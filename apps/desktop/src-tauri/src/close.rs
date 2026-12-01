//! The close path stays finite and never loses work (issue #10, Linux: the window's X did
//! nothing). Decided in auto mode, review: the window teardown leaves the main thread instead
//! of being cut.
//!
//! - A window's `Destroyed` hands its whole ordered teardown to one thread per label
//!   ([`Teardowns::begin`]) and returns at once; the main thread never waits on a feature.
//! - The exit waits for the pending teardowns under ONE deadline ([`CLOSE_TOTAL`]), then runs
//!   the exit hooks under the same deadline, and logs which teardowns were still running.
//! - A vault switch stays ordered and synchronous with no cut: a late hook must never touch
//!   the next vault.
//! - A hook is never cut sooner than its feature's own declared deadline ([`FEATURE_BUDGET`] plus
//!   [`FEATURE_GRACE`], per call: [`HOOK_CALLS`] calls at most): [`HOOK_LIMIT`] is derived from
//!   them, and a hook that still overruns gets a strike (`features::Containment::overran`).
//! - Every step logs at info (no paths): the last `close: <step>` without its `done` names where
//!   a close stalled.

use parking_lot::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, Runtime};

/// The one budget a feature's close work (a save, a sync) gives each of its calls; a feature's
/// own close budget is this constant, never a number of its own.
pub const FEATURE_BUDGET: Duration = Duration::from_secs(8);
/// How long a caller waits for such a call beyond its budget (the local work after the network).
pub const FEATURE_GRACE: Duration = Duration::from_secs(2);
/// The most calls one feature's close hook makes in a row, each with its own budget and grace
/// (two today: a save, then a sync).
const HOOK_CALLS: u32 = 2;
/// The longest one feature's close or exit hook may take: its declared deadline plus a margin.
pub const HOOK_LIMIT: Duration = Duration::from_secs(
    HOOK_CALLS as u64 * (FEATURE_BUDGET.as_secs() + FEATURE_GRACE.as_secs()) + 2,
);
/// The whole exit: pending window teardowns, then the exit hooks. One deadline for both.
pub const CLOSE_TOTAL: Duration = Duration::from_secs(HOOK_LIMIT.as_secs() + 2);
/// A core cleanup step off the hooks (a feature scope's join, children, the CLI socket).
pub const STEP_LIMIT: Duration = Duration::from_secs(5);
/// How long the web gets to flush its files and destroy the window before Rust destroys it
/// (its own flush is bounded to [`WEB_FLUSH_LIMIT`]).
pub const WEB_ANSWER_DEADLINE: Duration = Duration::from_secs(8);
/// The web's bound on saving its dirty files and session (`src/lib/close-window.ts` twin).
pub const WEB_FLUSH_LIMIT: Duration = Duration::from_secs(5);
/// The event that asks the window's web half to flush and destroy the window.
pub const CLOSE_REQUESTED_EVENT: &str = "window:close-requested";

const _: () = assert!(
    HOOK_LIMIT.as_secs()
        >= HOOK_CALLS as u64 * (FEATURE_BUDGET.as_secs() + FEATURE_GRACE.as_secs())
);
const _: () = assert!(WEB_ANSWER_DEADLINE.as_secs() > WEB_FLUSH_LIMIT.as_secs());

/// What a core cleanup step may take under the exit deadline `until`: [`STEP_LIMIT`], less when
/// the deadline is near, never under a floor that still lets a kill reach its children.
pub fn step_limit(until: Instant) -> Duration {
    STEP_LIMIT.min(left(until)).max(Duration::from_millis(250))
}

/// What is left of a total deadline.
pub fn left(until: Instant) -> Duration {
    until.saturating_duration_since(Instant::now())
}

/// `job` with the caller's tracing subscriber (a thread-local default in tests) carried to the
/// thread it will run on.
fn carry(job: impl FnOnce() + Send + 'static) -> impl FnOnce() + Send + 'static {
    let dispatch = tracing::dispatcher::get_default(|d| d.clone());
    move || tracing::dispatcher::with_default(&dispatch, job)
}

/// Starts `job` on a named thread; when no thread can be spawned it runs inline (skipping it
/// would lose the cleanup) and the result is `None`.
fn spawn_or_inline(name: String, job: impl FnOnce() + Send + 'static) -> Option<JoinHandle<()>> {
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
            log::warn!("close: could not start {shown} ({e}); running it inline");
            if let Some(job) = job.lock().take() {
                job();
            }
            None
        }
    }
}

/// Runs `job` on its own thread and waits at most `limit` for it. `false` when it overran (the
/// thread is left to finish or die with the process; nothing waits on it again).
///
/// Crash markers: a feature hook runs under `features::guard`, whose `inside.json` marker is a
/// process-wide stack. Close hooks of different windows can run at once on different threads, so
/// a native crash in one may name another's marker as the innermost. Accepted: close hooks are
/// Rust, and a crash there is logged by the panic hook with its own thread name.
pub fn run_bounded(name: &str, limit: Duration, job: impl FnOnce() + Send + 'static) -> bool {
    let (done, finished) = std::sync::mpsc::channel::<()>();
    spawn_or_inline(format!("writer-close-{name}"), move || {
        job();
        let _ = done.send(());
    });
    finished.recv_timeout(limit).is_ok()
}

/// One logged close step: `close: <step>` at info, then `done` with its duration, or a `warn`
/// when it overran `limit` and was skipped. Returns whether it finished in time.
pub fn step(name: &str, limit: Duration, job: impl FnOnce() + Send + 'static) -> bool {
    log::info!("close: {name}");
    let started = Instant::now();
    let in_time = run_bounded(name, limit, job);
    if in_time {
        log::info!("close: {name} done in {}ms", started.elapsed().as_millis());
    } else {
        log::warn!(
            "close: {name} took over {}s; skipped so the close can finish",
            limit.as_secs_f32()
        );
    }
    in_time
}

/// The per-hook bound of a close or exit: each hook at most `each`, and the whole run no later
/// than `until` when it has one.
#[derive(Clone, Copy, Debug)]
pub struct Limit {
    pub each: Duration,
    pub until: Option<Instant>,
}

impl Limit {
    pub fn each(each: Duration) -> Self {
        Self { each, until: None }
    }

    /// Each hook at most [`HOOK_LIMIT`], all of them before `until`.
    pub fn until(until: Instant) -> Self {
        Self {
            each: HOOK_LIMIT,
            until: Some(until),
        }
    }

    /// What the next hook may take.
    pub fn next(&self) -> Duration {
        self.until.map_or(self.each, |u| self.each.min(left(u)))
    }
}

/// The window teardowns in flight, one thread per window label (managed state).
#[derive(Default)]
pub struct Teardowns {
    running: Mutex<Vec<(String, JoinHandle<()>)>>,
    /// Windows whose web half was asked to flush and close, and not yet destroyed.
    asked: Mutex<std::collections::HashSet<String>>,
}

impl Teardowns {
    /// Runs `sequence` (a window's whole ordered teardown) on its own thread and returns at once.
    /// The thread is registered for [`Self::wait`].
    pub fn begin(&self, label: &str, sequence: impl FnOnce() + Send + 'static) {
        if let Some(handle) = spawn_or_inline(format!("writer-teardown-{label}"), sequence) {
            let mut running = self.running.lock();
            running.retain(|(_, h)| !h.is_finished());
            running.push((label.to_string(), handle));
        }
    }

    /// Waits for the pending teardowns until `until`; the labels still running after it (each is
    /// logged), none when all finished.
    pub fn wait(&self, until: Instant) -> Vec<String> {
        loop {
            let pending: Vec<String> = {
                let mut running = self.running.lock();
                running.retain(|(_, h)| !h.is_finished());
                running.iter().map(|(l, _)| l.clone()).collect()
            };
            if pending.is_empty() {
                return pending;
            }
            if Instant::now() >= until {
                for label in &pending {
                    log::warn!(
                        "close: the teardown of window {label} is still running at the deadline"
                    );
                }
                return pending;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Marks `label` as asked to close; `false` when it already was (one deadline per window).
    pub fn ask(&self, label: &str) -> bool {
        self.asked.lock().insert(label.to_string())
    }

    pub fn answered(&self, label: &str) {
        self.asked.lock().remove(label);
    }
}

/// The managed [`Teardowns`] (`lib.rs` manages it in `setup`; a test app manages its own).
pub fn teardowns<R: Runtime>(app: &AppHandle<R>) -> tauri::State<'_, Teardowns> {
    app.state::<Teardowns>()
}

/// A window of this app asked to close on a platform without the hide-on-close: ask its web half
/// to flush its files and destroy the window (`close-window.ts`), and destroy it ourselves when
/// the web does not answer within [`WEB_ANSWER_DEADLINE`]. Every close trigger lands here:
/// Writer's X, the desktop's frame, the menu, Ctrl+W.
pub fn ask_web_to_close<R: Runtime>(window: &tauri::WebviewWindow<R>) {
    ask_web_to_close_with(window, WEB_ANSWER_DEADLINE, |w| {
        let _ = w.destroy();
    });
}

/// [`ask_web_to_close`] with the deadline and the destroy as arguments (a test passes its own).
pub(crate) fn ask_web_to_close_with<R: Runtime>(
    window: &tauri::WebviewWindow<R>,
    deadline: Duration,
    destroy: impl Fn(&tauri::WebviewWindow<R>) + Send + 'static,
) {
    use tauri::{Emitter, EventTarget};
    let label = window.label().to_string();
    let app = window.app_handle().clone();
    if !teardowns(&app).ask(&label) {
        log::info!("close: already asked, waiting for the window");
        return;
    }
    log::info!("close: asking the window to save and close");
    // to this window's webview only: the web half listens on its own window (`use-menu-events`)
    let _ = window.emit_to(
        EventTarget::webview_window(&label),
        CLOSE_REQUESTED_EVENT,
        (),
    );
    let w = window.clone();
    let spawned = std::thread::Builder::new()
        .name("writer-close-deadline".into())
        .spawn(move || {
            std::thread::sleep(deadline);
            // still there: the web half did not answer (frozen, not loaded, an error)
            if w.app_handle().get_webview_window(w.label()).is_some() {
                log::warn!("close: the window did not answer in time; destroying it");
                destroy(&w);
            }
            teardowns(w.app_handle()).answered(w.label());
        });
    if let Err(e) = spawned {
        log::warn!("close: no deadline thread ({e}); the window is left to its web half");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hook_limit_covers_the_declared_deadlines_and_the_total_covers_a_hook() {
        assert!(HOOK_LIMIT >= (FEATURE_BUDGET + FEATURE_GRACE) * HOOK_CALLS);
        assert!(CLOSE_TOTAL > HOOK_LIMIT);
        assert!(WEB_ANSWER_DEADLINE > WEB_FLUSH_LIMIT);
    }

    #[test]
    fn a_step_that_returns_is_in_time() {
        assert!(run_bounded("quick", Duration::from_secs(5), || {}));
    }

    #[test]
    fn a_step_that_hangs_is_cut_at_the_limit() {
        let started = Instant::now();
        let in_time = step("hang", Duration::from_millis(50), || {
            std::thread::sleep(Duration::from_secs(30));
        });
        assert!(!in_time);
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn a_limit_never_outlasts_its_deadline() {
        let l = Limit::until(Instant::now() + Duration::from_millis(30));
        assert!(l.next() <= Duration::from_millis(30));
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(l.next(), Duration::ZERO);
        assert_eq!(
            Limit::each(Duration::from_secs(3)).next(),
            Duration::from_secs(3)
        );
    }

    #[test]
    fn begin_returns_at_once_and_wait_reports_what_outlives_the_deadline() {
        let t = Teardowns::default();
        let started = Instant::now();
        t.begin("w-1", || std::thread::sleep(Duration::from_millis(400)));
        assert!(started.elapsed() < Duration::from_millis(100));
        let late = t.wait(Instant::now() + Duration::from_millis(50));
        assert_eq!(late, ["w-1"]);
        assert!(t.wait(Instant::now() + Duration::from_secs(5)).is_empty());
    }

    #[test]
    fn a_window_is_asked_once_until_it_answers() {
        let t = Teardowns::default();
        assert!(t.ask("main"));
        assert!(!t.ask("main"));
        t.answered("main");
        assert!(t.ask("main"));
    }

    #[test]
    fn a_close_request_reaches_only_its_own_window_and_a_silent_one_is_destroyed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use tauri::{Listener, WebviewUrl, WebviewWindowBuilder};
        let app = tauri::test::mock_app();
        app.manage(Teardowns::default());
        let a = WebviewWindowBuilder::new(&app, "a", WebviewUrl::default())
            .build()
            .unwrap();
        let b = WebviewWindowBuilder::new(&app, "b", WebviewUrl::default())
            .build()
            .unwrap();
        let (heard_a, heard_b) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        // the web half's subscription: its own window's, as `use-menu-events.ts` makes it
        for (window, heard) in [(&a, &heard_a), (&b, &heard_b)] {
            let heard = heard.clone();
            window.listen(CLOSE_REQUESTED_EVENT, move |_| {
                heard.fetch_add(1, Ordering::SeqCst);
            });
        }
        let destroyed = Arc::new(AtomicUsize::new(0));
        let count = destroyed.clone();
        let destroy = move |w: &tauri::WebviewWindow<_>| {
            assert_eq!(w.label(), "a");
            count.fetch_add(1, Ordering::SeqCst);
        };
        ask_web_to_close_with(&a, Duration::from_millis(100), destroy.clone());
        // asked once until it answers
        ask_web_to_close_with(&a, Duration::from_millis(100), destroy);
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(
            heard_a.load(Ordering::SeqCst),
            1,
            "its own window heard it once"
        );
        assert_eq!(
            heard_b.load(Ordering::SeqCst),
            0,
            "the other window never heard it"
        );
        assert_eq!(
            destroyed.load(Ordering::SeqCst),
            1,
            "the silent window was destroyed, once"
        );
    }
}
