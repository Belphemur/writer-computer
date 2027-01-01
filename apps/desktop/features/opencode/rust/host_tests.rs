//! OpenCode on a headless host, over a real [`crate::serve::ServeHost`] composed as `writer serve` composes
//! it: the backend behind the gateway's own agent port, a process only once something asks, the files
//! and the environment that process gets, Writer's tools as its `writer` commands see them, and the
//! end of the process with the vault and with the host. The program is a script in a temporary
//! folder that stands for `opencode`; the server it announces is the fake one of the feature's own
//! tests. No real CLI and no network.
#![cfg(unix)]

use super::fake_server_tests::FakeServer;
use super::opencode_api::MIN_VERSION;
use crate::agent::cli_launcher::{self, LAUNCHER_NAME};
use crate::cli::{Env, Outcome, EXIT_FAIL, EXIT_OK};
use crate::config::ConfigValue;
use crate::features::gateway::core::agent::{AgentOpen, AgentPort, HostMessage};
use crate::features::gateway::host_agent::HostAgent;
use crate::features::host::Host;
use crate::features::lifecycle;
use crate::serve::feature_tests::{wait_for, Served};
use crate::serve::SERVE_LABEL;
use crate::settings_snapshot::SNAPSHOT_ENV;
use crate::spawn_identity::tests_support::host_identity;
use crate::test_script::{write_program, Gate, HANG};
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

type Vars = Vec<(String, String)>;

fn var<'a>(env: &'a Vars, name: &str) -> Option<&'a str> {
    let (_, v) = env.iter().find(|(k, _)| k == name)?;
    Some(v)
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The program: it answers `--version`, writes its environment next to itself, waits at the gate for
/// the port the test's server listens on, says the ready line and stays.
struct Program {
    path: PathBuf,
    gate: Arc<Gate>,
}

impl Program {
    fn in_folder(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("opencode");
        let gate = Arc::new(Gate::new(path.with_extension("gate")));
        let script = format!(
            r#"#!/bin/sh
me=$0
[ "$1" = "--version" ] && {{ echo "{MIN_VERSION}"; exit 0; }}
echo $$ > "$me.pid"
env > "$me.env"
: > "$me.started"
{wait} || exit 1
read -r port < "$me.port"
echo "server listening on http://127.0.0.1:$port"
{HANG}
"#,
            wait = gate.wait()
        );
        write_program(&path, &script);
        Self { path, gate }
    }

    fn file(&self, ext: &str) -> PathBuf {
        PathBuf::from(format!("{}.{ext}", self.path.display()))
    }

    fn was_started(&self) -> bool {
        self.file("pid").exists()
    }

    /// Answers the next start from another thread, as the program's own server would.
    fn serve(&self) -> std::thread::JoinHandle<(Vars, Arc<FakeServer>)> {
        let (env, started, port) = (self.file("env"), self.file("started"), self.file("port"));
        let gate = Arc::clone(&self.gate);
        std::thread::spawn(move || {
            wait_for("the program starts", || started.exists());
            let vars: Vars = std::fs::read_to_string(&env)
                .unwrap()
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let server = FakeServer::of_env(MIN_VERSION, &vars);
            std::fs::write(&port, format!("{}\n", server.port)).unwrap();
            gate.open();
            (vars, server)
        })
    }

    fn runs(&self) -> bool {
        let pid = std::fs::read_to_string(self.file("pid")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        // SAFETY: signal 0 only asks whether the process is there.
        unsafe { libc::kill(pid, 0) == 0 }
    }
}

/// A host with the program where its agents' programs are: their own folder in the container, the
/// path of the setting on a bare machine.
fn served(container: bool) -> (Served, Program) {
    served_over(container, |_| {})
}

/// [`served`] over a data folder `before` prepares.
fn served_over(container: bool, before: impl FnOnce(&Path)) -> (Served, Program) {
    let s = Served::over(container, before);
    let program = Program::in_folder(&match s.host.spawn_identity() {
        Some(identity) => identity.bin_dir,
        None => s.data.with_file_name("programs"),
    });
    if !container {
        let path = program.path.to_string_lossy().into_owned();
        s.set("agent.opencode.binary-path", ConfigValue::String(path));
    }
    (s, program)
}

/// The gateway's agent port over the host's one agent.
fn gateway(s: &Served) -> HostAgent {
    HostAgent::new(s.host.clone_host(), s.host.points().unwrap())
}

/// The model list, asked as the gateway asks it: what starts the program with no chat.
fn started(s: &Served, program: &Program) -> (Vars, Arc<FakeServer>) {
    let serving = program.serve();
    let gateway = gateway(s);
    let models = gateway.fetch_models("opencode").unwrap();
    assert!(!models.is_empty());
    assert_eq!(gateway.list_models(Some("opencode")), models, "kept");
    gateway.shutdown();
    serving.join().unwrap()
}

/// `writer <line>` run below the program: with its environment and nothing else.
fn shell(s: &Served, env: &Vars, line: &[&str]) -> Outcome {
    let (env, _settings) = Env::for_child(env);
    let argv: Vec<String> = line.iter().map(|s| s.to_string()).collect();
    crate::cli::execute(&argv, &s.root, &env)
}

/// The answers of `writer mcp`, started as the program starts it: its own environment with the one
/// Writer's config names.
fn mcp(s: &Served, env: &Vars, messages: &[Value]) -> Vec<Value> {
    let (env, _settings) = Env::for_child(env);
    let sent: String = messages.iter().map(|m| format!("{m}\n")).collect();
    let mut out = Vec::new();
    let vault = s.root.to_string_lossy();
    let max = crate::cli::mcp::MAX_MESSAGE_BYTES;
    crate::cli::mcp::serve(&mut sent.as_bytes(), &mut out, &s.root, &env, &vault, max).unwrap();
    let out = String::from_utf8(out).unwrap();
    out.lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn call(tool: &str, args: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":tool,"arguments":args}})
}

/// `env` is what the host gives a child of its agents: whose it is, the settings to follow and, with
/// an identity, the agents' own folders.
fn is_an_agent_of(s: &Served, env: &Vars) {
    assert_eq!(var(env, "WRITER_HOST"), Some("1"));
    assert_eq!(var(env, "WRITER_VAULT"), s.root.to_str());
    assert_eq!(var(env, "WRITER_MCP_NATIVE"), Some("chat-bound"));
    let published = s.host.settings_snapshot().unwrap();
    assert_eq!(var(env, SNAPSHOT_ENV), published.to_str());
    let Some(identity) = s.host.spawn_identity() else {
        return;
    };
    for (name, value) in &identity.env {
        // its config home is the one folder of the agents' the program is not given: the agent
        // writes there, and what it writes would count over Writer's config
        let own = identity.shared_dir.join("opencode/xdg-config");
        let value = match name == "XDG_CONFIG_HOME" {
            true => own.to_str().unwrap(),
            false => value,
        };
        assert_eq!(var(env, name), Some(value), "{name}");
    }
}

fn close(s: &Served) {
    let limit = crate::close::Limit::until(Instant::now() + crate::close::CLOSE_TOTAL);
    crate::workspace::close_host(&s.host, SERVE_LABEL, &s.root, limit);
}

const CUT_OFF: &str = "not available to this agent on a Writer server: don't retry";

#[test]
fn the_gateway_offers_opencode_and_nothing_runs_until_it_is_asked() {
    let (s, program) = served(true);
    let gateway = gateway(&s);
    assert_eq!(gateway.list_agents(), ["claude", "opencode"]);
    let points = s.host.points().unwrap();
    let default = || crate::features::default_agent_backend(&s.host, Some(&points));
    assert_eq!(default(), "claude");
    s.set(
        "agent.default-backend",
        ConfigValue::String("opencode".into()),
    );
    assert_eq!(default(), "opencode");
    let agent = gateway.running().unwrap();
    let sessions = agent.sessions();
    assert_eq!(
        sessions.backend_for(Some("opencode")).unwrap().id,
        "opencode"
    );
    assert!(gateway.list_models(Some("opencode")).is_empty());
    assert!(!program.was_started());
    // off, it is gone at once, and a chat falls back to the one that is always there
    s.switch("opencode", false);
    assert_eq!(gateway.list_agents(), ["claude"]);
    assert_eq!(default(), "claude");
    s.switch("opencode", true);
    assert_eq!(gateway.list_agents(), ["claude", "opencode"]);
    assert!(!program.was_started());
    gateway.shutdown();
}

/// The model list starts it: with the agents' own folders, the settings it follows and the tools it
/// has, on files it only reads; and it ends with the vault.
#[test]
fn a_model_list_starts_it_as_an_agent_of_the_host_and_the_vaults_close_ends_it() {
    for container in [true, false] {
        let (s, program) = served(container);
        let (env, _server) = started(&s, &program);
        assert!(program.runs());
        is_an_agent_of(&s, &env);

        let config = PathBuf::from(var(&env, "OPENCODE_CONFIG").unwrap());
        let folder = config.parent().unwrap().to_path_buf();
        let wrapper = PathBuf::from(var(&env, "SHELL").unwrap());
        let first_on_path = var(&env, "PATH").unwrap().split(':').next().unwrap();
        assert!(Path::new(first_on_path).join("writer").is_symlink());
        match s.host.spawn_identity() {
            Some(identity) => {
                assert_eq!(folder, identity.shared_dir.join("opencode"));
                assert_eq!(
                    first_on_path,
                    identity.shared_dir.join("bin").to_str().unwrap()
                );
                assert!(!s.data.join("opencode").join("writer-shell").exists());
            }
            None => assert_eq!(folder, s.data.join("opencode")),
        }
        assert_eq!((mode(&config), mode(&wrapper)), (0o600, 0o700));
        close(&s);
        wait_for("the program ends", || !program.runs());
    }
}

/// The servers a desktop gave the host: in Writer's config by reference, their values in the process's
/// environment and not in a shell of it; a new list ends the process, so none goes on with the old ones.
#[test]
fn it_starts_with_the_servers_a_desktop_gave_the_host() {
    const SENTINEL: &str = "sentinel-Oc27-header";
    let (s, program) = served(true);
    crate::control::devices::add(&s.data, "desk-1", "Desk", "a-token", 1).unwrap();
    let given = |servers: Value, values: Value| {
        let args = json!({"backend": "opencode", "servers": servers, "values": values});
        s.control("mcp.set", args).unwrap()
    };
    let notes = json!({
        "name": "notes", "transport": "http", "address": "https://mcp.example.test",
        "values": ["header.Authorization"], "enabled": true,
    });
    let off = json!({
        "name": "off one", "transport": "http", "address": "https://off.example.test", "enabled": false,
    });
    let value = json!({"server": "notes", "name": "header.Authorization", "value": SENTINEL});
    given(json!([notes, off]), json!([value]));
    assert!(!program.was_started(), "a list starts nothing");
    let (env, _server) = started(&s, &program);
    let held: Vec<&String> = env
        .iter()
        .filter(|(_, v)| v == SENTINEL)
        .map(|(k, _)| k)
        .collect();
    let [name] = held[..] else {
        panic!("one variable has it: {held:?}");
    };
    let text = std::fs::read_to_string(var(&env, "OPENCODE_CONFIG").unwrap()).unwrap();
    assert!(!text.contains(SENTINEL));
    let config: Value = serde_json::from_str(&text).unwrap();
    let servers = &config["mcp"]["servers"];
    let reference = json!(format!("{{env:{name}}}"));
    assert_eq!(servers["notes"]["headers"]["Authorization"], reference);
    assert!(servers.get("off one").is_none() && servers["writer"].is_object());
    let wrapper = std::fs::read_to_string(var(&env, "SHELL").unwrap()).unwrap();
    assert!(wrapper.contains(name.as_str()) && !wrapper.contains(SENTINEL));
    given(json!([]), json!([]));
    wait_for("the process with the old values ends", || !program.runs());
}

/// A sign-in through the server of the vault, as OpenCode answered it: the port it chose, the address
/// of another sign-in, the right one, and the state after it. The process goes on, and so do its chats.
#[test]
fn a_desktop_signs_in_to_a_server_of_it() {
    let (s, program) = served(true);
    crate::control::devices::add(&s.data, "desk-1", "Desk", "a-token", 1).unwrap();
    crate::logging::test_logger();
    let server = |name: &str| json!({"name": name, "transport": "http", "address": "http://127.0.0.1:42000", "enabled": true});
    let args = json!({"backend": "opencode", "servers": [server("fake"), server("pinned")]});
    s.control("mcp.set", args).unwrap();
    let (_env, oc) = started(&s, &program);
    super::mcp_signin::tests::replay(&oc);
    let state = || {
        let args = json!({"backend": "opencode", "refresh": true});
        s.control("mcp.list", args).unwrap()["servers"][0]["state"].clone()
    };
    assert_eq!(state(), "needs-auth");
    let start = |name: &str| {
        // the port a desktop offers is not for a program that chooses its own
        let args = json!({"backend": "opencode", "server": name, "port": 5});
        s.control("mcp.auth.start", args)
    };
    let begun = start("fake").unwrap();
    let redirect = json!({"host": "127.0.0.1", "port": 41999, "path": "/callback"});
    assert_eq!(
        (&begun["redirect"], &begun["expires"]),
        (&redirect, &json!(600))
    );
    let finish = |state: &str| {
        let callback = format!("http://127.0.0.1:41999/callback?code=code-1&state={state}");
        let args = json!({"attempt": begun["attempt"], "callback": callback});
        s.control("mcp.auth.finish", args)
    };
    let other = finish("another").unwrap_err();
    assert_eq!(other.message, "this is not the address the sign-in ends on");
    assert_eq!(finish("state-1").unwrap(), json!({"state": "connected"}));
    assert_eq!(state(), "connected");

    let again = start("fake").unwrap();
    let args = json!({"attempt": again["attempt"]});
    s.control("mcp.auth.cancel", args).unwrap();
    assert_eq!(oc.find("DELETE", "con_attempt2").len(), 1);
    let refused = start("pinned").unwrap_err();
    assert!(
        refused.message.contains("port is in use"),
        "{}",
        refused.message
    );
    assert!(program.runs(), "nothing of it was restarted");
    let said = crate::logging::test_records();
    for hidden in ["code-1", "state-1", "/authorize?"] {
        assert!(!said.iter().any(|l| l.contains(hidden)), "{hidden}");
    }
}

/// A check that fails says so, and no state from before stands for the answer.
#[test]
fn a_check_that_fails_says_why_and_shows_no_old_state() {
    let (s, program) = served(false);
    crate::control::devices::add(&s.data, "desk-1", "Desk", "a-token", 1).unwrap();
    let notes = json!({"name": "notes", "transport": "http", "address": "https://mcp.example.test", "enabled": true});
    let args = json!({"backend": "opencode", "servers": [notes]});
    assert_eq!(s.control("mcp.set", args).unwrap()["can_check"], true);
    let seen = [crate::agent::events::McpServerStatus {
        name: "notes".into(),
        status: crate::agent::events::McpState::Connected,
        in_process: false,
    }];
    let root = s.host.workspace_root(SERVE_LABEL).unwrap();
    let sessions = crate::ipc::host::Host::control_chat_sessions(&s.host).unwrap();
    sessions.mcp().observe("opencode", &root, &seen);
    let list = |refresh: bool| {
        let args = json!({"backend": "opencode", "refresh": refresh});
        s.control("mcp.list", args).unwrap()
    };
    assert_eq!(list(false)["servers"][0]["state"], "connected");
    let key = "agent.opencode.binary-path";
    s.set(key, ConfigValue::String("/nowhere/opencode".into()));
    let checked = list(true);
    assert!(checked["error"].is_string(), "{checked}");
    assert_eq!(checked["servers"][0]["state"], "unknown");
    assert!(!program.was_started());
}

/// Opens a chat of the gateway on OpenCode; what it says ends in the list.
fn open_chat(s: &Served, gateway: &HostAgent, model: Option<&str>) -> (String, Said) {
    let (chat, said) = (uuid::Uuid::new_v4().to_string(), Said::default());
    let heard = Arc::clone(&said);
    gateway.open(
        AgentOpen {
            root: s.root.clone(),
            label: SERVE_LABEL.into(),
            chat_id: chat.clone(),
            project_path: None,
            backend: Some("opencode".into()),
            model: model.map(str::to_string),
        },
        Arc::new(move |n| heard.lock().push(format!("{n:?}"))),
    );
    (chat, said)
}

type Said = Arc<parking_lot::Mutex<Vec<String>>>;

/// A list the plugin's file declares (`const <name> = [...]`).
fn plugin_const(plugin: &Path, name: &str) -> Value {
    let text = std::fs::read_to_string(plugin.join("server.js")).unwrap();
    let (_, list) = text.split_once(&format!("const {name} = ")).unwrap();
    let mut values = serde_json::Deserializer::from_str(list).into_iter();
    values.next().unwrap().unwrap()
}

/// `/new <project> opencode` and a first message: the chat's own start, with the skills of the host,
/// and the prompt reaches the program. It ends when the host does.
#[test]
fn a_chat_of_the_gateway_runs_on_it_and_the_hosts_exit_ends_it() {
    let (s, program) = served(true);
    let serving = program.serve();
    let gateway = gateway(&s);
    let (chat, _said) = open_chat(&s, &gateway, None);
    assert!(!program.was_started(), "an open chat starts nothing");
    gateway
        .send(&chat, HostMessage::text("water the plants"))
        .unwrap();
    let (env, server) = serving.join().unwrap();
    wait_for("the prompt arrives", || {
        server
            .prompts()
            .iter()
            .any(|p| p.contains("water the plants"))
    });
    is_an_agent_of(&s, &env);
    let config = PathBuf::from(var(&env, "OPENCODE_CONFIG").unwrap());
    let plugin = config.with_extension("tools");
    assert_eq!(mode(&plugin.join("server.js")), 0o600);
    assert!(!plugin.join("tool-key").exists(), "no route, no key to it");
    let config = std::fs::read_to_string(config).unwrap();
    let config: Value = serde_json::from_str(&config).unwrap();
    // every `writer` it is told to start is the one it cannot replace
    let launcher = s.host.spawn_identity().unwrap().shared_dir;
    let launcher = json!(launcher.join("bin/writer"));
    assert_eq!(config["mcp"]["servers"]["writer"]["command"][0], launcher);
    assert_eq!(plugin_const(&plugin, "WRITER")[0], launcher);
    assert_eq!(plugin_const(&plugin, "TOOLS"), json!([]));
    let bundle = s.host.skills_bundle_home().unwrap();
    let skills: Vec<PathBuf> = serde_json::from_value(config["skills"].clone()).unwrap();
    let ours: Vec<_> = skills.iter().filter(|p| p.starts_with(&bundle)).collect();
    assert!(!ours.is_empty(), "{skills:?} below {}", bundle.display());
    let skill = ours.iter().map(|p| p.join("writer-bases/SKILL.md"));
    assert!(skill.into_iter().any(|p| p.is_file()), "a skill");
    // it is told of Writer's tools as a chat of the desktop is, and only of ones it is served
    let told = server.find("PUT", "/instructions/entries/writer")[0].body["value"].to_string();
    assert!(
        told.contains("not `glob`, `grep`, shell grep or find"),
        "{told}"
    );
    assert!(told.contains("tools.writer.search("), "{told}");
    for spec in crate::cli::registry::commands().filter(|c| c.chat_bound()) {
        let tool = crate::cli::mcp::tool_name_of(spec.name);
        assert!(!told.contains(&format!("`{tool}`")), "{tool}");
    }
    // nothing is said of the tools it does not have (Python's, once a host runs it)
    assert!(!config.to_string().contains("run_python"));
    gateway.shutdown();
    assert!(program.runs(), "the server is the vault's, not the chat's");
    // the last hold on the chat goes on a thread that is no host's (tests keep the kind per thread):
    // what is written then stays the host's
    std::thread::spawn(move || drop(gateway)).join().unwrap();
    assert_eq!(plugin_const(&plugin, "TOOLS"), json!([]));
    lifecycle::exit_until(&s.host, Instant::now() + crate::close::CLOSE_TOTAL);
    wait_for("the program ends", || !program.runs());
}

/// `auto` on a server is `auto` on the desktop: the chat's requests are answered with no card, but for
/// what the gateway keeps for its user (the vault's configuration, a worktree, a write of the API).
#[test]
fn auto_answers_the_requests_of_a_gateway_chat_but_the_gateways_own() {
    let (s, program) = served(true);
    s.set("agent.permission-mode", ConfigValue::String("auto".into()));
    let serving = program.serve();
    let gateway = gateway(&s);
    let (chat, _said) = open_chat(&s, &gateway, None);
    gateway
        .send(&chat, HostMessage::text("water the plants"))
        .unwrap();
    let (_env, server) = serving.join().unwrap();
    wait_for("the prompt arrives", || !server.prompts().is_empty());
    wait_for("the stream", || server.streams() == 1);
    let asks = [
        ("per_conf", "edit", ".obsidian/app.json", false),
        ("per_tree", "edit", ".", false),
        ("per_post", "opencode_api", "POST /api/session", false),
        ("per_note", "edit", "a.md", true),
        ("per_get", "opencode_api", "GET /api/info", true),
        ("per_web", "webfetch", "https://example.com", true),
    ];
    for (id, action, resource, _) in asks {
        let ask = json!({"id": "e", "created": 1, "type": "permission.asked", "data": {
            "id": id, "sessionID": "ses_fake0001", "action": action, "resources": [resource],
            "save": [], "source": {"type": "tool", "messageID": "msg_1", "id": "call_1"}}});
        server.emit(&ask.to_string());
    }
    let decided = |id: &str| -> Option<Value> {
        let replies = server.find("POST", &format!("/permission/{id}/reply"));
        Some(replies.first()?.body["decision"].clone())
    };
    // the requests are read in order: when the last is answered, the ones before were decided
    wait_for("the last answer", || decided("per_web").is_some());
    for (id, _, _, answered) in asks {
        assert_eq!(decided(id) == Some(json!("once")), answered, "{id}");
    }
    gateway.shutdown();
}

/// A chat runs on the backend's own settings, never Claude's: its program, its model, and with none
/// named the first model that is on (here the server's own default is not).
#[test]
fn a_chat_of_the_gateway_runs_on_opencodes_own_settings() {
    for named in [true, false] {
        let (s, program) = served(false);
        let text = |v: &str| ConfigValue::String(v.into());
        s.set("agent.binary-path", text("/no/such/claude"));
        s.set("agent.model", text("opus"));
        s.set("agent.effort", text("max"));
        let serving = program.serve();
        let gateway = gateway(&s);
        let listed = gateway.fetch_models("opencode").unwrap();
        let expected = if named {
            s.set("agent.opencode.model", text(&listed[2].id));
            listed[2].id.clone()
        } else {
            let off = listed[..2].iter().map(|m| m.id.clone()).collect();
            s.set("agent.opencode.disabled-models", ConfigValue::List(off));
            listed[2].id.clone()
        };
        let (chat, _said) = open_chat(&s, &gateway, None);
        gateway
            .send(&chat, HostMessage::text("water the plants"))
            .unwrap();
        let (_env, server) = serving.join().unwrap();
        wait_for("the prompt arrives", || !server.prompts().is_empty());
        let ran = server.models();
        assert!(
            !ran.is_empty() && ran.iter().all(|m| *m == expected),
            "{ran:?}"
        );
        // back to the agent's default: the same rule, never the server's own default
        gateway.set_model(&chat, Some(&listed[3].id)).unwrap();
        gateway.set_model(&chat, None).unwrap();
        gateway
            .send(&chat, HostMessage::text("and the garden"))
            .unwrap();
        wait_for("the second prompt", || server.prompts().len() > 1);
        assert_eq!(server.models().last(), Some(&expected));
        gateway.shutdown();
        close(&s);
    }
}

/// A server has no Settings page: a chat on a model that is off says who can switch it on.
#[test]
fn a_chat_on_a_model_that_is_off_is_refused_in_the_hosts_words() {
    let (s, program) = served(true);
    let (_env, _server) = started(&s, &program);
    let gateway = gateway(&s);
    let off = gateway.list_models(Some("opencode"))[0].id.clone();
    s.set(
        "agent.opencode.disabled-models",
        ConfigValue::List(vec![off.clone()]),
    );
    let (chat, said) = open_chat(&s, &gateway, Some(&off));
    let sent = gateway.send(&chat, HostMessage::text("water the plants"));
    let told = || format!("{sent:?} {:?}", said.lock());
    wait_for("the refusal", || told().contains("is switched off"));
    assert!(told().contains("config file"), "{}", told());
    assert!(!told().contains("Settings"), "{}", told());
    gateway.shutdown();
}

/// Switched off while it runs, its program ends.
#[test]
fn switching_opencode_off_ends_its_program() {
    let (s, program) = served(true);
    let (_env, _server) = started(&s, &program);
    assert!(program.runs());
    s.switch("opencode", false);
    wait_for("the program ends", || !program.runs());
}

/// With no launcher (a file of someone's in its place) a `writer` it finds elsewhere still answers
/// as the host's: never by a desktop's rules. The file is there before the host starts, which makes
/// the launcher; after that the name is a link to this very test program.
#[test]
fn a_program_with_no_launcher_still_knows_whose_it_is() {
    let mut bin = PathBuf::new();
    let (s, program) = served_over(true, |data| {
        bin = cli_launcher::folder(Some(&host_identity(data)), data);
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join(LAUNCHER_NAME), "someone's").unwrap();
    });
    let own = s.host.spawn_identity();
    assert_eq!(cli_launcher::folder(own.as_ref(), &s.data), bin);
    assert_eq!(cli_launcher::given(own.as_ref(), &s.data), None);
    let (env, _server) = started(&s, &program);
    let path = var(&env, "PATH").unwrap();
    assert!(path.split(':').all(|p| Path::new(p) != bin), "{path}");
    is_an_agent_of(&s, &env);
    let out = shell(&s, &env, &["run_python"]);
    assert!(out.stderr.contains(CUT_OFF), "{}", out.stderr);
}

/// A model switched off in the host's settings is not offered, live or from the kept list.
#[test]
fn a_model_that_is_off_is_not_in_the_gateways_list() {
    let (s, program) = served(true);
    let (_env, _server) = started(&s, &program);
    let gateway = gateway(&s);
    let before = gateway.list_models(Some("opencode"));
    let off = before[0].id.clone();
    s.set(
        "agent.opencode.disabled-models",
        ConfigValue::List(vec![off.clone()]),
    );
    // from the kept list, with nothing asked again
    let after = gateway.list_models(Some("opencode"));
    assert_eq!(after, before[1..], "only {off} is gone");
    assert_eq!(gateway.fetch_models("opencode").unwrap(), after);
    s.set("agent.opencode.disabled-models", ConfigValue::List(vec![]));
    assert_eq!(gateway.list_models(Some("opencode")), before);
    gateway.shutdown();
}

/// What each route of the program answers: `writer mcp`, its shell, and the plugin's `writer tool`.
#[test]
fn it_has_the_plain_tools_follows_the_switches_and_is_told_what_it_cannot_have() {
    let (s, program) = served(true);
    let (env, _server) = started(&s, &program);
    s.switch("lint", false);
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
    let query = json!({"path":"Projects.base","view":"Open"});
    let answers = mcp(
        &s,
        &env,
        &[
            init,
            list,
            call("base_query", query),
            call("lint", json!({"path":"Words.md"})),
            call("run_python", json!({"code":"print(1)"})),
        ],
    );
    let [init, list, rows, lint, python] = answers.as_slice() else {
        panic!("{answers:?}");
    };
    assert!(!init.to_string().contains("run_python"), "{init}");
    let tools: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert!(tools.contains(&"base_query") && !tools.contains(&"lint"));
    let chat_bound: Vec<&str> = crate::cli::registry::commands()
        .filter(|c| c.chat_bound())
        .map(|c| c.name)
        .collect();
    assert!(chat_bound.contains(&"run_python") && chat_bound.len() > 5);
    for name in &chat_bound {
        assert!(!tools.contains(&name.replace(':', "_").as_str()), "{name}");
        let out = shell(&s, &env, &[name]);
        assert_eq!(
            (out.code, out.stderr),
            (EXIT_FAIL, format!("writer: {name}: {CUT_OFF}\n"))
        );
    }
    let text = |reply: &Value| reply.to_string();
    assert!(text(rows).contains("Projects/A.md") || text(rows).contains("hours"));
    assert!(text(lint).contains("turned off"), "{lint}");
    assert!(text(python).contains(CUT_OFF), "{python}");

    let out = shell(&s, &env, &["base:query", "path=Projects.base", "view=Open"]);
    assert_eq!(out.code, EXIT_OK, "{}", out.stderr);
    let out = shell(
        &s,
        &env,
        &["tool", "session=ses_1", "call=c1", "name=run_python"],
    );
    assert_eq!(out.code, EXIT_FAIL);
    assert!(out.stderr.contains(CUT_OFF), "{}", out.stderr);
}

/// Where the chat-bound tools are cut off nothing of the features' guidance is said, so guidance
/// about a tool that is still there would be lost with it.
#[test]
fn only_a_feature_with_chat_bound_tools_has_guidance() {
    let data = tempfile::tempdir().unwrap();
    let found = |_: &str| Some(PathBuf::from("/usr/bin/tool"));
    let mut told = 0;
    for feature in crate::features::registry() {
        if feature.agent_guidance(data.path(), &found).is_some() {
            told += 1;
            let bound = feature.cli_commands().iter().any(|c| c.chat_bound());
            assert!(bound, "{}", feature.manifest().unwrap().id);
        }
    }
    assert!(told > 0);
}

/// The plugin's gate is the host's: its private folder and the folders of the vault nobody writes
/// are refused, and what the owner allowed after an approval follows the setting at once.
#[test]
fn the_gate_of_its_shell_answers_as_the_host_does() {
    let (s, program) = served(true);
    let (env, _server) = started(&s, &program);
    // the program's user cannot enter the host's private folder
    let private = |on: bool| {
        let mode = if on { 0o000 } else { 0o700 };
        std::fs::set_permissions(&s.data, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let gate = |command: &str| -> Value {
        let out = shell(&s, &env, &["shell_gate", &format!("command={command}")]);
        assert_eq!(out.code, EXIT_OK, "{}", out.stderr);
        serde_json::from_str(&out.stdout).unwrap()
    };
    let host = |command: &str| -> Value {
        serde_json::from_str(&s.chat_gate().decide(command).to_json()).unwrap()
    };
    let secret = format!("cat {}/secrets.json", s.data.display());
    let commands = [
        "ls",
        "rm -rf .git",
        "echo x > .obsidian/app.json",
        secret.as_str(),
        "make all",
    ];
    for on in [false, true] {
        s.set(
            crate::settings_snapshot::COMMAND_APPROVALS,
            ConfigValue::Bool(on),
        );
        let expected: Vec<Value> = commands.iter().map(|c| host(c)).collect();
        private(true);
        let got: Vec<Value> = commands.iter().map(|c| gate(c)).collect();
        private(false);
        assert_eq!(got, expected, "approvals {on}");
        for (command, answer) in commands.iter().zip(&got).skip(1).take(3) {
            assert_eq!(answer["kind"], "deny", "{command}: {answer}");
        }
    }
}

/// A picture goes to OpenCode as a `data:` file of the prompt; a model whose list names no images
/// refuses it before anything is written or asked.
#[test]
fn a_picture_reaches_opencode_unless_its_model_reads_none() {
    use crate::agent::files::{FileKind, FileRefused, NewFile};
    use crate::agent::host_chats::{HostMessage, SendRefused};
    use crate::serve::agent_host_tests::send_to;

    let (s, program) = served(false);
    let serving = program.serve();
    let gateway = gateway(&s);
    let listed = gateway.fetch_models("opencode").unwrap();
    let (_env, server) = serving.join().unwrap();
    let that = |reads| listed.iter().find(|m| m.images == Some(reads)).unwrap();
    let chats = gateway.running().unwrap();
    let send = |model: &str| {
        let chat = host_chat(&s, Some(model));
        let message = HostMessage {
            files: vec![NewFile {
                name: "a.png".into(),
                bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
            }],
            ..HostMessage::text("look at this")
        };
        send_to(&chats, &chat, None, message)
    };
    let blind = that(false);
    let why = FileRefused::CannotRead {
        model: blind.label.clone(),
        kind: FileKind::Image,
    };
    assert_eq!(send(&blind.id), Err(SendRefused::File(why)));
    assert!(server.prompts().is_empty());
    assert!(!s.root.join(".writer/chats/assets").exists());

    send(&that(true).id).unwrap();
    wait_for("the prompt arrives", || !server.prompts().is_empty());
    let prompt = server.prompts().remove(0);
    assert!(
        prompt.contains("data:image/png;base64,iVBORw0KGgo="),
        "{prompt}"
    );
    assert!(
        prompt.contains("assets/a.png (image, also attached"),
        "{prompt}"
    );
    gateway.shutdown();
}

/// A server with no list of models yet: the question before a file is fetched starts nothing.
#[test]
fn asking_whether_a_chat_takes_a_picture_starts_nothing() {
    use crate::agent::files::FileKind;
    let (s, program) = served(true);
    let gateway = gateway(&s);
    let chats = gateway.running().unwrap();
    for model in [None, Some("fake/some-model")] {
        let chat = host_chat(&s, model);
        assert_eq!(chats.takes_files(&chat, &[FileKind::Image]), Ok(()));
    }
    assert!(!program.was_started());
    gateway.shutdown();
}

fn host_chat(s: &Served, model: Option<&str>) -> crate::agent::host_chats::HostChat {
    crate::agent::host_chats::HostChat {
        backend: Some("opencode".into()),
        model: model.map(str::to_string),
        ..crate::serve::agent_host_tests::chat_of(s)
    }
}

/// OpenCode swaps a picture its model does not read for a note to the model. When the kept list does
/// not say what models read (an earlier version's, or none), the program is asked once it runs, and
/// the first picture is refused, not lost.
#[test]
fn a_first_picture_is_refused_when_only_the_running_program_knows_its_model_reads_none() {
    use crate::agent::host_chats::{HostMessage, SendRefused};
    use crate::agent::{files::NewFile, model_cache};
    use crate::serve::agent_host_tests::send_to;

    let (s, program) = served(false);
    let serving = program.serve();
    let gateway = gateway(&s);
    let listed = gateway.fetch_models("opencode").unwrap();
    let (_env, server) = serving.join().unwrap();
    let chats = gateway.running().unwrap();
    let blind = listed.iter().find(|m| m.images == Some(false)).unwrap();
    // with no model chosen the chat runs on the first that is on: this one
    let others = listed.iter().filter(|m| m.id != blind.id);
    s.set(
        "agent.opencode.disabled-models",
        ConfigValue::List(others.map(|m| m.id.clone()).collect()),
    );
    let old = || {
        let mut rows = listed.clone();
        for row in &mut rows {
            (row.images, row.pdfs) = (None, None);
        }
        model_cache::write(&s.data, "opencode", &rows).unwrap();
        model_cache::tests_support::make_old(&s.data, "opencode");
        assert!(!model_cache::is_current(&s.data, "opencode"));
    };
    let none = || model_cache::tests_support::forget(&s.data, "opencode");
    let picture = || HostMessage {
        files: vec![NewFile {
            name: "a.png".into(),
            bytes: b"\x89PNG\r\n\x1a\n".to_vec(),
        }],
        ..HostMessage::text("look at this")
    };
    let nothing_left = |chat_id: &str| {
        chats.flush(chat_id).unwrap();
        let (_, note) = crate::agent::chat_store::load(&s.root, chat_id).unwrap();
        assert!(!note.contains("look at this"), "{note}");
        let assets = std::fs::read_dir(s.root.join(".writer/chats/assets"));
        assert_eq!(assets.map(|d| d.count()).unwrap_or(0), 0);
    };
    for (forget, model) in [
        (&old as &dyn Fn(), Some(blind.id.as_str())),
        (&none, Some(blind.id.as_str())),
        (&none, None),
    ] {
        forget();
        let chat = host_chat(&s, model);
        let sent = send_to(&chats, &chat, None, picture());
        assert!(
            matches!(sent, Err(SendRefused::File(_))),
            "{model:?} {sent:?}"
        );
        nothing_left(&chat.chat_id);
        assert!(model_cache::is_current(&s.data, "opencode"));
        // the chat goes on, and its running program is asked before the note has the next one
        send_to(&chats, &chat, None, HostMessage::text("only words")).unwrap();
        forget();
        let sent = send_to(&chats, &chat, None, picture());
        assert!(
            matches!(sent, Err(SendRefused::File(_))),
            "{model:?} {sent:?}"
        );
        nothing_left(&chat.chat_id);
    }
    assert!(server.prompts().iter().all(|p| !p.contains("data:")));
    gateway.shutdown();
}
