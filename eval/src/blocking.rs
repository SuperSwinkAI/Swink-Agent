//! Bridge from sync evaluator entry points into async work on a multi-thread
//! Tokio runtime.

use std::future::Future;

/// Block the current multi-thread-runtime thread until `future` completes.
///
/// Uses `block_in_place` so the runtime moves other tasks off this thread,
/// then drives the future with `futures::executor::block_on` rather than
/// `Handle::block_on`. The thread may itself be driving an outer
/// `Runtime::block_on` (a `#[tokio::main]` or `#[tokio::test]` body awaiting
/// `EvalRunner::run_set`, say). A nested `Handle::block_on` parks on the same
/// per-thread Tokio parker as that outer call and can consume a wakeup meant
/// for it — the outer future then never re-polls and hangs. The `futures`
/// executor parks on the std thread token instead, so the two never collide,
/// and the future still runs on this thread with its thread-locals (scoped
/// judge cancellation, tracing and OpenTelemetry context) intact.
///
/// Callers must have checked that a multi-thread runtime is current;
/// `block_in_place` panics on a current-thread runtime.
pub(crate) fn block_in_place_on<F: Future>(future: F) -> F::Output {
    tokio::task::block_in_place(|| futures::executor::block_on(future))
}

/// Drive `future` to completion from a sync entry point, regardless of the
/// caller's Tokio runtime state.
///
/// Multi-thread runtime active → [`block_in_place_on`]. Current-thread
/// runtime active → offload to a scoped helper thread with its own
/// current-thread runtime, re-installing the scoped judge cancellation
/// (see `crate::judge::with_scoped_judge_cancellation`) so runner
/// cancellation is still observed there. No runtime active → build an
/// ephemeral current-thread runtime and `block_on` it.
pub(crate) fn block_on_any<F>(future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    use tokio::runtime::{Handle, RuntimeFlavor};

    match Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == RuntimeFlavor::MultiThread => {
            block_in_place_on(future)
        }
        Ok(_) => on_helper_thread(future),
        Err(_) => block_on_owned_runtime(future),
    }
}

#[cfg(feature = "judge-core")]
fn on_helper_thread<F>(future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    let scoped_cancel = crate::judge::scoped_judge_cancellation();
    std::thread::scope(|scope| {
        scope
            .spawn(move || {
                crate::judge::with_scoped_judge_cancellation(scoped_cancel.as_ref(), || {
                    block_on_owned_runtime(future)
                })
            })
            .join()
            .expect("current-thread runtime helper panicked")
    })
}

#[cfg(not(feature = "judge-core"))]
fn on_helper_thread<F>(future: F) -> F::Output
where
    F: Future + Send,
    F::Output: Send,
{
    std::thread::scope(|scope| {
        scope
            .spawn(move || block_on_owned_runtime(future))
            .join()
            .expect("current-thread runtime helper panicked")
    })
}

fn block_on_owned_runtime<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build ephemeral current-thread runtime")
        .block_on(future)
}

#[cfg(test)]
#[path = "blocking_tests.rs"]
mod tests;
