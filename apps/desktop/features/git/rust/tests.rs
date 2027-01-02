//! The glue under Tauri's mock runtime: the manifest against the code, every command behind the
//! real ACL, the cadence reacting to the agent's points in a real (temporary) repository, the
//! guarantees when the feature is off, when the owner of a point is off and when the vault is not
//! set up, and `writer git:*` through the real argument parser. Every repository is a temp dir
//! with a repository-local identity read in isolation: never the user's git config or vault.

use super::*;
use crate::agent::api::{FileChange, FileChangeKind, TurnFinished, TurnStarted};
use crate::cli::registry;
use crate::config::ConfigValue;
use crate::features::ipc_tests::{request, test_context, with_main_window};
use crate::features::{install_features, Features, Manifest};
use crate::git::test_child::have_git;
use crate::state::AppState;
use serde_json::json;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::{Duration, Instant};
use tauri::test::{get_ipc_response, mock_builder, MockRuntime};
use tauri::Manager;

/// The owner's side of a point: what the agent does through its own `Points` handle.
fn emit_point<A: 'static>(
    app: &tauri::App<tauri::test::MockRuntime>,
    point: &crate::features::points::Point<A>,
    args: &A,
) {
    app.state::<Arc<Features>>().points.emit(point, args);
}

/// The desktop's host over the mock app: what the feature's functions run on.
fn desk(app: &tauri::App<MockRuntime>) -> crate::features::TauriHost<MockRuntime> {
    crate::features::TauriHost::for_workspace(app.handle())
}

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

/// An app with the features installed from the given settings (`(key, on)` switches).
fn app_with(features: Vec<&'static dyn Feature>, off: &[&str]) -> tauri::App<MockRuntime> {
    let dir = tempfile::tempdir().unwrap();
    let switches: Vec<(&str, bool)> = off.iter().map(|k| (*k, false)).collect();
    let settings = crate::features::tests::settings_with(dir.path(), &switches);
    let state = AppState::new();
    *state.get_or_create("main").settings.write() =
        Some(crate::features::tests::settings_with(dir.path(), &switches));
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(state);
            install_features(app.handle(), features, &settings);
            Ok(())
        })
        .build(test_context())
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    with_main_window(&app);
    app
}

fn write(root: &Path, rel: &str, text: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, text).unwrap();
}

/// A vault with a repository-local identity (tests are isolated from the user's config).
fn vault() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    crate::git::Repo::init(dir.path()).unwrap();
    let cfg = dir.path().join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str("[user]\n\tname = Ada\n\temail = ada@example.test\n");
    std::fs::write(cfg, text).unwrap();
    dir
}

fn subjects(root: &Path) -> Vec<String> {
    crate::git::Repo::open(root)
        .unwrap()
        .unwrap()
        .log(None, 20)
        .unwrap()
        .into_iter()
        .map(|e| {
            format!(
                "{}({}): {}",
                e.message.ty.map_or("?", crate::git::message::Type::as_str),
                e.message
                    .scope
                    .map_or("?", crate::git::message::Scope::as_str),
                e.message.subject
            )
        })
        .collect()
}

fn started(root: &Path) -> TurnStarted {
    TurnStarted {
        root: root.to_path_buf(),
        chat_id: "chat-1".into(),
        turn: 1,
    }
}

fn finished(root: &Path, files: &[&str]) -> TurnFinished {
    TurnFinished {
        root: root.to_path_buf(),
        chat_id: "chat-1".into(),
        turn: 1,
        turn_id: Some("turn-1".into()),
        title: Some("Tidy the plan".into()),
        backend: "claude".into(),
        models: vec!["claude-opus-5-5".into()],
        files: files
            .iter()
            .map(|p| FileChange {
                kind: FileChangeKind::Edit,
                path: p.to_string(),
                from: None,
            })
            .collect(),
    }
}

fn later(s: u64) -> Instant {
    Instant::now() + Duration::from_secs(s)
}

// ---- the manifest against the code ---------------------------------------------------------------

#[test]
fn the_manifest_names_exactly_what_the_feature_contributes() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
    let strings = |v: &serde_json::Value| -> BTreeSet<String> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let cli: BTreeSet<String> = cli::COMMANDS.iter().map(|c| c.name.to_string()).collect();
    assert_eq!(strings(&raw["rust"]["cliCommands"]), cli);
    assert!(cli::COMMANDS.iter().all(|c| c.feature == Some("git")));
    assert!(registry::find("git:status").is_some_and(|c| !c.writes));
    assert!(registry::find("git:log").is_some_and(|c| !c.writes));
    assert!(registry::find("git:commit").is_some_and(|c| c.writes));
    let skills: BTreeSet<String> = SKILLS.iter().map(|s| s.name.to_string()).collect();
    assert_eq!(strings(&raw["rust"]["skills"]), skills);
    // it extends the agent's three points, each with a note for when it is off; it owns none and
    // needs nothing (it works alone)
    assert_eq!(
        strings(&raw["extends"]),
        BTreeSet::from([
            TURN_STARTED.id.to_string(),
            TURN_FINISHED.id.to_string(),
            crate::agent::api::TURN_BASELINE.id.to_string()
        ])
    );
    let notes: BTreeSet<String> = raw["offNotes"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(notes, strings(&raw["extends"]));
    assert!(manifest().points.is_empty());
    assert!(raw.get("requires").is_none() || raw["requires"] == json!([]));
}

#[test]
fn the_settings_fragment_holds_the_spec_table() {
    let fragment: serde_json::Value =
        serde_json::from_str(include_str!("../settings.schema.json")).unwrap();
    let keys: BTreeSet<&str> = fragment["settings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "git.commit-after",
            "git.sync-interval",
            "git.agent-commits",
            "git.commit-message",
            "git.lfs",
            "git.lfs-threshold-mb",
        ])
    );
    // the engine reads what the page writes
    let cfg = |v: &str| {
        runtime::Config::from_lookup(|k| {
            (k == "git.commit-after").then(|| ConfigValue::String(v.into()))
        })
    };
    assert_eq!(cfg("30s").quiet, Some(Duration::from_secs(30)));
    assert_eq!(cfg("1min").quiet, Some(Duration::from_secs(60)));
    assert_eq!(cfg("5min").quiet, Some(Duration::from_secs(300)));
    assert_eq!(cfg("manual").quiet, None);
    let defaults = runtime::Config::from_lookup(|_| None);
    assert_eq!(defaults.quiet, Some(Duration::from_secs(60)));
    assert!(defaults.agent_commits);
    assert_eq!(defaults.template, "{{notes}}");
    // LFS: off at 100 MB by default, read from the two settings
    assert!(!defaults.lfs_on);
    assert_eq!(
        defaults.lfs_threshold_mb,
        crate::git::lfs::DEFAULT_THRESHOLD_MB
    );
    // the Rust constant is the schema's default, one number
    let schema: serde_json::Value =
        serde_json::from_str(include_str!("../settings.schema.json")).unwrap();
    let def = schema["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "git.lfs-threshold-mb")
        .unwrap();
    assert_eq!(
        def["default"].as_f64(),
        Some(crate::git::lfs::DEFAULT_THRESHOLD_MB)
    );
    let lfs = runtime::Config::from_lookup(|k| match k {
        "git.lfs" => Some(ConfigValue::Bool(true)),
        "git.lfs-threshold-mb" => Some(ConfigValue::Number(25.0)),
        _ => None,
    });
    assert!(lfs.lfs_on);
    assert_eq!(lfs.lfs_threshold_mb, 25.0);
    // and what applies needs git-lfs: the setting alone is not LFS
    assert!(!crate::git::Lfs::from_settings(lfs.lfs_on, lfs.lfs_threshold_mb, false).enabled);
    assert_eq!(
        crate::git::Lfs::from_settings(lfs.lfs_on, lfs.lfs_threshold_mb, true).threshold,
        25 * 1024 * 1024
    );
}

#[test]
fn every_command_is_allowed_from_main_and_workspace_windows_and_nowhere_else() {
    let app = app_with(vec![&Git], &[]);
    for cmd in &manifest().rust.commands {
        for label in ["main", "w-1"] {
            if app.get_webview_window(label).is_none() {
                tauri::WebviewWindowBuilder::new(&app, label, Default::default())
                    .build()
                    .unwrap();
            }
            let w = app.get_webview_window(label).unwrap();
            let r = get_ipc_response(&w, request(&format!("plugin:git|{cmd}"), json!({})));
            assert!(
                !r.as_ref()
                    .err()
                    .is_some_and(|e| e.to_string().contains("not allowed")),
                "{cmd} from {label}"
            );
        }
        if app.get_webview_window("stranger").is_none() {
            tauri::WebviewWindowBuilder::new(&app, "stranger", Default::default())
                .build()
                .unwrap();
        }
        let w = app.get_webview_window("stranger").unwrap();
        let err = get_ipc_response(&w, request(&format!("plugin:git|{cmd}"), json!({})))
            .unwrap_err()
            .to_string();
        assert!(err.contains("not allowed"), "{cmd}: {err}");
    }
}

// ---- the cadence in a real repository --------------------------------------------------------------

/// A vault's state file is anybody's word: one that says a clone is under way starts none here, where
/// the failure of one would take the vault's files away.
#[test]
fn a_desktop_vault_that_says_it_is_being_cloned_is_left_alone() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "Plan.md", "mine");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "Studio").unwrap();
    crate::git::config_write::set_remote(&root, "origin", "https://forge.test/a/b").unwrap();
    // (the vault's own sync is paused: what starts would be the clone)
    let state = r#"{"cloning":true,"sync_paused":true}"#;
    write(&root, ".writer/git/state.json", state);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    runtime::tick(&desk(&app), Instant::now());
    let record = vaults.record_of("main");
    assert!(!record.syncing && record.failure.is_none());
    let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
    assert_eq!(read("Plan.md"), "mine");
    assert_eq!(read(".writer/git/state.json"), state);
}

#[test]
fn the_agent_commit_goes_first_and_no_user_commit_runs_during_a_turn() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "mine.md", "1");
    write(&root, "agent.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "Studio").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);

    // the user's pending edit is committed just before the turn starts
    write(&root, "mine.md", "2");
    vaults.written("main", &root, &[root.join("mine.md")], Instant::now());
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    assert_eq!(subjects(&root)[0], "user(edit): mine");
    assert!(vaults.turn_running("main"));

    // during the turn: the agent edits its file, the user edits another; the quiet time passes
    write(&root, "agent.md", "2");
    write(&root, "other.md", "new");
    vaults.written(
        "main",
        &root,
        &[root.join("agent.md"), root.join("other.md")],
        Instant::now(),
    );
    runtime::tick(&desk(&app), later(600));
    assert_eq!(subjects(&root).len(), 2, "no commit while the turn runs");

    // the turn ends: its commit first, then the quiet timer resumes for the rest
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &["agent.md"]));
    assert!(!vaults.turn_running("main"));
    runtime::tick(&desk(&app), later(601));
    let log = subjects(&root);
    assert_eq!(log[0], "agent(edit): Tidy the plan");
    assert_eq!(log.len(), 3);
    runtime::tick(&desk(&app), later(602));
    let log = subjects(&root);
    assert_eq!(log[0], "user(add): other");
    assert_eq!(log[1], "agent(edit): Tidy the plan");
    // the agent commit carries the trailers
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    let entry = &repo.log(None, 5).unwrap()[1];
    assert_eq!(entry.message.chat.as_deref(), Some("chat-1"));
    assert_eq!(entry.message.agent.as_deref(), Some("claude"));
    assert_eq!(entry.message.models, vec!["claude-opus-5-5"]);
    assert_eq!(
        entry.message.device.as_deref().map(str::is_empty),
        Some(false)
    );
    assert!(repo.changes().unwrap().is_empty());
}

/// A message sent right after a turn (or a tool's write that landed after it) finds the turn's version
/// still to be made: it is made before the user's, which would take its files.
#[test]
fn a_turn_that_starts_at_once_finds_the_last_ones_version_made() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "agent.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "Studio").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    write(&root, "agent.md", "2");
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &["agent.md"]));
    write(&root, "mine.md", "new");
    // (no tick in between)
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    let log = subjects(&root);
    assert_eq!(log[..2], ["user(add): mine", "agent(edit): Tidy the plan"]);

    // one that cannot be made yet holds the user's back too, and is still made later
    write(&root, "agent.md", "3");
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &["agent.md"]));
    let lock = vaults.write_lock(&root);
    let held = lock.lock();
    runtime::turn_started_within(&desk(&app), &started(&root), Duration::from_millis(300));
    drop(held);
    assert_eq!(subjects(&root).len(), 3, "nothing was made");
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &[]));
    runtime::tick(&desk(&app), later(10));
    assert_eq!(subjects(&root)[0], "agent(edit): Tidy the plan");
}

use crate::agent::api::{TURN_FINISHED as TURN_FINISHED_POINT, TURN_STARTED as TURN_STARTED_POINT};

#[test]
fn agent_commits_off_leaves_the_agents_files_to_the_users_commit() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    runtime::vaults(&desk(&app)).unwrap().open("main", &root);
    // the window's settings turn agent commits off
    {
        let state = app.state::<AppState>().get_or_create("main");
        let mut guard = state.settings.write();
        guard
            .as_mut()
            .unwrap()
            .set_global("git.agent-commits", ConfigValue::Bool(false))
            .unwrap();
    }
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    write(&root, "a.md", "2");
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &["a.md"]));
    runtime::tick(&desk(&app), later(10));
    assert_eq!(subjects(&root).len(), 1, "no agent commit");
}

/// A repository whose write lock is held (another commit, a sync) does not hold the start of a
/// turn up: the hook returns within its budget, notes no baseline, and the turn goes on.
#[test]
fn a_busy_repository_does_not_hold_the_start_of_a_turn_up() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    let lock = vaults.write_lock(&root);
    let _held = lock.lock();
    let began = Instant::now();
    runtime::turn_started_within(&desk(&app), &started(&root), Duration::from_millis(300));
    assert!(
        began.elapsed() < Duration::from_secs(5),
        "the hook waited {:?}",
        began.elapsed()
    );
    assert!(
        vaults.turn_starts.lock().is_empty(),
        "no baseline was noted"
    );
    assert!(vaults.turn_running("main"), "the turn goes on");
    // the pending edit was not committed by the hook; the turn is not blocked from running
    assert_eq!(subjects(&root).len(), 1);
}

/// The turn's message goes out once the budget is spent: a save that had not read the files by
/// then commits nothing, since what it read may hold the agent's first edits. No failure is
/// recorded and no baseline is noted.
#[test]
fn a_save_that_outlives_its_budget_commits_nothing_and_records_no_failure() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::turn_started_within(&desk(&app), &started(&root), Duration::ZERO);
    assert_eq!(subjects(&root).len(), 1, "no commit");
    assert!(vaults.failure_of("main").is_none(), "nothing failed");
    assert!(
        vaults.turn_starts.lock().is_empty(),
        "no baseline was noted"
    );
    assert!(vaults.turn_running("main"), "the turn goes on");
}

/// A signer that records its pid (one line per call) and never answers, as 1Password does while
/// it is locked; the vault's commits are signed by it.
fn hung_signer(root: &Path, dir: &Path) -> std::path::PathBuf {
    let pids = dir.join("signer.pids");
    let program = dir.join("sign-hang");
    crate::test_script::write_program(
        &program,
        &format!(
            "#!/bin/sh\necho $$ >> '{}'\nexec sleep 120\n",
            pids.display()
        ),
    );
    let cfg = root.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str(&format!(
        "[commit]\n\tgpgsign = true\n[gpg]\n\tformat = ssh\n[user]\n\tsigningkey = ssh-ed25519 AAAAfakefakefake\n[gpg \"ssh\"]\n\tprogram = {}\n",
        program.display()
    ));
    std::fs::write(cfg, text).unwrap();
    pids
}

fn pids_of(file: &Path) -> Vec<String> {
    std::fs::read_to_string(file)
        .map(|t| t.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// The save before a turn meets a signer that does not answer (1Password locked): the turn starts
/// within the budget, no commit is made, no baseline is noted and the signer is killed. The
/// signer is then known blocked, so the next turn does not pay the budget again.
#[test]
fn a_signer_that_does_not_answer_does_not_hold_the_start_of_a_turn_up() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let home = tempfile::tempdir().unwrap();
    let pids = hung_signer(&root, home.path());
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    let before = subjects(&root);
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    let began = Instant::now();
    runtime::turn_started_within(&desk(&app), &started(&root), Duration::from_secs(3));
    assert!(
        began.elapsed() < Duration::from_secs(10),
        "the hook waited {:?}",
        began.elapsed()
    );
    assert_eq!(subjects(&root), before, "no commit");
    assert!(
        vaults.turn_starts.lock().is_empty(),
        "no baseline was noted"
    );
    assert!(vaults.turn_running("main"), "the turn goes on");
    let first = pids_of(&pids);
    assert_eq!(first.len(), 1, "the signer was asked once");
    assert!(
        (0..50).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !alive(&first[0])
        }),
        "the hung signer was killed"
    );
    // the next turn: the signer is known blocked, nothing waits and nothing is asked
    let again = Instant::now();
    runtime::turn_started_within(
        &desk(&app),
        &TurnStarted {
            chat_id: "chat-2".into(),
            ..started(&root)
        },
        Duration::from_secs(3),
    );
    assert!(
        again.elapsed() < Duration::from_millis(1500),
        "{:?}",
        again.elapsed()
    );
    assert_eq!(
        pids_of(&pids).len(),
        1,
        "the blocked signer was not asked again"
    );
}

/// Another commit waits on the signer and holds the repository's write lock: a turn starts within
/// its budget all the same, with no baseline.
#[test]
fn a_commit_stuck_on_the_signer_does_not_hold_the_start_of_a_turn_up() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let home = tempfile::tempdir().unwrap();
    let pids = hung_signer(&root, home.path());
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    // the cadence's commit: it takes the write lock and waits on the signer
    let handle = desk(&app);
    let committing = std::thread::spawn(move || runtime::commit_user_now(&handle, "main"));
    let deadline = Instant::now() + Duration::from_secs(20);
    while pids_of(&pids).is_empty() {
        assert!(Instant::now() < deadline, "the signer was never called");
        std::thread::sleep(Duration::from_millis(20));
    }
    // the real budget (8 s): a signer is known to be waiting, so nothing waits for the lock
    let began = Instant::now();
    runtime::turn_started(&desk(&app), &started(&root));
    assert!(
        began.elapsed() < Duration::from_millis(1500),
        "{:?}",
        began.elapsed()
    );
    assert!(
        vaults.turn_starts.lock().is_empty(),
        "no baseline was noted"
    );
    assert!(vaults.turn_running("main"));
    // let the stuck commit end (the test's own signer; never a process it did not start)
    let pid = pids_of(&pids)[0].clone();
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid])
        .output();
    let _ = committing.join();
}

/// The budget of the save before a turn is below the floor a signer needs: no signer is started
/// with the crumbs, and no "signing failed" is recorded (no hold of the next commits).
#[test]
fn a_budget_spent_on_the_lock_starts_no_signer_and_records_no_signing_failure() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let home = tempfile::tempdir().unwrap();
    let pids = hung_signer(&root, home.path());
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    // less than the floor a signer needs, with no waiting at all: nothing here is timed
    let budget = Duration::from_millis(500);
    let saved = runtime::commit_user_with(
        &desk(&app),
        "main",
        crate::git::ChatNotes::Hold,
        Some(budget),
    );
    assert!(saved.is_err(), "the save did not run");
    assert!(!matches!(saved, Err(crate::git::Error::Signing { .. })));
    assert!(pids_of(&pids).is_empty(), "no signer was started");
    assert!(!vaults.held("main"), "no signing failure was recorded");
}

/// With no signer configured the floor of 2 s does not apply: a save with little budget left
/// after the lock still commits.
#[test]
fn a_save_with_little_budget_left_still_commits_when_nothing_signs() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    // less than the floor a signer needs, with no waiting at all: nothing here is timed
    let budget = Duration::from_millis(500);
    let saved = runtime::commit_user_with(
        &desk(&app),
        "main",
        crate::git::ChatNotes::Hold,
        Some(budget),
    );
    assert!(matches!(saved, Ok(true)), "{saved:?}");
}

#[test]
fn a_vault_that_is_not_set_up_gets_no_commit_and_no_error_from_any_hook() {
    let app = app_with(vec![&Git], &[]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    // "Stop version history": the vault is not set up, and stays so
    crate::git::stop(&root).unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &["a.md"]));
    runtime::tick(&desk(&app), later(1000));
    runtime::flush(&desk(&app), "main");
    assert!(!root.join(".git").exists(), "nothing was created");
    assert!(!root.join(".gitignore").exists());
    assert_eq!(vaults.error_of("main"), None);
}

#[test]
fn the_first_tick_after_open_sets_a_plain_vault_up_by_default_once() {
    let app = app_with(vec![&Git], &[]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    runtime::tick(&desk(&app), later(1));
    assert!(root.join(".git").exists(), "git init");
    assert!(crate::git::is_set_up(&root), "the managed block is written");
    // the user stops it: it is not set up again on the next tick, nor on the next open
    crate::git::stop(&root).unwrap();
    runtime::tick(&desk(&app), later(2));
    assert!(!crate::git::is_set_up(&root));
    vaults.open("main", &root);
    runtime::tick(&desk(&app), later(3));
    assert!(!crate::git::is_set_up(&root));
}

#[test]
fn a_vault_inside_another_repository_is_not_set_up_by_the_tick() {
    let app = app_with(vec![&Git], &[]);
    let outer = tempfile::tempdir().unwrap();
    let outer_root = outer.path().canonicalize().unwrap();
    std::fs::create_dir_all(outer_root.join(".git")).unwrap();
    let root = outer_root.join("docs");
    write(&root, "a.md", "1");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    runtime::tick(&desk(&app), later(1));
    assert!(!root.join(".git").exists());
    assert!(!root.join(".gitignore").exists());
    assert_eq!(vaults.error_of("main"), None);
}

#[test]
fn a_paused_vault_is_never_committed() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    crate::git::state::set_paused(&root, true).unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::tick(&desk(&app), later(1000));
    runtime::flush(&desk(&app), "main");
    assert_eq!(subjects(&root).len(), 1);
}

#[test]
fn writes_to_device_local_state_never_reset_the_timer() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "1");
    let t0 = Instant::now();
    vaults.written("main", &root, &[root.join("a.md")], t0);
    // the workspace file is rewritten constantly: it must not push the commit back
    vaults.written(
        "main",
        &root,
        &[root.join(".obsidian/workspace.json")],
        t0 + Duration::from_secs(50),
    );
    runtime::tick(&desk(&app), t0 + Duration::from_secs(61));
    assert_eq!(subjects(&root)[0], "user(add): a");
}

#[test]
fn a_devices_open_tab_list_never_starts_a_commit_but_rides_along_in_the_next() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let before = subjects(&root).len();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    let tabs = ".writer/sessions/3f1c-device.json";
    write(&root, tabs, "{}");
    let t0 = Instant::now();
    vaults.written("main", &root, &[root.join(tabs)], t0);
    runtime::tick(&desk(&app), t0 + Duration::from_secs(600));
    assert_eq!(
        subjects(&root).len(),
        before,
        "the tab list alone commits nothing"
    );

    // a real change commits, and the tab list goes along, named readably
    write(&root, "a.md", "1");
    vaults.written(
        "main",
        &root,
        &[root.join("a.md")],
        t0 + Duration::from_secs(700),
    );
    runtime::tick(&desk(&app), t0 + Duration::from_secs(800));
    let subjects = subjects(&root);
    assert_eq!(subjects.len(), before + 1);
    assert!(subjects[0].contains("Open tabs"), "{}", subjects[0]);
    assert!(!subjects[0].contains("3f1c"), "{}", subjects[0]);
}

#[test]
fn a_missing_identity_is_an_explicit_error_state_and_nothing_is_committed() {
    let app = app_with(vec![&Git], &[]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    // an existing repository with no identity, already set up by an earlier run
    crate::git::Repo::init(&root).unwrap();
    std::fs::write(root.join(".gitignore"), crate::git::ignore::apply("")).unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::tick(&desk(&app), later(100));
    let error = vaults.error_of("main").unwrap();
    assert!(error.starts_with("Set your git name and email"), "{error}");
    assert!(error.contains("git config --global user.name"));
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    assert!(!repo.has_commits());
}

// ---- off ---------------------------------------------------------------------------------------------

// ---- the turn baseline (ADR 2026-11-23) ----------------------------------------------------------------

use crate::agent::api::{Baseline, TurnBaseline, TURN_BASELINE};

fn ask_turn(
    app: &tauri::App<MockRuntime>,
    root: &Path,
    chat: &str,
    turn: u64,
    path: &str,
) -> Option<Baseline> {
    app.state::<Arc<Features>>()
        .points
        .ask(
            &TURN_BASELINE,
            &TurnBaseline {
                root: root.to_path_buf(),
                chat_id: chat.into(),
                turn,
                paths: vec![path.into()],
            },
        )
        .and_then(|mut answers| answers.pop().flatten())
}

/// Turn 1 of the chat, the one [`start_turn`] announces.
fn ask(app: &tauri::App<MockRuntime>, root: &Path, chat: &str, path: &str) -> Option<Baseline> {
    ask_turn(app, root, chat, 1, path)
}

fn start_turn(app: &tauri::App<MockRuntime>, root: &Path, chat: &str) {
    start_turn_n(app, root, chat, 1);
}

fn start_turn_n(app: &tauri::App<MockRuntime>, root: &Path, chat: &str, turn: u64) {
    emit_point(
        app,
        &TURN_STARTED_POINT,
        &TurnStarted {
            root: root.to_path_buf(),
            chat_id: chat.into(),
            turn,
        },
    );
}

/// A set-up vault open in the app, holding `a.md` = "1" and `.gitignore` naming `ignored.md`.
fn baseline_vault(app: &tauri::App<MockRuntime>) -> (tempfile::TempDir, PathBuf) {
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    write(&root, ".gitignore", "ignored.md\n");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "Studio").unwrap();
    runtime::vaults(&desk(app)).unwrap().open("main", &root);
    (dir, root)
}

use std::path::PathBuf;

#[test]
fn the_turn_start_commit_answers_text_and_absent_and_the_users_pending_edit_is_in_it() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    write(&root, "a.md", "2 pending");
    start_turn(&app, &root, "chat-1");
    // the agent's command rewrites a file and creates another
    write(&root, "a.md", "3 by the command");
    write(&root, "made.md", "new");
    assert_eq!(
        ask(&app, &root, "chat-1", "a.md"),
        Some(Baseline::Bytes("2 pending".as_bytes().to_vec()))
    );
    assert_eq!(
        ask(&app, &root, "chat-1", "made.md"),
        Some(Baseline::Absent)
    );
    // another chat has no record
    assert_eq!(ask(&app, &root, "chat-2", "a.md"), None);
}

#[test]
fn a_file_the_commit_could_not_take_or_git_does_not_version_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    // an ignored file existing before the turn, one under node_modules, one in a nested repository
    write(&root, "ignored.md", "mine");
    write(&root, "node_modules/p/x.md", "dep");
    write(&root, "nested/.git/HEAD", "ref: refs/heads/main");
    write(&root, "nested/n.md", "in another repo");
    start_turn(&app, &root, "chat-1");
    for rel in ["ignored.md", "node_modules/p/x.md", "nested/n.md"] {
        assert_eq!(ask(&app, &root, "chat-1", rel), None, "{rel}");
    }
    // not a text file
    std::fs::write(root.join("bin.dat"), [0u8, 1, 2]).unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.written("main", &root, &[root.join("bin.dat")], Instant::now());
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "bin.dat"), None);
}

#[test]
fn a_file_uncommitted_when_the_turn_began_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    write(&root, "c.md", "clean");
    start_turn(&app, &root, "chat-2");
    // chat-2's turn is running: no user commit now, so this edit is not in the commit chat-1 sees
    write(&root, "a.md", "edited while chat-2 runs");
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
    assert_eq!(
        ask(&app, &root, "chat-1", "c.md"),
        Some(Baseline::Bytes("clean".as_bytes().to_vec()))
    );
}

#[test]
fn no_identity_or_a_merge_in_progress_gets_no_answer_and_the_next_turn_drops_the_record() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    start_turn(&app, &root, "chat-1");
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
    // a merge begins: the next turn records nothing, and the old record is gone
    std::fs::write(root.join(".git/MERGE_HEAD"), "x").unwrap();
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
    std::fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();
    // no identity
    let cfg = root.join(".git/config");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, text.replace("[user]", "[nouser]")).unwrap();
    write(&root, "a.md", "dirty so the commit has to run");
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
}

#[test]
fn the_record_is_dropped_when_the_vault_closes_and_when_git_shuts_down() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    start_turn(&app, &root, "chat-1");
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.close("main");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
    vaults.open("main", &root);
    start_turn(&app, &root, "chat-1");
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
    vaults.shutdown();
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
}

/// Runs the system `git` in `root` with a throwaway HOME and no system config (never the user's).
fn system_git(root: &Path, home: &Path, args: &[&str]) {
    let out = crate::test_script::git()
        .args(args)
        .current_dir(root)
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", crate::git::test_child::GLOBAL_CONFIG)
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.test")
        .env("GIT_COMMITTER_NAME", "Ada")
        .env("GIT_COMMITTER_EMAIL", "ada@example.test")
        .output()
        .expect("git runs");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn a_turn_that_ended_or_a_turn_that_was_not_announced_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    start_turn(&app, &root, "chat-1");
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
    // a message queued during the turn runs as turn 2, which nothing announced
    assert_eq!(ask_turn(&app, &root, "chat-1", 2, "a.md"), None);
    // the turn ends: its start answers for it no more
    emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &[]));
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
}

#[test]
fn a_file_git_converts_between_blob_and_disk_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (dir, root) = baseline_vault(&app);
    let home = tempfile::tempdir().unwrap();
    // `* text eol=crlf`: the blob holds LF, the file on disk CRLF, and status calls it clean
    write(&root, ".gitattributes", "crlf.md text eol=crlf\n");
    write(&root, "crlf.md", "one\ntwo\n");
    system_git(&root, home.path(), &["add", "-A"]);
    system_git(&root, home.path(), &["commit", "-q", "-m", "crlf"]);
    std::fs::remove_file(root.join("crlf.md")).unwrap();
    system_git(&root, home.path(), &["checkout", "--", "crlf.md"]);
    assert_eq!(
        std::fs::read(root.join("crlf.md")).unwrap(),
        b"one\r\ntwo\r\n"
    );
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "crlf.md"), None);
    assert!(ask(&app, &root, "chat-1", "a.md").is_some(), "a plain file");
    // `core.autocrlf` converts every file
    let cfg = root.join(".git/config");
    let text = std::fs::read_to_string(&cfg).unwrap();
    std::fs::write(&cfg, format!("{text}[core]\n\tautocrlf = input\n")).unwrap();
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None);
    drop(dir);
}

#[test]
fn skip_worktree_and_assume_unchanged_entries_get_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let home = tempfile::tempdir().unwrap();
    write(&root, "hidden.md", "1");
    write(&root, "assumed.md", "1");
    system_git(&root, home.path(), &["add", "-A"]);
    system_git(&root, home.path(), &["commit", "-q", "-m", "more"]);
    system_git(
        &root,
        home.path(),
        &["update-index", "--skip-worktree", "hidden.md"],
    );
    system_git(
        &root,
        home.path(),
        &["update-index", "--assume-unchanged", "assumed.md"],
    );
    // edits git is told not to look at
    write(&root, "hidden.md", "2");
    write(&root, "assumed.md", "2");
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "hidden.md"), None);
    assert_eq!(ask(&app, &root, "chat-1", "assumed.md"), None);
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
}

#[test]
fn a_name_that_differs_only_by_case_or_normalization_is_never_absent() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    write(&root, "Note.md", "committed");
    write(&root, "caf\u{e9}.md", "composed");
    start_turn(&app, &root, "chat-1");
    // another spelling of a committed file is not a file that did not exist
    assert_eq!(ask(&app, &root, "chat-1", "note.md"), None);
    assert_eq!(ask(&app, &root, "chat-1", "cafe\u{301}.md"), None);
    assert_eq!(
        ask(&app, &root, "chat-1", "Note.md"),
        Some(Baseline::Bytes(b"committed".to_vec()))
    );
    // a genuinely new name is
    assert_eq!(
        ask(&app, &root, "chat-1", "fresh.md"),
        Some(Baseline::Absent)
    );
}

#[test]
fn a_symlink_present_at_the_start_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    std::os::unix::fs::symlink("a.md", root.join("link.md")).unwrap();
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "link.md"), None);
}

#[test]
fn a_committed_file_that_grew_past_the_size_limit_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    {
        let state = app.state::<AppState>().get_or_create("main");
        state
            .settings
            .write()
            .as_mut()
            .unwrap()
            .set_global("git.lfs-threshold-mb", ConfigValue::Number(1.0))
            .unwrap();
    }
    write(&root, "big.md", "small");
    start_turn(&app, &root, "chat-0");
    emit_point(
        &app,
        &TURN_FINISHED_POINT,
        &TurnFinished {
            chat_id: "chat-0".into(),
            ..finished(&root, &[])
        },
    );
    // over the limit with LFS off: the next commit skips it, so it stays "not in the commit"
    write(&root, "big.md", &"x".repeat(1_300_000));
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "big.md"), None);
    assert!(ask(&app, &root, "chat-1", "a.md").is_some());
}

#[test]
fn an_lfs_pointer_still_on_disk_gets_no_answer() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let pointer = crate::git::lfs::Pointer {
        oid: "a".repeat(64),
        size: 5,
    };
    write(
        &root,
        ".gitattributes",
        "/p.md filter=lfs diff=lfs merge=lfs -text\n",
    );
    write(&root, "p.md", &pointer.text());
    start_turn(&app, &root, "chat-1");
    assert_eq!(ask(&app, &root, "chat-1", "p.md"), None);
}

#[test]
fn what_is_uncommitted_is_read_against_the_commit_it_is_given() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    let first = repo.head_id_string().unwrap();
    write(&root, "a.md", "2");
    crate::git::commit_user(
        &root,
        crate::git::message::DEFAULT_TEMPLATE,
        &crate::git::template_ctx("d"),
        "d",
        crate::git::Lfs::OFF,
    )
    .unwrap();
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    let second = repo.head_id_string().unwrap();
    assert_ne!(first, second);
    assert!(repo.uncommitted_at(&first).unwrap().contains("a.md"));
    assert!(!repo.uncommitted_at(&second).unwrap().contains("a.md"));
}

#[test]
fn agent_turn_baseline_is_owned_by_the_agent_provided_by_git_and_retracted_when_git_stops() {
    assert_eq!(TURN_BASELINE.owner, "agent");
    assert!(manifest().extends.iter().any(|p| p == TURN_BASELINE.id));
    let app = app_with(vec![&Git], &[]);
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    assert!(points.extended_by(TURN_BASELINE.id, "git"));
    assert_eq!(points.contributors(TURN_BASELINE.id), 1);
    crate::features::stop_feature(app.handle(), "git", true);
    assert_eq!(points.contributors(TURN_BASELINE.id), 0);
    // off from the start: never extended
    let off = app_with(vec![&Git], &["features.git.enabled"]);
    assert_eq!(
        off.state::<Arc<Features>>()
            .points
            .contributors(TURN_BASELINE.id),
        0
    );
}

#[test]
fn with_the_feature_off_nothing_is_set_up_and_no_point_has_a_subscriber() {
    let app = app_with(vec![&Git], &["features.git.enabled"]);
    assert!(runtime::vaults(&desk(&app)).is_none(), "no state, no hooks");
    assert!(!app
        .state::<Arc<Features>>()
        .points
        .extended_by(TURN_STARTED_POINT.id, "git"));
    assert!(!app
        .state::<Arc<Features>>()
        .points
        .extended_by(TURN_FINISHED_POINT.id, "git"));
    // its CLI commands answer "turned off" and its skill is held back
    assert!(crate::features::held_skills(|m| m.id != "git").contains(&"writer-git"));
    // an emit with nobody listening returns at once
    emit_point(
        &app,
        &TURN_FINISHED_POINT,
        &finished(Path::new("/nowhere"), &["a.md"]),
    );
}

#[test]
fn with_the_agent_off_nothing_is_announced_and_git_still_works_alone() {
    let app = app_with(vec![&Git], &["features.agent.enabled"]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    // the owner is off, so it announces nothing: no turn is tracked (an owner that is turned
    // off mid-turn still announces the end of that turn, which git hears)
    assert!(!vaults.turn_running("main"));
    // the user's own history still works alone
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::tick(&desk(&app), later(61));
    assert_eq!(subjects(&root)[0], "user(edit): a");
}

#[test]
fn a_panicking_contribution_fails_git_only_and_the_other_contributors_still_run() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static CALLS: AtomicUsize = AtomicUsize::new(0);
    let app = app_with(vec![&Git], &[]);
    let host = crate::features::TauriHost::from_app(app.handle()).unwrap();
    points::extend(&host, &TURN_FINISHED_POINT, "git", |_| panic!("boom"));
    app.state::<Arc<Features>>()
        .points
        .extend_raw(&TURN_FINISHED_POINT, "zz-probe", |a| {
            if a.root == Path::new("/nowhere") {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
        });
    emit_point(
        &app,
        &TURN_FINISHED_POINT,
        &finished(Path::new("/nowhere"), &[]),
    );
    app.state::<Arc<Features>>().points.retract("zz-probe");
    assert_eq!(CALLS.load(Ordering::SeqCst), 1, "the next contributor ran");
    assert!(crate::features::containment(app.handle()).is_some_and(|c| c.is_failed("git")));
}

#[test]
fn nothing_is_committed_during_a_merge_and_it_resumes_when_the_merge_ends() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    let before = subjects(&root).len();
    std::fs::write(root.join(".git/MERGE_HEAD"), "x").unwrap();
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::tick(&desk(&app), later(61));
    assert_eq!(subjects(&root).len(), before, "paused");
    std::fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();
    runtime::tick(&desk(&app), later(200));
    assert_eq!(subjects(&root).len(), before + 1, "resumed by itself");
}

#[test]
fn shutdown_releases_everything_the_feature_owns() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    assert!(!vaults.busy());
    // the global points registry is shared with every other test, so only this vault's own
    // state is asserted here (the scope's release is the scope module's test)
    vaults.shutdown();
    assert!(vaults.stopped());
    assert!(vaults.labels().is_empty());
    // nothing answers any more: no write is recorded, no turn tracked
    write(&root, "a.md", "2");
    vaults.written("main", &root, &[root.join("a.md")], Instant::now());
    runtime::tick(&desk(&app), later(1000));
    assert_eq!(subjects(&root).len(), 1);
}

mod cli_tests {
    //! `writer git:*` through the real argument parser on a temp vault and data dir.
    use crate::cli::{execute, Env, EXIT_FAIL, EXIT_OK, EXIT_USAGE};
    use serde_json::Value;
    use tempfile::TempDir;

    struct World {
        vault: TempDir,
        data: TempDir,
    }

    impl World {
        fn new() -> Self {
            let w = World {
                vault: TempDir::new().unwrap(),
                data: TempDir::new().unwrap(),
            };
            std::fs::write(w.vault.path().join("Plan.md"), "plan").unwrap();
            w
        }

        fn run(&self, line: &[&str]) -> crate::cli::Outcome {
            let env = Env::for_tests(Some(self.data.path().to_path_buf()));
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            execute(&argv, self.vault.path(), &env)
        }

        fn set_up(&self) {
            crate::git::Repo::init(self.vault.path()).unwrap();
            let cfg = self.vault.path().join(".git/config");
            let mut text = std::fs::read_to_string(&cfg).unwrap();
            text.push_str("[user]\n\tname = Ada\n\temail = ada@example.test\n");
            std::fs::write(cfg, text).unwrap();
            crate::git::setup(self.vault.path(), crate::git::SetupMode::Existing, "dev").unwrap();
        }
    }

    #[test]
    fn the_feature_answers_where_versions_are_saved_for_the_cores_commands() {
        let w = World::new();
        let env = Env::for_tests(Some(w.data.path().to_path_buf()));
        let ctx = crate::cli::Ctx::new(&env, w.vault.path(), None);
        let answer = || super::super::cli::versions_live(&ctx, w.vault.path()).unwrap();
        // not set up: no version is saved
        assert!(answer().is_none());
        w.set_up();
        assert!(answer().is_some());
        // paused, or the feature off in the settings file: none either
        crate::git::state::set_paused(w.vault.path(), true).unwrap();
        assert!(answer().is_none());
        crate::git::state::set_paused(w.vault.path(), false).unwrap();
        assert!(answer().is_some());
        std::fs::write(
            w.data.path().join("config"),
            "features.git.enabled = false\n",
        )
        .unwrap();
        assert!(answer().is_none());
    }

    #[test]
    fn status_says_not_set_up_before_setup_and_lists_changes_after() {
        let w = World::new();
        let o = w.run(&["git:status"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(o.stdout.starts_with("not set up"), "{}", o.stdout);
        w.set_up();
        std::fs::write(w.vault.path().join("Plan.md"), "plan 2").unwrap();
        std::fs::write(w.vault.path().join("New.md"), "n").unwrap();
        let o = w.run(&["git:status"]);
        assert!(o.stdout.contains("remote: none"), "{}", o.stdout);
        assert!(
            o.stdout.contains("edit Plan.md") && o.stdout.contains("add New.md"),
            "{}",
            o.stdout
        );
        let j: Value = serde_json::from_str(&w.run(&["git:status", "format=json"]).stdout).unwrap();
        assert_eq!(j["setUp"], true);
        assert_eq!(j["remote"], "none");
        assert_eq!(j["changed"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn commit_saves_a_user_version_and_log_reads_it_back() {
        let w = World::new();
        w.set_up();
        std::fs::write(w.vault.path().join("Plan.md"), "plan 2").unwrap();
        let o = w.run(&["git:commit"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(o.stdout.starts_with("committed "), "{}", o.stdout);
        assert_eq!(w.run(&["git:commit"]).stdout, "nothing to commit\n");
        let o = w.run(&["git:log", "path=Plan.md"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(
            o.stdout.contains("user(edit) Plan [device "),
            "{}",
            o.stdout
        );
        let j: Value =
            serde_json::from_str(&w.run(&["git:log", "path=Plan.md", "format=json"]).stdout)
                .unwrap();
        let versions = j["versions"].as_array().unwrap();
        assert_eq!(versions.len(), 2);
        assert_eq!(versions[0]["type"], "user");
        assert_eq!(versions[0]["scope"], "edit");
        assert_eq!(versions[0]["agent"], Value::Null);
        assert_eq!(versions[1]["type"], "chore");
    }

    /// Three versions of Plan.md; the revs of the second and the third, newest last.
    fn three_versions(w: &World) -> (String, String) {
        w.set_up();
        for text in ["one\ntwo\n", "one\nTWO\nthree\n"] {
            std::fs::write(w.vault.path().join("Plan.md"), text).unwrap();
            assert_eq!(w.run(&["git:commit"]).code, EXIT_OK);
        }
        let j: Value =
            serde_json::from_str(&w.run(&["git:log", "path=Plan.md", "format=json"]).stdout)
                .unwrap();
        let v = j["versions"].as_array().unwrap();
        (
            v[1]["rev"].as_str().unwrap().to_string(),
            v[0]["rev"].as_str().unwrap().to_string(),
        )
    }

    #[test]
    fn diff_shows_a_versions_change_against_its_parent_the_file_now_or_another_version() {
        let w = World::new();
        let (first, second) = three_versions(&w);
        let o = w.run(&["git:diff", "path=Plan.md", &format!("rev={}", &second[..8])]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert!(o.stdout.starts_with("+2 -1\n"), "{}", o.stdout);
        assert!(
            o.stdout.contains("- two")
                && o.stdout.contains("+ TWO")
                && o.stdout.contains("+ three"),
            "{}",
            o.stdout
        );
        // no rev: the latest version
        assert_eq!(
            w.run(&["git:diff", "path=Plan.md"]).stdout,
            w.run(&["git:diff", "path=Plan.md", &format!("rev={second}")])
                .stdout
        );
        std::fs::write(w.vault.path().join("Plan.md"), "one\nTWO\nthree\nfour\n").unwrap();
        let o = w.run(&[
            "git:diff",
            "path=Plan.md",
            &format!("rev={first}"),
            "against=current",
        ]);
        assert!(o.stdout.starts_with("+3 -1\n"), "{}", o.stdout);
        let o = w.run(&[
            "git:diff",
            "path=Plan.md",
            &format!("rev={second}"),
            &format!("against={first}"),
        ]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        let j: Value =
            serde_json::from_str(&w.run(&["git:diff", "path=Plan.md", "format=json"]).stdout)
                .unwrap();
        assert_eq!(j["kind"], "text");
        assert_eq!(j["diff"]["added"], 2);
    }

    #[test]
    fn show_prints_a_version_and_restore_writes_it_back_as_a_new_version() {
        let w = World::new();
        let (first, _second) = three_versions(&w);
        let o = w.run(&["git:show", "path=Plan.md", &format!("rev={first}")]);
        assert_eq!(o.stdout, "one\ntwo\n", "{}", o.stderr);
        let o = w.run(&["git:restore", "path=Plan.md", &format!("rev={first}")]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(o.stdout, "restored Plan.md\n");
        assert_eq!(
            std::fs::read_to_string(w.vault.path().join("Plan.md")).unwrap(),
            "one\ntwo\n"
        );
        let log = w.run(&["git:log", "path=Plan.md"]).stdout;
        assert!(
            log.lines()
                .next()
                .unwrap()
                .contains("user(restore) Plan to "),
            "{log}"
        );
        assert_eq!(
            log.lines().count(),
            4,
            "history grew, nothing was rewritten"
        );
        // the same content again is not a new version
        let o = w.run(&["git:restore", "path=Plan.md", &format!("rev={first}")]);
        assert!(o.stdout.contains("already holds"), "{}", o.stdout);
    }

    #[test]
    fn the_history_commands_refuse_an_unset_vault_a_missing_rev_and_an_unknown_one() {
        let w = World::new();
        for line in [
            vec!["git:diff", "path=Plan.md"],
            vec!["git:show", "path=Plan.md", "rev=abcd"],
            vec!["git:restore", "path=Plan.md", "rev=abcd"],
        ] {
            assert_eq!(w.run(&line).code, EXIT_FAIL, "{line:?}");
        }
        w.set_up();
        assert_eq!(w.run(&["git:restore", "path=Plan.md"]).code, EXIT_USAGE);
        assert_eq!(
            w.run(&["git:show", "path=Plan.md", "rev=zzzz"]).code,
            EXIT_FAIL
        );
        assert_eq!(
            w.run(&["git:restore", "path=../x.md", "rev=abcd"]).code,
            EXIT_FAIL
        );
    }

    #[test]
    fn bad_input_and_an_unset_vault_are_refused() {
        let w = World::new();
        assert_eq!(w.run(&["git:commit"]).code, EXIT_FAIL, "not set up");
        assert_eq!(
            w.run(&["git:log", "path=Plan.md"]).code,
            EXIT_FAIL,
            "not set up"
        );
        w.set_up();
        assert_eq!(
            w.run(&["git:log", "path=Plan.md", "limit=x"]).code,
            EXIT_USAGE
        );
        assert_eq!(w.run(&["git:status", "format=csv"]).code, EXIT_USAGE);
    }

    #[test]
    fn resolve_takes_a_whole_side_and_status_lists_the_conflict_until_then() {
        use crate::git::sync::tests::{pair, World as Remote};
        use crate::git::test_child::have_git;
        if !have_git() {
            return;
        }
        let remote = Remote::new();
        let note = "one\ntwo\nthree\n";
        let (a, b) = pair(&remote, &[("Note.md", note)]);
        a.write("Note.md", "one\ntwo from A\nthree\n");
        a.commit();
        a.ok();
        b.write("Note.md", "one\ntwo from B\nthree\n");
        b.commit();
        assert_eq!(b.ok().conflicts.len(), 1);
        let data = TempDir::new().unwrap();
        let run = |line: &[&str]| {
            let env = Env::for_tests(Some(data.path().to_path_buf()));
            let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
            execute(&argv, &b.root, &env)
        };
        let o = run(&["git:status"]);
        assert!(o.stdout.contains("conflict: Note.md"), "{}", o.stdout);
        let o = run(&["git:status", "format=json"]);
        let v: Value = serde_json::from_str(&o.stdout).unwrap();
        assert_eq!(v["conflicted"], serde_json::json!(["Note.md"]));
        // a side is required, and a bad one is refused before anything is written
        assert_eq!(run(&["git:resolve", "path=Note.md"]).code, EXIT_USAGE);
        assert_eq!(
            run(&["git:resolve", "path=Note.md", "take=ours"]).code,
            EXIT_USAGE
        );
        assert_eq!(b.read("Note.md"), "one\ntwo from B\nthree\n");
        let o = run(&["git:resolve", "path=Note.md", "take=theirs"]);
        assert_eq!(o.code, EXIT_OK, "{}", o.stderr);
        assert_eq!(b.read("Note.md"), "one\ntwo from A\nthree\n");
        assert!(!run(&["git:status"]).stdout.contains("conflict:"));
        // nothing left to resolve
        assert_eq!(
            run(&["git:resolve", "path=Note.md", "take=mine"]).code,
            EXIT_FAIL
        );
        assert_eq!(
            run(&["git:resolve", "path=../x.md", "take=mine"]).code,
            EXIT_FAIL
        );
    }

    #[test]
    fn with_the_feature_off_the_commands_say_so() {
        let w = World::new();
        std::fs::write(
            w.data.path().join("config"),
            "features.git.enabled = false\n",
        )
        .unwrap();
        for line in [
            ["git:status"],
            ["git:commit"],
            ["git:diff"],
            ["git:show"],
            ["git:restore"],
            ["git:resolve"],
        ] {
            let o = w.run(&line);
            assert_eq!(o.code, EXIT_FAIL);
            assert!(
                o.stderr.contains("git feature is turned off"),
                "{}",
                o.stderr
            );
        }
    }
}

// ---- one writer at a time ----------------------------------------------------------------------------

#[test]
fn a_ticker_commit_and_a_turn_start_on_a_dirty_vault_make_one_commit_and_no_error() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "Studio").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    for round in 0..5 {
        write(&root, "a.md", &format!("round {round}"));
        vaults.written("main", &root, &[root.join("a.md")], Instant::now());
        let before = subjects(&root).len();
        let (handle, r2) = (desk(&app), root.clone());
        let ticker = std::thread::spawn(move || {
            runtime::tick(&handle, later(600 + round));
        });
        emit_point(&app, &TURN_STARTED_POINT, &started(&r2));
        ticker.join().unwrap();
        assert_eq!(
            subjects(&root).len(),
            before + 1,
            "round {round}: one commit"
        );
        assert_eq!(vaults.error_of("main"), None);
        emit_point(&app, &TURN_FINISHED_POINT, &finished(&root, &[]));
    }
}

// ---- sync in the app -----------------------------------------------------------------------------------

#[cfg(unix)]
#[test]
fn a_running_sync_makes_the_feature_busy_and_stopping_the_scope_ends_it() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let sh = |cwd: &Path, args: &[&str]| {
        let ok = crate::test_script::git()
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", crate::git::test_child::GLOBAL_CONFIG)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "git {args:?}");
    };
    sh(remote.path(), &["init", "--bare", "-b", "main"]);
    sh(&root, &["checkout", "-b", "main"]);
    sh(
        &root,
        &[
            "remote",
            "add",
            "origin",
            &format!("file://{}", remote.path().display()),
        ],
    );
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::Existing, "d").unwrap();
    // the push waits, so the sync is observable
    let hook = root.join(".git/hooks/pre-push");
    crate::test_script::write_program(&hook, "#!/bin/sh\nsleep 5\nexit 0\n");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    let scope = crate::features::scope_of(app.handle(), "git").unwrap();
    assert_eq!(scope.busy_reason(), None);
    let handle = desk(&app);
    let worker = std::thread::spawn(move || {
        sync::run(&handle, "main", sync::Mode::Manual);
    });
    let start = Instant::now();
    while scope.busy_reason().is_none() && start.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(scope.busy_reason().as_deref(), Some("a sync in progress"));
    assert!(vaults.is_syncing("main"));
    // turning git off kills the git child: the sync ends long before the hook's sleep
    scope.shutdown(Duration::from_secs(3));
    worker.join().unwrap();
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "the child was killed"
    );
    assert!(!vaults.is_syncing("main"));
}

/// "No route to host" on macOS may be the Local Network privacy: the line says so as a possibility
/// and the status reads Offline, not Error.
#[test]
fn a_local_network_refusal_is_offline_with_a_hint_on_macos() {
    use crate::git::sync::Error;
    use crate::git::transport::{Kind, TransportError};
    let refused = |kind| {
        sync::failure(&Error::Transport(TransportError {
            kind,
            line: "x".into(),
            details: String::new(),
        }))
    };
    let f = refused(Kind::LocalNetwork);
    assert!(f.offline && f.kind == "local-network");
    assert!(!refused(Kind::Auth).offline);
    if cfg!(target_os = "macos") {
        use crate::git::transport::{classify, Output};
        let out = Output {
            code: Some(128),
            stdout: String::new(),
            stderr: "fatal: unable to access 'https://git.lan/v.git/': Failed to connect to git.lan port 443: No route to host".into(),
        };
        let e = classify(&out, Path::new("/v"), &[]);
        let f = sync::failure(&Error::Transport(e));
        assert!(f.offline);
        assert_eq!(f.kind, "local-network");
        assert_eq!(
            f.line,
            "Can't reach the server. On macOS, check Privacy & Security > Local Network."
        );
    }
}

/// The first push of "Sign in with ..." is a step: a sync that did not run is a failed step, never
/// "Synced".
#[test]
fn the_first_push_fails_when_no_sync_ran_and_succeeds_when_one_did() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let sh = |cwd: &Path, args: &[&str]| {
        let ok = crate::test_script::git()
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", crate::git::test_child::GLOBAL_CONFIG)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "git {args:?}");
    };
    sh(remote.path(), &["init", "--bare", "-b", "main"]);
    sh(&root, &["checkout", "-b", "main"]);
    sh(
        &root,
        &[
            "remote",
            "add",
            "origin",
            &format!("file://{}", remote.path().display()),
        ],
    );
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::Existing, "d").unwrap();
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);

    // another sync is running: this one cannot run, so the step fails and says why
    assert!(vaults.begin_sync("main"));
    let err = sync::first_push(&desk(&app), "main").unwrap_err();
    assert_eq!(err.line, "A sync is already running: try again");
    assert!(matches!(
        sync::run(&desk(&app), "main", sync::Mode::Manual),
        sync::Ran::Skipped(sync::Skip::Busy)
    ));
    // the held sync is untouched by the refused ones
    assert!(vaults.is_syncing("main"));
    vaults.end_sync("main", |_| {});

    // a vault that cannot sync (a merge under way) fails the step too
    std::fs::write(root.join(".git/MERGE_HEAD"), "0".repeat(40)).unwrap();
    let err = sync::first_push(&desk(&app), "main").unwrap_err();
    assert!(err.line.starts_with("Cannot sync now"), "{}", err.line);
    std::fs::remove_file(root.join(".git/MERGE_HEAD")).unwrap();

    // nothing in the way: the sync ran, and the remote has the history
    sync::first_push(&desk(&app), "main").unwrap();
    assert!(!vaults.is_syncing("main"));
    let pushed = crate::test_script::git()
        .args(["rev-parse", "--verify", "refs/heads/main"])
        .current_dir(remote.path())
        .output()
        .unwrap();
    assert!(pushed.status.success(), "the first push reached the remote");
}

#[cfg(unix)]
#[test]
fn closing_a_window_waits_for_its_sync_within_one_budget_and_never_runs_git_itself() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    let remote = tempfile::tempdir().unwrap();
    let sh = |cwd: &Path, args: &[&str]| {
        let ok = crate::test_script::git()
            .args(args)
            .current_dir(cwd)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", crate::git::test_child::GLOBAL_CONFIG)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        assert!(ok, "git {args:?}");
    };
    sh(remote.path(), &["init", "--bare", "-b", "main"]);
    sh(&root, &["checkout", "-b", "main"]);
    sh(
        &root,
        &[
            "remote",
            "add",
            "origin",
            &format!("file://{}", remote.path().display()),
        ],
    );
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::Existing, "d").unwrap();
    // a remote that hangs: every push sleeps far past the budget (the repository's own hooks,
    // whatever a global `core.hooksPath` says)
    let hooks = root.join(".git/hooks");
    sh(
        &root,
        &["config", "core.hooksPath", &hooks.to_string_lossy()],
    );
    let hook = hooks.join("pre-push");
    let marker = remote.path().join("push-started");
    crate::test_script::write_program(
        &hook,
        &format!(
            "#!/bin/sh\n: > '{}'\n{}\n",
            marker.display(),
            crate::test_script::HANG
        ),
    );
    runtime::vaults(&desk(&app)).unwrap().open("main", &root);
    write(&root, "b.md", "pending");
    let start = Instant::now();
    let host = crate::features::TauriHost::from_app(app.handle()).unwrap();
    Feature::on_workspace_close(&Git, &host, "main");
    let took = start.elapsed();
    assert!(
        took < sync::CLOSE_BUDGET + Duration::from_secs(3),
        "the close waited {took:?}"
    );
    // the sync really ran into the hanging push, and the pending edit was committed first
    assert!(marker.exists(), "the sync never reached the push");
    assert!(subjects(&root).len() >= 2, "{:?}", subjects(&root));
}

// ---- settling a conflict ---------------------------------------------------------------------------

#[test]
fn a_resolution_is_busy_while_it_writes_tells_the_editors_and_asks_the_sync_to_resume() {
    use tauri::Listener;
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::Existing, "d").unwrap();
    *app.state::<AppState>()
        .get_or_create("main")
        .workspace_root
        .write() = Some(root.clone());
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    let scope = crate::features::scope_of(app.handle(), "git").unwrap();
    assert_eq!(scope.busy_reason(), None);
    let heard = std::sync::Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
    let sink = heard.clone();
    app.listen_any(runtime::APPLYING_EVENT, move |e| {
        sink.lock().push(e.payload().to_string());
    });
    let busy = parking_lot::Mutex::new(None);
    let status = commands::resolving(&desk(&app), "main", &root, |announce| {
        *busy.lock() = scope.busy_reason();
        announce(&["a.md".to_string()]);
        Ok(())
    })
    .unwrap();
    assert_eq!(busy.lock().as_deref(), Some("a commit in progress"));
    assert_eq!(scope.busy_reason(), None, "released afterwards");
    assert!(status.set_up);
    // before the write, then the release once it is done (one typed payload)
    assert_eq!(
        heard.lock().as_slice(),
        [
            r#"{"paths":["a.md"],"done":false}"#,
            r#"{"paths":["a.md"],"done":true}"#
        ]
    );
    // a failed resolution is refused with its own sentence, and nothing stays busy
    let err = commands::resolving(&desk(&app), "main", &root, |_| {
        Err(crate::git::resolve::Error::NotConflicted)
    })
    .unwrap_err();
    assert!(err.to_string().contains("not in conflict"), "{err}");
    assert_eq!(scope.busy_reason(), None);
}

#[test]
fn the_merge_commands_refuse_a_vault_that_is_not_set_up_and_a_path_outside_it() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    *app.state::<AppState>()
        .get_or_create("main")
        .workspace_root
        .write() = Some(root.clone());
    let err = commands::conflict_target(&desk(&app), "main", "a.md").unwrap_err();
    assert!(err.to_string().contains("not set up"), "{err}");
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::Existing, "d").unwrap();
    let (_, rel) = commands::conflict_target(&desk(&app), "main", "a.md").unwrap();
    assert_eq!(rel, "a.md");
    assert!(commands::conflict_target(&desk(&app), "main", "../x.md").is_err());
}

// ---- signing in the runtime -----------------------------------------------------------------------

/// The vault signs through a fake ssh signer (`script` is its body, `$last` the buffer file);
/// every call leaves a line in `calls`. Set up first, so the setup commit is unsigned.
fn signing_vault(script: &str) -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, "a.md", "1");
    crate::git::setup(&root, crate::git::SetupMode::LocalOnly, "d").unwrap();
    let tools = tempfile::tempdir().unwrap().keep();
    let calls = tools.join("calls");
    let program = tools.join("sign");
    crate::test_script::write_program(
        &program,
        &format!(
            "#!/bin/sh\nfor last; do :; done\necho $$ >> '{calls}'\n{script}\n",
            calls = calls.display()
        ),
    );
    let cfg = root.join(".git/config");
    let mut text = std::fs::read_to_string(&cfg).unwrap();
    text.push_str(&format!(
        "[commit]\n\tgpgsign = true\n[gpg]\n\tformat = ssh\n[gpg \"ssh\"]\n\tprogram = {}\n[user]\n\tsigningkey = ssh-ed25519 AAAAfake\n",
        program.display()
    ));
    std::fs::write(cfg, text).unwrap();
    (dir, root, calls)
}

const SIGN_OK: &str =
    "printf -- '-----BEGIN SSH SIGNATURE-----\\nZmFrZQ==\\n-----END SSH SIGNATURE-----\\n' > \"$last.sig\"";

fn calls(file: &Path) -> usize {
    std::fs::read_to_string(file).map_or(0, |t| t.lines().count())
}

#[cfg(unix)]
#[test]
fn closing_never_waits_on_a_signer_longer_than_its_budget_and_commits_nothing_unsigned() {
    if !have_git() {
        return;
    }
    let app = app_with(vec![&Git], &[]);
    let (_dir, root, _calls) = signing_vault(crate::test_script::HANG);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    let started = Instant::now();
    runtime::flush(&desk(&app), "main");
    let took = started.elapsed();
    assert!(
        took < sync::CLOSE_BUDGET + Duration::from_secs(3),
        "{took:?}"
    );
    assert_eq!(subjects(&root).len(), 1, "no commit, signed or not");
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    assert_eq!(
        repo.changes().unwrap().len(),
        1,
        "the change is still pending"
    );
    assert_eq!(
        vaults.failure_of("main").map(|e| e.line),
        Some("Signing failed: unlock your key".to_string())
    );
}

#[cfg(unix)]
#[test]
fn a_commit_at_close_that_takes_longer_than_the_old_five_seconds_still_lands_through_the_hook_runner(
) {
    if !have_git() {
        return;
    }
    let app = app_with(vec![&Git], &[]);
    // a signer slower than the five seconds a close was once cut at, inside git's own budget
    let (_dir, root, calls_file) = signing_vault(&format!("sleep 5.5\n{SIGN_OK}"));
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    let started = Instant::now();
    // the hook as the window teardown runs it: bounded, through the one hook runner
    crate::features::workspace_close_bounded(
        app.handle(),
        "main",
        crate::close::Limit::each(crate::close::HOOK_LIMIT),
    );
    let took = started.elapsed();
    assert!(took > Duration::from_secs(5), "{took:?}");
    assert!(calls(&calls_file) >= 1, "the signer ran");
    // The save deadline applies inside the hook. Check that the hook finished its cleanup.
    assert!(
        vaults.root_of("main").is_none(),
        "the hook closed the vault"
    );
    assert_eq!(subjects(&root).len(), 2, "the pending edit was committed");
    let repo = crate::git::Repo::open(&root).unwrap().unwrap();
    assert!(repo.changes().unwrap().is_empty(), "nothing left pending");
}

#[cfg(unix)]
#[test]
fn stopping_the_feature_kills_a_waiting_signer_and_counts_no_leak() {
    if !have_git() {
        return;
    }
    let app = app_with(vec![&Git], &[]);
    crate::features::enforce_settle_for_test(app.handle(), Duration::from_millis(50));
    let (_dir, root, calls_file) = signing_vault("sleep 30");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    let handle = desk(&app);
    let commit = std::thread::spawn(move || runtime::commit_user_now(&handle, "main"));
    let waited = Instant::now();
    while calls(&calls_file) == 0 {
        assert!(
            waited.elapsed() < Duration::from_secs(20),
            "the signer never ran"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let pid = std::fs::read_to_string(&calls_file)
        .unwrap()
        .lines()
        .next()
        .unwrap()
        .trim()
        .to_string();
    let alive = || {
        std::process::Command::new("kill")
            .args(["-0", &pid])
            .output()
            .is_ok_and(|o| o.status.success())
    };
    assert!(alive(), "the signer waits");
    crate::features::stop_feature(app.handle(), "git", true);
    let result = commit.join().unwrap();
    assert!(result.is_err(), "no commit when the scope stops");
    let waited = Instant::now();
    while alive() {
        assert!(
            waited.elapsed() < Duration::from_secs(5),
            "the signer outlived the scope"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(400));
    assert_eq!(
        app.state::<Arc<Features>>().containment.strikes_of("git"),
        0,
        "no leak strike"
    );
    assert_eq!(subjects(&root).len(), 1);
}

#[cfg(unix)]
#[test]
fn while_commits_are_held_a_turn_start_commits_nothing_calls_no_signer_and_records_no_baseline() {
    if !have_git() {
        return;
    }
    let app = app_with(vec![&Git], &[]);
    let (_dir, root, calls_file) = signing_vault("exit 1");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    write(&root, "a.md", "2");
    // a commit that fails to sign holds the next ones
    assert!(runtime::commit_user_now(&desk(&app), "main").is_err());
    assert_eq!(calls(&calls_file), 1);
    assert!(vaults.held("main"));
    write(&root, "a.md", "3");
    emit_point(&app, &TURN_STARTED_POINT, &started(&root));
    assert_eq!(calls(&calls_file), 1, "no signer was called");
    assert_eq!(subjects(&root).len(), 1, "no commit");
    assert_eq!(ask(&app, &root, "chat-1", "a.md"), None, "no baseline");
    // the sync's own first step is held too, and the cadence does nothing before the retry time
    runtime::tick(&desk(&app), later(30));
    assert_eq!(calls(&calls_file), 1);
    // after the retry time the signer is asked again (and works)
    let config = std::fs::read_to_string(root.join(".git/config")).unwrap();
    let signer = config
        .lines()
        .find_map(|l| l.trim().strip_prefix("program = "))
        .unwrap();
    let body = format!("#!/bin/sh\nfor last; do :; done\n{SIGN_OK}\n");
    crate::test_script::write_program(Path::new(signer), &body);
    runtime::tick(&desk(&app), later(3600));
    assert_eq!(subjects(&root).len(), 2, "committed, signed");
}

// ---- the links other features keep out of sync (`git.ignore-lines`) -----------------------------------

use crate::git::api::{IgnoreAnswer, IgnoreLines, IGNORE_LINES};

fn answer_ignore_lines(app: &tauri::App<MockRuntime>, answer: Option<IgnoreAnswer>) {
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    match answer {
        Some(a) => points.provide_raw(&IGNORE_LINES, "probe-skills", move |_: &IgnoreLines| {
            Some(a.clone())
        }),
        None => points.retract("probe-skills"),
    }
}

fn lines(generation: u64, paths: &[&str]) -> Option<IgnoreAnswer> {
    Some(IgnoreAnswer::Lines {
        lines: paths.iter().map(|p| p.to_string()).collect(),
        generation,
    })
}

fn ignore_text(root: &Path) -> String {
    std::fs::read_to_string(root.join(".gitignore")).unwrap()
}

/// The links are lines of git's own block, written on git's pass, only for a vault it has set up
/// and the user has not stopped; with no contributor the block keeps none; nobody else writes them.
#[test]
fn git_writes_the_ignore_lines_it_is_asked_for_only_while_the_vault_is_set_up() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    let before = ignore_text(&root);
    // no contributor: not a byte changes
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    assert_eq!(ignore_text(&root), before);
    // lines are written on the next pass, with no change on disk to say so
    answer_ignore_lines(
        &app,
        lines(1, &[".claude/skills/a", ".claude/skills/.writer-managed"]),
    );
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    let text = ignore_text(&root);
    assert!(
        text.contains(".claude/skills/a\n") && text.contains(".claude/skills/.writer-managed\n")
    );
    assert!(
        text.starts_with("ignored.md\n"),
        "the user's lines are untouched"
    );
    // a new generation is written again; the same one is not asked to be
    answer_ignore_lines(&app, lines(2, &[".claude/skills/b"]));
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    let text = ignore_text(&root);
    assert!(text.contains(".claude/skills/b\n") && !text.contains(".claude/skills/a\n"));
    // the contributor stopped: the lines go with it
    answer_ignore_lines(&app, None);
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    assert!(!ignore_text(&root).contains(".claude/skills"));
    // stopped by the user: git writes nothing, whatever it is asked
    answer_ignore_lines(&app, lines(3, &[".claude/skills/a"]));
    crate::git::stop(&root).unwrap();
    let stopped = ignore_text(&root);
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    assert_eq!(ignore_text(&root), stopped);
}

/// At vault open the contributor has not refreshed yet: git keeps the lines it has and takes the
/// new ones when they come, with nothing changing on disk to prompt it.
#[test]
fn a_contributor_that_is_not_ready_leaves_the_lines_and_the_next_answer_replaces_them() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    answer_ignore_lines(&app, lines(1, &[".claude/skills/a"]));
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    assert!(ignore_text(&root).contains(".claude/skills/a\n"));
    // a reopen: the contributor is not ready, however often git asks
    answer_ignore_lines(&app, Some(IgnoreAnswer::NotYet));
    for _ in 0..3 {
        runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    }
    assert!(ignore_text(&root).contains(".claude/skills/a\n"), "kept");
    // it refreshed: the new lines, with no write on disk in between
    answer_ignore_lines(&app, lines(2, &[".claude/skills/b"]));
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    let text = ignore_text(&root);
    assert!(text.contains(".claude/skills/b\n") && !text.contains(".claude/skills/a\n"));
}

/// Git trusts the generation: the same one is not written twice, so a contributor must never
/// repeat a generation with other lines (the skills queue keeps its counter across a restart).
#[test]
fn git_writes_an_answer_once_per_generation() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    answer_ignore_lines(&app, lines(1, &[".claude/skills/a"]));
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    answer_ignore_lines(&app, lines(1, &[".claude/skills/b"]));
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    let text = ignore_text(&root);
    assert!(text.contains(".claude/skills/a\n") && !text.contains(".claude/skills/b\n"));
}

/// A line that could not mean exactly its path is never written: git, the owner of the file, says.
#[test]
fn git_writes_only_lines_that_mean_their_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    crate::git::ignore::ensure(root).unwrap();
    // a leading `#` or `!` is a comment or a negation; the rest is bad anywhere in the line
    let first = ["#x", "!x", " "];
    let anywhere = ["x*y", "x?", "x[1]", "a\\b", "a\nb", "a\tb"];
    let mut asked: Vec<String> = first.iter().map(|b| b.to_string()).collect();
    asked.extend(anywhere.iter().map(|b| format!(".claude/skills/{b}")));
    asked.push(".claude/skills/My Notes/s".into());
    crate::git::ignore::set_skill_links(root, &asked).unwrap();
    let text = std::fs::read_to_string(root.join(".gitignore")).unwrap();
    for b in anywhere {
        assert!(!text.contains(&format!("skills/{b}\n")), "{b:?}");
    }
    for b in ["#x", "!x"] {
        assert!(!text.lines().any(|l| l == b), "{b:?}");
    }
    assert!(text.contains(".claude/skills/My Notes/s\n"));
    assert!(
        crate::git::ignore::is_literal_line("a b") && !crate::git::ignore::is_literal_line("a ")
    );
}

/// A vault git has not set up has no block: the lines never create one.
#[test]
fn git_creates_no_ignore_block_for_a_vault_it_has_not_set_up() {
    let app = app_with(vec![&Git], &[]);
    let dir = vault();
    let root = dir.path().canonicalize().unwrap();
    write(&root, ".gitignore", "mine\n");
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    vaults.open("main", &root);
    answer_ignore_lines(&app, lines(1, &[".claude/skills/a"]));
    vaults.written(
        "main",
        &root,
        &[root.join(".claude/skills/a")],
        Instant::now(),
    );
    runtime::sync_ignore_lines(&desk(&app), &vaults, "main");
    assert_eq!(ignore_text(&root), "mine\n");
}

/// A finish of turn 1 that comes after turn 2 started (a stopped turn's deferred finish) leaves
/// turn 2's baseline and its running mark.
#[test]
fn a_late_finish_of_an_older_turn_leaves_the_newer_turns_start() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    let vaults = runtime::vaults(&desk(&app)).unwrap();
    start_turn_n(&app, &root, "chat-1", 1);
    start_turn_n(&app, &root, "chat-1", 2);
    emit_point(
        &app,
        &TURN_FINISHED_POINT,
        &TurnFinished {
            turn: 1,
            ..finished(&root, &[])
        },
    );
    assert!(ask_turn(&app, &root, "chat-1", 2, "a.md").is_some());
    assert!(vaults.turn_running("main"), "turn 2 is still running");
    // its own finish ends it
    emit_point(
        &app,
        &TURN_FINISHED_POINT,
        &TurnFinished {
            turn: 2,
            ..finished(&root, &[])
        },
    );
    assert!(ask_turn(&app, &root, "chat-1", 2, "a.md").is_none());
    assert!(!vaults.turn_running("main"));
}

/// What a tool writes once its turn is over (a Stop does not end it) is told as that turn's, finished
/// once more: a version of the chat, made also when the next turn runs already.
#[test]
fn a_write_after_the_turns_end_is_a_version_of_its_chat() {
    for next_runs in [false, true] {
        let app = app_with(vec![&Git], &[]);
        let (_dir, root) = baseline_vault(&app);
        let of_turn = |turn: u64, files: &[&str]| TurnFinished {
            turn,
            ..finished(&root, files)
        };
        start_turn_n(&app, &root, "chat-1", 1);
        emit_point(&app, &TURN_FINISHED_POINT, &of_turn(1, &[]));
        if next_runs {
            start_turn_n(&app, &root, "chat-1", 2);
        }
        write(&root, "late.md", "late");
        emit_point(&app, &TURN_FINISHED_POINT, &of_turn(1, &["late.md"]));
        if next_runs {
            emit_point(&app, &TURN_FINISHED_POINT, &of_turn(2, &[]));
        }
        runtime::tick(&desk(&app), later(10));
        let repo = crate::git::Repo::open(&root).unwrap().unwrap();
        let made = &repo.log(None, 1).unwrap()[0].message;
        assert_eq!(made.chat.as_deref(), Some("chat-1"), "{next_runs}");
        assert!(subjects(&root)[0].starts_with("agent("), "{next_runs}");
        assert!(repo.changes().unwrap().is_empty(), "{next_runs}");
    }
}

/// A start hook of turn 1 that comes late, after turn 2's, overwrites nothing of turn 2.
#[test]
fn a_late_start_of_an_older_turn_overwrites_nothing_of_the_newer_one() {
    let app = app_with(vec![&Git], &[]);
    let (_dir, root) = baseline_vault(&app);
    start_turn_n(&app, &root, "chat-1", 2);
    start_turn_n(&app, &root, "chat-1", 1);
    assert!(ask_turn(&app, &root, "chat-1", 2, "a.md").is_some());
    assert!(ask_turn(&app, &root, "chat-1", 1, "a.md").is_none());
}

/// The editor's apply sends an absolute path: the merge must still see the vault-relative one, so a
/// note of a tool folder is the same case in the editor and in the sync.
#[test]
fn merging_text_for_the_editor_reads_the_vault_relative_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let stamped = |updated: &str| {
        format!("---\ncreated_at: 2026-12-01T09:00:00Z\nupdated_at: {updated}\n---\nbody\n")
    };
    let (base, mine, theirs) = (
        stamped("2026-12-10T09:00:00Z"),
        stamped("2026-12-11T09:00:00Z"),
        stamped("2026-12-12T09:00:00Z"),
    );
    let merge = |rel: &str| {
        let path = root.join(rel).to_string_lossy().into_owned();
        commands::merged_text(
            &root,
            &path,
            &base,
            &mine,
            &theirs,
            &crate::note_stamp::Stamping::TEST,
        )
        .unwrap()
        .text
    };
    // a note of the vault: the later updated_at, no conflict
    assert_eq!(merge("Note.md"), Some(theirs.clone()));
    // a skill under `.agents/`: the keys are ordinary properties, both changed: a conflict
    assert_eq!(merge(".agents/skills/x.md"), None);
    // a tool folder's note is merged, as the sync does; its keys are ordinary properties
    assert_eq!(merge(".obsidian/plugins/x/Note.md"), None);
    let one_side = |rel: &str| {
        let path = root.join(rel).to_string_lossy().into_owned();
        commands::merged_text(
            &root,
            &path,
            &base,
            &base,
            &theirs,
            &crate::note_stamp::Stamping::TEST,
        )
        .unwrap()
        .text
    };
    assert_eq!(one_side(".obsidian/Note.md"), Some(theirs.clone()));
    // `.git` and outside the vault: refused
    assert!(commands::merged_text(
        &root,
        &root.join(".git/Note.md").to_string_lossy(),
        &base,
        &mine,
        &theirs,
        &crate::note_stamp::Stamping::TEST,
    )
    .is_err());
    let outside = commands::merged_text(
        &root,
        "/elsewhere/Note.md",
        &base,
        &mine,
        &theirs,
        &crate::note_stamp::Stamping::TEST,
    );
    assert!(outside.is_err());
}
