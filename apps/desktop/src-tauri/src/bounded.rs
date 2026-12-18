//! The one way to call something that may not return in time: it runs on a named thread of its own
//! and the caller waits at most a limit for it (the close path's steps, a feature hook on the
//! agent's send path). A job that overruns is left to finish on its thread; nothing waits on it
//! again, so the caller must not assume it has not run (or does not still run).

use parking_lot::Mutex;
use std::thread::JoinHandle;
use std::time::Duration;

/// `job` with the caller's tracing subscriber (a thread-local default in tests) carried to the
/// thread it will run on.
fn carry(job: impl FnOnce() + Send + 'static) -> impl FnOnce() + Send + 'static {
    let dispatch = tracing::dispatcher::get_default(|d| d.clone());
    move || tracing::dispatcher::with_default(&dispatch, job)
}

/// Starts `job` on a named thread; when no thread can be spawned it runs inline (skipping it
/// would lose the cleanup) and the result is `None`.
pub fn spawn_or_inline(
    name: String,
    job: impl FnOnce() + Send + 'static,
) -> Option<JoinHandle<()>> {
    let job = std::sync::Arc::new(Mutex::new(Some(carry(job))));
    let for_thread = job.clone();
    let shown = name.clone();
    match std::thread::Builder::new().name(name).spawn(move || {
        if let Some(job) = for_thread.lock().take() {
            job();
        }
    }) {
        Ok(handle) => Some(handle),
        Err(e) => {
            log::warn!("thread: could not start {shown} ({e}); running it inline");
            if let Some(job) = job.lock().take() {
                job();
            }
            None
        }
    }
}

/// Runs `job` on the thread `thread` and waits at most `limit` for it. `false` when it overran.
pub fn run_for(thread: String, limit: Duration, job: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel::<()>();
    spawn_or_inline(thread, move || {
        job();
        let _ = done.send(());
    });
    finished.recv_timeout(limit).is_ok()
}
