//! Checkpoint policy — persists agent state after each turn.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex, PoisonError};

use tokio::task::JoinHandle;

#[cfg(test)]
use swink_agent::CheckpointFuture;
use swink_agent::{
    Checkpoint, CheckpointStore, PolicyContext, PolicyVerdict, PostTurnPolicy, TurnPolicyContext,
};

/// Persists a **single, continuously overwritten** checkpoint after each turn.
///
/// Every turn overwrites one stable ID, so disk cost stays **O(context)**
/// regardless of session length. The `FileCheckpointStore` save path is an
/// atomic temp-file-plus-rename write, so the overwrite can never leave a torn
/// or partial checkpoint behind.
///
/// On a crash you lose **at most one turn** (the one being written). There is
/// no per-turn history, so no time-travel restore.
///
/// The checkpoint ID is `"rolling"` by default, or `"{session}-rolling"` after
/// [`with_session_id`](Self::with_session_id) — scope it when multiple
/// sessions share one store so they don't overwrite each other's
/// last-known-good state.
///
/// Uses `tokio::spawn` to avoid blocking the sync policy evaluation loop, and
/// always returns [`PolicyVerdict::Continue`] — persistence is a side effect.
/// Saves are chained in turn order, so the checkpoint never regresses to an
/// earlier turn when a slow write finishes after a later one.
///
/// # Example
/// ```rust,ignore
/// use swink_agent_policies::RollingCheckpointPolicy;
/// use swink_agent::AgentOptions;
///
/// let opts = AgentOptions::new(...)
///     .with_post_turn_policy(RollingCheckpointPolicy::new(store).with_session_id("session-42"));
/// ```
pub struct RollingCheckpointPolicy {
    store: Arc<dyn CheckpointStore>,
    handle: tokio::runtime::Handle,
    id: String,
    /// The most recently spawned save. Every turn overwrites the same ID, so
    /// each save waits for its predecessor — otherwise an earlier turn's save
    /// could land last and roll the checkpoint back.
    last_save: Mutex<Option<JoinHandle<()>>>,
}

impl RollingCheckpointPolicy {
    /// Default checkpoint ID used when no session ID is configured.
    const DEFAULT_ID: &'static str = "rolling";

    /// Create a new `RollingCheckpointPolicy`. Captures `Handle::current()`.
    ///
    /// # Panics
    /// Panics if called outside a tokio runtime context.
    pub fn new(store: Arc<dyn CheckpointStore>) -> Self {
        Self {
            store,
            handle: tokio::runtime::Handle::current(),
            id: Self::DEFAULT_ID.to_string(),
            last_save: Mutex::new(None),
        }
    }

    /// Override the tokio runtime handle used for spawning saves.
    #[must_use]
    pub fn with_handle(mut self, handle: tokio::runtime::Handle) -> Self {
        self.handle = handle;
        self
    }

    /// Scope the rolling checkpoint ID to a session: the ID becomes
    /// `"{session}-rolling"`.
    ///
    /// Use this when multiple sessions write to the same store; otherwise they
    /// all roll the same `"rolling"` checkpoint and overwrite each other's
    /// last-known-good state.
    #[must_use]
    pub fn with_session_id(mut self, id: impl Into<String>) -> Self {
        self.id = format!("{}-{}", id.into(), Self::DEFAULT_ID);
        self
    }
}

impl std::fmt::Debug for RollingCheckpointPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RollingCheckpointPolicy")
            .field("store", &"...")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl PostTurnPolicy for RollingCheckpointPolicy {
    fn name(&self) -> &'static str {
        "rolling-checkpoint"
    }

    fn evaluate(&self, ctx: &PolicyContext<'_>, turn: &TurnPolicyContext<'_>) -> PolicyVerdict {
        let checkpoint = build_checkpoint(self.id.clone(), ctx, turn);
        let mut last_save = self
            .last_save
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let previous = last_save.take();
        let store = Arc::clone(&self.store);
        *last_save = Some(self.handle.spawn(async move {
            if let Some(previous) = previous {
                // A failed or panicked predecessor must not block this save.
                let _ = previous.await;
            }
            if let Err(e) = store.save_checkpoint(checkpoint).await {
                tracing::warn!(error = %e, "checkpoint save failed");
            }
        }));
        PolicyVerdict::Continue
    }
}

/// Build a checkpoint from the policy contexts.
fn build_checkpoint(
    id: String,
    ctx: &PolicyContext<'_>,
    turn: &TurnPolicyContext<'_>,
) -> Checkpoint {
    let mut checkpoint = Checkpoint::new(
        id,
        turn.system_prompt,
        &turn.model_spec.provider,
        &turn.model_spec.model_id,
        turn.context_messages,
    )
    .with_turn_count(ctx.turn_index)
    .with_usage(ctx.accumulated_usage.clone())
    .with_cost(ctx.accumulated_cost.clone());

    if !ctx.state.is_empty() {
        checkpoint = checkpoint.with_state(ctx.state.snapshot());
    }

    checkpoint
}

#[cfg(test)]
#[path = "checkpoint_tests.rs"]
mod tests;
