use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info_span, warn};

use crate::policy::{
    PolicyContext, PolicySlot, PolicyVerdict, TurnPolicyContext, run_post_turn_policies_named,
};
use crate::types::{
    AgentContext, AgentMessage, AssistantMessage, ContentBlock, LlmMessage, StopReason,
    ToolResultMessage, TurnSnapshot,
};
use crate::util::now_timestamp;

use super::overflow::{OverflowRecoveryResult, attempt_overflow_recovery};
use super::stream::{capability_filter_tools, stream_with_retry};
use super::tool_dispatch::execute_tools_concurrently;
use super::{
    AgentEvent, AgentLoopConfig, ContextMessages, LoopState, StreamResult, ToolCallInfo,
    ToolExecOutcome, TransferRejectionReason, TurnEndReason, TurnOutcome, build_abort_message,
    emit,
};

/// Run a single turn of the inner loop: inject pending messages, transform
/// context, stream the assistant response, handle tool calls, and emit events.
#[allow(clippy::too_many_lines)]
#[allow(deprecated)]
pub async fn run_single_turn(
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    system_prompt: &str,
    cancellation_token: &CancellationToken,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    debug!(
        context_messages = state.context_messages.len(),
        pending_messages = state.pending_messages.len(),
        "turn starting"
    );

    // Reset per-turn overflow recovery flag so each turn gets an independent
    // recovery opportunity.
    state.overflow_recovery_attempted = false;

    // i. Inject any pending messages into context.
    // Snapshot fresh input before transformation so PreTurn policies inspect the
    // actual pending batch even if transformers prepend, remove, or reorder
    // context messages.
    let fresh_messages_start = if state.turn_index == 0 {
        state
            .context_messages
            .len()
            .saturating_sub(state.initial_new_messages_len)
    } else {
        state.context_messages.len()
    };
    if !state.pending_messages.is_empty() {
        state.context_messages.append(&mut state.pending_messages);
    }
    let fresh_messages = clone_messages_for_policy_snapshot(
        &state.context_messages.as_slice()[fresh_messages_start..],
    );
    state.initial_new_messages_len = 0;
    clear_pending_message_snapshot(config);
    // Sync the full context (including newly consumed pending messages) to the
    // loop_context_snapshot so that a concurrent pause() call can reconstruct
    // the complete message history even before this turn's TurnEnd event is
    // processed by the agent side.
    sync_loop_context_snapshot(config, state);

    // Check cancellation
    if cancellation_token.is_cancelled() {
        return handle_cancellation(config, state, tx).await;
    }

    // ii-a. Publish the previously-recorded cached prefix length into the
    // sliding-window transformer so compaction protects the cache boundary.
    // This must happen BEFORE `run_context_transformers` so the compaction
    // pass sees the right anchor.
    if config.cache_config.is_some()
        && let Some(ref transformer) = config.transform_context
    {
        let prior_prefix = {
            let cache_state = config
                .cache_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache_state.cached_prefix_len
        };
        // Clamp to the current message count so compaction never treats a
        // stale oversized prefix as the anchor.
        let clamped = prior_prefix.min(state.context_messages.len());
        if let Some(sw) = transformer
            .as_any()
            .downcast_ref::<crate::context_transformer::SlidingWindowTransformer>()
        {
            sw.publish_cached_prefix(clamped);
        }
    }

    // ii. Run context transformers (async first, then sync)
    run_context_transformers(
        config,
        &mut state.context_messages,
        state.overflow_signal,
        tx,
    )
    .await;
    state.overflow_signal = false;

    // Pre-turn policies: check budget, turn caps, etc. against the transformed
    // context that will be prepared for the provider call.
    {
        #[allow(deprecated)]
        use crate::policy::{PolicyContext, PolicyVerdict, run_pre_turn_policies_named};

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
            new_messages: &fresh_messages,
            state: &state_snapshot,
        };
        let (verdict, stopped_by) =
            run_pre_turn_policies_named(&config.pre_turn_policies, &policy_ctx);
        match verdict {
            PolicyVerdict::Continue => {}
            PolicyVerdict::Stop(reason) => {
                emit_policy_stopped(
                    tx,
                    PolicySlot::PreTurn,
                    (stopped_by.unwrap_or_default(), reason),
                )
                .await;
                // Emit AgentEnd directly — no TurnStart was emitted yet.
                let _ = super::emit(
                    tx,
                    super::AgentEvent::AgentEnd {
                        messages: Arc::new(state.context_messages.take_vec()),
                    },
                )
                .await;
                return TurnOutcome::Return;
            }
            PolicyVerdict::Inject(msgs) => {
                state.context_messages.extend(msgs);
                sync_loop_context_snapshot(config, state);
            }
        }
    }

    // Emit TurnStart
    if !emit(tx, AgentEvent::TurnStart).await {
        return TurnOutcome::Return;
    }

    let turn_span = info_span!(
        "agent.turn",
        agent.turn_index = state.turn_index,
        agent.stop_reason = tracing::field::Empty,
    );
    let _turn_guard = turn_span.enter();

    // ii-c. Annotate context messages with cache hints if caching is configured.
    //
    // The cached prefix is the count of leading messages whose content is
    // stable enough to be cached on the provider side. We treat the entire
    // current `context_messages` (post-compaction, pre-stream) as the
    // cacheable prefix on a `Write` turn: any new assistant reply or
    // subsequent user message appended later this turn or on the next turn
    // naturally falls outside the prefix. On a `Read` turn we reuse the
    // previously-recorded boundary, clamped to the current context length so
    // compaction-induced shrinkage never produces an out-of-bounds prefix.
    if let Some(ref cache_config) = config.cache_config {
        // Scope the MutexGuard so it's dropped before any await.
        let cache_event = {
            // Cache hints mutate messages in place, so this path invalidates
            // the snapshot mirror and re-clones the history at the next
            // `TurnEnd` (matching the pre-mirror cost for cache users).
            let context_messages = state.context_messages.make_mut();
            let mut cache_state = config
                .cache_state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let hint = cache_state.advance_turn(cache_config);
            let current_len = context_messages.len();
            let prior_prefix = cache_state.cached_prefix_len.min(current_len);

            // Compute the effective prefix for this turn based on the hint.
            // On `Write` we refresh the cache boundary to cover the whole
            // current context (every leading message is a candidate for the
            // new cache). On `Read` we reuse the boundary from the last
            // `Write`, clamped to today's context.
            let prefix_len = match hint {
                crate::context_cache::CacheHint::Write { .. } => current_len,
                crate::context_cache::CacheHint::Read => prior_prefix,
            };

            // Estimate prefix tokens and check min_tokens threshold
            let prefix_tokens: usize = context_messages
                .iter()
                .take(prefix_len)
                .map(crate::context::estimate_tokens)
                .sum();

            if prefix_tokens >= cache_config.min_tokens && prefix_len > 0 {
                // Annotate cacheable prefix messages with the hint
                for msg in context_messages.iter_mut().take(prefix_len) {
                    msg.set_cache_hint(hint.clone());
                }
                // Clear hints on messages beyond the prefix
                for msg in context_messages.iter_mut().skip(prefix_len) {
                    msg.clear_cache_hint();
                }
                cache_state.cached_prefix_len = prefix_len;
                drop(cache_state);
                Some((hint, prefix_tokens))
            } else {
                // Threshold not met: clear any stale hints and leave the
                // recorded prefix alone on `Read`; on `Write` we reset so the
                // next eligible turn starts fresh.
                for msg in &mut *context_messages {
                    msg.clear_cache_hint();
                }
                drop(cache_state);
                None
            }
        };
        // Cache hints rewrote messages in place; refresh the pause snapshot
        // before any await so `pause()` checkpoints the annotated context.
        sync_loop_context_snapshot(config, state);

        // Emit CacheAction event (after guard is dropped)
        if let Some((hint, prefix_tokens)) = cache_event {
            let _ = emit(
                tx,
                AgentEvent::CacheAction {
                    hint,
                    prefix_tokens,
                },
            )
            .await;
        }
    }

    // ii-d. Inject dynamic system prompt as a user-role message (non-cacheable)
    let dynamic_prompt_injected = build_dynamic_system_prompt_message(config);

    // iii. Apply convert_to_llm to filter messages for the provider
    let llm_messages = build_llm_messages(
        config,
        state.context_messages.as_slice(),
        dynamic_prompt_injected.as_ref(),
    );

    // iv. Resolve a per-call API key if configured
    let api_key = if let Some(ref get_key) = config.get_api_key {
        get_key(&config.model.provider)
            .await
            .map(crate::SecretString::from)
    } else {
        None
    };

    // v. Build context and call StreamFn with retry logic.
    // Filter tools based on model capabilities (strip tools if the model
    // does not support tool use).
    let effective_tools = capability_filter_tools(&config.model, &config.tools);
    let agent_context = AgentContext {
        system_prompt: system_prompt.to_string(),
        messages: Vec::new(),
        tools: effective_tools,
    };

    // Emit BeforeLlmCall
    if !emit(
        tx,
        AgentEvent::BeforeLlmCall {
            system_prompt: system_prompt.to_string(),
            messages: llm_messages.clone(),
            model: config.model.clone(),
        },
    )
    .await
    {
        return TurnOutcome::Return;
    }

    let turn_start = Instant::now();
    let llm_start = Instant::now();
    let stream_result = stream_with_retry(
        config,
        &agent_context,
        &llm_messages,
        system_prompt,
        api_key.clone(),
        true,
        cancellation_token,
        tx,
    )
    .await;
    let llm_call_duration = llm_start.elapsed();

    // ─── Emergency in-place overflow recovery (T069/T070) ───────────────
    let stream_result = if matches!(stream_result, StreamResult::ContextOverflow) {
        match attempt_overflow_recovery(
            config,
            state,
            system_prompt,
            &agent_context,
            dynamic_prompt_injected.as_ref(),
            api_key,
            cancellation_token,
            tx,
        )
        .await
        {
            OverflowRecoveryResult::Recovered(result) => *result,
            OverflowRecoveryResult::Failed(outcome) => return outcome,
        }
    } else {
        stream_result
    };

    let Some(mut assistant_message) =
        handle_stream_result(stream_result, config, state, system_prompt, tx).await
    else {
        return TurnOutcome::Return;
    };

    // vi-b. Price the response when the adapter left `cost` at zero (issue
    // #1100). Every built-in remote adapter reports `Usage` but emits
    // `Cost::default()`; only the proxy adapter passes real billed cost
    // through. Doing this in the loop — rather than in each adapter — covers
    // third-party `StreamFn` implementations too, and guarantees the priced
    // cost reaches accumulation, policies, metrics, the context history, and
    // the `TurnEnd` event alike. Adapters that priced their own response keep
    // precedence; after them, an operator-declared `CostCalculator` (issue
    // #1084) outranks the compiled catalog.
    //
    // The main streaming path already priced this message in
    // `finalize_stream_message`, so that `MessageEnd` consumers see real cost
    // too; this call is idempotent (a non-zero cost is never overwritten) and
    // catches the paths that bypass it — overflow recovery and abort messages.
    if crate::model_catalog::price_assistant_message_with(
        &mut assistant_message,
        config.cost_calculator.as_deref(),
    ) {
        debug!(
            model_id = %assistant_message.model_id,
            cost = assistant_message.cost.total,
            "priced assistant message (adapter reported no cost)"
        );
    }

    // Record OTel-compatible attributes on the turn span.
    turn_span.record(
        "agent.stop_reason",
        tracing::field::debug(&assistant_message.stop_reason),
    );

    // vii. Check stop_reason for error/aborted
    if matches!(
        assistant_message.stop_reason,
        StopReason::Error | StopReason::Aborted
    ) {
        return handle_error_stop(assistant_message, state, config, system_prompt, tx).await;
    }

    // viii. Extract tool calls from assistant message content. `extract_tool_calls`
    // derives `is_incomplete` from `partial_json.is_some()`, so it must run BEFORE
    // `sanitize_incomplete_tool_calls` clears that field.
    let tool_calls = extract_tool_calls(&assistant_message);

    // Issue #619: coerce any `ToolCall` blocks with `partial_json.is_some()` or
    // non-object `arguments` into a valid empty-object call before the assistant
    // message reaches any adapter again. Pairs with `recover_incomplete_tool_calls`
    // which inserts a matching synthetic error `ToolResult` for each incomplete
    // call so the provider sees a well-formed tool_use / tool_result pair.
    let fixed = crate::stream::sanitize_incomplete_tool_calls(&mut assistant_message);
    if fixed > 0 {
        debug!(
            fixed,
            "sanitized incomplete tool-use blocks before adapter dispatch"
        );
    }

    // ix. If no tool calls: emit TurnEnd, exit inner loop
    if tool_calls.is_empty() {
        return handle_no_tool_calls(
            assistant_message,
            state,
            config,
            system_prompt,
            llm_call_duration,
            turn_start,
            tx,
        )
        .await;
    }

    // x-xiii. Process tool calls
    handle_tool_calls(
        config,
        state,
        assistant_message,
        tool_calls,
        system_prompt,
        llm_call_duration,
        turn_start,
        cancellation_token,
        tx,
    )
    .await
}

pub(super) fn build_dynamic_system_prompt_message(
    config: &Arc<AgentLoopConfig>,
) -> Option<LlmMessage> {
    config
        .dynamic_system_prompt
        .as_ref()
        .and_then(|dynamic_fn| {
            let dynamic_text = dynamic_fn();
            if dynamic_text.is_empty() {
                None
            } else {
                Some(LlmMessage::User(crate::types::UserMessage {
                    content: vec![ContentBlock::Text { text: dynamic_text }],
                    timestamp: now_timestamp(),
                    cache_hint: None,
                }))
            }
        })
}

pub(super) fn build_llm_messages(
    config: &AgentLoopConfig,
    context_messages: &[AgentMessage],
    dynamic_prompt_injected: Option<&LlmMessage>,
) -> Vec<LlmMessage> {
    let mut llm_messages: Vec<LlmMessage> = context_messages
        .iter()
        .filter_map(|message| (config.convert_to_llm)(message))
        .collect();

    let dynamic_prompt_first = dynamic_prompt_injected.is_some()
        && config.dynamic_prompt_placement != super::DynamicPromptPlacement::End;
    #[allow(deprecated)]
    let legacy_hints = config.cache_config.is_some();
    if matches!(
        config.stream_options.cache_strategy,
        crate::stream::CacheStrategy::Auto
    ) && !dynamic_prompt_first
        && !legacy_hints
    {
        mark_history_boundaries(&mut llm_messages, config.stream_options.cache_lifetime);
    }

    if let Some(dynamic_prompt) = dynamic_prompt_injected {
        match config.dynamic_prompt_placement {
            super::DynamicPromptPlacement::End => llm_messages.push(dynamic_prompt.clone()),
            _ => llm_messages.insert(0, dynamic_prompt.clone()),
        }
    }

    llm_messages
}

const fn cache_hint_slot(message: &mut LlmMessage) -> &mut Option<crate::context_cache::CacheHint> {
    match message {
        LlmMessage::User(m) => &mut m.cache_hint,
        LlmMessage::Assistant(m) => &mut m.cache_hint,
        LlmMessage::ToolResult(m) => &mut m.cache_hint,
    }
}

fn mark_history_boundaries(messages: &mut [LlmMessage], lifetime: crate::stream::CacheLifetime) {
    let ttl = Duration::from_secs(match lifetime {
        crate::stream::CacheLifetime::Extended => 3600,
        _ => 300,
    });
    for message in messages.iter_mut() {
        *cache_hint_slot(message) = None;
    }
    let previous = messages
        .iter()
        .rposition(|message| matches!(message, LlmMessage::Assistant(_)))
        .and_then(|index| index.checked_sub(1));
    for index in [messages.len().checked_sub(1), previous]
        .into_iter()
        .flatten()
    {
        *cache_hint_slot(&mut messages[index]) =
            Some(crate::context_cache::CacheHint::Write { ttl });
    }
}

fn clone_messages_for_policy_snapshot(messages: &[AgentMessage]) -> Vec<AgentMessage> {
    messages
        .iter()
        .filter_map(|message| match message {
            AgentMessage::Llm(llm) => Some(AgentMessage::Llm(llm.clone())),
            AgentMessage::Custom(custom) => custom.clone_box().map_or_else(
                || {
                    tracing::warn!(
                        "CustomMessage {:?} does not support clone_box; dropped from pre-turn policy fresh-message snapshot",
                        custom
                    );
                    None
                },
                |cloned| Some(AgentMessage::Custom(cloned)),
            ),
        })
        .collect()
}

// ─── Context transformer runner ─────────────────────────────────────────

/// Run async and sync context transformers in sequence, emitting
/// `ContextCompacted` events for each. Returns whether any compaction occurred.
pub(super) async fn run_context_transformers(
    config: &AgentLoopConfig,
    messages: &mut ContextMessages,
    overflow: bool,
    tx: &mpsc::Sender<AgentEvent>,
) -> bool {
    // Fast path: no transformer configured — do not touch the history, so
    // its snapshot mirror stays valid.
    if config.async_transform_context.is_none() && config.transform_context.is_none() {
        return false;
    }

    // Transformers mutate the history in place, invalidating the snapshot
    // mirror; the next `TurnEnd` snapshot re-clones the full history.
    let messages = messages.make_mut();
    let mut any_compacted = false;

    // Each transformer may mutate context even without reporting compaction.
    // Refresh the pause snapshot right after each run — before the awaited
    // `ContextCompacted` emit — so a concurrent `pause()` never checkpoints
    // the pre-transform history (issue #1312).

    // Async transformer runs first
    if let Some(ref async_transformer) = config.async_transform_context {
        let report = async_transformer.transform(messages, overflow).await;
        config.runtime_state.replace_loop_context(messages);
        if let Some(report) = report {
            any_compacted = true;
            let _ = emit(tx, AgentEvent::ContextCompacted { report }).await;
        }
    }

    // Sync transformer runs second
    if let Some(ref transformer) = config.transform_context {
        let report = transformer.transform(messages, overflow);
        config.runtime_state.replace_loop_context(messages);
        if let Some(report) = report {
            any_compacted = true;
            let _ = emit(tx, AgentEvent::ContextCompacted { report }).await;
        }
    }

    any_compacted
}

fn clear_pending_message_snapshot(config: &AgentLoopConfig) {
    config.runtime_state.clear_pending_messages();
}

fn sync_pending_message_snapshot(config: &AgentLoopConfig, state: &LoopState) {
    config
        .runtime_state
        .replace_pending_messages(&state.pending_messages);
}

fn mark_assistant_message_aborted(message: &AssistantMessage) -> AssistantMessage {
    let mut aborted = message.clone();
    aborted.stop_reason = StopReason::Aborted;
    aborted.error_message = Some("operation aborted via cancellation token".to_string());
    aborted.error_kind = None;
    aborted.timestamp = now_timestamp();
    aborted
}

/// Sync the full loop context to the shared `loop_context_snapshot` so that
/// `Agent::pause()` can recover messages already drained from the shared pending
/// queue but not yet written back to `state.messages` by a `TurnEnd` event.
fn sync_loop_context_snapshot(config: &AgentLoopConfig, state: &LoopState) {
    config
        .runtime_state
        .replace_loop_context(state.context_messages.as_slice());
}

// ─── Shared helpers ──────────────────────────────────────────────────────

/// Update accumulated usage/cost and track the last assistant message.
fn accumulate_turn_state(state: &mut LoopState, message: &AssistantMessage) {
    state.accumulated_usage += message.usage.clone();
    state.accumulated_cost += message.cost.clone();
    state.last_assistant_message = Some(message.clone());
}

/// Emit turn metrics if a collector is configured.
async fn emit_turn_metrics(
    config: &Arc<AgentLoopConfig>,
    state: &LoopState,
    message: &AssistantMessage,
    llm_call_duration: Duration,
    tool_executions: Vec<crate::metrics::ToolExecMetrics>,
    turn_start: Instant,
) {
    if let Some(ref collector) = config.metrics_collector {
        let metrics = crate::metrics::TurnMetrics {
            turn_index: state.turn_index,
            llm_call_duration,
            tool_executions,
            usage: message.usage.clone(),
            cost: message.cost.clone(),
            turn_duration: turn_start.elapsed(),
        };
        collector.on_metrics(&metrics).await;
    }
}

/// Emit `TurnEnd` followed by `AgentEnd`, returning `TurnOutcome::Return`.
///
/// Consolidates the repeated pattern of emitting these two terminal events
/// and draining `context_messages` into the `AgentEnd` payload.
pub(super) async fn emit_turn_end_and_agent_end(
    assistant_message: AssistantMessage,
    tool_results: Vec<ToolResultMessage>,
    reason: TurnEndReason,
    snapshot: TurnSnapshot,
    state: &mut LoopState,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    if !emit(
        tx,
        AgentEvent::TurnEnd {
            assistant_message,
            tool_results,
            reason,
            snapshot,
        },
    )
    .await
    {
        return TurnOutcome::Return;
    }
    let _ = emit(
        tx,
        AgentEvent::AgentEnd {
            messages: Arc::new(state.context_messages.take_vec()),
        },
    )
    .await;
    TurnOutcome::Return
}

/// Emits [`AgentEvent::PolicyStopped`] for a policy that stopped the loop.
pub(super) async fn emit_policy_stopped(
    tx: &mpsc::Sender<AgentEvent>,
    slot: PolicySlot,
    (policy, reason): (String, String),
) {
    tracing::info!(policy = %policy, ?slot, "policy stopped agent: {reason}");
    let _ = emit(
        tx,
        AgentEvent::PolicyStopped {
            slot,
            policy,
            reason,
        },
    )
    .await;
}

/// Emit only `AgentEnd`, returning `TurnOutcome::Return`.
async fn emit_agent_end(state: &mut LoopState, tx: &mpsc::Sender<AgentEvent>) -> TurnOutcome {
    let _ = emit(
        tx,
        AgentEvent::AgentEnd {
            messages: Arc::new(state.context_messages.take_vec()),
        },
    )
    .await;
    TurnOutcome::Return
}

// ─── Snapshot builder ────────────────────────────────────────────────────

/// Build a `TurnSnapshot` from current loop state.
///
/// Extracts LLM messages from `context_messages` as shared `Arc` clones —
/// only messages touched since the previous snapshot are deep-cloned — using
/// the accumulated usage/cost and the given stop reason.
pub(super) fn build_snapshot(
    state: &mut LoopState,
    stop_reason: StopReason,
    state_delta: Option<crate::StateDelta>,
) -> TurnSnapshot {
    TurnSnapshot {
        turn_index: state.turn_index,
        messages: state.context_messages.snapshot_llm(),
        usage: state.accumulated_usage.clone(),
        cost: state.accumulated_cost.clone(),
        stop_reason,
        state_delta,
    }
}

/// Flush the session state delta and emit a `StateChanged` event if non-empty.
async fn flush_state_delta(
    config: &AgentLoopConfig,
    tx: &mpsc::Sender<AgentEvent>,
) -> Option<crate::StateDelta> {
    let delta = {
        let mut s = config
            .session_state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        s.flush_delta()
    };
    if delta.is_empty() {
        None
    } else {
        let _ = emit(
            tx,
            AgentEvent::StateChanged {
                delta: delta.clone(),
            },
        )
        .await;
        Some(delta)
    }
}

// ─── run_single_turn helpers ─────────────────────────────────────────────────

async fn emit_cancellation_for_turn(
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    tx: &mpsc::Sender<AgentEvent>,
    emit_turn_start: bool,
    emit_message_start: bool,
) -> TurnOutcome {
    let abort_msg = build_abort_message(&config.model);
    let msg_for_event = abort_msg.clone();
    state
        .context_messages
        .push(AgentMessage::Llm(LlmMessage::Assistant(abort_msg)));
    if emit_turn_start && !emit(tx, AgentEvent::TurnStart).await {
        return TurnOutcome::Return;
    }
    if emit_message_start && !emit(tx, AgentEvent::MessageStart).await {
        return TurnOutcome::Return;
    }
    if !emit(
        tx,
        AgentEvent::MessageEnd {
            message: msg_for_event.clone(),
        },
    )
    .await
    {
        return TurnOutcome::Return;
    }
    let snapshot = build_snapshot(state, StopReason::Aborted, None);
    emit_turn_end_and_agent_end(
        msg_for_event,
        vec![],
        TurnEndReason::Cancelled,
        snapshot,
        state,
        tx,
    )
    .await
}

/// Emit cancellation events and return before the turn has started.
pub(super) async fn handle_cancellation(
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    emit_cancellation_for_turn(config, state, tx, true, true).await
}

/// Emit cancellation events for a turn that already emitted `TurnStart`.
pub(super) async fn handle_started_turn_cancellation(
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    emit_cancellation_for_turn(config, state, tx, false, false).await
}

/// Process the `StreamResult`, returning the assistant message on success,
/// or `None` if the loop should return (overflow, abort, or channel closed).
async fn handle_stream_result(
    result: StreamResult,
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    system_prompt: &str,
    tx: &mpsc::Sender<AgentEvent>,
) -> Option<AssistantMessage> {
    match result {
        StreamResult::Message(msg) => Some(msg),
        StreamResult::ContextOverflow => {
            // Context overflow is now handled in-place by attempt_overflow_recovery
            // before reaching this function. If we get here, it means recovery
            // was not attempted (should not happen in normal flow).
            debug!("unexpected ContextOverflow in handle_stream_result");
            None
        }
        StreamResult::Aborted => {
            let abort_msg = build_abort_message(&config.model);
            let assistant_ctx_index = state.context_messages.len();
            state
                .context_messages
                .push(AgentMessage::Llm(LlmMessage::Assistant(abort_msg.clone())));
            let (msg_for_event, policy_stop) =
                run_post_turn_policy_check(&abort_msg, &[], state, config, system_prompt);
            state.context_messages.set(
                assistant_ctx_index,
                AgentMessage::Llm(LlmMessage::Assistant(msg_for_event.clone())),
            );
            let snapshot = build_snapshot(state, StopReason::Aborted, None);
            if let Some(stop) = policy_stop {
                emit_policy_stopped(tx, PolicySlot::PostTurn, stop).await;
            }
            emit_turn_end_and_agent_end(
                msg_for_event,
                vec![],
                TurnEndReason::Aborted,
                snapshot,
                state,
                tx,
            )
            .await;
            None
        }
        StreamResult::ChannelClosed => None,
    }
}

/// Handle an error or aborted stop reason: emit `TurnEnd` + `AgentEnd` and return.
async fn handle_error_stop(
    assistant_message: AssistantMessage,
    state: &mut LoopState,
    config: &Arc<AgentLoopConfig>,
    system_prompt: &str,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    // Issue #619: scrub any incomplete tool-use blocks before we persist the
    // message into `context_messages` — even on terminal error paths a resumed
    // session (e.g. continuation) could replay this history to an adapter.
    let mut assistant_message = assistant_message;
    crate::stream::sanitize_incomplete_tool_calls(&mut assistant_message);

    let is_abort = assistant_message.stop_reason == StopReason::Aborted;
    if is_abort {
        warn!("agent loop stopping due to abort");
    } else {
        error!(
            stop_reason = ?assistant_message.stop_reason,
            error_kind = ?assistant_message.error_kind,
            "agent loop stopping due to error"
        );
    }
    let msg_for_event = assistant_message.clone();
    let stop = assistant_message.stop_reason;
    let assistant_ctx_index = state.context_messages.len();
    state
        .context_messages
        .push(AgentMessage::Llm(LlmMessage::Assistant(assistant_message)));
    let (msg_for_event, policy_stop) =
        run_post_turn_policy_check(&msg_for_event, &[], state, config, system_prompt);
    state.context_messages.set(
        assistant_ctx_index,
        AgentMessage::Llm(LlmMessage::Assistant(msg_for_event.clone())),
    );
    let snapshot = build_snapshot(state, stop, None);
    let reason = if is_abort {
        TurnEndReason::Aborted
    } else {
        TurnEndReason::Error
    };
    // CRITICAL: On error/abort, exit immediately — no follow-up polling
    if let Some(stop) = policy_stop {
        emit_policy_stopped(tx, PolicySlot::PostTurn, stop).await;
    }
    emit_turn_end_and_agent_end(msg_for_event, vec![], reason, snapshot, state, tx).await
}

/// Extract tool call info from the assistant message content blocks.
fn extract_tool_calls(message: &AssistantMessage) -> Vec<ToolCallInfo> {
    message
        .content
        .iter()
        .filter_map(|b| {
            if let ContentBlock::ToolCall {
                id,
                name,
                arguments,
                partial_json,
            } = b
            {
                Some(ToolCallInfo {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                    is_incomplete: partial_json.is_some(),
                })
            } else {
                None
            }
        })
        .collect()
}

/// Run post-turn policies and return the (possibly replaced) assistant message.
///
/// If a policy returns `Inject` with an `AssistantMessage`, it replaces the
/// original — the replacement is what gets committed to context and emitted in
/// `TurnEnd`. Non-assistant injected messages go to `pending_messages`.
///
/// Returns `(final_assistant_message, Option<stop_reason>)`.
pub(super) fn run_post_turn_policy_check(
    assistant_message: &AssistantMessage,
    tool_results: &[ToolResultMessage],
    state: &mut LoopState,
    config: &Arc<AgentLoopConfig>,
    system_prompt: &str,
) -> (AssistantMessage, Option<(String, String)>) {
    if config.post_turn_policies.is_empty() {
        return (assistant_message.clone(), None);
    }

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
        new_messages: &[], // current-turn data is in TurnPolicyContext
        state: &state_snapshot,
    };
    let turn_ctx = TurnPolicyContext {
        assistant_message,
        tool_results,
        stop_reason: assistant_message.stop_reason,
        system_prompt,
        model_spec: &config.model,
        context_messages: state.context_messages.as_slice(),
    };
    let (verdict, stopped_by) =
        run_post_turn_policies_named(&config.post_turn_policies, &policy_ctx, &turn_ctx);
    match verdict {
        PolicyVerdict::Continue => (assistant_message.clone(), None),
        PolicyVerdict::Stop(reason) => (
            assistant_message.clone(),
            Some((stopped_by.unwrap_or_default(), reason)),
        ),
        PolicyVerdict::Inject(msgs) => {
            // If the injection includes an assistant message, use the last one
            // as a replacement. All other injected messages go to pending.
            let mut replaced = assistant_message.clone();
            for msg in msgs {
                match msg {
                    AgentMessage::Llm(LlmMessage::Assistant(new_msg)) => {
                        if assistant_replacement_preserves_tool_calls(assistant_message, &new_msg) {
                            replaced = new_msg;
                        } else {
                            tracing::warn!(
                                "ignoring post-turn assistant replacement that would change tool calls"
                            );
                        }
                    }
                    other => {
                        state.pending_messages.push(other);
                        sync_pending_message_snapshot(config, state);
                    }
                }
            }
            // Update last_assistant_message to reflect the replacement.
            state.last_assistant_message = Some(replaced.clone());
            (replaced, None)
        }
    }
}

fn assistant_replacement_preserves_tool_calls(
    original: &AssistantMessage,
    replacement: &AssistantMessage,
) -> bool {
    let original_tool_calls: Vec<ContentBlock> = original
        .content
        .iter()
        .filter(|block| matches!(block, ContentBlock::ToolCall { .. }))
        .cloned()
        .collect();

    let replacement_tool_calls: Vec<ContentBlock> = replacement
        .content
        .iter()
        .filter(|block| matches!(block, ContentBlock::ToolCall { .. }))
        .cloned()
        .collect();

    original_tool_calls == replacement_tool_calls
}

/// Corrective reminder injected (as a user-role message) when a turn ends
/// with hidden-channel reasoning only and the nudge is enabled. User-role
/// keeps provider-side prompt caches valid, mirroring how the dynamic
/// system prompt is injected.
const REASONING_ONLY_NUDGE: &str = "Your previous turn produced only hidden \
reasoning — no visible text and no tool call — so the user saw no reply. \
Respond again now with your answer as visible text (or a tool call if \
action is needed).";

/// Handle the case where no tool calls are present: commit the assistant,
/// run post-turn policies against the committed snapshot, emit `TurnEnd`,
/// and break inner.
///
/// A turn whose committed message is reasoning-only (no visible text, no
/// tool call) ends with [`TurnEndReason::ReasoningOnly`] instead of
/// `Complete`; when [`AgentLoopConfig::reasoning_only_nudge`] is enabled it
/// additionally injects a one-shot corrective reminder and continues the
/// inner loop for a single retry before accepting the outcome.
#[allow(clippy::too_many_arguments)]
async fn handle_no_tool_calls(
    assistant_message: AssistantMessage,
    state: &mut LoopState,
    config: &Arc<AgentLoopConfig>,
    system_prompt: &str,
    llm_call_duration: Duration,
    turn_start: Instant,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    accumulate_turn_state(state, &assistant_message);
    state.last_tool_results = vec![];

    emit_turn_metrics(
        config,
        state,
        &assistant_message,
        llm_call_duration,
        vec![],
        turn_start,
    )
    .await;

    let assistant_ctx_index = state.context_messages.len();
    state
        .context_messages
        .push(AgentMessage::Llm(LlmMessage::Assistant(
            assistant_message.clone(),
        )));

    // Run post-turn policies against the committed turn snapshot so text-only,
    // tool, and transfer turns expose the same history shape.
    let (assistant_message, policy_stop) =
        run_post_turn_policy_check(&assistant_message, &[], state, config, system_prompt);

    state.context_messages.set(
        assistant_ctx_index,
        AgentMessage::Llm(LlmMessage::Assistant(assistant_message.clone())),
    );
    // Publish the committed turn so a `pause()` between `TurnEnd` and the
    // next snapshot refresh does not drop the assistant reply.
    sync_loop_context_snapshot(config, state);

    // Classify against the committed (post-policy) message: a turn that
    // produced only hidden-channel reasoning gets the structural
    // `ReasoningOnly` signal so hosts can tell "answered invisibly" apart
    // from a normal completion.
    let reasoning_only = assistant_message.is_reasoning_only();

    let stop = assistant_message.stop_reason;
    let state_delta = flush_state_delta(config, tx).await;
    let snapshot = build_snapshot(state, stop, state_delta);
    if !emit(
        tx,
        AgentEvent::TurnEnd {
            assistant_message,
            tool_results: vec![],
            reason: if reasoning_only {
                TurnEndReason::ReasoningOnly
            } else {
                TurnEndReason::Complete
            },
            snapshot,
        },
    )
    .await
    {
        return TurnOutcome::Return;
    }

    if let Some(stop) = policy_stop {
        emit_policy_stopped(tx, PolicySlot::PostTurn, stop).await;
        return emit_agent_end(state, tx).await;
    }

    if reasoning_only {
        // Opt-in nudge: one corrective retry per occurrence. A second
        // consecutive reasoning-only turn is accepted as-is — the signal
        // above already told the host, and looping the model would only
        // burn tokens.
        if config.reasoning_only_nudge && !state.reasoning_only_nudged {
            tracing::info!("reasoning-only turn: injecting one-shot nudge");
            state.reasoning_only_nudged = true;
            state
                .pending_messages
                .push(AgentMessage::Llm(LlmMessage::User(
                    crate::types::UserMessage::new(vec![ContentBlock::Text {
                        text: REASONING_ONLY_NUDGE.to_string(),
                    }]),
                )));
            sync_pending_message_snapshot(config, state);
        }
    } else {
        // A visible turn re-arms the nudge for the next occurrence.
        state.reasoning_only_nudged = false;
    }

    if let Some(ref provider) = config.message_provider {
        let msgs = provider.poll_steering();
        if !msgs.is_empty() {
            state.pending_messages.extend(msgs);
            sync_pending_message_snapshot(config, state);
        }
    }

    if state.pending_messages.is_empty() {
        TurnOutcome::BreakInner
    } else {
        TurnOutcome::ContinueInner
    }
}

/// Handle tool calls: separate incomplete ones, execute the rest, collect results,
/// run post-turn policies, emit `TurnEnd`, and poll steering.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
async fn handle_tool_calls(
    config: &Arc<AgentLoopConfig>,
    state: &mut LoopState,
    assistant_message: AssistantMessage,
    mut tool_call_data: Vec<ToolCallInfo>,
    system_prompt: &str,
    llm_call_duration: Duration,
    turn_start: Instant,
    cancellation_token: &CancellationToken,
    tx: &mpsc::Sender<AgentEvent>,
) -> TurnOutcome {
    accumulate_turn_state(state, &assistant_message);

    // Record the index where we insert the assistant message so we can replace
    // it later if a post-turn policy returns a mutated version.
    let assistant_ctx_index = state.context_messages.len();
    state
        .context_messages
        .push(AgentMessage::Llm(LlmMessage::Assistant(
            assistant_message.clone(),
        )));
    let msg_for_turn_end = assistant_message;

    // Max tokens recovery: replace incomplete tool calls with error results
    let max_token_results =
        recover_incomplete_tool_calls(&mut tool_call_data, msg_for_turn_end.stop_reason);

    // Add max token error results to context
    for tr in &max_token_results {
        state
            .context_messages
            .push(AgentMessage::Llm(LlmMessage::ToolResult(tr.clone())));
    }

    // xi. Execute tool calls concurrently
    let mut tool_results: Vec<ToolResultMessage> = max_token_results;
    let mut steering_interrupted = false;
    let mut collected_tool_metrics: Vec<crate::metrics::ToolExecMetrics> = Vec::new();
    let mut detected_transfer_signal: Option<crate::transfer::TransferSignal> = None;
    let mut dispatch_stop_reason: Option<String> = None;

    if !tool_call_data.is_empty() {
        let exec_results =
            execute_tools_concurrently(config, &tool_call_data, cancellation_token, tx).await;

        match exec_results {
            ToolExecOutcome::Completed {
                results,
                tool_metrics,
                transfer_signal,
                injected_messages,
            } => {
                tool_results.extend(results);
                collected_tool_metrics = tool_metrics;
                detected_transfer_signal = transfer_signal;
                state.pending_messages.extend(injected_messages);
                sync_pending_message_snapshot(config, state);
            }
            ToolExecOutcome::Stopped {
                results,
                tool_metrics,
                reason,
                injected_messages,
            } => {
                tool_results.extend(results);
                collected_tool_metrics = tool_metrics;
                dispatch_stop_reason = Some(reason);
                state.pending_messages.extend(injected_messages);
                sync_pending_message_snapshot(config, state);
            }
            ToolExecOutcome::SteeringInterrupt {
                completed,
                cancelled,
                steering_messages,
                tool_metrics,
                injected_messages,
            } => {
                tool_results.extend(completed);
                tool_results.extend(cancelled);
                steering_interrupted = true;
                collected_tool_metrics = tool_metrics;
                state.pending_messages.extend(injected_messages);
                state.pending_messages.extend(steering_messages);
                sync_pending_message_snapshot(config, state);
            }
            ToolExecOutcome::Aborted {
                results,
                tool_metrics,
                injected_messages,
            } => {
                tool_results.extend(results);
                emit_turn_metrics(
                    config,
                    state,
                    &msg_for_turn_end,
                    llm_call_duration,
                    tool_metrics,
                    turn_start,
                )
                .await;

                state.pending_messages.extend(injected_messages);
                sync_pending_message_snapshot(config, state);

                for tr in &tool_results {
                    state
                        .context_messages
                        .push(AgentMessage::Llm(LlmMessage::ToolResult(tr.clone())));
                }

                state.last_tool_results.clone_from(&tool_results);

                let aborted_turn_end = mark_assistant_message_aborted(&msg_for_turn_end);
                let (aborted_turn_end, _) = run_post_turn_policy_check(
                    &aborted_turn_end,
                    &tool_results,
                    state,
                    config,
                    system_prompt,
                );
                state.context_messages.set(
                    assistant_ctx_index,
                    AgentMessage::Llm(LlmMessage::Assistant(aborted_turn_end.clone())),
                );

                let state_delta = flush_state_delta(config, tx).await;
                let snapshot = build_snapshot(state, StopReason::Aborted, state_delta);
                return emit_turn_end_and_agent_end(
                    aborted_turn_end,
                    tool_results,
                    TurnEndReason::Cancelled,
                    snapshot,
                    state,
                    tx,
                )
                .await;
            }
            ToolExecOutcome::ChannelClosed => return TurnOutcome::Return,
        }
    }

    emit_turn_metrics(
        config,
        state,
        &msg_for_turn_end,
        llm_call_duration,
        collected_tool_metrics,
        turn_start,
    )
    .await;

    // xii. Add tool result messages to context
    for tr in &tool_results {
        state
            .context_messages
            .push(AgentMessage::Llm(LlmMessage::ToolResult(tr.clone())));
    }

    // Store tool results for post-turn hook access
    state.last_tool_results.clone_from(&tool_results);

    // xiii. Run post-turn policies against the committed tool-turn snapshot
    // before emitting TurnEnd or honoring transfer termination.
    let (msg_for_turn_end, policy_stop) = run_post_turn_policy_check(
        &msg_for_turn_end,
        &tool_results,
        state,
        config,
        system_prompt,
    );

    // Update the assistant message in context in case a policy replaced it.
    state.context_messages.set(
        assistant_ctx_index,
        AgentMessage::Llm(LlmMessage::Assistant(msg_for_turn_end.clone())),
    );
    // Publish the committed assistant + tool results for `pause()`.
    sync_loop_context_snapshot(config, state);

    // xiii-a. Transfer signal detection: if a tool signaled a transfer,
    // validate against the transfer chain for safety, then enrich and exit.
    if let Some(mut signal) = detected_transfer_signal {
        // Enforce transfer chain safety: check for circular transfers and
        // max-depth violations before honoring the transfer.
        match state.transfer_chain.push(signal.target_agent()) {
            Ok(()) => {
                // Chain check passed — proceed with the transfer.
            }
            Err(chain_err) => {
                // Chain check failed — rewrite the transfer tool's false-success
                // result (already recorded in `tool_results` and mirrored into
                // `state.context_messages` at step xii, above) into an error
                // result so the LLM sees the rejection instead of a phantom
                // "initiated" confirmation.
                tracing::warn!(
                    target_agent = %signal.target_agent(),
                    error = %chain_err,
                    "transfer chain safety check failed, rejecting transfer"
                );

                let rejection_reason = match &chain_err {
                    crate::transfer::TransferError::CircularTransfer { .. } => {
                        TransferRejectionReason::Circular
                    }
                    crate::transfer::TransferError::MaxDepthExceeded { .. } => {
                        TransferRejectionReason::MaxDepthExceeded
                    }
                };
                let rejection_message = format!("transfer rejected: {chain_err}");
                let confirmation_text = format!("Transfer to {} initiated.", signal.target_agent());

                for tr in &mut tool_results {
                    if rewrite_tool_result_as_rejected(tr, &confirmation_text, &rejection_message) {
                        break;
                    }
                }
                // In-place rewrite of a committed message: invalidates the
                // snapshot mirror (rare rejected-transfer path).
                for msg in state.context_messages.make_mut() {
                    if let AgentMessage::Llm(LlmMessage::ToolResult(tr)) = msg
                        && rewrite_tool_result_as_rejected(
                            tr,
                            &confirmation_text,
                            &rejection_message,
                        )
                    {
                        break;
                    }
                }
                sync_loop_context_snapshot(config, state);

                let _ = emit(
                    tx,
                    AgentEvent::TransferRejected {
                        source_agent: config.agent_name.clone().unwrap_or_default(),
                        target_agent: signal.target_agent().to_string(),
                        reason: rejection_reason,
                    },
                )
                .await;

                // The transfer is rejected; continue the inner loop instead
                // of terminating.
                let state_delta = flush_state_delta(config, tx).await;
                let snapshot = build_snapshot(state, msg_for_turn_end.stop_reason, state_delta);
                if !emit(
                    tx,
                    AgentEvent::TurnEnd {
                        assistant_message: msg_for_turn_end,
                        tool_results,
                        reason: if steering_interrupted {
                            TurnEndReason::SteeringInterrupt
                        } else {
                            TurnEndReason::ToolsExecuted
                        },
                        snapshot,
                    },
                )
                .await
                {
                    return TurnOutcome::Return;
                }

                if let Some(stop) = policy_stop {
                    emit_policy_stopped(tx, PolicySlot::PostTurn, stop).await;
                    return emit_agent_end(state, tx).await;
                }

                return TurnOutcome::ContinueInner;
            }
        }

        let llm_history: Vec<LlmMessage> = state
            .context_messages
            .iter()
            .filter_map(|m| match m {
                AgentMessage::Llm(llm) => Some(llm.clone()),
                AgentMessage::Custom(_) => None,
            })
            .collect();
        signal = signal
            .with_conversation_history(llm_history)
            .with_transfer_chain(state.transfer_chain.clone());

        tracing::info!(
            target_agent = %signal.target_agent(),
            reason = %signal.reason(),
            "transfer signal detected, terminating turn"
        );

        let _ = emit(
            tx,
            AgentEvent::TransferInitiated {
                signal: signal.clone(),
            },
        )
        .await;

        let state_delta = flush_state_delta(config, tx).await;
        let snapshot = build_snapshot(state, StopReason::Transfer, state_delta);
        return emit_turn_end_and_agent_end(
            msg_for_turn_end,
            tool_results,
            TurnEndReason::Transfer,
            snapshot,
            state,
            tx,
        )
        .await;
    }

    // xiv. Emit TurnEnd
    let state_delta = flush_state_delta(config, tx).await;
    let snapshot = build_snapshot(state, msg_for_turn_end.stop_reason, state_delta);
    if !emit(
        tx,
        AgentEvent::TurnEnd {
            assistant_message: msg_for_turn_end,
            tool_results,
            reason: if steering_interrupted {
                TurnEndReason::SteeringInterrupt
            } else {
                TurnEndReason::ToolsExecuted
            },
            snapshot,
        },
    )
    .await
    {
        return TurnOutcome::Return;
    }

    if let Some(reason) = dispatch_stop_reason {
        tracing::info!("tool dispatch stopped agent: {reason}");
        return emit_agent_end(state, tx).await;
    }

    if let Some(stop) = policy_stop {
        emit_policy_stopped(tx, PolicySlot::PostTurn, stop).await;
        return emit_agent_end(state, tx).await;
    }

    // Poll steering if not already interrupted
    if !steering_interrupted && let Some(ref provider) = config.message_provider {
        let msgs = provider.poll_steering();
        if !msgs.is_empty() {
            state.pending_messages.extend(msgs);
            sync_pending_message_snapshot(config, state);
        }
    }
    // Inner loop continues — model must process tool results.
    TurnOutcome::ContinueInner
}

/// Rewrite a transfer tool's false-success result to an error in place, once
/// its content matches the transfer confirmation text produced by
/// `AgentToolResult::transfer` and it is not already an error.
///
/// Returns `true` if a rewrite happened, so callers can stop scanning after
/// the first (and only) matching entry.
fn rewrite_tool_result_as_rejected(
    tr: &mut ToolResultMessage,
    confirmation_text: &str,
    rejection_message: &str,
) -> bool {
    let is_match = !tr.is_error
        && tr.content.len() == 1
        && tr.content[0]
            == ContentBlock::Text {
                text: confirmation_text.to_string(),
            };
    if is_match {
        tr.is_error = true;
        tr.content = vec![ContentBlock::Text {
            text: rejection_message.to_string(),
        }];
    }
    is_match
}

/// Replace incomplete tool calls (from max-tokens truncation) with error results.
/// Removes incomplete entries from `tool_call_data` and returns their error results.
fn recover_incomplete_tool_calls(
    tool_call_data: &mut Vec<ToolCallInfo>,
    stop_reason: StopReason,
) -> Vec<ToolResultMessage> {
    let mut max_token_results: Vec<ToolResultMessage> = Vec::new();
    if stop_reason == StopReason::Length {
        let mut remaining = Vec::new();
        for tc in tool_call_data.drain(..) {
            if tc.is_incomplete {
                max_token_results.push(ToolResultMessage {
                    tool_call_id: tc.id,
                    content: vec![ContentBlock::Text {
                        text: "error: tool call was incomplete due to max tokens reached"
                            .to_string(),
                    }],
                    is_error: true,
                    timestamp: now_timestamp(),
                    details: serde_json::Value::Null,
                    cache_hint: None,
                });
            } else {
                remaining.push(tc);
            }
        }
        *tool_call_data = remaining;
    }
    max_token_results
}
