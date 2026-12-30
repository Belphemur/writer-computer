//! Starting and stopping features live (ADR 2026-11-20 "start and stop features live through an
//! owning scope, with leak guardrails"; spec `SPECs/builtin-plugins-spec.md` section 4).
//!
//! One start path and one stop path serve launch, the toggle in Settings > Features, "Turn back
//! on" after a failure, safe mode (nothing starts) and a failure (the feature is stopped). All of
//! them decide through [`reconcile`], which reads the switch, the failure and "started" under
//! the toggle lock, so two writes of a switch never leave a feature running that is switched off:
//!
//! - [`start_feature`] gives the feature a fresh [`FeatureScope`], runs [`Feature::start`] under
//!   [`guard_with`], then hands it `on_workspace_open` for every window that has a workspace, and
//!   announces `features:started`;
//! - [`stop_feature`] runs `on_workspace_close` for every such window and [`Feature::stop`] (a
//!   failed feature skips both), drops the scope, announces `features:stopped` and, a few
//!   seconds later, checks that nothing the scope owned is still alive.
//!
//! Every feature's plugin is added at launch (`install`), started or not; a command answers
//! `FeatureUnavailable` unless the feature is started, so the web half that appears only once
//! `features:started` arrived never calls into a Rust half that is not there.
//!
//! The runtime state lives in [`super::runtime::Features`] (Tauri-free). This module takes
//! `&Features` and `&dyn Host`; the app-based wrappers in `features::` resolve them from the
//! `AppHandle`.

use super::runtime::{manifest_of, Features, Live};
use super::scope::{self, Counts, FeatureScope, JOIN_WAIT};
use super::Host;
use super::{guard_with, Boundary, Feature, Manifest};
use crate::close::{self, Limit};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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

/// Runs `f` under the toggle lock, the one that serialises every start and stop: what `f` reads of
/// the live set cannot change before it has acted on it. Not reentrant: never call it from `f`
/// or from a function that already holds the lock.
pub(super) fn under_toggle(features: &Features, f: impl FnOnce()) {
    let _toggle = features.running.toggle.lock();
    f();
}

/// Is the feature started (its Rust half is up)?
pub fn is_started(features: &Features, id: &str) -> bool {
    features.running.is_started(id)
}

/// The ids of the started features.
pub fn started_ids(features: &Features) -> Vec<String> {
    features
        .running
        .started
        .lock()
        .iter()
        .map(|l| l.id.clone())
        .collect()
}

/// What the started features are busy with (those that are idle are absent).
pub fn busy(features: &Features) -> Vec<Busy> {
    let scopes: Vec<(String, FeatureScope)> = features
        .running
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
pub fn scope_of(features: &Features, id: &str) -> Option<FeatureScope> {
    features.running.scope(id)
}

/// `scope` for a feature that starts agent children: each runs as the host says
/// (`Host::spawn_identity`) and follows the settings the host publishes (`Host::settings_snapshot`).
pub(crate) fn for_agents(scope: FeatureScope, host: &dyn Host) -> FeatureScope {
    scope
        .with_spawn_identity(host.spawn_identity().map(Arc::new))
        .with_settings_snapshot(host.settings_snapshot())
}

/// The state of type `T` that feature `id` keeps in its scope (`FeatureScope::manage`): `None`
/// while the feature is not started. Commands and core code reach a feature's state only here.
pub fn state_of<T: Send + Sync + 'static>(features: &Features, id: &str) -> Option<Arc<T>> {
    scope_of(features, id)?.state::<T>()
}

/// The features that are started now, in start order.
pub(super) fn running_features(features: &Features) -> Vec<&'static dyn Feature> {
    features.running.features()
}

/// Tests: how a stop checks for leftovers.
#[cfg(test)]
pub(crate) fn set_settle(features: &Features, settle: Settle) {
    *features.running.settle.lock() = settle;
}

/// The live windows that have a workspace: `(label, root)`.
fn open_windows(host: &dyn Host) -> Vec<(String, PathBuf)> {
    host.open_windows()
}

fn announce(host: &dyn Host, event: &str, id: &str) {
    let payload = LifecyclePayload { id: id.to_string() };
    host.emit(event, serde_json::to_value(payload).unwrap_or_default());
}

fn hook_open(
    host: &dyn Host,
    features: &Features,
    f: &dyn Feature,
    id: &str,
    label: &str,
    root: &Path,
) {
    let _ = guard_with(features, host, id, Boundary::WorkspaceOpen, || {
        f.on_workspace_open(host, label, root)
    });
}

/// Starts feature `f`: a fresh scope, `start` under [`guard_with`], `on_workspace_open` for every
/// open window, `features:started`. Already started is `Ok`. A failure (an `Err`, a panic, or a
/// failure raised by one of its threads before `start` returned) stops what the partial start
/// created and leaves the feature failed for the session.
#[cfg_attr(not(test), allow(dead_code))]
pub fn start_feature(
    features: &Features,
    host: &dyn Host,
    f: &'static dyn Feature,
) -> Result<(), String> {
    let manifest = f
        .manifest()
        .map_err(|e| format!("feature manifest is unreadable: {e}"))?;
    let all = all_manifests(features);
    if !features.host_kind.runs_feature(&manifest, &all) {
        return Err(format!("feature {} cannot run on this host", manifest.id));
    }
    let _toggle = features.running.toggle.lock();
    start_locked(features, host, f)
}

/// Does feature `f` declare that its children are agent CLIs or sandboxes (and so receive the
/// host spawn identity on its scope)? The property lives in the manifest (`spawnsAgentChildren`),
/// never as a hardcoded id list in core.
pub(crate) fn spawns_agent_children(f: &dyn Feature) -> bool {
    match f.manifest() {
        Ok(manifest) => manifest.spawns_agent_children.unwrap_or(manifest.host),
        Err(_) => true,
    }
}

fn start_locked(
    features: &Features,
    host: &dyn Host,
    f: &'static dyn Feature,
) -> Result<(), String> {
    let id = id_of(f);
    if features.running.is_started(&id) {
        return Ok(());
    }
    let wrap_host = host.clone_host();
    let wrap_id = id.clone();
    let scope = FeatureScope::new(
        &id,
        Some(Arc::new(move |name, run| {
            if let Some(features) = wrap_host.features() {
                let _ = guard_with(
                    &features,
                    &*wrap_host,
                    &wrap_id,
                    Boundary::Thread(name),
                    run,
                );
            }
        })),
    );
    let scope = if spawns_agent_children(f) {
        for_agents(scope, host)
    } else {
        scope
    };
    let outcome = guard_with(features, host, &id, Boundary::Setup, || {
        f.start(host, &scope)
    })
    .and_then(|r| r);
    let outcome = outcome.and_then(|()| {
        // a scope thread may have failed the feature while `start` was still running
        if features.containment.is_failed(&id) {
            Err(format!("feature {id} failed while it was starting"))
        } else {
            Ok(())
        }
    });
    if let Err(e) = outcome {
        // what the partial start created goes with it
        release(features, &id, &scope);
        let _ = guard_with(features, host, &id, Boundary::Stop, || f.off());
        // a panic was announced by the guard; a plain error is announced here
        if !e.starts_with("panic in ") && !features.containment.is_failed(&id) {
            super::fail_with(features, host, &id, "setup", false);
        }
        return Err(e);
    }
    features.running.started.lock().push(Live {
        feature: f,
        id: id.clone(),
        scope,
    });
    for (label, root) in open_windows(host) {
        hook_open(host, features, f, &id, &label, &root);
    }
    announce(host, STARTED_EVENT, &id);
    Ok(())
}

/// Everything a feature's start created goes: its scope (threads, processes, state) and what it
/// extended through the points.
fn release(features: &Features, id: &str, scope: &FeatureScope) {
    scope.shutdown(JOIN_WAIT);
    features.points.retract(id);
}

/// Stops feature `id`. `graceful` runs `on_workspace_close` for every open window and
/// [`Feature::stop`] first (a failed feature skips them: it is not trusted to run code).
#[cfg_attr(not(test), allow(dead_code))]
pub fn stop_feature(features: &Features, host: &dyn Host, id: &str, graceful: bool) {
    let _toggle = features.running.toggle.lock();
    stop_locked(features, host, id, graceful);
}

fn stop_locked(features: &Features, host: &dyn Host, id: &str, graceful: bool) {
    let live = {
        let mut started = features.running.started.lock();
        match started.iter().position(|l| l.id == id) {
            Some(i) => started.remove(i),
            None => return,
        }
    };
    if graceful {
        for (label, _) in open_windows(host) {
            let _ = guard_with(features, host, id, Boundary::WorkspaceClose, || {
                live.feature.on_workspace_close(host, &label)
            });
        }
        let _ = guard_with(features, host, id, Boundary::Stop, || {
            live.feature.stop(host, &live.scope)
        });
    }
    release(features, id, &live.scope);
    let _ = guard_with(features, host, id, Boundary::Stop, || live.feature.off());
    announce(host, STOPPED_EVENT, id);
    let settle = *features.running.settle.lock();
    let host = host.clone_host();
    let id = id.to_string();
    scope::verify_stopped(live.scope, settle.delay, move |scope, counts| {
        leaked(&*host, &id, scope, &counts, settle.enforce)
    });
}

/// A scope still owns something after its feature stopped. Debug builds warn; release builds
/// force-kill what can be killed, log it and count a strike (three switch the feature off for the
/// session, as failures do).
fn leaked(host: &dyn Host, id: &str, scope: &FeatureScope, counts: &Counts, enforce: bool) {
    let what = scope::describe(counts);
    if !enforce {
        log::warn!("feature {id}: {what} still alive after it stopped");
        return;
    }
    scope.force_kill();
    log::error!("feature {id}: {what} still alive after it stopped (force-killed what could be)");
    if let Some(features) = host.features() {
        if features.containment.strike(id) >= STRIKE_LIMIT {
            super::fail_with(&features, host, id, "leak", true);
        }
    }
}

/// A feature failed in Rust: its scope is released (no hooks, no `stop`) off the failing thread,
/// since the failure may be raised from inside a hook or a scope thread.
pub(super) fn stop_after_failure(features: &Features, host: &dyn Host, id: &str) {
    let Some(f) = feature_of(features, id) else {
        return;
    };
    let Some(owned) = host.features() else {
        log::error!(
            "feature {id}: host has no feature runtime; its scope cannot be released after the failure"
        );
        return;
    };
    if !std::ptr::eq(features, &*owned) {
        log::error!(
            "feature {id}: host features differ from the failing runtime; its scope cannot be released"
        );
        return;
    }
    let host = host.clone_host();
    let id = id.to_string();
    let spawned = std::thread::Builder::new()
        .name("feature-failed-stop".into())
        .spawn(crate::code_files::carry_test_policy(move || {
            let _ = reconcile(&owned, &*host, f, Trigger::Failure);
        }));
    if let Err(e) = spawned {
        log::warn!("feature {id}: could not release its scope after the failure: {e}");
    }
}

/// The manifests of every registered feature (what the nesting rule reads, `features::off_reason`).
pub(super) fn all_manifests(features: &Features) -> Vec<Manifest> {
    features
        .running
        .manifests
        .iter()
        .flatten()
        .cloned()
        .collect()
}

/// The parent of feature `id`, from its cached manifest.
pub(super) fn parent_of(features: &Features, id: &str) -> Option<String> {
    features.running.manifest(id)?.parent.clone()
}

fn feature_of(features: &Features, id: &str) -> Option<&'static dyn Feature> {
    let i = features
        .running
        .manifests
        .iter()
        .position(|m| m.as_ref().is_some_and(|m| m.id == id))?;
    Some(features.running.all[i])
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
/// callers always end in a state that matches the last reading.
pub(super) fn reconcile(
    features: &Features,
    host: &dyn Host,
    f: &'static dyn Feature,
    trigger: Trigger,
) -> Result<(), String> {
    let _toggle = features.running.toggle.lock();
    let result = reconcile_locked(features, host, f, trigger);
    // What is live changed: the skill bundle follows (a launch writes it once, after the last
    // feature started, `features::install_roots`)
    if trigger != Trigger::Launch && host.features().is_some() {
        super::refresh_skills_bundle_host(host, crate::managed_skills::Sweep::Keep);
    }
    result
}

/// [`reconcile`] under the toggle lock, then the same for each child of `f` (nested one level,
/// ADR 2026-12-02): a child is live only while its parent is.
fn reconcile_locked(
    features: &Features,
    host: &dyn Host,
    f: &'static dyn Feature,
    trigger: Trigger,
) -> Result<(), String> {
    let Some(manifest) = manifest_of(f) else {
        return Ok(());
    };
    let id = manifest.id.clone();
    let all = all_manifests(features);
    let runs = features.host_kind.runs_feature(&manifest, &all);
    let safe = features.containment.is_safe_mode();
    let switched = match trigger {
        Trigger::Launch => true,
        _ => super::switch_of(features, host, &manifest),
    };
    // the host kind gates a live switch too: a feature this host does not run is never started
    if !runs && switched && trigger == Trigger::Setting {
        features.host_kind.log_skipped(&manifest, &all);
    }
    let on = runs && switched;
    let started = features.running.is_started(&id);
    let mut failed = features.containment.is_failed(&id);
    let failed_before = failed;
    if trigger == Trigger::Setting && on && !safe && (failed || !started) {
        features.containment.forget(&id);
        failed = false;
    }
    // a parent that failed takes its children down; a parent that is only not started yet (launch
    // starts it first) does not
    let parent_failed = manifest
        .parent
        .as_deref()
        .is_some_and(|p| features.containment.is_failed(p));
    let want = on && !safe && !failed && !parent_failed;
    // children go before their parent stops, and after it starts
    let stopping = started && (!want || failed_before);
    let mut result = Ok(());
    if stopping {
        result = reconcile_children(features, host, &id, trigger);
        // a failed feature is not trusted to run code: no hooks, no `stop`
        stop_locked(features, host, &id, !failed_before);
    }
    if want && (!started || failed_before) {
        result = start_locked(features, host, f)
            .and_then(|()| reconcile_children(features, host, &id, trigger))
            .and(result);
    } else if !stopping {
        result = reconcile_children(features, host, &id, trigger);
    }
    result
}

/// [`reconcile_locked`] for each child of `id`. A launch plans the children itself
/// (`features::plan` held them by their switches) and its settings are not read again.
fn reconcile_children(
    features: &Features,
    host: &dyn Host,
    id: &str,
    trigger: Trigger,
) -> Result<(), String> {
    let children = if trigger == Trigger::Launch {
        Vec::new()
    } else {
        children_of(features, id)
    };
    let mut result = Ok(());
    for child in children {
        let outcome = reconcile_locked(features, host, child, Trigger::Parent);
        if result.is_ok() {
            result = outcome;
        }
    }
    result
}

/// The registered features nested under `id`.
fn children_of(features: &Features, id: &str) -> Vec<&'static dyn Feature> {
    features
        .running
        .all
        .iter()
        .copied()
        .zip(&features.running.manifests)
        .filter(|(_, m)| m.as_ref().is_some_and(|m| m.parent.as_deref() == Some(id)))
        .map(|(f, _)| f)
        .collect()
}

/// Starts each feature in `features` (the caller already chose them by their switch). Returns
/// the id and reason of those that failed, for the log and the tests.
pub(super) fn start_planned(
    features: &Features,
    host: &dyn Host,
    list: Vec<&'static dyn Feature>,
) -> Vec<(String, String)> {
    let mut failed = Vec::new();
    for f in list {
        if let Err(e) = reconcile(features, host, f, Trigger::Launch) {
            failed.push((id_of(f), e));
        }
    }
    failed
}

/// A global setting was written: when it is a feature's switch, start or stop that feature to
/// match (turning it on also forgets a failure and the strikes: "Turn back on").
pub fn settings_written(features: &Features, host: &dyn Host, key: &str) {
    let Some(id) = key
        .strip_prefix("features.")
        .and_then(|rest| rest.strip_suffix(".enabled"))
    else {
        return;
    };
    let Some(f) = feature_of(features, id) else {
        return;
    };
    if let Err(e) = reconcile(features, host, f, Trigger::Setting) {
        log::error!("feature {id} could not start: {e}");
    }
}

/// The one hook runner: `hook` for every started feature that has not failed, in order or
/// reversed. With a `limit` each hook runs through [`close::step`] and one that overruns is
/// left behind, logged and struck in containment.
fn run_hooks(
    host: &dyn Host,
    boundary: Boundary,
    reverse: bool,
    limit: Option<Limit>,
    hook: impl Fn(&dyn Host, &dyn Feature) + Send + Sync + 'static,
) {
    let Some(features) = host.features() else {
        return;
    };
    let mut list = features.running.features();
    if reverse {
        list.reverse();
    }
    let hook = Arc::new(hook);
    let host_arc = host.clone_host();
    for f in list {
        let id = id_of(f);
        if features.containment.is_failed(&id) {
            continue;
        }
        // the exit never starts a feature's exit hook while its own window hook is still going
        if matches!(boundary, Boundary::Exit) && features.containment.is_closing(&id) {
            log::warn!("close: {id} exit hook skipped, its window hook is still running");
            continue;
        }
        let tracked = matches!(boundary, Boundary::WorkspaceClose);
        if tracked {
            features.containment.close_hook_started(&id);
        }
        let run = {
            let features = Arc::clone(&features);
            let host = Arc::clone(&host_arc);
            let hook = Arc::clone(&hook);
            let id = id.clone();
            move || {
                let _ = guard_with(&features, &*host, &id, boundary, || hook(&*host, f));
                if tracked {
                    features.containment.close_hook_ended(&id);
                }
            }
        };
        let Some(limit) = limit else {
            run();
            continue;
        };
        let budget = limit.next();
        if budget.is_zero() {
            log::warn!(
                "close: {id} {} skipped, the close deadline passed",
                boundary.name()
            );
            if tracked {
                features.containment.close_hook_ended(&id);
            }
            continue;
        }
        let name = format!("{id} {}", boundary.name());
        if !close::step(&name, budget, run) && features.containment.strike(&id) >= STRIKE_LIMIT {
            super::fail_with(&features, host, &id, "close hook", true);
        }
    }
}

/// A window now has a workspace root.
pub fn workspace_open(host: &dyn Host, label: &str, root: &Path) {
    let (label, root) = (label.to_string(), root.to_path_buf());
    run_hooks(
        host,
        Boundary::WorkspaceOpen,
        false,
        None,
        move |host, f| f.on_workspace_open(host, &label, &root),
    );
}

/// A window left its workspace for another: ordered, inline, nothing cut.
pub fn workspace_close(host: &dyn Host, label: &str) {
    close_hooks(host, label, None);
}

/// A window was destroyed (on its teardown thread): the same hooks, each bounded.
pub fn workspace_close_bounded(host: &dyn Host, label: &str, limit: Limit) {
    close_hooks(host, label, Some(limit));
}

fn close_hooks(host: &dyn Host, label: &str, limit: Option<Limit>) {
    let label = label.to_string();
    run_hooks(
        host,
        Boundary::WorkspaceClose,
        true,
        limit,
        move |host, f| f.on_workspace_close(host, &label),
    );
}

/// The app is exiting under `until`: `on_exit` hooks in reverse, then every scope is released
/// without waiting (no process of a feature outlives the app).
pub fn exit_until(host: &dyn Host, until: std::time::Instant) {
    let Some(features) = host.features() else {
        return;
    };
    run_hooks(
        host,
        Boundary::Exit,
        true,
        Some(Limit::until(until)),
        move |host, f| f.on_exit(host),
    );
    let scopes: Vec<FeatureScope> = features
        .running
        .started
        .lock()
        .iter()
        .map(|l| l.scope.clone())
        .collect();
    close::step("feature scopes", close::step_limit(until), move || {
        for s in scopes.iter().rev() {
            s.shutdown(Duration::ZERO);
        }
    });
    features.containment.clean_exit();
}

fn id_of(f: &dyn Feature) -> String {
    f.manifest().map(|m| m.id).unwrap_or_default()
}
