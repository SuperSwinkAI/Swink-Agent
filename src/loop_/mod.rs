//! Core agent loop execution engine.
//!
//! Implements the nested inner/outer loop, tool dispatch, steering/follow-up
//! injection, event emission, retry integration, error/abort handling, and max
//! tokens recovery. Stateless — all state is passed in via [`AgentLoopConfig`].

mod config;
mod event;
mod overflow;
mod stream;
mod tool_dispatch;
mod turn;
mod types;

pub use config::{AgentLoopConfig, DynamicPromptPlacement};
pub use event::{AgentEvent, TransferRejectionReason, TurnEndReason};
pub use types::*;

use std::error::Error as _;
use std::pin::Pin;
use std::sync::Arc;

use futures::Stream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, info, info_span};

use crate::error::AgentError;
use crate::stream::StreamErrorKind;
use crate::types::{AgentMessage, AssistantMessage, ModelSpec, StopReason};
use crate::util::now_timestamp;

// ─── Constants ───────────────────────────────────────────────────────────────

/// Channel capacity for agent events. Sized to handle burst streaming
/// without backpressure under normal operation.
const EVENT_CHANNEL_CAPACITY: usize = 256;

// ─── Entry Points ────────────────────────────────────────────────────────────

/// Start a new agent loop with prompt messages.
///
/// Creates an initial context with the prompt messages, then runs the loop.
/// Returns a stream of `AgentEvent` values.
#[must_use]
pub fn agent_loop(
    prompt_messages: Vec<AgentMessage>,
    system_prompt: String,
    config: AgentLoopConfig,
    cancellation_token: CancellationToken,
) -> Pin<Box<dyn Stream<Item = AgentEvent> + Send>> {
    let initial_new_messages_len = prompt_messages.len();
    agent_loop_with_initial_new_messages_len(
        prompt_messages,
        initial_new_messages_len,
        system_prompt,
        config,
        cancellation_token,
    )
}

/// Resume an agent loop from existing messages.
///
/// Resumes from existing messages (no new prompt), calls the loop.
/// Returns a stream of `AgentEvent` values.
#[must_use]
pub fn agent_loop_continue(
    messages: Vec<AgentMessage>,
    initial_new_messages_len: usize,
    system_prompt: String,
    config: AgentLoopConfig,
    cancellation_token: CancellationToken,
) -> Pin<Box<dyn Stream<Item = AgentEvent> + Send>> {
    agent_loop_with_initial_new_messages_len(
        messages,
        initial_new_messages_len,
        system_prompt,
        config,
        cancellation_token,
    )
}

pub(crate) fn agent_loop_with_initial_new_messages_len(
    messages: Vec<AgentMessage>,
    initial_new_messages_len: usize,
    system_prompt: String,
    config: AgentLoopConfig,
    cancellation_token: CancellationToken,
) -> Pin<Box<dyn Stream<Item = AgentEvent> + Send>> {
    run_loop(
        messages,
        initial_new_messages_len,
        system_prompt,
        config,
        cancellation_token,
    )
}

// ─── Internal Loop ───────────────────────────────────────────────────────────

/// The core loop implementation. Spawns a task that drives the loop and sends
/// events through an mpsc channel, returning a stream of events.
fn run_loop(
    initial_messages: Vec<AgentMessage>,
    initial_new_messages_len: usize,
    system_prompt: String,
    config: AgentLoopConfig,
    cancellation_token: CancellationToken,
) -> Pin<Box<dyn Stream<Item = AgentEvent> + Send>> {
    let (tx, mut rx) = mpsc::channel::<AgentEvent>(EVENT_CHANNEL_CAPACITY);

    tokio::spawn(async move {
        run_loop_inner(
            initial_messages,
            initial_new_messages_len,
            system_prompt,
            config,
            cancellation_token,
            tx,
        )
        .await;
    });

    Box::pin(futures::stream::poll_fn(move |cx| rx.poll_recv(cx)))
}

/// Send an event through the channel. Returns false if the receiver is dropped.
pub async fn emit(tx: &mpsc::Sender<AgentEvent>, event: AgentEvent) -> bool {
    tx.send(event).await.is_ok()
}

// ─── run_loop_inner ──────────────────────────────────────────────────────────

/// The actual loop logic running inside the spawned task.
#[allow(clippy::too_many_lines)]
async fn run_loop_inner(
    initial_messages: Vec<AgentMessage>,
    initial_new_messages_len: usize,
    system_prompt: String,
    config: AgentLoopConfig,
    cancellation_token: CancellationToken,
    tx: mpsc::Sender<AgentEvent>,
) {
    let config = Arc::new(config);
    let span = info_span!(
        "agent.run",
        model_id = %config.model.model_id,
        provider = %config.model.provider,
        tool_count = config.tools.len(),
        message_count = initial_messages.len(),
    );
    async {
        info!(
            model = %config.model.model_id,
            provider = %config.model.provider,
            tools = config.tools.len(),
            "starting agent loop"
        );
        // Build the transfer chain and push the current agent name (if known)
        // so that circular transfers back to this agent are detected.
        let mut transfer_chain = config.transfer_chain.clone().unwrap_or_default();
        if let Some(ref name) = config.agent_name {
            // Ignore the error — when resuming from a handoff chain the agent
            // name may already be present as the latest hop.
            let _ = transfer_chain.push(name.clone());
        }

        let mut state = LoopState {
            context_messages: ContextMessages::new(initial_messages),
            pending_messages: Vec::new(),
            initial_new_messages_len,
            overflow_signal: false,
            overflow_recovery_attempted: false,
            turn_index: 0,
            accumulated_usage: crate::types::Usage::default(),
            accumulated_cost: crate::types::Cost::default(),
            last_assistant_message: None,
            last_tool_results: Vec::new(),
            transfer_chain,
            reasoning_only_nudged: false,
        };

        // 1. Emit AgentStart
        if !emit(&tx, AgentEvent::AgentStart).await {
            return;
        }

        // 2. Outer loop (follow-up phase)
        'outer: loop {
            // Inner loop (turn + tool phase)
            'inner: loop {
                let turn_result = turn::run_single_turn(
                    &config,
                    &mut state,
                    &system_prompt,
                    &cancellation_token,
                    &tx,
                )
                .await;

                let should_break = match turn_result {
                    TurnOutcome::ContinueInner => {
                        state.turn_index += 1;
                        false
                    }
                    TurnOutcome::BreakInner => {
                        state.turn_index += 1;
                        true
                    }
                    TurnOutcome::Return => return,
                };

                // Post-turn policies are evaluated inside the turn handlers
                // (handle_no_tool_calls / handle_tool_calls) against the
                // committed turn snapshot before TurnEnd is emitted or transfer
                // termination is honored. This lets policies replace the
                // assistant message before listeners observe the turn.

                if should_break {
                    break 'inner;
                }
            }

            // Post-loop policies: evaluate after inner loop exits
            {
                use crate::policy::{
                    PolicyContext, PolicySlot, PolicyVerdict, run_post_loop_policies_named,
                };

                let state_snapshot = {
                    let guard = config
                        .session_state
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    guard.clone()
                };
                let policy_ctx = PolicyContext {
                    turn_index: state.turn_index,
                    accumulated_usage: &state.accumulated_usage,
                    accumulated_cost: &state.accumulated_cost,
                    message_count: state.context_messages.len(),
                    overflow_signal: state.overflow_signal,
                    new_messages: &[], // no new messages at post-loop
                    state: &state_snapshot,
                };
                let (verdict, stopped_by) =
                    run_post_loop_policies_named(&config.post_loop_policies, &policy_ctx);
                match verdict {
                    PolicyVerdict::Continue => {}
                    PolicyVerdict::Stop(reason) => {
                        turn::emit_policy_stopped(
                            &tx,
                            PolicySlot::PostLoop,
                            (stopped_by.unwrap_or_default(), reason),
                        )
                        .await;
                        let _ = emit(
                            &tx,
                            AgentEvent::AgentEnd {
                                messages: Arc::new(state.context_messages.into_vec()),
                            },
                        )
                        .await;
                        return;
                    }
                    PolicyVerdict::Inject(msgs) => {
                        state.pending_messages.extend(msgs);
                        config
                            .runtime_state
                            .replace_pending_messages(&state.pending_messages);
                        continue 'outer;
                    }
                }
            }

            // Outer loop: poll follow-up messages
            if let Some(ref provider) = config.message_provider {
                let msgs = provider.poll_follow_up();
                if !msgs.is_empty() {
                    state.pending_messages.extend(msgs);
                    config
                        .runtime_state
                        .replace_pending_messages(&state.pending_messages);
                    continue 'outer;
                }
            }

            // No follow-up → emit AgentEnd and exit
            let _ = emit(
                &tx,
                AgentEvent::AgentEnd {
                    messages: Arc::new(state.context_messages.into_vec()),
                },
            )
            .await;
            info!("agent loop finished");
            return;
        }
    }
    .instrument(span)
    .await;
}

// ─── Helpers ─────────────────────────────────────────────────────────────────

/// Build a terminal `AssistantMessage` with the given stop reason and message.
fn build_terminal_message(
    model: &ModelSpec,
    stop_reason: StopReason,
    error_message: String,
) -> AssistantMessage {
    AssistantMessage {
        content: vec![],
        provider: model.provider.clone(),
        model_id: model.model_id.clone(),
        served_model_id: None,
        usage: crate::types::Usage::default(),
        cost: crate::types::Cost::default(),
        stop_reason,
        error_message: Some(error_message),
        error_kind: None,
        timestamp: now_timestamp(),
        cache_hint: None,
    }
}

/// Build an aborted `AssistantMessage`.
pub fn build_abort_message(model: &ModelSpec) -> AssistantMessage {
    build_terminal_message(
        model,
        StopReason::Aborted,
        "operation aborted via cancellation token".to_string(),
    )
}

/// Build an error `AssistantMessage` from a `AgentError`.
pub fn build_error_message(model: &ModelSpec, error: &AgentError) -> AssistantMessage {
    AssistantMessage {
        error_kind: stream_error_kind(error),
        ..build_terminal_message(model, StopReason::Error, format_error_with_sources(error))
    }
}

/// The [`StreamErrorKind`] that [`classify_stream_error`] maps to `error`.
pub const fn stream_error_kind(error: &AgentError) -> Option<StreamErrorKind> {
    match error {
        AgentError::ModelThrottled => Some(StreamErrorKind::Throttled),
        AgentError::ContextWindowOverflow { .. } => Some(StreamErrorKind::ContextWindowExceeded),
        AgentError::Auth { .. } => Some(StreamErrorKind::Auth),
        AgentError::NetworkError { .. } => Some(StreamErrorKind::Network),
        AgentError::ContentFiltered => Some(StreamErrorKind::ContentFiltered),
        AgentError::ModelRetired { .. } => Some(StreamErrorKind::ModelRetired),
        _ => None,
    }
}

pub fn format_error_with_sources(error: &AgentError) -> String {
    let mut message = error.to_string();
    let mut source = error.source();

    while let Some(err) = source {
        let source_message = err.to_string();
        if !source_message.is_empty() && !message.contains(&source_message) {
            message.push_str(": ");
            message.push_str(&source_message);
        }
        source = err.source();
    }

    message
}

/// Classify an `AssistantMessageEvent::Error` into a `AgentError`.
///
/// When `error_kind` is present, structural classification takes priority
/// over string matching on the error message.
///
/// Context-overflow errors classified through this entry point carry an empty
/// `model` id; use [`classify_stream_error_for_model`] when the in-flight
/// model is known so the error names it.
pub fn classify_stream_error(
    error_message: &str,
    stop_reason: StopReason,
    error_kind: Option<StreamErrorKind>,
) -> AgentError {
    classify_stream_error_for_model("", error_message, stop_reason, error_kind)
}

/// Classify an `AssistantMessageEvent::Error` into a `AgentError`, naming
/// `model_id` in model-scoped variants ([`AgentError::ContextWindowOverflow`]).
///
/// When `error_kind` is present, structural classification takes priority
/// over string matching on the error message.
#[allow(deprecated)]
pub fn classify_stream_error_for_model(
    model_id: &str,
    error_message: &str,
    stop_reason: StopReason,
    error_kind: Option<StreamErrorKind>,
) -> AgentError {
    // Prefer structural classification when the adapter provides it
    if let Some(kind) = error_kind {
        return match kind {
            StreamErrorKind::Throttled => AgentError::ModelThrottled,
            StreamErrorKind::ContextWindowExceeded => AgentError::ContextWindowOverflow {
                model: model_id.to_string(),
            },
            StreamErrorKind::Auth => AgentError::Auth {
                message: error_message.to_string(),
            },
            StreamErrorKind::Network => {
                AgentError::network(std::io::Error::other(error_message.to_string()))
            }
            StreamErrorKind::ContentFiltered => AgentError::ContentFiltered,
            StreamErrorKind::ModelRetired => AgentError::ModelRetired {
                message: error_message.to_string(),
            },
        };
    }

    // Fallback to string matching for adapters that don't set error_kind
    let lower = error_message.to_lowercase();
    if lower.contains("context window") || lower.contains("context_length_exceeded") {
        return AgentError::ContextWindowOverflow {
            model: model_id.to_string(),
        };
    }
    if lower.contains("rate limit") || lower.contains("429") || lower.contains("throttl") {
        return AgentError::ModelThrottled;
    }
    if lower.contains("cache miss")
        || lower.contains("cache not found")
        || lower.contains("cache_miss")
    {
        return AgentError::CacheMiss;
    }
    if lower.contains("content filter") || lower.contains("content_filter") {
        return AgentError::ContentFiltered;
    }
    if lower.contains("model_not_found")
        || lower.contains("model_decommissioned")
        || (lower.contains("model")
            && (lower.contains("decommissioned") || lower.contains("has been retired")))
    {
        return AgentError::ModelRetired {
            message: error_message.to_string(),
        };
    }
    // Deliberately no bare "401"/"403" digit matching: token counts and ids
    // trip substring checks on 3-digit codes far too easily.
    if lower.contains("unauthorized")
        || lower.contains("invalid api key")
        || lower.contains("authentication")
        || lower.contains("forbidden")
    {
        return AgentError::Auth {
            message: error_message.to_string(),
        };
    }
    if stop_reason == StopReason::Aborted {
        return AgentError::Aborted;
    }
    AgentError::StreamError {
        source: Box::new(std::io::Error::other(error_message.to_string())),
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
