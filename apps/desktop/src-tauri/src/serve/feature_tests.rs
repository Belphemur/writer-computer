//! What the host serves of the features it runs, on a real [`ServeHost`] composed as
//! `writer serve` composes it (`ServeHost::start_features`): `host.info`, each feature's commands
//! on the two routes of an agent (Writer's tools answered in the app, and `writer <command>` in its
//! shell), the kill switches, the settings and the skill bundle.

use super::*;
use crate::agent::ports::InAppCall;
use crate::cli::{Env, Outcome, EXIT_FAIL, EXIT_OK};
use crate::config::{ConfigValue, Settings};
use crate::control::commands::ControlHost;
use crate::features::host::Host as FeatureHost;
use crate::features::scope::{Kind, Spawner};
use crate::features::{lifecycle, Boot, HostGuard, HostKind, SHIPPED_HOST_PLAN};
use crate::managed_skills::Bundle;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

const CHAT: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

const BASE: &str = "filters:\n  and:\n    - file.inFolder(\"Projects\")\nviews:\n  - type: table\n    name: Open\n    order:\n      - file.name\n      - status\n      - hours\n";
const CHART: &str = r#"{"type":"bar","source":"[[Projects.base#Open]]","x":"status","y":[{"field":"hours","aggregate":"sum"}]}"#;
const DRAWING: &str =
    r#"{"nodes":[{"id":"api","text":"API"},{"id":"db","text":"Store"}],"edges":[["api","db"]]}"#;

/// A running host over a made-up vault, closed when dropped.
pub(super) struct Served {
    pub(super) host: ServeHost,
    pub(super) data: PathBuf,
    pub(super) root: PathBuf,
    pub(super) dir: Arc<tempfile::TempDir>,
    // what a host's features set for the whole process
    _icons: parking_lot::MutexGuard<'static, ()>,
    _device: crate::device::GlobalsGuard,
    _kind: HostGuard,
}

impl Served {
    fn new() -> Self {
        let dir = crate::spawn_identity::tests_support::host_test_tempdir();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(vault.join("Projects")).unwrap();
        for (rel, text) in [
            ("Projects.base", BASE),
            ("Projects/A.md", "---\nstatus: open\nhours: 3\n---\n"),
            ("Projects/B.md", "---\nstatus: done\nhours: 2\n---\n"),
            ("Projects/C.md", "---\nstatus: open\nhours: 5\n---\n"),
            ("Words.md", "This is teh first line.   \nAnd more.\n"),
        ] {
            std::fs::write(vault.join(rel), text).unwrap();
        }
        Self::over(Arc::new(dir), None)
    }

    /// A host over what `dir` holds: its `vault`, and in `writer` the data of an earlier run, if any.
    pub(super) fn over(
        dir: Arc<tempfile::TempDir>,
        secrets: Option<crate::plugin_secrets::PluginSecrets>,
    ) -> Self {
        let icons = crate::icons::TEST_SWITCH.lock();
        let device = crate::device::GlobalsGuard::new();
        let kind = HostGuard::host();
        let (data, vault) = (dir.path().join("writer"), dir.path().join("vault"));
        for folder in [&data, &vault] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let root = vault.canonicalize().unwrap();
        let identity = crate::spawn_identity::tests_support::identity_for_current_user(&data);
        crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
        crate::control::identity::load_or_create(&data).unwrap();
        let settings = Settings::new_with_schema(data.clone(), HostKind::Host).unwrap();
        let host = ServeHost::with_spawn_identity_for_tests(
            data.clone(),
            root.clone(),
            settings,
            secrets,
            Some(identity),
        )
        .unwrap();
        host.start_features(Boot::none());
        // open means scanned, as the host's own readiness does
        let (_, opened) = crate::workspace::open_host_tracked(&host, SERVE_LABEL, &root).unwrap();
        opened
            .recv_timeout(Duration::from_secs(20))
            .unwrap()
            .unwrap();
        Self {
            host,
            data,
            root,
            dir,
            _icons: icons,
            _device: device,
            _kind: kind,
        }
    }

    /// One message to Writer's tools as the agent's own process sends it: the environment and the
    /// link `agent::stdio_transport` makes for a chat.
    fn message(&self, method: &str, params: Value) -> Value {
        let link = self.host.app_link_port().unwrap().link(InAppCall {
            chat: CHAT.into(),
            tool_call: None,
            alive: Arc::new(|| true),
        });
        let env = Env::for_chat(self.data.clone(), CHAT, Spawner::detached(), link);
        let message = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let vault = self.root.to_string_lossy();
        crate::cli::mcp::handle_in_band(&message, &self.root, &env, &vault).unwrap()
    }

    pub(super) fn call(&self, tool: &str, args: Value) -> Result<String, String> {
        let reply = self.message("tools/call", json!({"name":tool,"arguments":args}));
        // a tool that is not served is refused by the protocol, with the reason
        if let Some(why) = reply["error"]["message"].as_str() {
            return Err(why.into());
        }
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool}: {reply}"))
            .to_string();
        match reply["result"]["isError"] == true {
            true => Err(text),
            false => Ok(text),
        }
    }

    pub(super) fn ok(&self, tool: &str, args: Value) -> String {
        self.call(tool, args)
            .unwrap_or_else(|e| panic!("{tool}: {e}"))
    }

    pub(super) fn tools(&self) -> Vec<String> {
        self.message("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// `writer <line>` in the agent's shell, with the host's own data folder.
    pub(super) fn shell(&self, line: &[&str]) -> Outcome {
        let env = Env::for_tests(Some(self.data.clone()));
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        crate::cli::execute(&argv, &self.root, &env)
    }

    fn info(&self) -> Value {
        self.control("host.info", json!({})).unwrap()
    }

    /// One command of the control channel, as a paired desktop's call runs it.
    pub(super) fn control(
        &self,
        command: &str,
        args: Value,
    ) -> Result<Value, crate::ipc::protocol::IpcError> {
        let host = Arc::new(ControlHost::new(
            Arc::new(self.host.clone()),
            self.data.clone(),
            self.root.clone(),
            Vec::new(),
        ));
        let args = match args {
            Value::Object(m) if m.is_empty() => rmpv::Value::Map(Vec::new()),
            args => crate::ipc::protocol::to_wire(&args).unwrap(),
        };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(crate::control::server::dispatch_endpoint(
                crate::control::commands::find(command).unwrap(),
                &host,
                "desk-1",
                args,
                Duration::from_secs(20),
            ))
            .map(crate::cli::cmd_app::wire_to_json)
    }

    fn set(&self, key: &str, value: ConfigValue) {
        self.host.write_global_setting(key, value).unwrap();
    }

    pub(super) fn switch(&self, id: &str, on: bool) {
        self.set(&format!("features.{id}.enabled"), ConfigValue::Bool(on));
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    fn skills(&self) -> Vec<String> {
        let home = FeatureHost::skills_bundle_home(&self.host).unwrap();
        Bundle::open(&home).map_or_else(Vec::new, |b| b.skills().to_vec())
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let until = Instant::now() + crate::close::CLOSE_TOTAL;
        let limit = crate::close::Limit::until(until);
        crate::workspace::close_host(&self.host, SERVE_LABEL, &self.root, limit);
        lifecycle::exit_until(&self.host, until);
        crate::icons::set_enabled(true);
    }
}

pub(super) fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !cond() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One read of each feature that has commands: its tool, the arguments, and the same call in the
/// shell. The files they name are made by [`made`].
fn reads() -> Vec<(&'static str, &'static str, Value, Vec<&'static str>)> {
    let line = |s: &'static str| s.split(' ').collect::<Vec<_>>();
    vec![
        (
            "bases",
            "base_query",
            json!({"path":"Projects.base","view":"Open"}),
            line("base:query path=Projects.base view=Open"),
        ),
        (
            "charts",
            "chart_data",
            json!({"path":"Hours"}),
            line("chart:data path=Hours"),
        ),
        (
            "dataview",
            "dql",
            json!({"query":"LIST FROM \"Projects\""}),
            vec!["dql", "query=LIST FROM \"Projects\""],
        ),
        (
            "excalidraw",
            "excalidraw_read",
            json!({"path":"Map.excalidraw"}),
            line("excalidraw:read path=Map.excalidraw"),
        ),
        (
            "icons",
            "icon_get",
            json!({"path":"Words.md"}),
            line("icon:get path=Words.md"),
        ),
        (
            "lint",
            "lint",
            json!({"path":"Words.md"}),
            line("lint path=Words.md"),
        ),
        (
            "spellcheck",
            "check",
            json!({"path":"Words.md"}),
            line("check path=Words.md"),
        ),
        (
            "tasks",
            "task_edit",
            json!({"ref":"Tasks.md:5","priority":"high"}),
            line("task:edit ref=Tasks.md:5 priority=high"),
        ),
    ]
}

/// The files [`reads`] reads, made through the tools that write.
fn made(s: &Served) {
    s.ok("chart_create", json!({"path":"Hours","spec":CHART}));
    s.ok("excalidraw_create", json!({"path":"Map","spec":DRAWING}));
    s.ok("icon_set", json!({"path":"Words.md","icon":"emoji:✅"}));
    s.ok("task_add", json!({"text":"Call the printer"}));
    // after the front matter with the two dates the write path keeps
    let fifth = s.read("Tasks.md").lines().nth(4).map(str::to_string);
    assert_eq!(fifth.as_deref(), Some("- [ ] Call the printer"));
}

#[test]
fn a_host_reports_starts_and_lists_every_feature_of_its_plan() {
    let s = Served::new();
    assert_eq!(s.info()["features"], json!(SHIPPED_HOST_PLAN));
    let features = s.host.features().unwrap();
    assert_eq!(lifecycle::started_ids(&features), SHIPPED_HOST_PLAN);
    assert!(!features.containment.is_safe_mode());
    let tools = s.tools();
    for (id, tool, ..) in reads() {
        assert!(SHIPPED_HOST_PLAN.contains(&id));
        assert!(tools.iter().any(|t| t == tool), "{tool} is in {tools:?}");
    }
    assert!(!tools.iter().any(|t| t == "project_archive"));
}

#[test]
fn an_agent_of_the_host_reads_and_writes_what_each_feature_understands() {
    let s = Served::new();
    made(&s);
    let rows: Value =
        serde_json::from_str(&s.ok("base_query", json!({"path":"Projects.base","view":"Open"})))
            .unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 3, "{rows}");
    let data: Value =
        serde_json::from_str(&s.ok("chart_data", json!({"path":"Hours","format":"json"}))).unwrap();
    assert_eq!(data["total"], 2, "{data}");
    assert!(data["rows"].to_string().contains('8'), "3 + 5: {data}");
    assert!(s
        .ok("chart_read", json!({"path":"Hours"}))
        .contains("Projects.base#Open"));
    let paths = s.ok(
        "dql",
        json!({"query":"LIST FROM \"Projects\" WHERE status = \"open\"","format":"paths"}),
    );
    assert_eq!(paths.lines().count(), 2, "{paths}");
    assert!(s
        .ok("excalidraw_read", json!({"path":"Map.excalidraw"}))
        .contains("Store"));
    assert!(s.ok("icon_get", json!({"path":"Words.md"})).contains('✅'));
    assert!(s.read(".writer/icons.json").contains('✅'));
    let found = s.ok("lint", json!({"path":"Words.md"}));
    assert!(found.contains("Words.md:1"), "{found}");
    s.ok("lint_fix", json!({"path":"Words.md"}));
    assert!(!s.read("Words.md").contains("line.   \n"));
    let found = s.ok("check", json!({"path":"Words.md"}));
    assert!(found.contains("\"teh\""), "{found}");
    assert!(s.ok("tasks", json!({})).contains("Call the printer"));
    s.ok("task_done", json!({"ref":"Tasks.md:5"}));
    assert!(s.read("Tasks.md").contains("- [x] Call the printer"));
}

/// The shell route (the version history has none on a server: `git_tests.rs`), and the control case: a
/// feature the host does not run is still refused there.
#[test]
fn each_command_runs_in_the_agents_shell_and_one_of_another_feature_does_not() {
    let s = Served::new();
    made(&s);
    for (_, tool, _, line) in reads() {
        let out = s.shell(&line);
        assert_eq!(out.code, EXIT_OK, "{tool}: {}", out.stderr);
        assert!(!out.stdout.trim().is_empty(), "{tool}");
    }
    let refused = "project:archive: the agent feature does not run on a Writer server";
    let out = s.shell(&["project:archive"]);
    assert_eq!(
        (out.code, out.stderr.as_str()),
        (EXIT_FAIL, format!("writer: {refused}\n").as_str())
    );
    assert_eq!(s.call("project_archive", json!({})), Err(refused.into()));
}

#[test]
fn a_switch_turns_each_feature_off_and_on_again_on_the_host() {
    let s = Served::new();
    made(&s);
    for (id, tool, args, line) in reads() {
        s.switch(id, false);
        let off = format!("the {id} feature is turned off");
        let err = s.call(tool, args.clone()).unwrap_err();
        assert!(err.contains(&off), "{tool}: {err}");
        let out = s.shell(&line);
        assert_eq!(out.code, EXIT_FAIL, "{tool}");
        assert!(out.stderr.contains(&off), "{tool}: {}", out.stderr);
        assert!(!s.tools().iter().any(|t| t == tool), "{tool}");
        let live = s.info()["features"].clone();
        assert!(!live.as_array().unwrap().contains(&json!(id)), "{live}");
        s.switch(id, true);
        s.ok(tool, args);
    }
    assert_eq!(s.info()["features"], json!(SHIPPED_HOST_PLAN));
}

/// Drawing an image takes a window: refused in words on both routes and not offered as a tool, and
/// the layer below refuses too. Nothing is written.
#[test]
fn an_image_is_refused_on_a_host_at_every_layer() {
    let s = Served::new();
    made(&s);
    let why = "a Writer server has no window to draw it in; run it on the desktop";
    for (command, tool, path) in [
        ("chart:preview", "chart_preview", "Hours.chart"),
        ("chart:export", "chart_export", "Hours.chart"),
        ("excalidraw:preview", "excalidraw_preview", "Map.excalidraw"),
        ("excalidraw:export", "excalidraw_export", "Map.excalidraw"),
    ] {
        assert!(!s.tools().iter().any(|t| t == tool), "{tool}");
        assert_eq!(s.call(tool, json!({"path":path})), Err(why.into()));
        let out = s.shell(&[command, &format!("path={path}")]);
        assert_eq!(
            (out.code, out.stderr.as_str()),
            (EXIT_FAIL, format!("writer: {why}\n").as_str())
        );
    }
    let link = s.host.app_link_port().unwrap().link(InAppCall {
        chat: CHAT.into(),
        tool_call: None,
        alive: Arc::new(|| true),
    });
    for (command, path) in [
        ("charts:export", "Hours.chart"),
        ("excalidraw:export", "Map.excalidraw"),
    ] {
        let err = link
            .call(
                &Env::for_tests(Some(s.data.clone())),
                command,
                Some(&s.root),
                Default::default(),
                crate::ipc::protocol::to_wire(&json!({"path":path})).unwrap(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("has no windows"), "{err}");
    }
    for image in ["Hours.svg", "Hours.png", "Map.svg", "Map.png"] {
        assert!(!s.root.join(image).exists(), "{image}");
    }
}

/// A value of the setting's type that is not its default.
fn another(def: &crate::config::SettingDef) -> ConfigValue {
    match (def.value_type.as_str(), &def.default) {
        (_, ConfigValue::Bool(b)) => ConfigValue::Bool(!b),
        (_, ConfigValue::List(_)) => ConfigValue::List(vec!["sample".into()]),
        ("enum", d) => ConfigValue::String(
            def.options
                .iter()
                .flatten()
                .find(|o| Some(o.as_str()) != d.as_str())
                .unwrap()
                .clone(),
        ),
        (_, ConfigValue::String(_)) => ConfigValue::String("sample".into()),
        (_, ConfigValue::Number(n)) => ConfigValue::Number(n + 1.0),
    }
}

/// Every setting of a feature of the plan has its default on the host, is written through the host
/// and is read back from the file; a command then follows it.
#[test]
fn the_settings_of_the_plan_go_through_the_host_and_reach_the_commands() {
    let s = Served::new();
    let reload = || Settings::new_with_schema(s.data.clone(), HostKind::Host).unwrap();
    let mut seen = 0;
    let manifests: Vec<_> = crate::features::registry()
        .iter()
        .filter_map(|f| Some((f.manifest().ok()?.id, f.settings_source()?)))
        .filter(|(id, _)| SHIPPED_HOST_PLAN.contains(&id.as_str()))
        .collect();
    let schema = crate::config::settings_schema_with(HostKind::Host);
    for (id, source) in &manifests {
        let source: Value = serde_json::from_str(source).unwrap();
        for entry in source["settings"].as_array().unwrap() {
            let key = entry["key"].as_str().unwrap();
            let def = schema
                .iter()
                .find(|d| d.key == key)
                .unwrap_or_else(|| panic!("{key} of {id} is in the host's schema"));
            assert_eq!(s.host.global_setting(key), Some(def.default.clone()));
            let value = another(def);
            s.set(key, value.clone());
            assert_eq!(s.host.global_setting(key), Some(value.clone()), "{key}");
            assert_eq!(reload().get_global_or_default(key), Some(&value), "{key}");
            s.set(key, def.default.clone());
            seen += 1;
        }
    }
    assert!(seen > 10, "{seen}");

    s.set("tasks.inbox", ConfigValue::String("Inbox.md".into()));
    s.ok("task_add", json!({"text":"Water the plants"}));
    assert!(s.read("Inbox.md").contains("Water the plants"));
    s.set("spellcheck.check-spelling", ConfigValue::Bool(false));
    let found = s.ok("check", json!({"path":"Words.md"}));
    assert!(!found.contains("\"teh\""), "{found}");
    s.set("lint.rules-off", ConfigValue::List(vec!["MD009".into()]));
    let found = s.ok("lint", json!({"path":"Words.md"}));
    assert!(!found.contains("MD009"), "{found}");
}

/// The bundle holds the skills of what is live, so the plan's come with it and leave with a switch.
#[test]
fn the_skill_bundle_of_a_host_holds_the_skills_of_its_plan() {
    let s = Served::new();
    let (of_plan, others): (Vec<_>, Vec<_>) = crate::features::registry()
        .iter()
        .flat_map(|f| {
            let id = f.manifest().unwrap().id;
            f.skills().iter().map(move |s| (id.clone(), s.name))
        })
        .partition(|(id, _)| SHIPPED_HOST_PLAN.contains(&id.as_str()));
    for name in [
        "writer-bases",
        "writer-charts",
        "writer-diagram",
        "writer-excalidraw",
        "writer-lint",
    ] {
        assert!(of_plan.iter().any(|(_, n)| *n == name), "{name}");
    }
    let has = |name: &str| s.skills().iter().any(|n| n == name);
    wait_for("the bundle", || has("writer-cli"));
    for (id, name) in &of_plan {
        assert!(has(name), "{name} of {id}");
    }
    for (id, name) in &others {
        assert!(!has(name), "{name} of {id}");
    }
    s.switch("bases", false);
    wait_for("writer-bases leaves", || !has("writer-bases"));
    assert!(has("writer-charts"));
    s.switch("bases", true);
    wait_for("writer-bases is back", || has("writer-bases"));
}

/// The icons' watch and the checker's state live on the host like in the app; an event has no window
/// to go to and is one debug line.
#[test]
fn the_features_that_start_something_hold_it_in_their_scope_on_a_host() {
    let s = Served::new();
    let features = s.host.features().unwrap();
    let icons = lifecycle::scope_of(&features, "icons").unwrap();
    assert_eq!(icons.live_counts(), [(Kind::Observer, 1)].into());
    assert!(crate::icons::enabled());
    let events = || {
        crate::logging::test_records()
            .iter()
            .filter(|l| l.contains("host event icons:changed for serve"))
            .count()
    };
    let before = events();
    let path = s.root.join(".writer/icons.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    // the watcher starts on its own time: write until it tells
    wait_for("the change is seen", || {
        std::fs::write(&path, r#"{"icons":{"Words.md":{"icon":"emoji:✅"}}}"#).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        events() > before
    });
    s.switch("icons", false);
    assert!(icons.live_counts().is_empty());
    assert!(!crate::icons::enabled());

    let spelling = lifecycle::scope_of(&features, "spellcheck").unwrap();
    let states = spelling.state_weaks();
    assert_eq!(states.len(), 1);
    s.switch("spellcheck", false);
    assert!(states.iter().all(|w| w.upgrade().is_none()));
}

/// A dictionary is downloaded from the app's Settings, which a host does not have: a language
/// without one is said to be missing here, with no page to open.
#[test]
fn a_language_with_no_dictionary_is_named_as_missing_on_the_server() {
    let s = Served::new();
    let said = s.ok("check", json!({"path":"Words.md","lang":"de"}));
    assert_eq!(
        said,
        "Words.md: no dictionary for de on this Writer server\n"
    );
}

/// The host may read what the agent may not: a link the agent put in the vault to a file of the
/// host's own is refused by every command that reads one, and none of its text comes back.
#[cfg(unix)]
#[test]
fn no_command_of_the_plan_reads_through_a_link_out_of_the_vault() {
    let s = Served::new();
    let secret = "sentinel-Kq71";
    let theirs = s.data.join("private");
    std::fs::write(&theirs, format!("- [ ] {secret}\n")).unwrap();
    for (tool, name) in [
        ("base_query", "Leak.base"),
        ("chart_read", "Leak.chart"),
        ("chart_data", "Leak.chart"),
        ("dql", "Leak.md"),
        ("excalidraw_read", "Leak.excalidraw"),
        ("lint", "Leak.md"),
        ("lint_fix", "Leak.md"),
        ("check", "Leak.md"),
    ] {
        let link: &Path = &s.root.join(name);
        if !link.is_symlink() {
            std::os::unix::fs::symlink(&theirs, link).unwrap();
        }
        let err = s.call(tool, json!({"path":name})).unwrap_err();
        assert!(!err.contains(secret), "{tool}: {err}");
    }
    let err = s
        .call("task_edit", json!({"ref":"Leak.md:1","status":"done"}))
        .unwrap_err();
    assert!(!err.contains(secret), "{err}");
    assert_eq!(
        std::fs::read_to_string(&theirs).unwrap(),
        format!("- [ ] {secret}\n")
    );
}
