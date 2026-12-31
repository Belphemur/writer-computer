//! The lifecycle guardrails of ADR 2026-11-20 "start and stop features live through an owning
//! scope, with leak guardrails": a generic cycle test over the registry, the handshake events
//! and the stop-time leak check. A new feature is covered the day it is added to `registry()`.
#![allow(deprecated)]

use super::ipc_tests::{test_context, with_main_window};
use super::lifecycle::{self, Settle};
use super::scope::{describe, Kind};
use super::tests::settings_with;
use super::*;
use crate::config::ConfigValue;
use crate::state::AppState;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tauri::test::{mock_builder, MockRuntime};
use tauri::Listener;

fn app_with(features: Vec<&'static dyn Feature>) -> tauri::App<MockRuntime> {
    app_keeping(features).0
}

/// `features` and the registered features they are nested under (ADR 2026-12-02): a child is live
/// only with its parent, so a test of one feature installs both.
pub(super) fn with_parents(features: Vec<&'static dyn Feature>) -> Vec<&'static dyn Feature> {
    let parents: Vec<String> = features
        .iter()
        .filter_map(|f| f.manifest().ok()?.parent)
        .collect();
    let mut all: Vec<&'static dyn Feature> = registry()
        .iter()
        .copied()
        .filter(|f| parents.contains(&id_of(*f)))
        .collect();
    all.extend(features);
    all
}

/// [`app_with`] and the settings directory, which a test that writes a switch must keep alive.
pub(super) fn app_keeping(
    features: Vec<&'static dyn Feature>,
) -> (tauri::App<MockRuntime>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    let state = AppState::new();
    *state.get_or_create("main").settings.write() = Some(settings_with(dir.path(), &[]));
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(state);
            install_features(app.handle(), features, &settings);
            Ok(())
        })
        .build(test_context())
        .expect("the app builds");
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    (app, dir)
}

/// The vault at `root` open in the window `main`, for a command that asks for its window's vault.
pub(super) fn open_vault(
    app: &tauri::App<MockRuntime>,
    root: &Path,
) -> std::sync::Arc<crate::state::WorkspaceState> {
    let state = app.state::<crate::state::AppState>().get_or_create("main");
    state.replace_workspace_root(root.canonicalize().unwrap());
    state
}

/// "Convert to Base": the command `cmd` of `feature`, called with `args` in a vault that has the note
/// `Notes/Plan.md`, makes `rel` as the window's own write, indexed and told to the window.
pub(super) fn convert_makes_an_own_file(
    feature: &'static dyn Feature,
    cmd: &str,
    args: serde_json::Value,
    rel: &str,
) {
    use tauri::test::get_ipc_response;
    let (app, _dir) = app_keeping(vec![feature]);
    let (vault, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::create_dir(vault.path().join("Notes")).unwrap();
    std::fs::write(vault.path().join("Notes/Plan.md"), "").unwrap();
    let state = open_vault(&app, vault.path());
    let index = crate::index::Index::open_for_cli(vault.path(), Some(data.path())).unwrap();
    crate::commands::index::use_test_index(app.handle(), "main", index);
    let told = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let sink = told.clone();
    app.listen_any("fs:directory-changed", move |e| {
        let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
        sink.lock().push(v["path"].as_str().unwrap().to_string());
    });
    let w = app.get_webview_window("main").unwrap();
    get_ipc_response(&w, super::ipc_tests::request(cmd, args)).unwrap();
    let made = vault.path().canonicalize().unwrap().join(rel);
    assert!(made.is_file(), "{rel}");
    assert!(crate::watcher::is_self_write(&state, &made));
    assert_eq!(*told.lock(), [made.parent().unwrap().to_str().unwrap()]);
    let (_, index) = crate::commands::index::window_index(app.handle(), w.as_ref()).unwrap();
    let row = index.read(|c| {
        let of = "SELECT count(*) FROM files WHERE path = ?1";
        Ok(c.query_row(of, [rel], |r| r.get::<_, i64>(0))?)
    });
    assert_eq!(row.unwrap(), 1, "indexed");
}

/// Writes feature `id`'s switch the way the Settings page does, then runs the lifecycle's reaction.
pub(super) fn write_switch(app: &AppHandle<MockRuntime>, id: &str, on: bool) {
    let key = format!("features.{id}.enabled");
    app.state::<AppState>()
        .get("main")
        .unwrap()
        .settings
        .write()
        .as_mut()
        .unwrap()
        .set_global(&key, ConfigValue::Bool(on))
        .unwrap();
    settings_written(app, &key);
}

pub(super) fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "timed out: {what}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn every_registered_feature_starts_and_stops_twice_and_leaves_nothing_alive() {
    // the icons and code-files flags are process-wide: stopping them must not race their own tests
    let _icons = crate::icons::TEST_SWITCH.lock();
    // stopping code-files publishes the notes-only policy: keep it off the process-wide one
    let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
    let mut all = registry().to_vec();
    all.extend(fixture::registry());
    all.push(&fixture::FixtureHostOnly);
    let manifests: Vec<Manifest> = all.iter().filter_map(|f| f.manifest().ok()).collect();
    for f in all {
        let id = id_of(f);
        // a registered feature this host does not run (hostOnly on desktop) never starts
        if !HostKind::Desktop.runs_feature(&f.manifest().unwrap(), &manifests) {
            continue;
        }
        let app = app_with(vec![f]);
        if !is_started(app.handle(), &id) {
            // a default-off registered feature starts once its switch is flipped on
            write_switch(app.handle(), &id, true);
            wait_for(&format!("{id} starts after its switch is flipped"), || {
                is_started(app.handle(), &id)
            });
        }
        for round in 1..=2 {
            assert!(is_started(app.handle(), &id), "{id} round {round}: started");
            let scope = scope_of(app.handle(), &id).unwrap();
            let weaks = scope.state_weaks();
            // a window with a workspace gets the hooks, like any started feature
            workspace_open(app.handle(), "main", Path::new("/vault"));
            workspace_close(app.handle(), "main");

            stop_feature(app.handle(), &id, true);
            assert!(
                !is_started(app.handle(), &id),
                "{id} round {round}: stopped"
            );
            wait_for(&format!("{id} round {round}: nothing alive"), || {
                scope.live_counts().is_empty()
            });
            let left = scope.live_counts();
            assert!(left.is_empty(), "{id} round {round}: {}", describe(&left));
            assert!(
                weaks.iter().all(|w| w.upgrade().is_none()),
                "{id} round {round}: a state handle is still alive"
            );
            assert!(scope.is_stopped());
            assert!(
                scope.spawn("late", |_| {}).is_err(),
                "{id}: refuses after the stop"
            );
            if round == 1 {
                start_feature(app.handle(), f).unwrap();
            }
        }
    }
}

#[test]
fn started_and_stopped_are_announced_and_the_status_lists_started_ids() {
    let app = app_with(fixture::registry());
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    for event in [lifecycle::STARTED_EVENT, lifecycle::STOPPED_EVENT] {
        let s = Arc::clone(&seen);
        app.listen(event, move |e| {
            s.lock().push(format!("{event} {}", e.payload()))
        });
    }
    assert_eq!(status(app.handle()).started, ["fixture-hello"]);
    stop_feature(app.handle(), "fixture-hello", true);
    assert!(status(app.handle()).started.is_empty());
    start_feature(app.handle(), fixture::registry()[0]).unwrap();
    assert_eq!(status(app.handle()).started, ["fixture-hello"]);
    let seen = seen.lock().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert!(seen[0].starts_with("features:stopped") && seen[1].starts_with("features:started"));
    assert!(seen[0].contains("fixture-hello"));
}

#[test]
fn a_feature_started_after_launch_gets_open_workspace_hooks_and_a_stopped_one_none() {
    static LOG: Mutex<Vec<String>> = Mutex::new(Vec::new());
    struct Hooked;
    impl Feature for Hooked {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"hooked","name":"Hooked"}"#
        }
        fn on_workspace_open(&self, _host: &dyn Host, label: &str, _root: &Path) {
            LOG.lock().push(format!("open({label})"));
        }
        fn on_workspace_close(&self, _host: &dyn Host, label: &str) {
            LOG.lock().push(format!("close({label})"));
        }
        fn stop(&self, _host: &dyn Host, _: &FeatureScope) {
            LOG.lock().push("stop".into());
        }
    }
    static HOOKED: Hooked = Hooked;
    let dir = tempfile::tempdir().unwrap();
    let off = settings_with(dir.path(), &[("features.hooked.enabled", false)]);
    let app = mock_builder()
        .manage(AppState::new())
        .build(test_context())
        .unwrap();
    install_features(app.handle(), vec![&HOOKED], &off);
    assert!(!is_started(app.handle(), "hooked"));
    let state = app.state::<AppState>().get_or_create("main");
    state.transition_to_workspace(std::path::PathBuf::from("/vault-for-hooks"));
    start_feature(app.handle(), &HOOKED).unwrap();
    assert_eq!(*LOG.lock(), ["open(main)"]);
    stop_feature(app.handle(), "hooked", true);
    assert_eq!(*LOG.lock(), ["open(main)", "close(main)", "stop"]);
    // nothing reaches a stopped feature
    workspace_open(app.handle(), "main", Path::new("/vault-for-hooks"));
    workspace_close(app.handle(), "main");
    exit(app.handle());
    assert_eq!(LOG.lock().len(), 3);
}

#[test]
fn a_leak_after_a_stop_is_checked_later_and_released_builds_force_kill_and_strike_it() {
    static ESCAPEE: AtomicUsize = AtomicUsize::new(0);
    struct Leaky;
    impl Feature for Leaky {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"leaky","name":"Leaky"}"#
        }
        fn start(&self, _host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
            // a manager that reports something alive however often it is stopped
            scope.adopt(Kind::Process, || ESCAPEE.load(Ordering::SeqCst));
            Ok(())
        }
    }
    static LEAKY: Leaky = Leaky;
    let app = app_with(vec![&LEAKY]);
    let fs = app.state::<Arc<Features>>();
    lifecycle::set_settle(
        &fs,
        Settle {
            delay: Duration::from_millis(20),
            enforce: true,
        },
    );
    ESCAPEE.store(1, Ordering::SeqCst);
    for strike in 1..=lifecycle::STRIKE_LIMIT {
        stop_feature(app.handle(), "leaky", true);
        wait_for("the stop check strikes", || {
            app.state::<Arc<Features>>()
                .containment
                .strikes
                .lock()
                .get("leaky")
                .copied()
                == Some(strike)
        });
        if strike < lifecycle::STRIKE_LIMIT {
            assert!(!app.state::<Arc<Features>>().containment.is_failed("leaky"));
            start_feature(app.handle(), &LEAKY).unwrap();
        }
    }
    wait_for(
        "three strikes switch the feature off for the session",
        || app.state::<Arc<Features>>().containment.is_failed("leaky"),
    );
    ESCAPEE.store(0, Ordering::SeqCst);
}

// ---------- one liveness, one reconcile (review fixes 1, 3, 4, 9) ----------

use super::host::fake_host::TestHost;
use super::points::{self, Point, Provider};

fn wait_stopped(app: &tauri::App<MockRuntime>, id: &str) {
    wait_for(&format!("{id} released"), || !is_started(app.handle(), id));
}

/// `is_live` is `is_started` and not failed and not safe mode, for every registered feature
/// through start, stop, failure and "Turn back on": nothing else decides.
#[test]
fn is_live_agrees_with_started_through_start_stop_and_failure_for_every_feature() {
    let _icons = crate::icons::TEST_SWITCH.lock();
    // stopping code-files publishes the notes-only policy: keep it off the process-wide one
    let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
    let mut all = registry().to_vec();
    all.extend(fixture::registry());
    all.push(&fixture::FixtureHostOnly);
    let manifests: Vec<Manifest> = all.iter().filter_map(|f| f.manifest().ok()).collect();
    for f in all {
        let id = id_of(f);
        if !HostKind::Desktop.runs_feature(&f.manifest().unwrap(), &manifests) {
            continue;
        }
        let (app, _dir) = app_keeping(with_parents(vec![f]));
        if !is_started(app.handle(), &id) {
            write_switch(app.handle(), &id, true);
            wait_for(&format!("{id} starts after its switch is flipped"), || {
                is_started(app.handle(), &id)
            });
        }
        let live = |app: &tauri::App<MockRuntime>| is_live(app.handle(), &id);
        assert!(is_started(app.handle(), &id) && live(&app), "{id}: started");
        stop_feature(app.handle(), &id, true);
        assert!(
            !is_started(app.handle(), &id) && !live(&app),
            "{id}: stopped"
        );
        start_feature(app.handle(), f).unwrap();
        assert!(live(&app), "{id}: started again");
        fail_for_test(app.handle(), &id);
        assert!(
            !live(&app),
            "{id}: failed is not live, even before its scope is released"
        );
        wait_stopped(&app, &id);
        assert!(!live(&app), "{id}: failed and released");
        write_switch(app.handle(), &id, true);
        assert!(
            is_started(app.handle(), &id) && live(&app),
            "{id}: turned back on"
        );
    }
}

static SAID: Point<&'static str> = Point::new("pt-owner.said", "pt-owner");
static HEARD: Mutex<Vec<String>> = Mutex::new(Vec::new());

struct Owner;
impl Feature for Owner {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"pt-owner","name":"Owner"}"#
    }
}
struct Listener1;
impl Feature for Listener1 {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"pt-listener","name":"Listener"}"#
    }
    fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        points::extend(host, &SAID, "pt-listener", |s| {
            HEARD.lock().push((*s).to_string())
        });
        Ok(())
    }
}

/// An owner that is being turned off (or has failed) still announces the end of what it was
/// doing, and the contributor hears it: only the contributor's own liveness gates a handler.
#[test]
fn a_contributor_hears_its_owner_after_the_owner_is_switched_off_but_not_once_it_failed() {
    let (app, _dir) = app_keeping(vec![&Owner, &Listener1]);
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    points.emit(&SAID, &"turn-started");
    write_switch(app.handle(), "pt-owner", false);
    assert!(!is_started(app.handle(), "pt-owner"));
    points.emit(&SAID, &"turn-finished");
    assert_eq!(*HEARD.lock(), ["turn-started", "turn-finished"]);
    // the contributor's own failure silences it at once
    fail_for_test(app.handle(), "pt-listener");
    points.emit(&SAID, &"late");
    assert_eq!(HEARD.lock().len(), 2);
    // and a stopped contributor is retracted
    wait_stopped(&app, "pt-listener");
    assert!(!points.extended_by(SAID.id, "pt-listener"));
}

static ANSWER: Provider<(), &'static str> = Provider::new("pt-owner.answer", "pt-owner");

struct Answerer1;
impl Feature for Answerer1 {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"pt-answerer","name":"Answerer"}"#
    }
    fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        points::provide(host, &ANSWER, "pt-answerer", |_| Some("answered"));
        Ok(())
    }
}

struct Panicker;
impl Feature for Panicker {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"aa-panicker","name":"Panicker"}"#
    }
    fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        points::provide(host, &ANSWER, "aa-panicker", |_| panic!("no answer today"));
        Ok(())
    }
}

/// A provider's answer comes only from a live contributor: one that panicked fails and counts as
/// no answer (the next is asked), a failed or stopped one is skipped and retracted.
#[test]
fn a_provider_skips_a_panicking_or_failed_contributor_and_retracts_a_stopped_one() {
    let (app, _dir) = app_keeping(vec![&Owner, &Panicker, &Answerer1]);
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    // `aa-panicker` is asked first (id order): it fails, the next contributor answers
    assert_eq!(points.ask(&ANSWER, &()), Some("answered"));
    assert!(!is_live(app.handle(), "aa-panicker"));
    wait_stopped(&app, "aa-panicker");
    // the release retracts right after the stop is observable: allow it a moment under load
    let deadline = Instant::now() + Duration::from_secs(5);
    while points.extended_by(ANSWER.id, "aa-panicker") && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(!points.extended_by(ANSWER.id, "aa-panicker"));
    // a failed contributor is silent at once, then retracted
    fail_for_test(app.handle(), "pt-answerer");
    assert_eq!(points.ask(&ANSWER, &()), None);
    wait_stopped(&app, "pt-answerer");
    let deadline = Instant::now() + Duration::from_secs(5);
    while points.contributors(ANSWER.id) > 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(points.contributors(ANSWER.id), 0);
    // the owner is not consulted: it may be off and still ask
    write_switch(app.handle(), "pt-owner", false);
    assert_eq!(points.ask(&ANSWER, &()), None);
}

struct Slow;
impl Feature for Slow {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"slow","name":"Slow"}"#
    }
    fn start(&self, _host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
        std::thread::sleep(Duration::from_millis(15));
        Ok(())
    }
}

/// Two writes of one switch around a slow `start`: the state read under the toggle lock always
/// ends as the last switch says (the switch was once read outside it, so a stop could land
/// before the start it was meant to undo).
#[test]
fn two_writers_of_a_switch_around_a_slow_start_end_in_the_state_it_says() {
    let (app, _dir) = app_keeping(vec![&Slow]);
    for round in 0..20 {
        write_switch(app.handle(), "slow", false);
        assert!(!is_started(app.handle(), "slow"));
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            for on in [true, false] {
                let (handle, barrier) = (app.handle().clone(), &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    write_switch(&handle, "slow", on);
                });
            }
        });
        let switch = app
            .state::<AppState>()
            .get("main")
            .unwrap()
            .settings
            .read()
            .as_ref()
            .unwrap()
            .get_global_or_default("features.slow.enabled")
            .and_then(|v| v.as_bool())
            .unwrap();
        assert_eq!(is_started(app.handle(), "slow"), switch, "round {round}");
    }
}

static FLAKY_STARTS: AtomicUsize = AtomicUsize::new(0);
struct Flaky;
impl Feature for Flaky {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"flaky","name":"Flaky"}"#
    }
    /// The first start has a thread that panics while `start` is still running.
    fn start(&self, _host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        if FLAKY_STARTS.fetch_add(1, Ordering::SeqCst) == 0 {
            scope
                .spawn("boom", |_| panic!("a thread fails during start"))
                .map_err(|e| e.to_string())?;
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(())
    }
}

/// A scope thread that fails the feature before `start` returned: the feature is not left
/// started and announced while failed, and "Turn back on" starts it.
#[test]
fn a_failure_while_start_runs_leaves_the_feature_stopped_and_turn_back_on_starts_it() {
    let (app, _dir) = app_keeping(vec![&Flaky]);
    let fs = app.state::<Arc<Features>>();
    let c = &fs.containment;
    assert!(!is_started(app.handle(), "flaky"), "not started");
    assert!(c.is_failed("flaky"));
    assert!(!is_live(app.handle(), "flaky"));
    assert_eq!(scope_of(app.handle(), "flaky").map(|_| ()), None);
    write_switch(app.handle(), "flaky", true);
    assert!(is_started(app.handle(), "flaky") && is_live(app.handle(), "flaky"));
    assert!(!c.is_failed("flaky"));
    assert_eq!(FLAKY_STARTS.load(Ordering::SeqCst), 2);
}

// ---- Writer's skill bundle (ADR 2026-12-01) ----

/// The skills in the bundle under `data`.
fn bundled(data: &Path) -> Vec<String> {
    crate::managed_skills::read_bundle_stamp(data)
        .expect("a bundle is written")
        .skills
}

#[test]
fn the_skill_bundle_follows_what_is_live_and_a_switch_rewrites_it() {
    use crate::managed_skills::{Sweep, SKILLS};
    let (app, _settings) = app_keeping(with_parents(vec![&python::Python]));
    let data = tempfile::tempdir().unwrap();
    // an app that never names the folder (every other test) writes nothing
    refresh_skills_bundle(app.handle(), Sweep::Startup);
    assert!(crate::managed_skills::read_bundle_stamp(data.path()).is_none());
    app.manage(SkillsBundleHome(data.path().to_path_buf()));
    refresh_skills_bundle(app.handle(), Sweep::Startup);
    let core: Vec<&str> = SKILLS.iter().map(|s| s.name).collect();
    let with = bundled(data.path());
    assert!(core.iter().all(|c| with.iter().any(|w| w == c)));
    assert!(with.iter().any(|w| w == "writer-python"), "{with:?}");
    // the features that are not installed hold their skills out
    assert!(!with.iter().any(|w| w == "writer-bases"), "{with:?}");
    // switched off: the lifecycle stops the feature and the bundle drops its skill
    write_switch(app.handle(), "python", false);
    let off = bundled(data.path());
    assert!(!off.iter().any(|w| w == "writer-python"), "{off:?}");
    assert!(core.iter().all(|c| off.iter().any(|w| w == c)));
    // and back on
    write_switch(app.handle(), "python", true);
    assert!(bundled(data.path()).iter().any(|w| w == "writer-python"));
    // ADR 2026-12-02: with the agent off Python is not live, its own switch still on, and the
    // bundle holds its skill out; the agent back on brings it back
    write_switch(app.handle(), "agent", false);
    assert!(!is_live(app.handle(), "python"));
    let parent_off = bundled(data.path());
    assert!(
        !parent_off.iter().any(|w| w == "writer-python"),
        "{parent_off:?}"
    );
    write_switch(app.handle(), "agent", true);
    assert!(is_live(app.handle(), "python"));
    assert!(bundled(data.path()).iter().any(|w| w == "writer-python"));
}

/// ADR 2026-12-01, contract: every backend a chat can run on is handed the bundle by its adapter.
/// The backends are the core's Claude and every feature that extends `agent.backends` (answering
/// for its own id), so a backend added tomorrow is covered the day it is registered. Asking is
/// all it takes: `SkillsAdapter` is a supertrait of the `RoleAdapter` every `Backend::new` takes,
/// so a backend without it does not compile (`agent/skills_wiring.rs`).
#[test]
fn every_registered_backend_hands_over_the_bundle() {
    use crate::agent::api::BACKENDS;
    use crate::agent::skills_wiring::launch_text;
    use crate::managed_skills::Bundle;
    let bundle = Bundle::at("/synthetic/agent-skills/writer", &[]);
    let user =
        crate::managed_skills::UserSkills::at("/synthetic/agent-skills/user-0123456789ab", &[]);
    let mut backends = vec![crate::agent::backend::claude_shared()];
    for f in registry().iter().copied() {
        let m = f.manifest().unwrap();
        if m.extends.iter().any(|p| p == BACKENDS.id) {
            let app = app_with(vec![f]);
            let backend = app
                .state::<Arc<Features>>()
                .points
                .ask(&BACKENDS, &m.id)
                .unwrap_or_else(|| {
                    panic!("{} extends {} and answers for its id", m.id, BACKENDS.id)
                });
            backends.push(backend);
        }
    }
    assert!(
        backends.len() >= 2,
        "claude and at least one feature backend"
    );
    for b in backends {
        let launch = launch_text(&b.skills().launch_bundle(&bundle));
        assert!(
            launch.contains("/synthetic/agent-skills/writer"),
            "{}: its launch carries the bundle: {launch}",
            b.id
        );
        assert!(
            b.skills().skill_name("writer-cli").ends_with("writer-cli"),
            "{}",
            b.id
        );
        // ADR 2026-12-02: and the chat's user skills, beside the bundle, never instead of it
        let launch = launch_text(&b.skills().launch_user_skills(&user));
        assert!(
            launch.contains("/synthetic/agent-skills/user-0123456789ab")
                && !launch.contains("/synthetic/agent-skills/writer"),
            "{}: its launch carries the user skills: {launch}",
            b.id
        );
        assert!(
            b.skills()
                .user_skill_name("jira-sprint")
                .ends_with("jira-sprint"),
            "{}",
            b.id
        );
    }
}

/// The host-neutral runtime: a feature with plain hooks starts and stops on a Tauri-free
/// `TestHost` through the same `Features` state the desktop manages.
#[test]
fn a_host_neutral_feature_starts_stops_and_hooks_on_a_test_host() {
    static OPENED: Mutex<Vec<String>> = Mutex::new(Vec::new());
    struct Ping;
    impl Feature for Ping {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"ping","name":"Ping"}"#
        }
        fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            host.emit("ping:started", serde_json::json!({ "id": "ping" }));
            Ok(())
        }
        fn on_workspace_open(&self, _host: &dyn Host, label: &str, _root: &Path) {
            OPENED.lock().push(label.to_string());
        }
        fn stop(&self, host: &dyn Host, _: &FeatureScope) {
            host.emit("ping:stopped", serde_json::json!({}));
        }
    }
    static PING: Ping = Ping;
    let features = Arc::new(Features::new(Boot::none(), vec![&PING], HostKind::Desktop));
    let host = TestHost::new(Arc::clone(&features));
    host.set_window("serve", PathBuf::from("/vault"));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    install_roots(&host, &features, &settings);
    assert!(is_live_host(&host, "ping"));
    assert_eq!(*OPENED.lock(), ["serve"]);
    assert!(host
        .emitted()
        .iter()
        .any(|(_, event, _)| event == "ping:started"));
    lifecycle::stop_feature(&features, &host, "ping", true);
    assert!(!is_live_host(&host, "ping"));
    assert!(host
        .emitted()
        .iter()
        .any(|(_, event, _)| event == "ping:stopped"));
}

/// The staged Tauri bridge fails closed on a host without a Tauri app: a `host: true` feature
/// whose `start` needs Tauri returns an explicit error and is contained (not started, not live),
/// and its bridged hooks log one warning and do nothing.
#[test]
fn a_bridged_feature_start_fails_closed_on_a_test_host() {
    struct Bridged;
    impl Feature for Bridged {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"bridged","name":"Bridged","host":true,"spawnsAgentChildren":false}"#
        }
        fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            crate::features::with_tauri_app!(start, host, "bridged", _app => Ok(()))
        }
        fn on_exit(&self, host: &dyn Host) {
            crate::features::with_tauri_app!("on_exit", host, "bridged", _app => ())
        }
    }
    static BRIDGED: Bridged = Bridged;
    let features = Arc::new(Features::new(Boot::none(), vec![&BRIDGED], HostKind::Host));
    let host = TestHost::new(Arc::clone(&features));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    install_roots(&host, &features, &settings);
    assert!(!lifecycle::is_started(&features, "bridged"));
    assert!(!is_live_host(&host, "bridged"));
    assert!(features.containment.is_failed("bridged"));
    let err = lifecycle::start_feature(&features, &host, &BRIDGED).unwrap_err();
    assert!(err.contains("needs a Tauri host"), "{err}");
    BRIDGED.on_exit(&host);
}

/// The feature switches are global settings, read without any window: a headless host has no
/// `main` window, and a `TestHost` with no window still honours a global switch.
#[test]
fn a_global_switch_is_read_without_a_window_on_a_test_host() {
    struct Switched;
    impl Feature for Switched {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"switched","name":"Switched"}"#
        }
    }
    static SWITCHED: Switched = Switched;
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&SWITCHED],
        HostKind::Desktop,
    ));
    let host = TestHost::new(Arc::clone(&features));
    let m = SWITCHED.manifest().unwrap();
    assert!(super::switch_of(&features, &host, &m));
    host.set_global("features.switched.enabled", ConfigValue::Bool(false));
    assert!(!super::switch_of(&features, &host, &m));
}

/// The switch-default rule is one helper: an absent switch uses `enabledByDefault` identically
/// through `is_enabled` (settings layer) and `own_switch` (live host).
#[test]
fn an_absent_switch_uses_the_manifest_default_through_both_paths() {
    struct On;
    impl Feature for On {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"switch-on","name":"On"}"#
        }
    }
    struct Off;
    impl Feature for Off {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"switch-off","name":"Off","enabledByDefault":false}"#
        }
    }
    static ON: On = On;
    static OFF: Off = Off;
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&ON, &OFF],
        HostKind::Desktop,
    ));
    let host = TestHost::new(Arc::clone(&features));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    for (f, expected) in [(&ON as &'static dyn Feature, true), (&OFF, false)] {
        let m = f.manifest().unwrap();
        assert_eq!(super::is_enabled(&settings, &m), expected, "{}", m.id);
        assert_eq!(super::own_switch(&host, &m), expected, "{}", m.id);
    }
    // the CLI reads the same rule from the global config file: absent uses the default, a written
    // false turns the feature off, a written true turns it on
    let cli_dir = tempfile::tempdir().unwrap();
    let git_off = || super::cli_off(Some(cli_dir.path()), "git", HostKind::Desktop);
    assert_eq!(git_off(), None, "absent uses default on");
    let mut config = Settings::new(cli_dir.path().to_path_buf()).unwrap();
    config
        .set_global("features.git.enabled", ConfigValue::Bool(false))
        .unwrap();
    assert_eq!(git_off(), Some(super::Off::Itself), "written false is off");
    config
        .set_global("features.git.enabled", ConfigValue::Bool(true))
        .unwrap();
    assert_eq!(git_off(), None, "written true is on");
}

/// `TestHost` follows the same settings layer contract as `TauriHost`: schema defaults through
/// `setting` and `global_setting`, a global write visible through both, a window value through
/// `setting` only.
#[test]
fn a_test_host_reads_defaults_and_globals_like_the_settings_layer() {
    let features = Arc::new(Features::new(Boot::none(), vec![], HostKind::Desktop));
    let host = TestHost::new(Arc::clone(&features));
    // a window that is not open answers None, like `TauriHost::setting`
    assert_eq!(host.setting("main", "agent.pane-width"), None);
    host.set_window("main", PathBuf::from("/vault"));
    let dir = tempfile::tempdir().unwrap();
    let settings = Settings::new(dir.path().to_path_buf()).unwrap();
    for key in [
        "agent.pane-width",
        "editor.font-size",
        "features.agent.enabled",
    ] {
        assert_eq!(
            host.setting("main", key),
            settings.get(key).cloned(),
            "{key} setting"
        );
        assert_eq!(
            host.global_setting(key),
            settings.get_global_or_default(key).cloned(),
            "{key} global"
        );
    }
    host.set_global("agent.pane-width", ConfigValue::Number(420.0));
    assert_eq!(
        host.global_setting("agent.pane-width"),
        Some(ConfigValue::Number(420.0))
    );
    assert_eq!(
        host.setting("main", "agent.pane-width"),
        Some(ConfigValue::Number(420.0))
    );
    host.set_setting("main", "editor.font-size", ConfigValue::Number(22.0));
    assert_eq!(
        host.setting("main", "editor.font-size"),
        Some(ConfigValue::Number(22.0))
    );
    assert_eq!(
        host.global_setting("editor.font-size"),
        settings.get_global_or_default("editor.font-size").cloned()
    );
}

/// The typed readers over the desktop's host, on a window's real settings layer: trimmed text, a
/// list and a number, nothing for a blank or wrongly typed value, and nothing (no default either)
/// for a window that is not open. (`serve::setting_tests` has the headless host's.)
#[test]
fn the_desktop_reads_typed_settings_of_an_open_window() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    let app = tauri::test::mock_app();
    app.manage(AppState::default());
    let window = app.state::<AppState>().get_or_create("main");
    *window.settings.write() = Some(settings);
    let host = TauriHost::for_workspace(app.handle());
    let write = |key: &str, value: ConfigValue| {
        let mut settings = window.settings.write();
        settings.as_mut().unwrap().set_global(key, value).unwrap();
    };
    let (text, list, number) = (
        "agent.binary-path",
        "agent.allowed-tools",
        "agent.max-concurrent-chats",
    );
    assert_eq!(host_text(&host, "main", text), None, "blank by default");
    assert!(!host_list(&host, "main", list).is_empty());
    assert_eq!(host_number(&host, "main", number), Some(4.0));
    write(text, ConfigValue::String(" /opt/x ".into()));
    write(list, ConfigValue::List(vec!["Read".into()]));
    write(number, ConfigValue::Number(7.0));
    assert_eq!(host_text(&host, "main", text).as_deref(), Some("/opt/x"));
    assert_eq!(host_list(&host, "main", list), ["Read"]);
    assert_eq!(host_number(&host, "main", number), Some(7.0));
    // each of the wrong type
    assert_eq!(host_text(&host, "main", list), None);
    assert!(host_list(&host, "main", number).is_empty());
    assert_eq!(host_number(&host, "main", text), None);
    // a window that is not open
    assert_eq!(host_text(&host, "other", text), None);
    assert!(host_list(&host, "other", list).is_empty());
    assert_eq!(host_number(&host, "other", number), None);
    assert!(app.state::<AppState>().get("other").is_none());
}

/// The host kind gates the live start path too, not only the launch plan: a global switch
/// written at runtime never starts a feature this host does not run, and never fails it.
#[test]
fn a_runtime_switch_never_starts_a_feature_the_host_kind_excludes() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    // desktop: hostOnly stays off even when its switch is written on
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHostOnly],
        HostKind::Desktop,
    ));
    let host = TestHost::new(Arc::clone(&features));
    install_roots(&host, &features, &settings);
    assert!(!lifecycle::is_started(&features, "fixture-host-only"));
    host.set_global(
        "features.fixture-host-only.enabled",
        ConfigValue::Bool(true),
    );
    lifecycle::settings_written(&features, &host, "features.fixture-host-only.enabled");
    assert!(!lifecycle::is_started(&features, "fixture-host-only"));
    assert!(!features.containment.is_failed("fixture-host-only"));
    // host: a feature without `host` stays off even when its switch is written on
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHello],
        HostKind::Host,
    ));
    let host = TestHost::new(Arc::clone(&features));
    install_roots(&host, &features, &settings);
    assert!(!lifecycle::is_started(&features, "fixture-hello"));
    host.set_global("features.fixture-hello.enabled", ConfigValue::Bool(true));
    lifecycle::settings_written(&features, &host, "features.fixture-hello.enabled");
    assert!(!lifecycle::is_started(&features, "fixture-hello"));
    assert!(!features.containment.is_failed("fixture-hello"));
}

/// The host kind gates the explicit start path too, not only `plan` and `reconcile_locked`: a
/// feature this host does not run cannot be started by a test or harness through `start_feature`.
#[test]
fn start_feature_respects_the_host_kind_gate() {
    let desktop = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHostOnly],
        HostKind::Desktop,
    ));
    lifecycle::set_settle(
        &desktop,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let host = TestHost::new(Arc::clone(&desktop));
    let err = lifecycle::start_feature(&desktop, &host, &fixture::FixtureHostOnly).unwrap_err();
    assert!(err.contains("cannot run on this host"), "{err}");
    assert!(!lifecycle::is_started(&desktop, "fixture-host-only"));

    let host_only = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHello],
        HostKind::Host,
    ));
    lifecycle::set_settle(
        &host_only,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let host = TestHost::new(Arc::clone(&host_only));
    let err = lifecycle::start_feature(&host_only, &host, &fixture::FixtureHello).unwrap_err();
    assert!(err.contains("cannot run on this host"), "{err}");
    assert!(!lifecycle::is_started(&host_only, "fixture-hello"));

    let feasible = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHostOnly],
        HostKind::Host,
    ));
    lifecycle::set_settle(
        &feasible,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let host = TestHost::new(Arc::clone(&feasible));
    lifecycle::start_feature(&feasible, &host, &fixture::FixtureHostOnly).unwrap();
    assert!(lifecycle::is_started(&feasible, "fixture-host-only"));
    lifecycle::stop_feature(&feasible, &host, "fixture-host-only", true);
}

/// A host-kind cycle on a Tauri-free `TestHost`: a `hostOnly` feature the Host runs starts, stops
/// twice, and leaves nothing alive, like the desktop cycle test for the desktop's features.
#[test]
fn the_host_cycle_test_starts_and_stops_a_host_only_feature_twice() {
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&fixture::FixtureHostOnly],
        HostKind::Host,
    ));
    lifecycle::set_settle(
        &features,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let host = TestHost::new(Arc::clone(&features));
    host.set_window("serve", PathBuf::from("/vault"));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    install_roots(&host, &features, &settings);
    assert!(is_live_host(&host, "fixture-host-only"));
    for round in 1..=2 {
        assert!(lifecycle::is_started(&features, "fixture-host-only"));
        let scope = lifecycle::scope_of(&features, "fixture-host-only").unwrap();
        let weaks = scope.state_weaks();
        lifecycle::stop_feature(&features, &host, "fixture-host-only", true);
        assert!(!lifecycle::is_started(&features, "fixture-host-only"));
        wait_for(&format!("round {round}: nothing alive"), || {
            scope.live_counts().is_empty()
        });
        let left = scope.live_counts();
        assert!(left.is_empty(), "round {round}: {}", describe(&left));
        assert!(
            weaks.iter().all(|w| w.upgrade().is_none()),
            "round {round}: a state handle is still alive"
        );
        assert!(scope.is_stopped());
        assert!(
            scope.spawn("late", |_| {}).is_err(),
            "refuses after the stop"
        );
        if round == 1 {
            lifecycle::start_feature(&features, &host, &fixture::FixtureHostOnly).unwrap();
        }
    }
}

/// The shipped `host: true` feature `python` starts on a Tauri-free host: its `start` needs only
/// `Host::app_data_dir` and `FeatureScope::spawner()`, never a Tauri handle.
#[test]
fn a_host_marked_feature_starts_on_a_test_host_without_tauri() {
    assert!(python::Python.manifest().unwrap().host);
    let features = Arc::new(Features::new(Boot::none(), vec![], HostKind::Host));
    let data = tempfile::tempdir().unwrap();
    let stale = data.path().join("python").join("runs").join("earlier-boot");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("marker"), "stale").unwrap();
    let host = TestHost::new(Arc::clone(&features)).with_data_dir(data.path().to_path_buf());
    let scope = FeatureScope::new("python", None);
    python::Python.start(&host, &scope).unwrap();
    wait_for("the spawned sweep removes the stale run", || {
        !stale.exists()
    });
    let left = scope.shutdown(super::scope::JOIN_WAIT);
    assert!(left.is_empty(), "{}", describe(&left));
}

/// The gateway talks to the agent's chats, so it starts after `agent` and is torn down before it:
/// its stop, and its part of [`close_host_chat`], still see the chat as it stands.
#[test]
fn the_gateway_is_registered_after_the_agent_whose_chats_it_talks_to() {
    let at = |id: &str| registry().iter().position(|f| id_of(*f) == id).unwrap();
    assert!(at("agent") < at("gateway"));
}

/// The host invariant (spec 2.2): after `install_roots(Host)`, every started feature is live,
/// every planned feature is started-and-live or failed, and a `host: true` child of a non-host
/// parent is skipped with one info line naming both ids.
#[test]
fn the_host_plan_never_starts_a_feature_that_cannot_be_live_there() {
    // `install_roots` leaves every unstarted registered feature in its `off` state: keep the
    // process-wide code-files policy and icons switch off the other tests' path.
    let _icons = crate::icons::TEST_SWITCH.lock();
    let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    let shipped = Arc::new(Features::new(
        Boot::none(),
        registry().to_vec(),
        HostKind::Host,
    ));
    let host = TestHost::new(Arc::clone(&shipped)).with_data_dir(dir.path().to_path_buf());
    let shipped_planned: Vec<String> = plan(registry(), &settings, HostKind::Host)
        .into_iter()
        .map(id_of)
        .collect();
    assert_eq!(shipped_planned, SHIPPED_HOST_PLAN);
    install_roots(&host, &shipped, &settings);
    assert_eq!(lifecycle::started_ids(&shipped), SHIPPED_HOST_PLAN);
    for id in SHIPPED_HOST_PLAN {
        assert!(is_live_host(&host, id), "{id}");
    }

    // a fixture host child of a non-host parent is skipped; a plain host feature starts and is
    // live; every started feature is live and every planned one is live or failed
    let list: Vec<&'static dyn Feature> = vec![
        &fixture::FixtureHello,
        &fixture::FixtureHostOnly,
        &fixture::FixtureHostChild,
    ];
    let features = Arc::new(Features::new(Boot::none(), list.clone(), HostKind::Host));
    let host = TestHost::new(Arc::clone(&features));
    let logged = super::containment_tests::captured_log(|| {
        install_roots(&host, &features, &settings);
    });
    let planned: Vec<String> = plan(&list, &settings, HostKind::Host)
        .into_iter()
        .map(id_of)
        .collect();
    assert_eq!(planned, ["fixture-host-only"]);
    assert_eq!(lifecycle::started_ids(&features), ["fixture-host-only"]);
    assert!(is_live_host(&host, "fixture-host-only"));
    assert!(!lifecycle::is_started(&features, "fixture-host-child"));
    for f in plan(&list, &settings, HostKind::Host) {
        let id = id_of(f);
        assert!(
            is_live_host(&host, &id) || features.containment.is_failed(&id),
            "{id}: planned but neither live nor failed"
        );
    }
    for id in lifecycle::started_ids(&features) {
        assert!(is_live_host(&host, &id), "{id}: started but not live");
    }
    assert!(
        logged.iter().any(
            |l| l.contains("feature fixture-host-child skipped on the host")
                && l.contains("fixture-hello")
        ),
        "the skip is logged with child and parent ids: {logged:?}"
    );
}

/// §5.3/§5.4: the host spawn identity is attached only to features whose children are agent CLIs
/// or sandboxes (`agent`, `opencode`, `skills`, `python`), never to host-owned `git`.
#[test]
fn host_spawn_identity_is_attached_only_to_agent_child_features() {
    struct IdProbe {
        manifest: &'static str,
        seen: Arc<Mutex<Option<bool>>>,
    }
    impl Feature for IdProbe {
        fn manifest_source(&self) -> &'static str {
            self.manifest
        }
        fn start(&self, _host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
            *self.seen.lock() = Some(scope.spawner().identity().is_some());
            Ok(())
        }
    }
    let mut probes = Vec::new();
    for id in ["git", "agent", "opencode", "skills", "python"] {
        let spawns = matches!(id, "agent" | "opencode" | "skills" | "python");
        let manifest: &'static str = Box::leak(
            format!(
                r#"{{"id":"{id}","name":"{id}","host":true,"enabledByDefault":true,"spawnsAgentChildren":{spawns}}}"#
            )
            .into_boxed_str(),
        );
        let seen = Arc::new(Mutex::new(None));
        let feature: &'static dyn Feature = Box::leak(Box::new(IdProbe {
            manifest,
            seen: Arc::clone(&seen),
        }));
        probes.push((id, feature, seen));
    }
    let list: Vec<&'static dyn Feature> = probes.iter().map(|(_, f, _)| *f).collect();
    let features = Arc::new(Features::new(Boot::none(), list, HostKind::Host));
    let host = TestHost::new(Arc::clone(&features)).with_spawn_identity(
        crate::spawn_identity::tests_support::identity_for_current_user(Path::new("/data/writer")),
    );
    for (id, feature, seen) in &probes {
        lifecycle::start_feature(&features, &host, *feature).unwrap();
        let expected = matches!(*id, "agent" | "opencode" | "skills" | "python");
        assert_eq!((*seen.lock()).expect("started"), expected, "{id}");
    }
    let mut declared: Vec<String> = crate::features::registry()
        .iter()
        .filter(|f| lifecycle::spawns_agent_children(**f))
        .map(|f| f.manifest().unwrap().id)
        .collect();
    declared.sort();
    assert_eq!(
        declared,
        ["agent", "gateway", "opencode", "python", "skills"]
    );
}

/// Points driven on a Tauri-free `TestHost`: a feature extends a point and another provides an
/// answer; `emit`/`ask` reach them while they are live and stop once the feature stops.
#[test]
fn points_extend_provide_and_retract_run_on_a_test_host() {
    static POINT: Point<&'static str> = Point::new("host-owner.said", "host-owner");
    static PROVIDER: Provider<(), &'static str> = Provider::new("host-owner.answer", "host-owner");
    static HEARD: Mutex<Vec<String>> = Mutex::new(Vec::new());
    struct Extender;
    impl Feature for Extender {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"host-extender","name":"Extender"}"#
        }
        fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            points::extend(host, &POINT, "host-extender", |s| {
                HEARD.lock().push((*s).to_string())
            });
            Ok(())
        }
    }
    struct Answerer;
    impl Feature for Answerer {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"host-answerer","name":"Answerer"}"#
        }
        fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            points::provide(host, &PROVIDER, "host-answerer", |_| Some("answered"));
            Ok(())
        }
    }
    static EXTENDER: Extender = Extender;
    static ANSWERER: Answerer = Answerer;
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&EXTENDER, &ANSWERER],
        HostKind::Desktop,
    ));
    let host = TestHost::new(Arc::clone(&features));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    install_roots(&host, &features, &settings);
    let points = host.points().unwrap();
    points.emit(&POINT, &"hi");
    assert_eq!(*HEARD.lock(), ["hi"]);
    assert_eq!(points.ask(&PROVIDER, &()), Some("answered"));
    lifecycle::stop_feature(&features, &host, "host-extender", true);
    assert!(!points.extended_by(POINT.id, "host-extender"));
    points.emit(&POINT, &"late");
    assert_eq!(*HEARD.lock(), ["hi"]);
    lifecycle::stop_feature(&features, &host, "host-answerer", true);
    assert_eq!(points.ask(&PROVIDER, &()), None);
}

/// A feature that fails on a `TestHost` always runs the failure cleanup (its scope released and
/// its point contributions retracted), through the passed runtime.
#[test]
fn a_failing_feature_on_a_test_host_runs_its_cleanup() {
    static POINT: Point<()> = Point::new("fail-owner.said", "fail-owner");
    struct Failing;
    impl Feature for Failing {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"failing","name":"Failing"}"#
        }
        fn start(&self, host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            points::extend(host, &POINT, "failing", |_| {});
            Ok(())
        }
    }
    static FAILING: Failing = Failing;
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&FAILING],
        HostKind::Desktop,
    ));
    let host = TestHost::new(Arc::clone(&features));
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[]);
    install_roots(&host, &features, &settings);
    assert!(is_live_host(&host, "failing"));
    assert!(features.points.extended_by(POINT.id, "failing"));
    super::fail_with(&features, &host, "failing", "test", false);
    // (released first, retracted after it, on the failure's own thread)
    wait_for("the failed feature is released and retracted", || {
        !lifecycle::is_started(&features, "failing")
            && !features.points.extended_by(POINT.id, "failing")
    });
}

/// A host whose `Host::features()` reports `None` or a different runtime never has the failing
/// runtime's feature reconciled (started a second time) on that foreign runtime.
#[test]
fn a_host_reporting_another_runtime_never_restarts_the_failing_feature() {
    static STARTS: AtomicUsize = AtomicUsize::new(0);
    struct FailingStart;
    impl Feature for FailingStart {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"failing-start","name":"Failing start"}"#
        }
        fn start(&self, _host: &dyn Host, _scope: &FeatureScope) -> Result<(), String> {
            STARTS.fetch_add(1, Ordering::SeqCst);
            Err("forced start error".into())
        }
    }
    static FAILING_START: FailingStart = FailingStart;
    for reported in ["fresh", "none"] {
        STARTS.store(0, Ordering::SeqCst);
        let features = Arc::new(Features::new(
            Boot::none(),
            vec![&FAILING_START],
            HostKind::Desktop,
        ));
        let fresh = (reported == "fresh").then(|| {
            Arc::new(Features::new(
                Boot::none(),
                vec![&FAILING_START],
                HostKind::Desktop,
            ))
        });
        let host = TestHost::new(Arc::clone(&features));
        host.reporting_features(fresh.clone());
        let dir = tempfile::tempdir().unwrap();
        let settings = settings_with(dir.path(), &[]);
        install_roots(&host, &features, &settings);
        // give any spawned cleanup thread time to act on a foreign runtime
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(STARTS.load(Ordering::SeqCst), 1, "{reported}: start once");
        assert!(
            !lifecycle::is_started(&features, "failing-start"),
            "{reported}"
        );
        assert!(
            features.containment.is_failed("failing-start"),
            "{reported}"
        );
        if let Some(fresh) = fresh {
            assert!(
                !lifecycle::is_started(&fresh, "failing-start"),
                "{reported}"
            );
        }
    }
}

/// A host-only default-off shipped feature (the gateway): with its switch on the host starts and
/// stops it twice, leaving nothing alive; the desktop never starts it.
#[test]
fn the_shipped_gateway_cycle_starts_and_stops_twice_on_the_host_only() {
    let dir = tempfile::tempdir().unwrap();
    let settings = settings_with(dir.path(), &[("features.gateway.enabled", true)]);
    let features = Arc::new(Features::new(
        Boot::none(),
        vec![&super::gateway::Gateway],
        HostKind::Host,
    ));
    lifecycle::set_settle(
        &features,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let host = TestHost::new(Arc::clone(&features)).with_data_dir(dir.path().to_path_buf());
    host.set_window("serve", PathBuf::from("/vault"));
    for _round in 1..=2 {
        install_roots(&host, &features, &settings);
        assert!(lifecycle::is_started(&features, "gateway"));
        assert!(is_live_host(&host, "gateway"));
        lifecycle::stop_feature(&features, &host, "gateway", true);
        assert!(!lifecycle::is_started(&features, "gateway"));
        assert_eq!(
            features
                .running
                .scope("gateway")
                .map(|s| s.live_counts())
                .unwrap_or_default(),
            Default::default()
        );
    }
    let desktop = Arc::new(Features::new(
        Boot::none(),
        vec![&super::gateway::Gateway],
        HostKind::Desktop,
    ));
    lifecycle::set_settle(
        &desktop,
        Settle {
            delay: Duration::from_millis(10),
            enforce: false,
        },
    );
    let dhost = TestHost::new(Arc::clone(&desktop));
    install_roots(&dhost, &desktop, &settings);
    assert!(!lifecycle::is_started(&desktop, "gateway"));
}
