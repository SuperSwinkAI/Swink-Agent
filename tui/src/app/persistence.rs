//! Session persistence and credential helpers.

use std::io;

use swink_agent::{
    AgentMessage, ContentBlock, LlmMessage, SessionState, StopReason, ToolResultMessage,
};
use swink_agent_memory::now_utc;
use tracing::{info, warn};

#[cfg(feature = "cli")]
use crate::credentials;
use crate::session::{SessionMeta, SessionStore};
use crate::transport::ControlRequest;
use crate::ui::conversation::ConversationView;

use super::state::{App, ControlFollowUp, DisplayMessage, MessageRole};

impl App {
    fn restored_tool_result_message(tool_result: &ToolResultMessage) -> Option<DisplayMessage> {
        let content = ContentBlock::extract_text(&tool_result.content);
        if content.is_empty() {
            return None;
        }

        let role = if tool_result.is_error {
            MessageRole::Error
        } else {
            MessageRole::ToolResult
        };
        let summary = content
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(60)
            .collect::<String>();
        let mut message = DisplayMessage::new(role, content);
        message.collapsed = true;
        message.summary = summary;
        message.diff_data = crate::ui::diff::DiffData::from_details(&tool_result.details);
        Some(message)
    }

    /// Build the metadata for the next save. Preserves `created_at` and the
    /// optimistic-concurrency `sequence` from the last successful save.
    fn next_session_meta(&self) -> SessionMeta {
        let now = now_utc();
        match self.session.session_meta.clone() {
            Some(mut existing) => {
                existing.id.clone_from(&self.session.session_id);
                existing.title.clone_from(&self.mode.model_name);
                existing.updated_at = now;
                existing
            }
            None => SessionMeta::new(
                self.session.session_id.clone(),
                self.mode.model_name.clone(),
                now,
                now,
            ),
        }
    }

    /// Persist the current session. Returns an error if the save failed so that
    /// callers can surface it to the user instead of silently dropping failures.
    ///
    /// In transport mode the transcript lives behind the transport, so this
    /// queues a [`ControlRequest::SnapshotSession`] instead and returns
    /// `Ok(())`; the flush pass persists the response through
    /// [`persist_remote_snapshot`](Self::persist_remote_snapshot). A
    /// turn-I/O-only transport answers `Unsupported`, which keeps the old
    /// behavior of silently saving nothing.
    pub(super) fn auto_save_session(&mut self) -> io::Result<()> {
        let Some(ref store) = self.session.session_store else {
            return Ok(());
        };
        let Some(ref agent) = self.agent_io.agent else {
            if self.agent_io.external_transport {
                self.queue_control(
                    "session snapshot",
                    ControlRequest::SnapshotSession,
                    ControlFollowUp::SaveSnapshot { announce: false },
                );
            }
            return Ok(());
        };
        let state = agent.state();
        let session_state_snapshot = agent
            .session_state()
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .snapshot();
        let meta = self.next_session_meta();

        match store.save_full(
            &self.session.session_id,
            &meta,
            &state.messages,
            &session_state_snapshot,
        ) {
            Ok(persisted_meta) => {
                self.session.session_meta = Some(persisted_meta);
                Ok(())
            }
            Err(error) => {
                warn!(
                    session_id = %self.session.session_id,
                    error = %error,
                    "failed to save session"
                );
                Err(error)
            }
        }
    }

    /// Persist a transcript+state snapshot returned by the backend over the
    /// transport ([`ControlRequest::SnapshotSession`]).
    ///
    /// Same store path and meta handling as
    /// [`auto_save_session`](Self::auto_save_session); only the payload
    /// source differs (remote snapshot vs. in-process agent).
    pub(super) fn persist_remote_snapshot(
        &mut self,
        messages: &[AgentMessage],
        state: &serde_json::Value,
    ) -> io::Result<()> {
        let Some(ref store) = self.session.session_store else {
            return Ok(());
        };
        let meta = self.next_session_meta();
        match store.save_full(&self.session.session_id, &meta, messages, state) {
            Ok(persisted_meta) => {
                self.session.session_meta = Some(persisted_meta);
                Ok(())
            }
            Err(error) => {
                warn!(
                    session_id = %self.session.session_id,
                    error = %error,
                    "failed to save session"
                );
                Err(error)
            }
        }
    }

    pub(super) fn save_session(&mut self) {
        info!(session_id = %self.session.session_id, "saving session");
        if self.agent_io.agent.is_none() && self.agent_io.external_transport {
            // The snapshot round-trips through the backend; the flush pass
            // reports the save outcome (`announce`) when it lands.
            self.queue_control(
                "save session",
                ControlRequest::SnapshotSession,
                ControlFollowUp::SaveSnapshot { announce: true },
            );
            return;
        }
        match self.auto_save_session() {
            Ok(()) => {
                self.push_system_message(format!("Session saved: {}", self.session.session_id));
            }
            Err(error) => {
                self.push_system_message(format!("Failed to save session: {error}"));
            }
        }
    }

    pub(super) fn load_session(&mut self, id: &str) -> io::Result<()> {
        let Some(ref store) = self.session.session_store else {
            warn!("session persistence unavailable");
            self.push_system_message("Session persistence unavailable.".to_string());
            return Err(io::Error::other("session persistence unavailable"));
        };
        info!(session_id = %id, "loading session");
        let registry = self
            .agent_io
            .agent
            .as_ref()
            .and_then(|a| a.custom_message_registry());
        let result: io::Result<_> = (|| {
            let (meta, messages, saved_state) = store.load_full(id, registry)?;
            // Validate the snapshot up front for both drive modes; the raw
            // value is kept alongside so transport mode can forward it to
            // the backend as loaded.
            let restored_state = match saved_state.clone() {
                Some(snapshot) => {
                    SessionState::restore_from_snapshot(snapshot).map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("invalid session state snapshot for session {id}: {error}"),
                        )
                    })?
                }
                None => SessionState::new(),
            };

            Ok((meta, messages, saved_state, restored_state))
        })();

        match result {
            Ok((meta, messages, saved_state, restored_state)) => {
                let mut display_messages = Vec::new();
                for msg in &messages {
                    match msg {
                        AgentMessage::Llm(LlmMessage::User(user)) => {
                            display_messages.push(DisplayMessage::new(
                                MessageRole::User,
                                ContentBlock::extract_text(&user.content),
                            ));
                        }
                        AgentMessage::Llm(LlmMessage::Assistant(assistant)) => {
                            let (text, thinking) = DisplayMessage::assistant_content(assistant);
                            let (role, content) = if assistant.stop_reason == StopReason::Error {
                                let content = if text.is_empty() {
                                    assistant.error_message.clone().unwrap_or_default()
                                } else {
                                    text
                                };
                                (MessageRole::Error, content)
                            } else {
                                (MessageRole::Assistant, text)
                            };
                            let mut message = DisplayMessage::new(role, content);
                            message.thinking = thinking;
                            display_messages.push(message);
                        }
                        AgentMessage::Llm(LlmMessage::ToolResult(tool_result)) => {
                            if let Some(message) = Self::restored_tool_result_message(tool_result) {
                                display_messages.push(message);
                            }
                        }
                        // Covers AgentMessage::Custom (not displayed in the
                        // TUI) and, since AgentMessage / LlmMessage are
                        // #[non_exhaustive], any future variant.
                        &_ => {}
                    }
                }
                self.view.messages = display_messages;
                self.session.session_id = id.to_string();
                self.mode.model_name.clone_from(&meta.title);
                self.session.session_meta = Some(meta.clone());
                self.view.conversation = ConversationView::new();
                self.trim_messages_to_recent_turns();
                if let Some(agent) = &mut self.agent_io.agent {
                    *agent
                        .session_state()
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = restored_state;
                    agent.set_messages(messages);
                } else if self.agent_io.external_transport {
                    // Push the loaded transcript and state into the remote
                    // agent so the backend's conversation matches the
                    // restored display. On `Unsupported` the flush pass
                    // shows a notice while the local display stays restored.
                    self.queue_control(
                        "restore session",
                        ControlRequest::RestoreSession {
                            messages,
                            state: saved_state,
                        },
                        ControlFollowUp::Discard,
                    );
                }
                self.push_system_message(format!(
                    "Loaded session: {} ({} messages)",
                    id,
                    self.view.messages.len()
                ));
                Ok(())
            }
            Err(error) => {
                warn!(session_id = %id, error = %error, "failed to load session");
                self.push_system_message(format!("Failed to load session: {error}"));
                Err(error)
            }
        }
    }

    /// Load a prior session into the app before the event loop starts.
    ///
    /// Returns [`io::Error`] with kind [`io::ErrorKind::NotFound`] when the session
    /// does not exist, allowing CLI callers to surface the correct exit code.
    pub fn resume_into(&mut self, id: &str) -> io::Result<()> {
        self.load_session(id)
    }

    pub(super) fn list_sessions(&mut self) {
        use std::fmt::Write;

        let Some(ref store) = self.session.session_store else {
            self.push_system_message("Session persistence unavailable.".to_string());
            return;
        };
        match store.list() {
            Ok(sessions) if sessions.is_empty() => {
                self.push_system_message("No saved sessions.".to_string());
            }
            Ok(sessions) => {
                let mut text = String::from("Saved sessions:\n");
                for session in &sessions {
                    let current = if session.id == self.session.session_id {
                        " (current)"
                    } else {
                        ""
                    };
                    let _ = writeln!(text, "  {} — {}{current}", session.id, session.title);
                }
                text.push_str("\nUse #load <id> to restore a session.");
                self.push_system_message(text);
            }
            Err(error) => {
                self.push_system_message(format!("Failed to list sessions: {error}"));
            }
        }
    }

    #[cfg(not(feature = "cli"))]
    pub(super) fn store_key(&mut self, _provider: &str, _key: &str) {
        self.push_system_message("This build does not store API keys.".to_string());
    }

    #[cfg(not(feature = "cli"))]
    pub(super) fn list_keys(&mut self) {
        self.push_system_message("This build does not store API keys.".to_string());
    }

    #[cfg(feature = "cli")]
    pub(super) fn store_key(&mut self, provider: &str, key: &str) {
        match credentials::store_credential(provider, key) {
            Ok(()) => {
                info!(provider = %provider, "API key stored");
                self.push_system_message(format!("API key stored for: {provider}"));
            }
            Err(error) => {
                warn!(provider = %provider, error = %error, "failed to store API key");
                self.push_system_message(format!("Failed to store key: {error}"));
            }
        }
    }

    #[cfg(feature = "cli")]
    pub(super) fn list_keys(&mut self) {
        use std::fmt::Write;

        let status = credentials::check_credentials();
        let providers = credentials::providers();
        let mut text = String::from("Provider credentials:\n");
        for provider in &providers {
            let configured = status.get(provider.key_name).copied().unwrap_or(false);
            let icon = if configured { "✓" } else { "✗" };
            let note = if provider.requires_key {
                ""
            } else {
                " (no key needed)"
            };
            let _ = writeln!(
                text,
                "  {icon} {} — {}{note}",
                provider.name, provider.description
            );
        }
        text.push_str("\nUse #key <provider> <api-key> to store a key.");
        self.push_system_message(text);
    }
}
