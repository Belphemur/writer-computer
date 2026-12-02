//! Starting and stopping features live (ADR 2026-11-20 "start and stop features live through an
//! owning scope, with leak guardrails"; spec `SPECs/builtin-plugins-spec.md` section 4).
//!
//! One start path and one stop path serve launch, the toggle in Settings > Features, "Turn back
//! on" after a failure, safe mode (nothing starts) and a failure (the feature is stopped). All of
//! them decide through [`reconcile`], which reads the switch, the failure and "started" under
//! the toggle lock, so two writes of a switch never leave a feature running that is switched off:
//!
//! - [`start_feature`] gives the feature a fresh [`FeatureScope`], runs [`Feature::start`] under
//!   [`guard`], then hands it `on_workspace_open` for every window that has a workspace, and
//!   announces `features:started`;
//! - [`stop_feature`] runs `on_workspace_close` for every such window and [`Feature::stop`] (a
//!   failed feature skips both), drops the scope, announces `features:stopped` and, a few
//!   seconds later, checks that nothing the scope owned is still alive.
//!
//! Every feature's plugin is added at launch (`install`), started or not; a command answers
//! `FeatureUnavailable` unless the feature is started, so the web half that appears only once
//! `features:started` arrived never calls into a Rust half that is not there.
//!
//! Start and stop are serialised by one lock; neither runs under the settings locks (the toggle
//! path calls [`settings_written`] after the write is done).

use super::scope::{self, Counts, FeatureScope, JOIN_WAIT};
use super::{containment, fail, guard, id_of, switch_of, Boundary, Feature, Manifest, WindowCtx};
use crate::close::{self, Limit};
use crate::state::AppState;
use parking_lot::Mutex;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Sent to every window once a feature's Rust half is up; payload [`LifecyclePayload`].
pub const STARTED_EVENT: &str = "features:started";
/// Sent to every window once a feature's Rust half is down; payload [`LifecyclePayload`].
pub const STOPPED_EVENT: &str = "features:stopped";

/// Leaks (a thread, a process that outlived a stop) counted against a feature before it is
/// switched off for the session, like failures.
pub const STRIKE_LIMIT: u32 = 3;

#[derive(Debug, Clone, Serialize)]
pub struct LifecyclePayload {
    pub id: String,
}

/// A started feature that is doing work the user would lose by turning it off.
#[derive(Debug, Clone, Serialize)]
pub struct Busy {
    pub id: String,
    pub reason: String,
}

/// How a stop checks for leftovers.
#[derive(Debug, Clone, Copy)]
pub struct Settle {
    /// How long after a stop the scope is looked at again.
    pub delay: Duration,
    /// Release behaviour: force-kill the leftovers and count a strike. Debug builds only warn.
    pub enforce: bool,
}

impl Default for Settle {
    fn default() -> Self {
        Self {
            delay: Duration::from_secs(3),
            enforce: !cfg!(debug_assertions),
        }
    }
}

struct Live<R: Runtime> {
    feature: &'static dyn Feature<R>,
    id: String,
    scope: FeatureScope,
}

/// Every registered feature and the ones that are started now, in start order. Managed state.
pub struct Running<R: Runtime> {
    all: Vec<&'static dyn Feature<R>>,
    /// The manifest of each of `all`, parsed once here: liveness is asked on every gated call.
    manifests: Vec<Option<Manifest>>,
    started: Mutex<Vec<Live<R>>>,
    /// Serialises start and stop.
    toggle: Mutex<()>,
    settle: Mutex<Settle>,
}

impl<R: Runtime> Running<R> {
    pub(super) fn new(all: Vec<&'static dyn Feature<R>>) -> Self {
        Self {
            manifests: all.iter().map(|f| manifest_of(*f)).collect(),
            all,
            started: Mutex::new(Vec::new()),
            toggle: Mutex::new(()),
            settle: Mutex::new(Settle::default()),
        }
    }

    fn is_started(&self, id: &str) -> bool {
        self.started.lock().iter().any(|l| l.id == id)
    }

    /// The cached manifest of feature `id`.
    fn manifest(&self, id: &str) -> Option<&Manifest> {
        self.manifests.iter().flatten().find(|m| m.id == id)
    }

    /// The started features, in start order.
    pub(super) fn features(&self) -> Vec<&'static dyn Feature<R>> {
        self.started.lock().iter().map(|l| l.feature).collect()
    }

    fn scope(&self, id: &str) -> Option<FeatureScope> {
        self.started
            .lock()
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.scope.clone())
    }
}

fn running<R: Runtime>(app: &AppHandle<R>) -> Option<tauri::State<'_, Running<R>>> {
    app.try_state::<Running<R>>()
}

/// Runs `f` under the toggle lock, the one that serialises every start and stop: what `f` reads of
/// the live set cannot change before it has acted on it (the skill bundle's startup write, which
/// every later switch repeats from inside [`reconcile`]). Not reentrant: never call it from `f`
/// or from a function that already holds the lock.
pub(super) fn under_toggle<R: Runtime>(app: &AppHandle<R>, f: impl FnOnce()) {
    match running(app) {
        Some(r) => {
            let _toggle = r.toggle.lock();
            f();
        }
        None => f(),
    }
}

/// Is the feature started (its Rust half is up)?
pub fn is_started<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    running(app).is_some_and(|r| r.is_started(id))
}

/// The ids of the started features.
pub fn started_ids<R: Runtime>(app: &AppHandle<R>) -> Vec<String> {
    running(app)
        .map(|r| r.started.lock().iter().map(|l| l.id.clone()).collect())
        .unwrap_or_default()
}

/// What the started features are busy with (those that are idle are absent).
pub fn busy<R: Runtime>(app: &AppHandle<R>) -> Vec<Busy> {
    let Some(r) = running(app) else {
        return Vec::new();
    };
    let scopes: Vec<(String, FeatureScope)> = r
        .started
        .lock()
        .iter()
        .map(|l| (l.id.clone(), l.scope.clone()))
        .collect();
    // outside the lock: a probe takes the feature's own locks
    scopes
        .into_iter()
        .filter_map(|(id, s)| s.busy_reason().map(|reason| Busy { id, reason }))
        .collect()
}

/// The started feature's scope.
pub fn scope_of<R: Runtime>(app: &AppHandle<R>, id: &str) -> Option<FeatureScope> {
    running(app)?.scope(id)
}

/// The state of type `T` that feature `id` keeps in its scope (`FeatureScope::manage`): `None`
/// while the feature is not started. Commands and core code reach a feature's state only here.
pub fn state_of<R: Runtime, T: Send + Sync + 'static>(
    app: &AppHandle<R>,
    id: &str,
) -> Option<Arc<T>> {
    scope_of(app, id)?.state::<T>()
}

/// Tests: how a stop checks for leftovers.
#[cfg(test)]
pub(crate) fn set_settle<R: Runtime>(app: &AppHandle<R>, settle: Settle) {
    if let Some(r) = running(app) {
        *r.settle.lock() = settle;
    }
}

/// The live windows that have a workspace: `(label, root)`.
fn open_windows<R: Runtime>(app: &AppHandle<R>) -> Vec<(String, PathBuf)> {
    let Some(state) = app.try_state::<AppState>() else {
        return Vec::new();
    };
    let mut labels = state.labels();
    labels.sort();
    labels
        .into_iter()
        .filter_map(|label| {
            let (root, _) = state.get(&label)?.workspace_snapshot()?;
            Some((label, root))
        })
        .collect()
}

fn announce<R: Runtime>(app: &AppHandle<R>, event: &str, id: &str) {
    let payload = LifecyclePayload { id: id.to_string() };
    if let Err(e) = app.emit(event, payload) {
        log::warn!("feature {id}: could not announce {event}: {e}");
    }
}

fn hook_open<R: Runtime>(
    app: &AppHandle<R>,
    f: &dyn Feature<R>,
    id: &str,
    label: &str,
    root: &Path,
) {
    let window = WindowCtx {
        label,
        root: Some(root),
    };
    let _ = guard(app, id, Boundary::WorkspaceOpen, || {
        f.on_workspace_open(app, &window)
    });
}

/// Starts feature `f`: a fresh scope, `start` under [`guard`], `on_workspace_open` for every
/// open window, `features:started`. Already started is `Ok`. A failure (an `Err`, a panic, or a
/// failure raised by one of its threads before `start` returned) stops what the partial start
/// created and leaves the feature failed for the session.
#[cfg_attr(not(test), allow(dead_code))] // the explicit path of tests; the app goes through `reconcile`
pub fn start_feature<R: Runtime>(
    app: &AppHandle<R>,
    f: &'static dyn Feature<R>,
) -> Result<(), String> {
    let Some(r) = running(app) else {
        return Err("features are not installed".into());
    };
    let _toggle = r.toggle.lock();
    start_locked(app, &r, f)
}

fn start_locked<R: Runtime>(
    app: &AppHandle<R>,
    r: &Running<R>,
    f: &'static dyn Feature<R>,
) -> Result<(), String> {
    let id = id_of(f);
    if r.is_started(&id) {
        return Ok(());
    }
    let wrap_app = app.clone();
    let wrap_id = id.clone();
    let scope = FeatureScope::new(
        &id,
        Some(Arc::new(move |name, run| {
            let _ = guard(&wrap_app, &wrap_id, Boundary::Thread(name), run);
        })),
    );
    let outcome = guard(app, &id, Boundary::Setup, || f.start(app, &scope)).and_then(|r| r);
    let outcome = outcome.and_then(|()| {
        // a scope thread may have failed the feature while `start` was still running
        if is_failed(app, &id) {
            Err(format!("feature {id} failed while it was starting"))
        } else {
            Ok(())
        }
    });
    if let Err(e) = outcome {
        // what the partial start created goes with it
        release(app, &id, &scope);
        let _ = guard(app, &id, Boundary::Stop, || f.off());
        // a panic was announced by the guard; a plain error is announced here
        if !e.starts_with("panic in ") && !is_failed(app, &id) {
            fail(app, &id, "setup", false);
        }
        return Err(e);
    }
    r.started.lock().push(Live {
        feature: f,
        id: id.clone(),
        scope,
    });
    for (label, root) in open_windows(app) {
        hook_open(app, f, &id, &label, &root);
    }
    announce(app, STARTED_EVENT, &id);
    Ok(())
}

/// Everything a feature's start created goes: its scope (threads, processes, state) and what it
/// extended through the points.
fn release<R: Runtime>(app: &AppHandle<R>, id: &str, scope: &FeatureScope) {
    scope.shutdown(JOIN_WAIT);
    super::points::retract(app, id);
}

fn is_failed<R: Runtime>(app: &AppHandle<R>, id: &str) -> bool {
    containment(app).is_some_and(|c| c.is_failed(id))
}

/// Stops feature `id`. `graceful` runs `on_workspace_close` for every open window and
/// [`Feature::stop`] first (a failed feature skips them: it is not trusted to run code).
#[cfg_attr(not(test), allow(dead_code))]
pub fn stop_feature<R: Runtime>(app: &AppHandle<R>, id: &str, graceful: bool) {
    let Some(r) = running(app) else { return };
    let _toggle = r.toggle.lock();
    stop_locked(app, &r, id, graceful);
}

fn stop_locked<R: Runtime>(app: &AppHandle<R>, r: &Running<R>, id: &str, graceful: bool) {
    let live = {
        let mut started = r.started.lock();
        match started.iter().position(|l| l.id == id) {
            Some(i) => started.remove(i),
            None => return,
        }
    };
    if graceful {
        for (label, _) in open_windows(app) {
            let _ = guard(app, id, Boundary::WorkspaceClose, || {
                live.feature.on_workspace_close(app, &label)
            });
        }
        let _ = guard(app, id, Boundary::Stop, || live.feature.stop(app));
    }
    release(app, id, &live.scope);
    let _ = guard(app, id, Boundary::Stop, || live.feature.off());
    announce(app, STOPPED_EVENT, id);
    let settle = *r.settle.lock();
    let (handle, id) = (app.clone(), id.to_string());
    scope::verify_stopped(live.scope, settle.delay, move |scope, counts| {
        leaked(&handle, &id, scope, &counts, settle.enforce)
    });
}

/// A scope still owns something after its feature stopped. Debug builds warn; release builds
/// force-kill what can be killed, log it and count a strike (three switch the feature off for
/// the session, as failures do).
fn leaked<R: Runtime>(
    app: &AppHandle<R>,
    id: &str,
    scope: &FeatureScope,
    counts: &Counts,
    enforce: bool,
) {
    let what = scope::describe(counts);
    if !enforce {
        log::warn!("feature {id}: {what} still alive after it stopped");
        return;
    }
    scope.force_kill();
    log::error!("feature {id}: {what} still alive after it stopped (force-killed what could be)");
    if let Some(c) = containment(app) {
        if c.strike(id) >= STRIKE_LIMIT {
            fail(app, id, "leak", true);
        }
    }
}

/// A feature failed in Rust: its scope is released (no hooks, no `stop`) off the failing thread,
/// since the failure may be raised from inside a hook or a scope thread.
pub(super) fn stop_after_failure<R: Runtime>(app: &AppHandle<R>, id: &str) {
    let Some(f) = feature_of(app, id) else { return };
    let (app, id) = (app.clone(), id.to_string());
    let spawned = std::thread::Builder::new()
        .name("feature-failed-stop".into())
        .spawn(crate::code_files::carry_test_policy(move || {
            let _ = reconcile(&app, f, Trigger::Failure);
        }));
    if let Err(e) = spawned {
        log::warn!("feature {id}: could not release its scope after the failure: {e}");
    }
}

fn manifest_of<R: Runtime>(f: &dyn Feature<R>) -> Option<Manifest> {
    f.manifest().ok()
}

/// The manifests of every registered feature (what the nesting rule reads, `features::off_reason`).
pub(super) fn all_manifests<R: Runtime>(app: &AppHandle<R>) -> Vec<Manifest> {
    running(app)
        .map(|r| r.manifests.iter().flatten().cloned().collect())
        .unwrap_or_default()
}

/// The parent of feature `id`, from its cached manifest.
pub(super) fn parent_of<R: Runtime>(app: &AppHandle<R>, id: &str) -> Option<String> {
    running(app)?.manifest(id)?.parent.clone()
}

fn feature_of<R: Runtime>(app: &AppHandle<R>, id: &str) -> Option<&'static dyn Feature<R>> {
    let r = running(app)?;
    let i = r
        .manifests
        .iter()
        .position(|m| m.as_ref().is_some_and(|m| m.id == id))?;
    Some(r.all[i])
}

/// Why [`reconcile`] runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Trigger {
    /// App launch: the caller already chose the feature by its switch (the settings read lock is
    /// held, so the switch is not read again).
    Launch,
    /// The user wrote the feature's switch: turning it on also forgets a failure and the strikes
    /// ("Turn back on").
    Setting,
    /// The feature failed: it is released, whatever its switch says.
    Failure,
    /// Its parent changed (switched, started, failed): the child follows its own switch again,
    /// and keeps a failure of its own (only the user's switch forgets it).
    Parent,
}

/// Brings feature `f` to the state its switch, a failure and safe mode ask for, deciding under
/// the toggle lock: the switch, the failure and "started" are read inside it, so concurrent
/// callers (two writes, a failure during a toggle) always end in a state that matches the last
/// reading. The one function that starts or stops a feature other than the explicit
/// [`start_feature`] and [`stop_feature`] calls of tests and hosts.
pub(super) fn reconcile<R: Runtime>(
    app: &AppHandle<R>,
    f: &'static dyn Feature<R>,
    trigger: Trigger,
) -> Result<(), String> {
    let Some(r) = running(app) else {
        return Err("features are not installed".into());
    };
    let _toggle = r.toggle.lock();
    let result = reconcile_locked(app, &r, f, trigger);
    // What is live changed: the skill bundle follows (a launch writes it once, after the last
    // feature started, `features::install`)
    if trigger != Trigger::Launch {
        super::refresh_skills_bundle(app, crate::managed_skills::Sweep::Keep);
    }
    result
}

/// [`reconcile`] under the toggle lock, then the same for each child of `f` (nested one level,
/// ADR 2026-12-02): a child is live only while its parent is, so turning the parent off stops it
/// and turning the parent on starts it when its own switch is on.
fn reconcile_locked<R: Runtime>(
    app: &AppHandle<R>,
    r: &Running<R>,
    f: &'static dyn Feature<R>,
    trigger: Trigger,
) -> Result<(), String> {
    let Some(manifest) = manifest_of(f) else {
        return Ok(());
    };
    let id = manifest.id.clone();
    let safe = containment(app).is_some_and(|c| c.is_safe_mode());
    let on = match trigger {
        Trigger::Launch => true,
        _ => switch_of(app, &manifest),
    };
    let started = r.is_started(&id);
    let mut failed = is_failed(app, &id);
    let failed_before = failed;
    if trigger == Trigger::Setting && on && !safe && (failed || !started) {
        if let Some(c) = containment(app) {
            c.forget(&id);
        }
        failed = false;
    }
    // a parent that failed takes its children down; a parent that is only not started yet (launch
    // starts it first) does not
    let parent_failed = manifest
        .parent
        .as_deref()
        .is_some_and(|p| is_failed(app, p));
    let want = on && !safe && !failed && !parent_failed;
    // children go before their parent stops, and after it starts
    let stopping = started && (!want || failed_before);
    let mut result = Ok(());
    if stopping {
        result = reconcile_children(app, r, &id, trigger);
        // a failed feature is not trusted to run code: no hooks, no `stop`
        stop_locked(app, r, &id, !failed_before);
    }
    if want && (!started || failed_before) {
        result = start_locked(app, r, f)
            .and_then(|()| reconcile_children(app, r, &id, trigger))
            .and(result);
    } else if !stopping {
        result = reconcile_children(app, r, &id, trigger);
    }
    result
}

/// [`reconcile_locked`] for each child of `id`. A launch plans the children itself
/// (`features::plan` held them by their switches) and its settings are not read again.
fn reconcile_children<R: Runtime>(
    app: &AppHandle<R>,
    r: &Running<R>,
    id: &str,
    trigger: Trigger,
) -> Result<(), String> {
    let children = if trigger == Trigger::Launch {
        Vec::new()
    } else {
        children_of(r, id)
    };
    let mut result = Ok(());
    for child in children {
        let outcome = reconcile_locked(app, r, child, Trigger::Parent);
        if result.is_ok() {
            result = outcome;
        }
    }
    result
}

/// The registered features nested under `id`.
fn children_of<R: Runtime>(r: &Running<R>, id: &str) -> Vec<&'static dyn Feature<R>> {
    r.all
        .iter()
        .copied()
        .zip(&r.manifests)
        .filter(|(_, m)| m.as_ref().is_some_and(|m| m.parent.as_deref() == Some(id)))
        .map(|(f, _)| f)
        .collect()
}

/// Starts each feature in `features` (the caller already chose them by their switch). Returns
/// the id and reason of those that failed, for the log and the tests.
pub(super) fn start_planned<R: Runtime>(
    app: &AppHandle<R>,
    features: Vec<&'static dyn Feature<R>>,
) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    for f in features {
        if let Err(e) = reconcile(app, f, Trigger::Launch) {
            failed.push((id_of(f), e));
        }
    }
    failed
}

/// A global setting was written: when it is a feature's switch, start or stop that feature to
/// match (turning it on also forgets a failure and the strikes: "Turn back on"). Call it after
/// the write, with no settings lock held; it can take seconds when a feature stops.
pub fn settings_written<R: Runtime>(app: &AppHandle<R>, key: &str) {
    let Some(id) = key
        .strip_prefix("features.")
        .and_then(|rest| rest.strip_suffix(".enabled"))
    else {
        return;
    };
    let Some(f) = feature_of(app, id) else { return };
    if let Err(e) = reconcile(app, f, Trigger::Setting) {
        log::error!("feature {id} could not start: {e}");
    }
}

/// The one hook runner: `hook` for every started feature that has not failed, in order or
/// reversed. With a `limit` each hook runs through [`close::step`] and one that overruns is
/// left behind, logged and struck in containment (the strikes, not a skip list: a stuck hook of
/// one window must not stop the next window's hook); with none it runs inline and in order,
/// nothing is cut (the vault-switch path: a late hook must never touch the next vault).
fn run_hooks<R: Runtime>(
    app: &AppHandle<R>,
    boundary: Boundary,
    reverse: bool,
    limit: Option<Limit>,
    hook: impl Fn(&dyn Feature<R>) + Send + Sync + 'static,
) {
    let Some(r) = running(app) else {
        return;
    };
    let mut list = r.features();
    if reverse {
        list.reverse();
    }
    let hook = Arc::new(hook);
    for f in list {
        let id = id_of(f);
        let c = containment(app);
        if c.as_ref().is_some_and(|c| c.is_failed(&id)) {
            continue;
        }
        // the exit never starts a feature's exit hook while its own window hook is still going
        if matches!(boundary, Boundary::Exit) && c.as_ref().is_some_and(|c| c.is_closing(&id)) {
            log::warn!("close: {id} exit hook skipped, its window hook is still running");
            continue;
        }
        let tracked = matches!(boundary, Boundary::WorkspaceClose);
        if tracked {
            if let Some(c) = &c {
                c.close_hook_started(&id);
            }
        }
        let run = {
            let (a, h, hook_id) = (app.clone(), hook.clone(), id.clone());
            // a panic is logged and announced by the guard; the other features still get the hook
            move || {
                let _ = guard(&a, &hook_id, boundary, || h(f));
                if tracked {
                    if let Some(c) = containment(&a) {
                        c.close_hook_ended(&hook_id);
                    }
                }
            }
        };
        let Some(limit) = limit else {
            run();
            continue;
        };
        let budget = limit.next();
        if budget.is_zero() {
            // the deadline passed before this hook's turn: not run, and not a strike (it was
            // given no time to overrun)
            log::warn!(
                "close: {id} {} skipped, the close deadline passed",
                boundary.name()
            );
            if tracked {
                if let Some(c) = &c {
                    c.close_hook_ended(&id);
                }
            }
            continue;
        }
        let name = format!("{id} {}", boundary.name());
        if !close::step(&name, budget, run) {
            if let Some(c) = &c {
                c.overran(app, &id);
            }
        }
    }
}

/// A window now has a workspace root.
pub fn workspace_open<R: Runtime>(app: &AppHandle<R>, label: &str, root: &Path) {
    let (a, label, root) = (app.clone(), label.to_string(), root.to_path_buf());
    run_hooks(app, Boundary::WorkspaceOpen, false, None, move |f| {
        let window = WindowCtx {
            label: &label,
            root: Some(&root),
        };
        f.on_workspace_open(&a, &window)
    });
}

/// A window left its workspace for another (`commands::plugins::stop_window_work`): ordered,
/// inline, nothing cut, so the next vault's open never meets a late hook of this one.
pub fn workspace_close<R: Runtime>(app: &AppHandle<R>, label: &str) {
    close_hooks(app, label, None);
}

/// A window was destroyed (on its teardown thread, `lib.rs`): the same hooks, each bounded.
pub fn workspace_close_bounded<R: Runtime>(app: &AppHandle<R>, label: &str, limit: Limit) {
    close_hooks(app, label, Some(limit));
}

fn close_hooks<R: Runtime>(app: &AppHandle<R>, label: &str, limit: Option<Limit>) {
    let (a, label) = (app.clone(), label.to_string());
    run_hooks(app, Boundary::WorkspaceClose, true, limit, move |f| {
        f.on_workspace_close(&a, &label)
    });
}

/// The app is exiting (tests: under the default deadline; `lib.rs` uses [`exit_until`]):
/// `on_exit` hooks in reverse, then every scope is released without waiting (no process of a
/// feature outlives the app). The hooks share the one `until` deadline.
#[cfg(test)]
pub fn exit<R: Runtime>(app: &AppHandle<R>) {
    exit_until(app, std::time::Instant::now() + close::CLOSE_TOTAL);
}

/// [`exit`] under a deadline the caller already started (`lib.rs`: the window teardowns it
/// waited for count against it).
pub fn exit_until<R: Runtime>(app: &AppHandle<R>, until: std::time::Instant) {
    let a = app.clone();
    run_hooks(
        app,
        Boundary::Exit,
        true,
        Some(Limit::until(until)),
        move |f| f.on_exit(&a),
    );
    if let Some(r) = running(app) {
        let scopes: Vec<FeatureScope> = r.started.lock().iter().map(|l| l.scope.clone()).collect();
        close::step("feature scopes", close::step_limit(until), move || {
            for s in scopes.iter().rev() {
                s.shutdown(Duration::ZERO);
            }
        });
    }
    if let Some(c) = containment(app) {
        c.clean_exit();
    }
}
