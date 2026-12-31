use super::*;
use crate::agent::api::{UserSkillsAsk, SKILL_SCRIPT, USER_SKILLS};
use crate::agent::claude_adapter::ClaudeAdapter;
use crate::agent::skills::user_skills_folder;
use crate::agent::skills_wiring::{launch_text, SkillsAdapter};
use crate::features::Features;
use crate::features::Manifest;
use crate::skills_state::{self, Switches};
use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::test::{mock_builder, MockRuntime};
use tauri::Manager;

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

#[test]
fn the_manifest_names_exactly_what_the_feature_contributes_and_nests_under_agent() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
    let names = |key: &str| -> BTreeSet<String> {
        raw["rust"][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let cli: BTreeSet<String> = cli::COMMANDS.iter().map(|c| c.name.to_string()).collect();
    assert_eq!(names("cliCommands"), cli);
    assert_eq!(
        names("skills"),
        SKILLS.iter().map(|s| s.name.to_string()).collect()
    );
    assert!(cli::COMMANDS
        .iter()
        .all(|c| c.feature == Some("skills") && c.group == "Skills"));
    assert_eq!(manifest().id, "skills");
    assert_eq!(manifest().parent.as_deref(), Some("agent"));
    assert!(manifest().extends.iter().any(|p| p == USER_SKILLS.id));
    assert_eq!(USER_SKILLS.owner, "agent");
}

/// The parent the manifest names: a feature is live only while its parent is, so the app of the
/// test has one (the real Agent is far heavier and nothing here needs it).
struct Mother;
impl Feature for Mother {
    fn manifest_source(&self) -> &'static str {
        r#"{"id":"agent","name":"Agent"}"#
    }
}

fn scope_state<T: Send + Sync + 'static>(app: &tauri::App<MockRuntime>) -> Arc<T> {
    crate::features::state_of::<MockRuntime, T>(app.handle(), ID).expect("the feature runs")
}

fn app_with(off: &[&str]) -> (tauri::App<MockRuntime>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let switches: Vec<(&str, bool)> = off.iter().map(|k| (*k, false)).collect();
    let settings = crate::features::tests::settings_with(dir.path(), &switches);
    let features: Vec<&'static dyn Feature> = vec![&Mother, &Skills];
    let mut app = mock_builder()
        .setup(move |app| {
            app.manage(crate::state::AppState::new());
            crate::features::install_features(app.handle(), features, &settings);
            Ok(())
        })
        .build(crate::features::ipc_tests::test_context())
        .expect("the app builds");
    #[allow(deprecated)]
    app.run_iteration(|_, _| {});
    (app, dir)
}

/// The point is the agent's, the feature answers it with the switches while it runs and the answer
/// goes when it stops; off from the start it is never answered.
#[test]
fn user_skills_are_asked_of_the_feature_and_nothing_answers_while_it_is_off() {
    let (app, _dir) = app_with(&[]);
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    assert!(points.extended_by(USER_SKILLS.id, "skills"));
    let vault = tempfile::tempdir().unwrap();
    skills_state::set_vault(vault.path(), ".agents/skills/a", false).unwrap();
    let ask = UserSkillsAsk {
        root: vault.path().to_path_buf(),
    };
    let answer = points.ask(&USER_SKILLS, &ask).expect("the feature answers");
    assert!(answer.vault.contains(".agents/skills/a"));
    crate::features::stop_feature(app.handle(), "skills", true);
    assert_eq!(points.contributors(USER_SKILLS.id), 0);
    assert!(points.ask(&USER_SKILLS, &ask).is_none());
    let (off, _d) = app_with(&["features.skills.enabled"]);
    assert_eq!(
        off.state::<Arc<Features>>()
            .points
            .contributors(USER_SKILLS.id),
        0
    );
    assert!(off
        .state::<Arc<Features>>()
        .points
        .ask(&USER_SKILLS, &ask)
        .is_none());
}

/// Every way the feature ends closes its two queues, the ones that never call `Feature::stop` (a
/// failure, the app's exit) included; the links in `.claude/skills` are for Claude Code outside
/// Writer, so only the switch takes them away.
#[cfg(unix)]
#[test]
fn every_end_of_the_feature_closes_its_queues_and_only_the_switch_removes_the_links() {
    use crate::managed_skills::claude_folder as links;
    use std::sync::mpsc::{channel, TryRecvError};
    type End = fn(&tauri::App<MockRuntime>);
    let ends: [(&str, End, bool); 3] = [
        (
            "a failure",
            |a| crate::features::stop_feature(a.handle(), "skills", false),
            true,
        ),
        (
            "the exit",
            |a| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
                crate::features::exit_until(a.handle(), until)
            },
            true,
        ),
        (
            "the switch",
            |a| crate::features::stop_feature(a.handle(), "skills", true),
            false,
        ),
    ];
    for (name, end, links_stay) in ends {
        let (app, _dir) = app_with(&[]);
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        fs::create_dir_all(root.join(".agents/skills/a")).unwrap();
        links::sync(&root, "", &["a".to_string()], false).unwrap();
        app.state::<crate::state::AppState>()
            .get_or_create("main")
            .replace_workspace_root(root.clone());
        // this test's own threads in place of the feature's: what a queue still reaches is seen
        let (jobs_tx, jobs) = channel();
        scope_state::<trust::Jobs>(&app).start(jobs_tx);
        let (asks_tx, asks) = channel();
        let queue = scope_state::<claude_folder::Queue>(&app);
        queue.start(asks_tx);
        end(&app);
        assert_eq!(jobs.try_recv().err(), Some(TryRecvError::Disconnected));
        assert_eq!(asks.try_recv(), Err(TryRecvError::Disconnected), "{name}");
        let data = tempfile::tempdir().unwrap();
        assert!(
            queue.refresh(&root, data.path(), &[], false).is_none(),
            "{name}"
        );
        assert_eq!(links::has_marker(&root, ""), links_stay, "{name}");
    }
}

/// A feature that was stopped and starts again has both queues open again.
#[test]
fn a_restarted_feature_has_its_queues_open_again() {
    let (app, _dir) = app_with(&[]);
    crate::features::stop_feature(app.handle(), "skills", true);
    crate::features::start_feature(app.handle(), &Skills).unwrap();
    let vault = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    assert!(scope_state::<claude_folder::Queue>(&app)
        .refresh(vault.path(), data.path(), &[], false)
        .is_some());
}

/// A `run_python` call that is a skill's script is asked of the feature through the agent's point;
/// the answer goes when the feature stops and is never there while it is off, so `run_python` runs
/// as it always did.
#[test]
fn a_skill_script_is_asked_of_the_feature_and_nothing_answers_while_it_is_off() {
    use super::script::tests::{ask, skill};
    use crate::ipc::ToolRoute;
    assert!(manifest().extends.iter().any(|p| p == SKILL_SCRIPT.id));
    assert_eq!(SKILL_SCRIPT.owner, "agent");
    let (app, _dir) = app_with(&[]);
    let fs = app.state::<Arc<Features>>();
    let points = &fs.points;
    assert!(points.extended_by(SKILL_SCRIPT.id, "skills"));
    let h = super::ipc::tests::run_in_app::host(false, false);
    skill(&h.vault, "", "echo hello\n");
    let by_file = ask(
        &h,
        ToolRoute::Agent,
        "exec(open('.agents/skills/echoer/scripts/run.py').read())",
        &[],
        &[],
    );
    let Some(crate::agent::api::SkillScriptReply::Done(answer)) =
        points.ask(&SKILL_SCRIPT, &by_file)
    else {
        panic!("the feature answers with a refusal");
    };
    assert!(!answer.ok && answer.text.contains("call skill_run skill=`echoer`"));
    // a call that is no skill's script has no answer, and neither has one while the feature is off
    let plain = ask(&h, ToolRoute::Agent, "print(1)", &[], &[]);
    assert!(points.ask(&SKILL_SCRIPT, &plain).is_none());
    crate::features::stop_feature(app.handle(), "skills", true);
    assert_eq!(points.contributors(SKILL_SCRIPT.id), 0);
    assert!(points.ask(&SKILL_SCRIPT, &by_file).is_none());
    let (off, _d) = app_with(&["features.skills.enabled"]);
    assert_eq!(
        off.state::<Arc<Features>>()
            .points
            .contributors(SKILL_SCRIPT.id),
        0
    );
    assert!(off
        .state::<Arc<Features>>()
        .points
        .ask(&SKILL_SCRIPT, &by_file)
        .is_none());
}

/// Skills off holds the three tools, the paragraph and only its own bundled skill; Python's stays.
#[test]
fn the_switch_takes_the_tools_the_guidance_and_the_skill_and_leaves_the_other_features() {
    let dir = tempfile::tempdir().unwrap();
    let find = |_: &str| -> Option<PathBuf> { None };
    let features: Vec<&'static dyn Feature> = vec![&Skills];
    let on = crate::features::guidance::collect(&features, dir.path(), &find);
    assert!(on.text().unwrap().contains("skill_list"));
    assert!(on.shell_denied.is_empty());
    assert!(
        on.shell_route_text().contains("skill_run"),
        "the hint is there while it is on"
    );
    fs::write(
        dir.path().join("config"),
        "features.skills.enabled = false\n",
    )
    .unwrap();
    let off = crate::features::guidance::collect(&features, dir.path(), &find);
    assert!(off.is_empty() && off.shell_route_text().is_empty());
    assert!(!crate::features::cli_enabled(dir.path(), "skills"));
    let held = crate::features::held_skills(|m| m.id != "skills");
    assert_eq!(held, ["writer-skills"]);
    // the agent's own switch takes it too (nesting)
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("config"),
        "features.agent.enabled = false\n",
    )
    .unwrap();
    assert!(!crate::features::cli_enabled(dir.path(), "skills"));
}

#[test]
fn the_guidance_follows_the_setting_the_file_holds() {
    let dir = tempfile::tempdir().unwrap();
    let g = guidance::of(dir.path()).unwrap().text().unwrap();
    assert!(g.contains("Create it?"));
    fs::write(
        dir.path().join("config"),
        "agent.skills.auto-create = automatic\n",
    )
    .unwrap();
    let g = guidance::of(dir.path()).unwrap().text().unwrap();
    assert!(g.contains("without asking first"));
}

#[test]
fn the_skill_teaches_the_tools_without_naming_a_backend() {
    let text = SKILLS[0].files[0].content;
    let report = crate::skills_spec::check("writer-skills", text, true);
    assert!(report.findings.is_empty(), "{:?}", report.findings);
    for tool in [
        "skill_list",
        "skill_create",
        "skill_update",
        "run_python",
        "--dry-run",
    ] {
        assert!(text.contains(tool), "{tool}");
    }
    for backend in ["claude", "opencode", "mcp__"] {
        assert!(!text.to_lowercase().contains(backend), "{backend}");
    }
}

/// The skill teaches a skill's run time the one way it is set (its own `run_timeout`, never a
/// `skill_run` parameter), with the most from the constant: static text, so raising the most fails
/// here until the text says it.
#[test]
fn the_skill_teaches_a_skills_run_time_with_the_constants_most() {
    let text = SKILLS[0].files[0].content;
    let max = crate::pysandbox::MAX_TIMEOUT_SECS;
    assert!(text.contains("`run_timeout`"), "the parameter");
    assert!(
        text.contains(&format!("at most {max}, {} minutes", max / 60)),
        "the most"
    );
    assert!(text.contains(&format!(
        "may take {} seconds",
        crate::pysandbox::DEFAULT_TIMEOUT_SECS
    )));
    assert!(text.contains("`skill_run` takes no timeout of its own"));
}

// ---- reach: a skill gets to both backends through their adapters, or to neither ------------------

fn write_skill(root: &std::path::Path, base: &str, name: &str, fm_name: &str) {
    let d = root.join(base).join(".agents/skills").join(name);
    fs::create_dir_all(d.join("scripts")).unwrap();
    fs::write(
        d.join("SKILL.md"),
        format!("---\nname: {fm_name}\ndescription: Does a thing. Use when asked.\n---\n\nbody\n"),
    )
    .unwrap();
}

/// What each backend's launch carries for the folder `agent_start` makes, and the folder itself.
fn reach(
    root: &std::path::Path,
    data: &std::path::Path,
    switches: &Switches,
) -> (Vec<String>, String, String) {
    let folder = user_skills_folder(data, root, None, None, switches, &ClaudeAdapter)
        .unwrap()
        .folder;
    let Some(f) = folder else {
        return (Vec::new(), String::new(), String::new());
    };
    let claude = launch_text(&ClaudeAdapter.launch_user_skills(&f));
    let opencode =
        launch_text(&crate::features::opencode::adapter::OpencodeAdapter.launch_user_skills(&f));
    let linked: Vec<String> = fs::read_dir(f.skills_dir())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    (linked, claude, opencode)
}

#[cfg(unix)]
#[test]
fn a_valid_skill_reaches_claude_and_opencode_off_or_invalid_it_reaches_neither() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("vault");
    let data = t.path().join("data");
    fs::create_dir_all(&root).unwrap();
    let root = root.canonicalize().unwrap();
    write_skill(&root, "", "good", "good");
    write_skill(&root, "", "switched-off", "switched-off");
    write_skill(&root, "", "broken", "not-its-folder");
    let mut sw = Switches::default();
    skills_state::set_vault(&root, ".agents/skills/switched-off", false).unwrap();
    sw.vault = skills_state::read_vault(&root);

    let (linked, claude, opencode) = reach(&root, &data, &sw);
    assert_eq!(linked, ["good"]);
    // Claude: a second plugin directory; OpenCode: a config `skills` path; the same folder
    assert!(claude.starts_with("--plugin-dir\n"));
    let folder = claude.lines().nth(1).unwrap();
    assert!(opencode.contains(&format!("{folder}/skills")), "{opencode}");
    // the link points at the skill, nothing was written into the vault for it
    let target = fs::read_link(PathBuf::from(folder).join("skills/good")).unwrap();
    assert_eq!(target, root.join(".agents/skills/good"));
    assert!(!root.join(".claude").exists());
    for e in walk(&root) {
        assert!(
            !fs::symlink_metadata(&e).unwrap().file_type().is_symlink(),
            "{e:?}"
        );
    }

    // everything off or invalid: neither backend gets a folder
    let mut all_off = sw.clone();
    all_off.vault = {
        skills_state::set_vault(&root, ".agents/skills/good", false).unwrap();
        skills_state::read_vault(&root)
    };
    assert_eq!(reach(&root, &data, &all_off).0, Vec::<String>::new());
    // the validator, not the switch, keeps the broken one out: it is listed with its finding
    let listed =
        crate::agent::skills::inventory(&root, &[], None, None, &Switches::default()).unwrap();
    let broken = listed.iter().find(|s| s.name == "broken").unwrap();
    assert!(broken.findings.iter().any(|f| f.code == "name-folder"));
    assert!(broken.enabled && !broken.handed());
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in fs::read_dir(dir).unwrap().flatten() {
        out.push(e.path());
        if e.file_type().unwrap().is_dir() {
            out.extend(walk(&e.path()));
        }
    }
    out
}

/// The switch writes `.writer/skills.json` and nothing else; a global switch goes to the app data
/// folder; SKILL.md stays as it was.
#[test]
fn a_switch_touches_only_its_file() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().join("vault");
    let data = t.path().join("data");
    fs::create_dir_all(&root).unwrap();
    write_skill(&root, "", "a", "a");
    let md = root.join(".agents/skills/a/SKILL.md");
    let before = fs::read_to_string(&md).unwrap();
    let files_before = walk(&root);
    skills_state::set_vault(&root, ".agents/skills/a", false).unwrap();
    let new: Vec<_> = walk(&root)
        .into_iter()
        .filter(|p| !files_before.contains(p))
        .collect();
    assert_eq!(
        new,
        [root.join(".writer"), root.join(".writer/skills.json")]
    );
    assert_eq!(fs::read_to_string(&md).unwrap(), before);
    fs::create_dir_all(&data).unwrap();
    skills_state::set_global(&data, "g", false).unwrap();
    assert!(data.join("skills/global-off.json").is_file());
    assert_eq!(walk(&root).len(), files_before.len() + 2);
}

/// The agent's tools: a finding writes nothing, a write is never offered a delete or a switch, the
/// result names secrets and never a value.
#[test]
fn the_tools_write_only_through_the_validator_and_have_no_delete_or_switch() {
    let names: Vec<&str> = cli::COMMANDS.iter().map(|c| c.name).collect();
    assert_eq!(
        names,
        ["skill_list", "skill_create", "skill_update", "skill_run"]
    );
    for forbidden in ["delete", "remove", "enable", "disable", "switch", "off"] {
        assert!(names.iter().all(|n| !n.contains(forbidden)), "{forbidden}");
    }
    let params = |n: &str| -> Vec<&str> {
        cli::COMMANDS
            .iter()
            .find(|c| c.name == n)
            .unwrap()
            .params
            .iter()
            .map(|p| p.name)
            .collect()
    };
    // secrets are a list of names: there is no parameter that could carry a value
    for n in ["skill_create", "skill_update"] {
        assert!(params(n).contains(&"secrets"));
    }
    // and no tool takes a value of one, nor lets the agent name the secrets a run uses: the run's
    // secrets are the skill's own declared ones
    for c in cli::COMMANDS {
        assert!(!c
            .params
            .iter()
            .any(|p| p.name.contains("value") || p.name.contains("token")));
    }
    assert!(!params("skill_run").iter().any(|p| p.contains("secret")));
}

#[test]
fn settings_lists_one_row_per_skill_with_the_claude_twin_beside_it() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    for (base, name) in [
        (".agents/skills", "pair"),
        (".claude/skills", "pair"),
        (".claude/skills", "solo"),
    ] {
        let d = root.join(base).join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: x\n---\nbody\n"),
        )
        .unwrap();
    }
    let inv = core::inventory(
        &root,
        None,
        None,
        None,
        &|_| None,
        &|all, bundled| crate::agent::skills::native_refusals(all, bundled),
        &|_| None,
    )
    .unwrap();
    let mut names: Vec<(&str, bool)> = inv
        .rows
        .iter()
        .map(|r| (r.skill.name.as_str(), r.skill.native))
        .collect();
    names.sort();
    assert_eq!(names, [("pair", false), ("solo", true)]);
    let pair = &inv
        .rows
        .iter()
        .find(|r| r.skill.name == "pair")
        .unwrap()
        .skill;
    assert_eq!(pair.dir, ".agents/skills/pair");
    assert_eq!(
        pair.also_in_claude.as_ref().map(|t| t.relation),
        Some(crate::agent::skills::TwinRelation::Same)
    );
}

/// The rows say what the active backend refuses: a pair whose `.claude` copy is invalid holds the
/// handed skill back for Claude (it refuses the name), not for a backend that hands everything.
#[test]
fn the_held_back_line_follows_the_active_backends_refusals() {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let write = |base: &str, description: &str| {
        let d = root.join(base).join("x");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: x\ndescription: {description}\n---\nbody\n"),
        )
        .unwrap();
    };
    write(".agents/skills", "does a thing");
    // the `.claude` copy differs and has no description: invalid
    write(".claude/skills", "");
    let held = |refusals: &dyn Fn(
        &[crate::agent::skills::DiskSkill],
        &[String],
    ) -> crate::agent::skills::Refusals| {
        let inv = core::inventory(&root, None, None, None, &|_| None, refusals, &|_| None).unwrap();
        inv.rows
            .iter()
            .find(|r| !r.skill.native)
            .unwrap()
            .skill
            .held_back
            .clone()
    };
    assert_eq!(
        held(&|all, b| crate::agent::skills::native_refusals(all, b)).as_deref(),
        Some("the .claude copy is invalid")
    );
    // a backend that hands everything and refuses by rule: the handed twin is not held back
    assert_eq!(
        held(&|all, b| crate::agent::skills::name_keyed_refusals(all, b)),
        None
    );
}
