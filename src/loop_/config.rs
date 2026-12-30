//! Configuration for the agent loop.

use std::sync::Arc;

use crate::agent_options::{ApproveToolFn, GetApiKeyFn};
use crate::async_context_transformer::AsyncContextTransformer;
use crate::fallback::ModelFallback;
use crate::message_provider::MessageProvider;
use crate::retry::{DefaultRetryStrategy, RetryStrategy};
use crate::stream::{StreamFn, StreamOptions};
use crate::tool::{AgentTool, ApprovalMode};
use crate::tool_execution_policy::ToolExecutionPolicy;
use crate::types::{AgentMessage, ModelSpec};

use super::ConvertToLlmFn;

// ─── AgentLoopRuntimeState ──────────────────────────────────────────────────

#[derive(Default)]
pub(crate) struct AgentLoopRuntimeState {
    /// Shared snapshot of loop-local pending messages for pause checkpoints.
    pending_messages: Arc<crate::pause_state::PendingMessageSnapshot>,

    /// Shared snapshot of the loop's full `context_messages` for pause checkpoints.
    ///
    /// Updated after each turn's pending-message drain, after every in-turn
    /// context mutation (transformers, overflow recovery, cache hints), and
    /// when a turn commits, so that `Agent::pause()` never checkpoints stale
    /// loop context.
    loop_context: Arc<crate::pause_state::LoopContextSnapshot>,
}

impl AgentLoopRuntimeState {
    #[must_use]
    pub(crate) fn from_snapshots(
        pending_messages: Arc<crate::pause_state::PendingMessageSnapshot>,
        loop_context: Arc<crate::pause_state::LoopContextSnapshot>,
    ) -> Self {
        Self {
            pending_messages,
            loop_context,
        }
    }

    pub(crate) fn clear_pending_messages(&self) {
        self.pending_messages.clear();
    }

    pub(crate) fn replace_pending_messages(&self, messages: &[AgentMessage]) {
        self.pending_messages.replace(messages);
    }

    pub(crate) fn replace_loop_context(&self, messages: &[AgentMessage]) {
        self.loop_context.replace(messages);
    }
}

/// Where the dynamic system prompt message goes in the messages of a call.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DynamicPromptPlacement {
    /// Ahead of all conversation history. Any change to the text changes the
    /// request from the first message on, so while a dynamic prompt is set
    /// with this placement [`CacheStrategy::Auto`](crate::CacheStrategy::Auto)
    /// places no cache points in the history. Tools and the system prompt
    /// are still cached.
    #[default]
    Start,
    /// After every stored message, so the history before it is the same from
    /// one call to the next. History caching with a dynamic prompt needs this
    /// placement.
    End,
}

// ─── AgentLoopConfig ─────────────────────────────────────────────────────────

/// Configuration for the agent loop.
///
/// Carries the model spec, stream options, retry strategy, stream function,
/// tools, and all the hooks that the loop calls at various points.
pub struct AgentLoopConfig {
    /// Optional agent name used for transfer chain safety enforcement.
    ///
    /// When set, the loop pushes this name onto the [`TransferChain`](crate::transfer::TransferChain)
    /// at startup so circular transfers back to this agent are detected.
    pub agent_name: Option<String>,
    /// Optional transfer chain carried from a previous handoff.
    ///
    /// When set, the loop resumes transfer safety checks from this chain.
    pub transfer_chain: Option<crate::transfer::TransferChain>,

    /// Model specification passed through to `StreamFn`.
    pub model: ModelSpec,

    /// Stream options passed through to `StreamFn`.
    pub stream_options: StreamOptions,

    /// Retry strategy applied to model calls.
    pub retry_strategy: Box<dyn RetryStrategy>,

    /// The pluggable streaming function that calls the LLM provider.
    pub stream_fn: Arc<dyn StreamFn>,

    /// Available tools for the agent to call.
    pub tools: Vec<Arc<dyn AgentTool>>,

    /// Converts an `AgentMessage` to an `LlmMessage` for the provider.
    /// Returns `None` to filter out custom or UI-only messages.
    pub convert_to_llm: Box<ConvertToLlmFn>,

    /// Optional hook called before `convert_to_llm`; used for context pruning,
    /// token budget enforcement, or external context injection.
    /// When the overflow signal is set, the transformer should prune more
    /// aggressively.
    pub transform_context: Option<Arc<dyn crate::context_transformer::ContextTransformer>>,

    /// Optional async callback for dynamic API key resolution.
    pub get_api_key: Option<Box<GetApiKeyFn>>,

    /// Optional provider polled for steering and follow-up messages.
    ///
    /// [`MessageProvider::poll_steering`] is called after each tool execution batch.
    /// [`MessageProvider::poll_follow_up`] is called when the agent would otherwise stop.
    pub message_provider: Option<Arc<dyn MessageProvider>>,

    /// Runtime-only loop state owned by `Agent` or initialized internally for
    /// low-level loop callers.
    pub(crate) runtime_state: AgentLoopRuntimeState,

    /// Optional async callback for approving/rejecting tool calls before execution.
    /// When `Some` and `approval_mode` is `Enabled`, each tool call is sent through
    /// this callback before dispatch. Rejected tools return an error result to the LLM.
    pub approve_tool: Option<Box<ApproveToolFn>>,

    /// Controls whether the approval gate is active. Defaults to `Enabled`.
    pub approval_mode: ApprovalMode,

    /// Pre-turn policies evaluated before each LLM call.
    pub pre_turn_policies: Vec<Arc<dyn crate::policy::PreTurnPolicy>>,

    /// Pre-dispatch policies evaluated per tool call, before approval.
    pub pre_dispatch_policies: Vec<Arc<dyn crate::policy::PreDispatchPolicy>>,

    /// Post-turn policies evaluated after each completed turn.
    pub post_turn_policies: Vec<Arc<dyn crate::policy::PostTurnPolicy>>,

    /// Post-loop policies evaluated after the inner loop exits.
    pub post_loop_policies: Vec<Arc<dyn crate::policy::PostLoopPolicy>>,

    /// Optional async context transformer (runs before the sync transformer).
    ///
    /// Enables async operations like fetching summaries or RAG retrieval
    /// before context compaction.
    pub async_transform_context: Option<Arc<dyn AsyncContextTransformer>>,

    /// Optional metrics collector invoked at the end of each turn with
    /// per-turn timing, token usage, and cost data.
    pub metrics_collector: Option<Arc<dyn crate::metrics::MetricsCollector>>,

    /// Optional model fallback chain tried when the primary model exhausts
    /// its retry budget on a retryable error.
    pub fallback: Option<ModelFallback>,

    /// Controls how tool calls within a turn are dispatched.
    ///
    /// Defaults to [`ToolExecutionPolicy::Concurrent`] for backward
    /// compatibility.
    pub tool_execution_policy: ToolExecutionPolicy,

    /// Session key-value state store shared with tools and policies.
    pub session_state: Arc<std::sync::RwLock<crate::SessionState>>,

    /// Optional credential resolver for tool authentication.
    pub credential_resolver: Option<Arc<dyn crate::credential::CredentialResolver>>,

    /// Timeout applied around a credential resolver's `resolve()` call.
    /// Defaults to 30 seconds; see [`AgentOptions::with_credential_timeout`](crate::AgentOptions::with_credential_timeout).
    pub credential_timeout: std::time::Duration,

    /// Optional context caching configuration.
    #[deprecated(
        since = "0.18.0",
        note = "set `StreamOptions::with_cache_strategy(CacheStrategy::Auto)` and `with_cache_lifetime` instead"
    )]
    #[allow(deprecated)]
    pub cache_config: Option<crate::context_cache::CacheConfig>,

    /// Mutable cache state tracking turns since last write.
    #[deprecated(
        since = "0.18.0",
        note = "providers decide cache writes and reads; use `CacheStrategy::Auto`"
    )]
    #[allow(deprecated)]
    pub cache_state: std::sync::Mutex<crate::context_cache::CacheState>,

    /// Optional dynamic system prompt closure (called fresh each turn).
    ///
    /// Its output is sent as a user-role message that is not stored in
    /// history, placed according to `dynamic_prompt_placement`.
    pub dynamic_system_prompt: Option<Arc<dyn Fn() -> String + Send + Sync>>,

    /// Where the dynamic system prompt message is placed.
    ///
    /// See [`AgentOptions::with_dynamic_system_prompt_placement`](crate::AgentOptions::with_dynamic_system_prompt_placement).
    pub dynamic_prompt_placement: DynamicPromptPlacement,

    /// Optional operator-declared cost calculator, consulted before the
    /// compiled model catalog when pricing an assistant message the adapter
    /// left unpriced.
    ///
    /// See [`AgentOptions::with_cost_calculator`](crate::AgentOptions::with_cost_calculator).
    pub cost_calculator: Option<Arc<dyn crate::pricing::CostCalculator>>,

    /// When `true`, a turn that ends with hidden-channel reasoning only (no
    /// visible text, no tool call) triggers a one-shot corrective reminder
    /// and one retry before the turn is accepted. Defaults to `false`; the
    /// structural [`TurnEndReason::ReasoningOnly`](crate::TurnEndReason::ReasoningOnly)
    /// signal is emitted regardless of this setting.
    ///
    /// See [`AgentOptions::with_reasoning_only_nudge`](crate::AgentOptions::with_reasoning_only_nudge).
    pub reasoning_only_nudge: bool,

    /// When `true`, assistant deltas are emitted as `MessageUpdate` events
    /// while a provider attempt streams instead of after it finishes.
    /// Defaults to `false`.
    ///
    /// See [`AgentOptions::with_live_stream_deltas`](crate::AgentOptions::with_live_stream_deltas).
    pub live_stream_deltas: bool,
}

impl AgentLoopConfig {
    /// Create a loop configuration with public runtime defaults.
    ///
    /// The state used by `Agent::pause()` is initialized internally so low-level
    /// loop callers do not need to construct private checkpoint plumbing.
    #[must_use]
    #[allow(deprecated)]
    pub fn new(
        model: ModelSpec,
        stream_fn: Arc<dyn StreamFn>,
        convert_to_llm: Box<ConvertToLlmFn>,
    ) -> Self {
        Self {
            agent_name: None,
            transfer_chain: None,
            model,
            stream_options: StreamOptions::default(),
            retry_strategy: Box::new(DefaultRetryStrategy::default()),
            stream_fn,
            tools: vec![],
            convert_to_llm,
            transform_context: None,
            get_api_key: None,
            message_provider: None,
            runtime_state: AgentLoopRuntimeState::default(),
            approve_tool: None,
            approval_mode: ApprovalMode::default(),
            pre_turn_policies: vec![],
            pre_dispatch_policies: vec![],
            post_turn_policies: vec![],
            post_loop_policies: vec![],
            async_transform_context: None,
            metrics_collector: None,
            fallback: None,
            tool_execution_policy: ToolExecutionPolicy::default(),
            session_state: Arc::new(std::sync::RwLock::new(crate::SessionState::new())),
            credential_resolver: None,
            credential_timeout: std::time::Duration::from_secs(30),
            cache_config: None,
            cache_state: std::sync::Mutex::new(crate::context_cache::CacheState::default()),
            dynamic_system_prompt: None,
            dynamic_prompt_placement: DynamicPromptPlacement::default(),
            cost_calculator: None,
            reasoning_only_nudge: false,
            live_stream_deltas: false,
        }
    }

    pub(crate) fn with_runtime_snapshots(
        mut self,
        pending_message_snapshot: Arc<crate::pause_state::PendingMessageSnapshot>,
        loop_context_snapshot: Arc<crate::pause_state::LoopContextSnapshot>,
    ) -> Self {
        self.runtime_state =
            AgentLoopRuntimeState::from_snapshots(pending_message_snapshot, loop_context_snapshot);
        self
    }
}

impl std::fmt::Debug for AgentLoopConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentLoopConfig")
            .field("model", &self.model)
            .field("stream_options", &self.stream_options)
            .field("tools", &format_args!("[{} tool(s)]", self.tools.len()))
            .field(
                "pre_turn_policies",
                &format_args!("[{} policy(ies)]", self.pre_turn_policies.len()),
            )
            .field(
                "pre_dispatch_policies",
                &format_args!("[{} policy(ies)]", self.pre_dispatch_policies.len()),
            )
            .field(
                "post_turn_policies",
                &format_args!("[{} policy(ies)]", self.post_turn_policies.len()),
            )
            .field(
                "post_loop_policies",
                &format_args!("[{} policy(ies)]", self.post_loop_policies.len()),
            )
            .field("tool_execution_policy", &self.tool_execution_policy)
            .finish_non_exhaustive()
    }
}
