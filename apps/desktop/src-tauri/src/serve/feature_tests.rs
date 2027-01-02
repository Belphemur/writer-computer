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
use crate::features::scope::{FeatureScope, Kind, Spawner};
use crate::features::{lifecycle, HostGuard, HostKind, SHIPPED_HOST_PLAN};
use crate::managed_skills::Bundle;
use crate::spawn_identity::SpawnIdentity;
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
pub(crate) struct Served {
    pub(crate) host: ServeHost,
    pub(crate) data: PathBuf,
    pub(crate) root: PathBuf,
    pub(super) dir: Arc<tempfile::TempDir>,
    // what a host's features set for the whole process
    _icons: parking_lot::MutexGuard<'static, ()>,
    _device: crate::device::GlobalsGuard,
    _kind: HostGuard,
    _policy: crate::code_files::TestPolicyGuard,
}

impl Served {
    pub(crate) fn new() -> Self {
        Self::over(true, |_| {})
    }

    /// A host in the container (with its agents' own identity and folders) or on a bare machine;
    /// `before` prepares the data folder it starts over.
    pub(crate) fn over(container: bool, before: impl FnOnce(&Path)) -> Self {
        Self::as_identity(before, |identity| container.then_some(identity))
    }

    /// [`Self::over`] with the identity its agents get made from the current user's.
    pub(crate) fn as_identity(
        before: impl FnOnce(&Path),
        identity: impl FnOnce(SpawnIdentity) -> Option<SpawnIdentity>,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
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
        Self::at(Arc::new(dir), before, identity)
    }

    /// The same over what `dir` holds: its `vault`, and in `writer` the data of an earlier run, if
    /// any.
    pub(super) fn at(
        dir: Arc<tempfile::TempDir>,
        before: impl FnOnce(&Path),
        identity: impl FnOnce(SpawnIdentity) -> Option<SpawnIdentity>,
    ) -> Self {
        let icons = crate::icons::TEST_SWITCH.lock();
        let device = crate::device::GlobalsGuard::new();
        let kind = HostGuard::host();
        let policy = crate::code_files::test_policy_guard(Default::default());
        let (data, vault) = (dir.path().join("writer"), dir.path().join("vault"));
        for folder in [&data, &vault] {
            std::fs::create_dir_all(folder).unwrap();
        }
        let root = vault.canonicalize().unwrap();
        let own = crate::spawn_identity::tests_support::host_identity(&data);
        crate::spawn_identity::tests_support::host_identity_dirs(&own).unwrap();
        let identity = identity(own);
        crate::control::identity::load_or_create(&data).unwrap();
        before(&data);
        let mut settings = Settings::new_with_schema(data.clone(), HostKind::Host).unwrap();
        let boot = crate::features::boot(&data, &mut settings);
        let secrets = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::serve::secrets::FileBackend::new(data.join(crate::serve::secrets::SECRETS_FILE)),
        ));
        let host = ServeHost::with_agents(
            data.clone(),
            root.clone(),
            settings,
            Some(secrets.into()),
            identity,
        )
        .unwrap();
        host.start_features(boot).unwrap();
        // open means scanned, as the host's own readiness does
        let (_, opened) = crate::workspace::open_host_tracked(&host, SERVE_LABEL, &root).unwrap();
        opened
            .recv_timeout(crate::test_script::PATIENCE)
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
            _policy: policy,
        }
    }

    /// One message to Writer's tools as the agent's own process sends it: the environment and the
    /// link `agent::stdio_transport` makes for a chat.
    pub(crate) fn message(&self, method: &str, params: Value) -> Value {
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

    pub(crate) fn call(&self, tool: &str, args: Value) -> Result<String, String> {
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

    pub(crate) fn ok(&self, tool: &str, args: Value) -> String {
        self.call(tool, args)
            .unwrap_or_else(|e| panic!("{tool}: {e}"))
    }

    pub(crate) fn tools(&self) -> Vec<String> {
        self.message("tools/list", json!({}))["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap().to_string())
            .collect()
    }

    /// The environment of a chat's process, and so of its shell: made by the function every
    /// backend's process gets it from, on a spawner made as the lifecycle makes an agent feature's.
    pub(crate) fn child_env(&self) -> Vec<(String, String)> {
        let scope = lifecycle::for_agents(FeatureScope::new("a-chat", None), &self.host);
        let bin = self.data.with_file_name("bin");
        crate::agent::env::for_chat(&scope.spawner(), &[], Some(&bin), &self.root)
    }

    /// The copy of the settings that environment names.
    pub(crate) fn published(&self) -> PathBuf {
        let env = self.child_env();
        let named = env
            .iter()
            .find(|(k, _)| k == crate::settings_snapshot::SNAPSHOT_ENV);
        PathBuf::from(&named.unwrap().1)
    }

    /// `writer <line>` in the agent's shell: a process with that environment and nothing else.
    pub(crate) fn shell(&self, line: &[&str]) -> Outcome {
        let (env, _settings) = Env::for_child(&self.child_env());
        assert_ne!(env.data_dir().unwrap(), self.data, "the host's is private");
        let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
        crate::cli::execute(&argv, &self.root, &env)
    }

    pub(crate) fn info(&self) -> Value {
        self.control("host.info", json!({})).unwrap()
    }

    /// One command of the control channel, as a paired desktop's call runs it.
    pub(crate) fn control(
        &self,
        command: &str,
        args: Value,
    ) -> Result<Value, crate::ipc::protocol::IpcError> {
        let host = Arc::new(ControlHost::over(
            Arc::new(self.host.clone()),
            self.data.clone(),
            self.root.clone(),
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
                crate::test_script::PATIENCE,
            ))
            .map(crate::cli::cmd_app::wire_to_json)
    }

    /// The chat store of the running agent, with the ports it was started with.
    pub(crate) fn sessions(&self) -> Arc<crate::agent::session::AgentSessions> {
        let features = self.host.features().unwrap();
        crate::features::agent_sessions(&features).expect("the agent is on")
    }

    /// The gate of a chat of this host: the facts its running agent reads.
    pub(crate) fn chat_gate(&self) -> crate::agent::shell_gate::ShellGate {
        let source = crate::agent::shell_gate::OriginGateSource {
            inner: self.sessions().ports().shell_gate(),
            origin: crate::agent::session::SessionOrigin::HostGateway,
        };
        let (root, cwd) = (self.root.clone(), self.root.clone());
        crate::agent::shell_gate::ShellGate::new(Arc::new(source), root, cwd, false, Vec::new())
    }

    pub(crate) fn set(&self, key: &str, value: ConfigValue) {
        self.host.write_global_setting(key, value).unwrap();
    }

    pub(crate) fn switch(&self, id: &str, on: bool) {
        self.set(&format!("features.{id}.enabled"), ConfigValue::Bool(on));
    }

    pub(crate) fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.root.join(rel)).unwrap()
    }

    pub(crate) fn skills(&self) -> Vec<String> {
        let home = FeatureHost::skills_bundle_home(&self.host).unwrap();
        Bundle::open(&home).map_or_else(Vec::new, |b| b.skills().to_vec())
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let until = Instant::now() + crate::close::CLOSE_TOTAL;
        let limit = crate::close::Limit::until(until);
        self.host.close_socket();
        crate::workspace::close_host(&self.host, SERVE_LABEL, &self.root, limit);
        lifecycle::exit_until(&self.host, until);
        crate::icons::set_enabled(true);
    }
}

pub(crate) fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let end = Instant::now() + crate::test_script::PATIENCE;
    while !cond() {
        assert!(Instant::now() < end, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// One read of each feature that has commands both routes serve (the ones of `agent` and its
/// children are for a chat or a project: `agent_host_tests`): its tool, the arguments, and the same call in the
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

/// The shell route. The version history has none on a server (`git_tests.rs`), and what a host does not
/// run is refused on every route (`cli::mcp`).
#[test]
fn each_command_runs_in_the_agents_shell() {
    let s = Served::new();
    made(&s);
    for (_, tool, _, line) in reads() {
        let out = s.shell(&line);
        assert_eq!(out.code, EXIT_OK, "{tool}: {}", out.stderr);
        assert!(!out.stdout.trim().is_empty(), "{tool}");
    }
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

/// A setting the host writes is what the next command in the shell follows, in the container and on
/// a bare machine, whatever a config file in the child's own folder says.
#[test]
fn the_agents_shell_follows_the_hosts_settings_and_not_a_file_of_its_own() {
    for container in [true, false] {
        let s = Served::over(container, |_| {});
        let (child, _settings) = Env::for_child(&s.child_env());
        let own = child.data_dir().unwrap();
        if container {
            // the agent's folder is a made-up one there; on a bare machine it is the user's own
            std::fs::create_dir_all(&own).unwrap();
            let planted = "tasks.inbox = Planted.md\nfeatures.lint.enabled = true\n";
            std::fs::write(own.join("config"), planted).unwrap();
        }
        s.set("tasks.inbox", ConfigValue::String("Inbox.md".into()));
        s.switch("lint", false);
        let read = |key: &str| crate::config::read_global_value(&own, key);
        assert_eq!(
            read("tasks.inbox"),
            Some(ConfigValue::String("Inbox.md".into()))
        );
        assert_eq!(
            read("features.lint.enabled"),
            Some(ConfigValue::Bool(false))
        );
        assert_eq!(read("tasks.no-such"), None);
        if container {
            let out = s.shell(&["task:add", "text=Water the plants"]);
            assert_eq!(out.code, EXIT_OK, "{}", out.stderr);
            assert!(s.read("Inbox.md").contains("Water the plants"));
            assert!(!s.root.join("Planted.md").exists());
            let out = s.shell(&["lint", "path=Words.md"]);
            assert_eq!(
                (out.code, out.stderr.as_str()),
                (
                    EXIT_FAIL,
                    "writer: lint: the lint feature is turned off (features.lint.enabled); only the server's owner can turn it on, in its config file\n"
                )
            );
        }
    }
}

/// Settings that cannot be read are not the defaults: every command is refused, a core one too, no
/// tool is offered, and the next write of a setting brings them back.
#[test]
fn a_copy_of_the_settings_that_cannot_be_read_refuses_every_command() {
    let s = Served::new();
    let copy = s.published();
    let refused = |line: &[&str]| {
        let out = s.shell(line);
        let why = "the Writer server's settings cannot be read, so nothing was run";
        assert_eq!(out.code, EXIT_FAIL, "{line:?}");
        assert!(out.stdout.is_empty(), "{line:?}");
        assert_eq!(out.stderr, format!("writer: {}: {why}\n", line[0]));
    };
    for broken in [
        Some("{oops"),
        Some("{}"),
        Some(""),
        Some(r#"{"version":2,"settings":{}}"#),
        None,
    ] {
        match broken {
            Some(text) => std::fs::write(&copy, text).unwrap(),
            None => std::fs::remove_file(&copy).unwrap(),
        }
        refused(&["lint", "path=Words.md"]);
        refused(&["read", "path=Words.md"]);
        let (env, _settings) = Env::for_child(&s.child_env());
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        let reply = crate::cli::mcp::handle_in_band(&list, &s.root, &env, "").unwrap();
        assert_eq!(reply["result"]["tools"], json!([]));
        assert!(!crate::features::cli_enabled(&s.data, "lint"));
    }
    s.set("tasks.inbox", ConfigValue::String("Inbox.md".into()));
    assert_eq!(s.shell(&["read", "path=Words.md"]).code, EXIT_OK);
    // a child the host names no copy to knows nothing either
    let mut vars = s.child_env();
    vars.retain(|(k, _)| k != crate::settings_snapshot::SNAPSHOT_ENV);
    let (env, _settings) = Env::for_child(&vars);
    let line = ["read".to_string(), "path=Words.md".to_string()];
    assert_eq!(crate::cli::execute(&line, &s.root, &env).code, EXIT_FAIL);
}

/// The socket of the agents' `writer` commands is the desktop's own, in the folder a child is told:
/// one Writer on a data folder, no window behind it, no secret through it, and gone once it is closed.
#[test]
fn the_agents_socket_is_the_desktops_where_a_child_looks_for_it() {
    use crate::ipc::{client, endpoint, protocol};
    for container in [true, false] {
        let s = Served::over(container, |_| {});
        let dir = {
            let (_env, _settings) = Env::for_child(&s.child_env());
            crate::settings_snapshot::host_dir().unwrap()
        };
        let folder = match s.host.spawn_identity() {
            Some(identity) => identity.shared_dir,
            None => s.data.clone(),
        };
        assert_eq!(dir, folder);
        assert!(endpoint::socket_path(&dir).exists() && endpoint::token_path(&dir).exists());
        let out = s.shell(&["status"]);
        assert_eq!(out.code, EXIT_OK, "{}", out.stderr);
        assert!(out.stdout.contains("is running"), "{}", out.stdout);

        let refused = |command: &str, args: Value| {
            let answer = client::call(
                &dir,
                command,
                s.root.to_str(),
                &Default::default(),
                protocol::to_wire(&args).unwrap(),
                crate::test_script::PATIENCE,
            );
            match answer {
                Err(client::ClientError::Remote(e)) => (e.code, e.message),
                other => panic!("{command}: {other:?}"),
            }
        };
        let (_, why) = refused("open", json!({"path": "Words.md"}));
        assert!(why.contains("no window"), "{why}");
        let put = json!({"key": "gateway.access-token", "value": "x"});
        assert_eq!(refused("secrets.put", put).0, "unknown_command");

        let second = s.host.open_socket().unwrap_err();
        assert_eq!(second, "another Writer is running on this data folder");
        assert_eq!(s.shell(&["status"]).code, EXIT_OK, "the first one's stays");
        s.host.close_socket();
        assert!(!endpoint::socket_path(&dir).exists() && !endpoint::token_path(&dir).exists());
        let out = s.shell(&["status"]);
        assert_eq!(out.code, crate::cli::EXIT_NOT_RUNNING, "{}", out.stdout);
    }
}

/// What Python can do is said in one line, the same to the desktop and to the agents.
#[test]
fn the_host_says_what_python_can_do() {
    let s = Served::new();
    let said = s.info()["python"].as_str().unwrap().to_string();
    let (_env, _settings) = Env::for_child(&s.child_env());
    let told = crate::settings_snapshot::python().unwrap();
    assert!(!said.is_empty());
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    if crate::pysandbox::runtime_found(&Default::default(), &find) {
        // the setting `agent.python.network` is off here: no online run is promised
        assert_eq!(said, told.with_network(false).label());
        assert!(!said.starts_with("online"), "{said}");
    }
}

/// The agents are told again once the machine can do something else than when the server started.
#[test]
fn the_agents_hear_of_a_python_that_changed() {
    let s = Served::new();
    let copy = s.published();
    let now = std::fs::read_to_string(&copy).unwrap();
    let mut old: Value = serde_json::from_str(&now).unwrap();
    old["host"]["python"] = json!({"runs": "nothing", "why": "as it was at the start"});
    std::fs::write(&copy, old.to_string()).unwrap();
    s.info();
    let again: Value = serde_json::from_str(&std::fs::read_to_string(&copy).unwrap()).unwrap();
    let before: Value = serde_json::from_str(&now).unwrap();
    assert_eq!(again["host"], before["host"]);
}

/// A server whose agents' folder is too deep for a socket runs, and says what they miss.
#[test]
fn a_server_with_no_socket_runs_and_says_so() {
    let s = Served::as_identity(
        |_| {},
        |mut identity| {
            identity.shared_dir = identity.shared_dir.join("x".repeat(100));
            Some(identity)
        },
    );
    let warning = s.info()["warning"].as_str().unwrap().to_string();
    assert!(warning.contains("only part of Writer's tools"), "{warning}");
    assert!(warning.contains("too long for a socket"), "{warning}");
    assert_eq!(s.shell(&["read", "path=Words.md"]).code, EXIT_OK);
    let out = s.shell(&["status"]);
    assert_eq!(out.code, crate::cli::EXIT_NOT_RUNNING, "{}", out.stdout);
}

/// The agent may read the copy: settings both hosts know, no secret, and nothing of the gateway's.
#[test]
fn the_copy_of_the_settings_holds_settings_only() {
    let s = Served::new();
    let secret = "sentinel-Zp42";
    let secrets = crate::serve::secrets::FileBackend::new(s.data.join("secrets.json"));
    crate::plugin_secrets::PluginSecrets::new(Box::new(secrets))
        .feature_set("features.git.token", secret)
        .unwrap();
    s.set(
        "gateway.homeserver",
        ConfigValue::String("https://m.example".into()),
    );
    s.set("tasks.inbox", ConfigValue::String("Inbox.md".into()));
    let text = std::fs::read_to_string(s.published()).unwrap();
    assert!(text.contains("Inbox.md"));
    // the failure names the position, never the value: the first one stands for a secret
    for (nth, absent) in [
        secret,
        "m.example",
        "gateway.homeserver",
        "gateway.allowlist",
    ]
    .into_iter()
    .enumerate()
    {
        assert!(!text.contains(absent), "value {nth} is in the copy");
    }
    let copy: Value = serde_json::from_str(&text).unwrap();
    let schema = crate::config::settings_schema_with(HostKind::Host);
    for key in copy["settings"].as_object().unwrap().keys() {
        assert!(schema.iter().any(|d| d.key == *key), "{key}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(s.published())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o600);
    }
}

/// A host whose last run died in a feature starts without it: `boot` turns the switch off before
/// the settings are applied, so the feature, its core state and its commands are all off.
#[test]
fn a_feature_the_last_run_crashed_in_is_off_from_the_start() {
    let s = Served::over(true, |data| {
        crate::features::recovery::Files::new(data).write_inside(
            &crate::features::recovery::Marker {
                id: "icons".into(),
                boundary: "setup".into(),
                pid: std::process::id().wrapping_add(100_000),
                at: 1,
                setting: None,
                run: "previous-run".into(),
            },
        );
    });
    let features = s.host.features().unwrap();
    let started = lifecycle::started_ids(&features);
    let mut rest = SHIPPED_HOST_PLAN.to_vec();
    rest.retain(|id| *id != "icons");
    assert_eq!(started, rest);
    assert!(!crate::icons::enabled(), "its core state is off");
    let off = "the icons feature is turned off";
    let err = s.call("icon_get", json!({"path":"Words.md"})).unwrap_err();
    assert!(err.contains(off), "{err}");
    let out = s.shell(&["icon:get", "path=Words.md"]);
    assert!(out.stderr.contains(off), "{}", out.stderr);
}

/// The agent can make a file as large as it likes without filling the disk; the host does not read
/// it into memory for any command that names it.
#[test]
fn a_huge_file_is_refused_by_every_command_that_reads_one() {
    let s = Served::new();
    for (tool, name) in [
        ("lint", "Huge.md"),
        ("lint_fix", "Huge.md"),
        ("check", "Huge.md"),
        ("base_query", "Huge.base"),
        ("chart_read", "Huge.chart"),
        ("excalidraw_read", "Huge.excalidraw"),
    ] {
        let file = std::fs::File::create(s.root.join(name)).unwrap();
        file.set_len(crate::code_files::max_read_bytes() + 1)
            .unwrap();
        let err = s.call(tool, json!({"path":name})).unwrap_err();
        assert!(err.contains("large"), "{tool}: {err}");
    }
    let err = s
        .call("task_edit", json!({"ref":"Huge.md:1","status":"done"}))
        .unwrap_err();
    assert!(err.contains("large"), "{err}");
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

/// What a host of a test does with the code-files policy is that test's own: the tests that run
/// beside it read the policy of the process, and another host's settings do not reach this one.
#[test]
fn a_hosts_code_files_policy_stays_in_its_test() {
    let code = || crate::code_files::with_policy(|p| p.code);
    let s = Served::new();
    s.switch("code-files", false);
    assert!(!code());
    let beside = std::thread::spawn(move || {
        let before = code();
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::new(dir.path().to_path_buf()).unwrap();
        crate::features::apply_settings(&settings);
        (before, code())
    });
    assert_eq!(beside.join().unwrap(), (true, true));
    s.set("files.show-images", ConfigValue::Bool(false));
    assert!(crate::code_files::with_policy(|p| !p.code && !p.show_images));
}
