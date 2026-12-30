//! Pluggable context transformation with compaction awareness.
//!
//! Replaces the bare `TransformContextFn` closure with a trait that supports
//! both transformation and compaction reporting.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::context::{
    CompactionReport, TokenCounter, compact_sliding_window_with, estimate_tokens,
    extend_anchor_for_tool_results,
};
use crate::types::AgentMessage;

pub trait ContextTransformer: Send + Sync {
    /// Transform the context messages in-place.
    ///
    /// Called synchronously before each LLM call. The `overflow` flag is true
    /// when the previous turn exceeded the context window.
    ///
    /// Returns `Some(CompactionReport)` if messages were dropped, `None` otherwise.
    fn transform(
        &self,
        messages: &mut Vec<AgentMessage>,
        overflow: bool,
    ) -> Option<CompactionReport>;

    /// Downcast support so the turn pipeline can inject the cached-prefix
    /// boundary into a built-in [`SlidingWindowTransformer`] each turn.
    ///
    /// The default impl returns a sentinel that downcasts to no concrete type
    /// the turn pipeline inspects, leaving custom transformers opaque and
    /// unaffected by the cache pipeline. Custom transformers that wish to
    /// participate in cache-protected compaction can override this to expose
    /// their concrete type.
    fn as_any(&self) -> &dyn std::any::Any {
        static SENTINEL: NoDowncast = NoDowncast;
        &SENTINEL
    }
}

/// Sentinel type returned by the default [`ContextTransformer::as_any`] impl.
///
/// Downcasts against this type always fail to match the concrete transformers
/// the turn pipeline cares about, which is the intended behavior for types
/// that don't opt in to the downcast hook.
struct NoDowncast;

/// Blanket impl for existing closures (backward compat).
impl<F: Fn(&mut Vec<AgentMessage>, bool) + Send + Sync> ContextTransformer for F {
    fn transform(
        &self,
        messages: &mut Vec<AgentMessage>,
        overflow: bool,
    ) -> Option<CompactionReport> {
        let before = messages.len();
        self(messages, overflow);
        let after = messages.len();
        if after < before {
            Some(CompactionReport {
                dropped_count: before - after,
                tokens_before: 0, // bare closures can't report token counts
                tokens_after: 0,
                overflow,
                dropped_messages: Vec::new(), // bare closures don't have access to the dropped slice
            })
        } else {
            None
        }
    }
}

/// Built-in sliding window context transformer with compaction reporting.
///
/// Keeps messages within a token budget by dropping older messages from the
/// middle and captures compaction metrics for reporting.
///
/// Accepts an optional [`TokenCounter`] for pluggable token estimation.
/// When none is provided, the default `chars / 4` heuristic is used.
///
/// Supports runtime updates of `cached_prefix_len` via interior mutability so
/// the turn pipeline can propagate the cache boundary into each compaction pass
/// without needing `&mut` access to the transformer (which is shared behind
/// `Arc<dyn ContextTransformer>`).
pub struct SlidingWindowTransformer {
    normal_budget: usize,
    overflow_budget: usize,
    anchor: usize,
    token_counter: Option<Arc<dyn TokenCounter>>,
    /// Builder-set cached prefix length. When caching is active, protects
    /// this many leading messages from compaction unless `published_prefix`
    /// overrides it.
    cached_prefix_len: usize,
    /// Runtime-published cached prefix length, set by the turn pipeline
    /// through interior mutability. Zero means "no runtime publish yet";
    /// otherwise it takes precedence over `cached_prefix_len`.
    published_prefix: AtomicUsize,
    compaction_target: Option<usize>,
}

impl SlidingWindowTransformer {
    /// Create a new sliding window transformer.
    ///
    /// # Arguments
    ///
    /// * `normal_budget` - Token budget under normal operation.
    /// * `overflow_budget` - Smaller token budget used when overflow is signaled.
    /// * `anchor` - Number of messages at the start to always preserve.
    #[must_use]
    pub const fn new(normal_budget: usize, overflow_budget: usize, anchor: usize) -> Self {
        Self {
            normal_budget,
            overflow_budget,
            anchor,
            token_counter: None,
            cached_prefix_len: 0,
            published_prefix: AtomicUsize::new(0),
            compaction_target: None,
        }
    }

    /// Compact down to `tokens` whenever the history exceeds the normal
    /// budget, instead of dropping the minimum on every turn.
    ///
    /// Between two drops the history only grows at the end, which keeps a
    /// provider-side cache of the conversation prefix valid. A target at or
    /// above the normal budget has no effect, and the overflow budget is
    /// unaffected. When the anchors and the newest message do not fit in the
    /// target, that pass compacts to the normal budget instead, so the newest
    /// turn is never dropped for the sake of the target.
    #[must_use]
    pub const fn with_compaction_target(mut self, tokens: usize) -> Self {
        self.compaction_target = Some(tokens);
        self
    }

    #[must_use]
    pub fn with_token_counter(mut self, counter: Arc<dyn TokenCounter>) -> Self {
        self.token_counter = Some(counter);
        self
    }

    /// Set the cached prefix length to protect from compaction.
    ///
    /// When caching is active, the effective anchor is `max(anchor, cached_prefix_len)`.
    #[must_use]
    #[deprecated(
        since = "0.18.0",
        note = "use `with_compaction_target` to keep the cached prefix stable between drops"
    )]
    pub const fn with_cached_prefix_len(mut self, len: usize) -> Self {
        self.cached_prefix_len = len;
        self
    }

    /// Set the cached prefix length on a uniquely-owned transformer.
    ///
    /// Use [`Self::publish_cached_prefix`] when the transformer is shared
    /// behind an `Arc` at runtime.
    #[deprecated(
        since = "0.18.0",
        note = "use `with_compaction_target` to keep the cached prefix stable between drops"
    )]
    pub const fn set_cached_prefix_len(&mut self, len: usize) {
        self.cached_prefix_len = len;
    }

    /// Publish a new cached prefix length through interior mutability.
    ///
    /// Used by the turn pipeline to update the boundary before each
    /// compaction pass without taking `&mut` on the shared `Arc<dyn ...>`.
    /// A non-zero value takes precedence over the builder-set field.
    #[deprecated(
        since = "0.18.0",
        note = "use `with_compaction_target` to keep the cached prefix stable between drops"
    )]
    pub fn publish_cached_prefix(&self, len: usize) {
        self.published_prefix.store(len, Ordering::Relaxed);
    }

    /// Read the current effective cached prefix length — the runtime
    /// publish if set, otherwise the builder-set value.
    #[must_use]
    #[deprecated(
        since = "0.18.0",
        note = "use `with_compaction_target` to keep the cached prefix stable between drops"
    )]
    pub fn cached_prefix_len(&self) -> usize {
        let published = self.published_prefix.load(Ordering::Relaxed);
        if published > 0 {
            published
        } else {
            self.cached_prefix_len
        }
    }
}

impl SlidingWindowTransformer {
    fn normal_pass_budget(
        &self,
        messages: &[AgentMessage],
        anchor: usize,
        counter: Option<&dyn TokenCounter>,
    ) -> usize {
        let Some(target) = self
            .compaction_target
            .filter(|target| *target < self.normal_budget)
        else {
            return self.normal_budget;
        };
        let count = |message: &AgentMessage| {
            counter.map_or_else(|| estimate_tokens(message), |c| c.count_tokens(message))
        };
        let total: usize = messages.iter().map(count).sum();
        let anchor_end = extend_anchor_for_tool_results(messages, anchor.min(messages.len()));
        let anchors_and_newest: usize = messages[..anchor_end].iter().map(count).sum::<usize>()
            + messages[anchor_end..].last().map_or(0, count);
        if total > self.normal_budget && anchors_and_newest <= target {
            target
        } else {
            self.normal_budget
        }
    }
}

impl ContextTransformer for SlidingWindowTransformer {
    #[allow(deprecated)]
    fn transform(
        &self,
        messages: &mut Vec<AgentMessage>,
        overflow: bool,
    ) -> Option<CompactionReport> {
        let counter_ref = self.token_counter.as_deref();
        let cached_prefix = self.cached_prefix_len();
        let effective_anchor = self.anchor.max(cached_prefix);
        let budget = if overflow {
            self.overflow_budget
        } else {
            self.normal_pass_budget(messages, effective_anchor, counter_ref)
        };
        let mut report =
            compact_sliding_window_with(messages, budget, effective_anchor, counter_ref)?;
        report.overflow = overflow;
        Some(report)
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
#[path = "context_transformer_tests.rs"]
mod tests;
