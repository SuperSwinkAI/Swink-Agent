//! Shared retry, cancellation, and blocking helpers used by every judge
//! client in this crate.
//!
//! The building blocks are deliberately small:
//!
//! * [`build_retry`] wraps [`RetryPolicy`] into a `backon::ExponentialBuilder`
//!   pinned to the policy values from research.md §R-002 (6 attempts,
//!   4-minute max delay, jitter on).
//! * [`retry_with_cancel`] runs an async factory under that builder while
//!   racing each attempt against a [`CancellationToken`], so cancellation
//!   surfaces as [`JudgeError::Other`] rather than waiting out the backoff
//!   schedule. Every dispatch attempt and retry decision is logged via
//!   `tracing` (`debug!`/`warn!`) — attempt number and the classified
//!   [`JudgeError`], never the prompt or response body — so this single
//!   choke point instruments every provider client in this crate.
//! * [`BlockingJudgeClient`] wraps any cloneable [`JudgeClient`] and drives
//!   it synchronously via [`block_on_judge`], which owns a runtime when the
//!   ambient one cannot be blocked directly.

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use tokio::runtime::{Builder, Handle, RuntimeFlavor};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use swink_agent_eval::judge::{JudgeClient, JudgeError, JudgeVerdict, RetryPolicy};

/// Convert a workspace [`RetryPolicy`] into a `backon::ExponentialBuilder`
/// pinned to the research.md §R-002 schedule (jitter on by default).
///
/// `RetryPolicy::max_attempts` is the **total** attempts allowed (initial
/// call plus retries), matching FR-004 ("up to 6 attempts"). Backon's
/// `with_max_times` is the retry count, so this helper subtracts one from
/// `max_attempts` with a floor of zero — i.e. `max_attempts = 1` means
/// "one shot, no retries".
#[must_use]
pub fn build_retry(policy: &RetryPolicy) -> ExponentialBuilder {
    let max_retries = policy.max_attempts.saturating_sub(1) as usize;
    // Floor the per-attempt minimum at the policy's `max_delay` so tight
    // test policies (`max_delay = 10ms`) don't inherit the backon default
    // of 1 s. In production, `max_delay = 4 min` dominates `min_delay =
    // 1 s` and the schedule is unaffected.
    let min_delay = std::cmp::min(Duration::from_secs(1), policy.max_delay);
    let mut builder = ExponentialBuilder::default()
        .with_max_times(max_retries)
        .with_min_delay(min_delay)
        .with_max_delay(policy.max_delay);
    if policy.jitter {
        builder = builder.with_jitter();
    }
    builder
}

/// Run a retryable async factory under [`build_retry`] while racing each
/// attempt against `cancel`.
///
/// * `should_retry` classifies [`JudgeError`] values. It must return `true`
///   only for transient errors (e.g. HTTP 429 / 5xx). Terminal errors are
///   bubbled through immediately so unit-test expectations stay tight.
/// * Cancellation wins the race: if the token fires mid-attempt, the future
///   resolves to [`JudgeError::Other`] with a cancellation tag and the
///   builder schedule is abandoned.
pub async fn retry_with_cancel<Fut, Factory, Retry>(
    policy: &RetryPolicy,
    cancel: &CancellationToken,
    should_retry: Retry,
    mut factory: Factory,
) -> Result<JudgeVerdict, JudgeError>
where
    Factory: FnMut() -> Fut + Send,
    Fut: Future<Output = Result<JudgeVerdict, JudgeError>> + Send,
    Retry: Fn(&JudgeError) -> bool + Send + Sync,
{
    if cancel.is_cancelled() {
        debug!("judge dispatch skipped: cancellation observed before first attempt");
        return Err(JudgeError::Other("cancelled".to_string()));
    }

    let builder = build_retry(policy);
    let attempt = AtomicUsize::new(0);
    // Wrap the Retry driver in an async block so `tokio::select!` can
    // race it against cancellation uniformly. The inner closure logs each
    // dispatch attempt; `when` logs the resulting error and whether backon
    // will retry it — never the prompt or response body.
    let driver = async move {
        (move || {
            let n = attempt.fetch_add(1, Ordering::SeqCst) + 1;
            debug!(attempt = n, "dispatching judge request");
            factory()
        })
        .retry(builder)
        .when(|err: &JudgeError| {
            let retryable = should_retry(err);
            warn!(error = %err, retryable, "judge request failed");
            retryable
        })
        .await
    };

    tokio::select! {
        biased;
        () = cancel.cancelled() => {
            debug!("judge dispatch cancelled mid-flight");
            Err(JudgeError::Other("cancelled".to_string()))
        },
        res = driver => res,
    }
}

/// Classifier: return `true` for [`JudgeError`] variants that a judge client should retry.
///
/// Transport errors are assumed transient (the provider layer tags 429 / 5xx
/// as [`JudgeError::Transport`]); every other variant is terminal.
#[must_use]
pub fn is_retryable(err: &JudgeError) -> bool {
    matches!(err, JudgeError::Transport(_))
}

/// Blocking convenience wrapper around any cloneable [`JudgeClient`].
///
/// Safe to call outside Tokio or from a Tokio runtime; [`block_on_judge`]
/// owns a runtime when the ambient runtime cannot be blocked directly.
#[derive(Clone, Debug)]
pub struct BlockingJudgeClient<C> {
    inner: C,
}

impl<C> BlockingJudgeClient<C> {
    /// Wrap an existing async judge client.
    #[must_use]
    pub const fn new(inner: C) -> Self {
        Self { inner }
    }

    /// Borrow the underlying async client for mixed sync/async call sites.
    #[must_use]
    pub const fn inner(&self) -> &C {
        &self.inner
    }
}

impl<C: JudgeClient + Clone + 'static> BlockingJudgeClient<C> {
    /// Run a single judge call synchronously.
    pub fn judge(&self, prompt: &str) -> Result<JudgeVerdict, JudgeError> {
        let client = self.inner.clone();
        let prompt = prompt.to_string();
        block_on_judge(async move { client.judge(&prompt).await })
    }
}

/// Drive a judge future from a blocking wrapper without depending on the
/// caller's Tokio runtime context.
pub fn block_on_judge<Fut>(future: Fut) -> Result<JudgeVerdict, JudgeError>
where
    Fut: Future<Output = Result<JudgeVerdict, JudgeError>> + Send + 'static,
{
    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            block_in_place_on(future)
        }
        Ok(_) => std::thread::Builder::new()
            .name("swink-blocking-judge".to_string())
            .spawn(|| block_on_owned_runtime(future))
            .map_err(|error| {
                JudgeError::Other(format!("failed to spawn blocking judge thread: {error}"))
            })?
            .join()
            .map_err(|_| JudgeError::Other("blocking judge thread panicked".to_string()))?,
        Err(_) => block_on_owned_runtime(future),
    }
}

/// Block the current multi-thread-runtime thread until `future` completes.
///
/// Drives the future with `futures::executor::block_on` rather than
/// `Handle::block_on`: this thread may itself be driving an outer
/// `Runtime::block_on` (a `#[tokio::main]` body, say), and a nested
/// `Handle::block_on` parks on the same per-thread Tokio parker, where it can
/// consume a wakeup meant for the outer call and hang it.
fn block_in_place_on<F: Future>(future: F) -> F::Output {
    tokio::task::block_in_place(|| futures::executor::block_on(future))
}

fn block_on_owned_runtime<Fut>(future: Fut) -> Result<JudgeVerdict, JudgeError>
where
    Fut: Future<Output = Result<JudgeVerdict, JudgeError>>,
{
    let runtime = Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| {
            JudgeError::Other(format!(
                "failed to build runtime for blocking judge client: {error}"
            ))
        })?;
    runtime.block_on(future)
}

/// Small policy used by tests and callers that want a tight retry schedule.
#[must_use]
pub const fn fast_test_policy() -> RetryPolicy {
    RetryPolicy::new(3, Duration::from_millis(50), false)
}

/// Parse a judge verdict out of an arbitrary text blob.
///
/// Supports bare JSON objects or the same object wrapped in a fenced code
/// block. Each judge client extracts the provider's text content and funnels
/// it through this helper so the verdict schema stays identical across
/// providers.
pub fn parse_verdict_text(text: &str) -> Result<JudgeVerdict, JudgeError> {
    let cleaned = strip_code_fence(text.trim());
    let value: serde_json::Value = serde_json::from_str(cleaned)
        .map_err(|e| JudgeError::MalformedResponse(format!("verdict not valid JSON: {e}")))?;

    let obj = value
        .as_object()
        .ok_or_else(|| JudgeError::MalformedResponse("verdict must be a JSON object".into()))?;

    let score = obj
        .get("score")
        .and_then(serde_json::Value::as_f64)
        .ok_or_else(|| JudgeError::MalformedResponse("verdict missing numeric `score`".into()))?;
    let pass = obj
        .get("pass")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| JudgeError::MalformedResponse("verdict missing boolean `pass`".into()))?;
    let reason = obj
        .get("reason")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let label = obj
        .get("label")
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);

    let mut verdict = JudgeVerdict::new(score.clamp(0.0, 1.0), pass);
    verdict.reason = reason;
    verdict.label = label;
    Ok(verdict)
}

fn strip_code_fence(text: &str) -> &str {
    let trimmed = text.trim();
    if let Some(rest) = trimmed.strip_prefix("```json") {
        return rest.trim().trim_end_matches("```").trim();
    }
    if let Some(rest) = trimmed.strip_prefix("```") {
        return rest.trim().trim_end_matches("```").trim();
    }
    trimmed
}

#[cfg(test)]
#[path = "client_tests.rs"]
mod tests;
