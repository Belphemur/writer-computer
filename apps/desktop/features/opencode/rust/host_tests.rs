//! OpenCode on a headless host, over a real [`crate::serve::ServeHost`] composed as `writer serve` composes
//! it: the backend behind the gateway's own agent port, a process only once something asks, the files
//! and the environment that process gets, Writer's tools as its `writer` commands see them, and the
//! end of the process with the vault and with the host. The program is a script in a temporary
//! folder that stands for `opencode`; the server it announces is the fake one of the feature's own
//! tests. What only OpenCode would do, load Writer's plugin and call it, Node does below that program
//! ([`Plugin`]), with this test binary as `writer`. No real CLI and no network.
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
use crate::test_script::{write_program, Gate};
use serde_json::{json, Value};
use std::collections::BTreeSet;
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
    /// Lets it run the commands of its `run` file once ([`Program::runs_below`]).
    next: Gate,
}

impl Program {
    fn in_folder(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("opencode");
        let gate = Arc::new(Gate::new(path.with_extension("gate")));
        let next = Gate::new(path.with_extension("next"));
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
while {next}; do . "$me.run"; : > "$me.ran"; done
"#,
            wait = gate.wait(),
            next = next.wait()
        );
        write_program(&path, &script);
        Self { path, gate, next }
    }

    /// Runs the shell text `line` in the program's own process, so what it starts is below it, and
    /// waits for its end.
    fn runs_below(&self, line: &str) {
        let ran = self.file("ran");
        let _ = std::fs::remove_file(&ran);
        std::fs::write(self.file("run"), line).unwrap();
        self.next.let_one_through();
        wait_for("what the program runs", || ran.exists());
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

/// The config Writer gave the program.
fn config_of(env: &Vars) -> Value {
    let text = std::fs::read_to_string(var(env, "OPENCODE_CONFIG").unwrap()).unwrap();
    serde_json::from_str(&text).unwrap()
}

/// The answers of `writer mcp`, started as the program starts it: its own environment with the one
/// Writer's config names.
fn mcp(s: &Served, env: &Vars, messages: &[Value]) -> Vec<Value> {
    let config = config_of(env);
    let named = config["mcp"]["servers"]["writer"]["environment"]
        .as_object()
        .unwrap();
    let mut env = env.clone();
    env.extend(
        named
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap().into())),
    );
    let (env, _settings) = Env::for_child(&env);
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
    assert_eq!(
        var(env, "WRITER_MCP_NATIVE"),
        None,
        "its MCP server's alone"
    );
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
    let looks = oc.find("GET", "con_attempt1").len();
    assert_eq!(looks, 2, "one that is at work is looked at again");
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
    assert_eq!(mode(&plugin.join("tool-key")), 0o600);
    let config = std::fs::read_to_string(config).unwrap();
    let config: Value = serde_json::from_str(&config).unwrap();
    // every `writer` it is told to start is the one it cannot replace
    let launcher = s.host.spawn_identity().unwrap().shared_dir;
    let launcher = json!(launcher.join("bin/writer"));
    assert_eq!(config["mcp"]["servers"]["writer"]["command"][0], launcher);
    assert_eq!(plugin_const(&plugin, "WRITER")[0], launcher);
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
    assert!(told.contains("skill_create"), "the features' rules: {told}");
    let tools = plugin_const(&plugin, "TOOLS");
    gateway.shutdown();
    assert!(program.runs(), "the server is the vault's, not the chat's");
    // the last hold on the chat goes on a thread that is no host's (tests keep the kind per thread):
    // what is written then stays the host's
    std::thread::spawn(move || drop(gateway)).join().unwrap();
    assert_eq!(plugin_const(&plugin, "TOOLS"), tools);
    lifecycle::exit_until(&s.host, Instant::now() + crate::close::CLOSE_TOTAL);
    wait_for("the program ends", || !program.runs());
}

/// `auto` on a server is `auto` on the desktop: the chat's requests are answered with no card, a shell
/// command by the gate alone whatever `gateway.command-approvals` says. Only an edit of the vault's
/// own configuration is left to the gateway.
#[test]
fn auto_answers_the_requests_of_a_gateway_chat_as_the_desktop_does() {
    for approvals in [true, false] {
        let (s, program) = served(true);
        s.set("agent.permission-mode", ConfigValue::String("auto".into()));
        s.set(
            crate::settings_snapshot::COMMAND_APPROVALS,
            ConfigValue::Bool(approvals),
        );
        let (gateway, _chat, _env, server) = chatting(&s, &program);
        let secret = format!("cat {}/config", s.data.display());
        let asks = [
            ("per_conf", "edit", ".obsidian/app.json", None),
            ("per_tree", "edit", ".", Some("once")),
            (
                "per_post",
                "opencode_api",
                "POST /api/session",
                Some("once"),
            ),
            ("per_note", "edit", "a.md", Some("once")),
            ("per_get", "opencode_api", "GET /api/info", Some("once")),
            ("per_ls", "shell", "ls -la", Some("once")),
            ("per_make", "shell", "make all", Some("once")),
            ("per_pass", "shell", "pass show x", Some("reject")),
            ("per_data", "shell", secret.as_str(), Some("reject")),
            ("per_web", "webfetch", "https://example.com", Some("once")),
        ];
        for (n, (id, action, resource, _)) in asks.iter().enumerate() {
            let call = format!("call_{n}");
            if *action == "shell" {
                server.emit(&called("shell", &call, &json!({"command": resource}))[1]);
            }
            let ask = json!({"id": "e", "created": 1, "type": "permission.asked", "data": {
                "id": id, "sessionID": SESSION, "action": action, "resources": [resource],
                "save": [], "source": {"type": "tool", "messageID": "msg_1", "id": call}}});
            server.emit(&ask.to_string());
        }
        let decided = |id: &str| -> Option<Value> {
            let replies = server.find("POST", &format!("/permission/{id}/reply"));
            Some(replies.first()?.body["decision"].clone())
        };
        // a shell ask is judged off the stream's thread, so each is waited for
        for (id, _, _, answer) in asks {
            match answer {
                Some(answer) => {
                    wait_for(id, || decided(id).is_some());
                    assert_eq!(decided(id), Some(json!(answer)), "{id}, {approvals}");
                }
                None => assert_eq!(decided(id), None, "{id}"),
            }
        }
        assert_eq!(decided("per_conf"), None, "still, after all the others");
        gateway.shutdown();
    }
}

/// "Always" in a server's chat: OpenCode is told `once` and keeps nothing, the rule is in the server's
/// store, and the next request it covers has no card. A folder's rule does not follow a link in it,
/// also when the request comes from a Code Mode script.
#[test]
fn an_always_is_kept_by_the_server_and_answers_the_next_request() {
    use crate::agent::cards::{CardChoice, CardEnd, CardPlace, CardReply};
    let (s, program) = served(true);
    let (gateway, (chat, _said), _env, server) = chatting(&s, &program);
    let sessions = s.sessions();
    let kept = s.root.with_file_name("kept");
    std::fs::create_dir_all(kept.join("sub")).unwrap();
    std::os::unix::fs::symlink("/etc", kept.join("link")).unwrap();
    server.emit(&called("execute", "call_script", &json!({"code": "1"}))[0]);
    server.emit(&called("execute", "call_script", &json!({"code": "1"}))[1]);
    let ask = |id: &str, action: &str, resource: &str, call: &str| {
        let ask = json!({"id": "e", "created": 1, "type": "permission.asked", "data": {
            "id": id, "sessionID": SESSION, "action": action, "resources": [resource],
            "save": [resource], "source": {"type": "tool", "messageID": "msg_1", "id": call}}});
        server.emit(&ask.to_string());
    };
    let replies = |id: &str| server.find("POST", &format!("/permission/{id}/reply"));
    let card = |id: &str| {
        let open = || sessions.open_cards(SERVE_LABEL, &chat);
        wait_for(id, || open().iter().any(|(_, c)| c.id == id));
        let mut cards = open().into_iter().map(|(_, c)| c);
        cards.find(|c| c.id == id).unwrap()
    };
    let give = |id: &str, choice| {
        let reply = CardReply::Chose(choice);
        sessions.answer_card(SERVE_LABEL, &chat, id, &reply, CardPlace::Room)
    };
    let folder = |of: &str| format!("{}/{of}*", kept.display());
    let (all, sub, link) = (folder(""), folder("sub/"), folder("link/"));
    for (first, next, action, resource, again) in [
        (
            "per_web",
            "per_web2",
            "webfetch",
            "https://a.test/*",
            "https://a.test/*",
        ),
        ("per_dir", "per_dir2", "external_directory", &*all, &*sub),
    ] {
        ask(first, action, resource, "call_1");
        let shown = serde_json::to_string(&card(first).view).unwrap();
        assert!(shown.contains(&format!("{action}({resource})")), "{shown}");
        assert_eq!(
            give(first, CardChoice::Always).unwrap(),
            CardEnd::AlwaysAllowed
        );
        ask(next, action, again, "call_2");
        for id in [first, next] {
            wait_for(id, || !replies(id).is_empty());
            assert_eq!(replies(id)[0].body, json!({"decision": "once"}), "{id}");
        }
        assert!(sessions.open_cards(SERVE_LABEL, &chat).is_empty());
    }
    for (id, call) in [("per_link", "call_3"), ("per_script", "call_script")] {
        ask(id, "external_directory", &link, call);
        let card = card(id);
        let offers: Vec<_> = card.view.offers.iter().map(|o| o.choice).collect();
        assert!(!offers.contains(&CardChoice::Always), "{id}: {offers:?}");
        assert!(replies(id).is_empty());
        give(id, CardChoice::No).unwrap();
    }
    // and a folder below the kept one asked about by the script is not a card
    ask("per_script2", "external_directory", &sub, "call_script");
    wait_for("the script's", || !replies("per_script2").is_empty());
    assert_eq!(replies("per_script2")[0].body["decision"], "once");
    assert!(server.find("POST", "/permission/saved").is_empty());
    gateway.shutdown();
}

/// An agent can make a session of its own through OpenCode's API. Nobody sees what it asks, so it is
/// refused with the reason: its call ends, and does not wait for good.
#[test]
fn a_request_of_a_session_no_chat_has_is_refused_at_once() {
    let (s, program) = served(true);
    s.set("agent.permission-mode", ConfigValue::String("auto".into()));
    let (gateway, _chat, _env, server) = chatting(&s, &program);
    for (id, session, action, resource) in [
        ("per_stray", "ses_stray", "shell", "ls -la"),
        ("per_edit", "ses_stray", "edit", "a.md"),
        ("per_ours", SESSION, "edit", "a.md"),
    ] {
        let ask = json!({"id": "e", "created": 1, "type": "permission.asked", "data": {
            "id": id, "sessionID": session, "action": action, "resources": [resource],
            "save": [], "source": {"type": "tool", "messageID": "msg_1", "id": "call_1"}}});
        server.emit(&ask.to_string());
    }
    let replies =
        |session: &str, id: &str| server.find("POST", &format!("/{session}/permission/{id}/reply"));
    for id in ["per_stray", "per_edit"] {
        wait_for(id, || !replies("ses_stray", id).is_empty());
        let body = &replies("ses_stray", id)[0].body;
        assert_eq!(body["decision"], "reject");
        assert_eq!(body["message"], "Writer runs this only in a chat it opened");
    }
    wait_for("the chat's own", || {
        !replies(SESSION, "per_ours").is_empty()
    });
    let ours = replies(SESSION, "per_ours");
    assert_eq!((ours.len(), &ours[0].body["decision"]), (1, &json!("once")));
    gateway.shutdown();
}

const SESSION: &str = "ses_fake0001";

/// A chat of the gateway whose first message reached the program, its stream open.
fn chatting(s: &Served, program: &Program) -> (HostAgent, (String, Said), Vars, Arc<FakeServer>) {
    let serving = program.serve();
    let gateway = gateway(s);
    let (chat, said) = open_chat(s, &gateway, None);
    gateway
        .send(&chat, HostMessage::text("water the plants"))
        .unwrap();
    let (env, server) = serving.join().unwrap();
    wait_for("the prompt arrives", || !server.prompts().is_empty());
    wait_for("the stream", || server.streams() == 1);
    (gateway, (chat, said), env, server)
}

/// What the program's stream says of a call before it runs.
fn called(tool: &str, call: &str, input: &Value) -> [String; 2] {
    let event = |kind: &str, more: Value| {
        let mut data = json!({"sessionID": SESSION, "assistantMessageID": "msg_1", "id": call});
        let data_of = data.as_object_mut().unwrap();
        data_of.extend(more.as_object().unwrap().clone());
        json!({"id": "e", "created": 1, "type": kind, "data": data}).to_string()
    };
    [
        event("session.tool.input.started", json!({"name": tool})),
        event(
            "session.tool.called",
            json!({"input": input, "executed": false}),
        ),
    ]
}

/// What a tool of Writer's server writes is its turn's. The program's one `writer mcp` cannot say which
/// chat called it, so the host takes the change from the watcher while the stream shows the call.
#[test]
fn what_a_tool_of_its_writer_server_writes_is_a_change_of_the_turn() {
    use crate::agent::api::{FileChangeKind, TurnFinished, TURN_FINISHED};
    let (s, program) = served(true);
    let (gateway, (chat, _said), env, server) = chatting(&s, &program);
    let ended = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let heard = Arc::clone(&ended);
    let listen = move |t: &TurnFinished| heard.lock().push((t.chat_id.clone(), t.files.clone()));
    let points = s.host.points().unwrap();
    points.extend_raw(&TURN_FINISHED, "test", listen);
    let there: BTreeSet<String> = ignore::WalkBuilder::new(&s.root)
        .standard_filters(false)
        .build()
        .flatten()
        .filter_map(|e| Some(e.path().strip_prefix(&s.root).ok()?.to_str()?.to_string()))
        .collect();
    let input = json!({"path": "Plants.md", "content": "water"});
    for event in called("writer_create", "call_1", &input) {
        server.emit(&event);
    }
    let sessions = crate::features::control_chat_sessions(&s.host).unwrap();
    wait_for("the call is seen", || {
        sessions.changes().open_turn_id(&chat).is_some()
    });
    let answer = &mcp(&s, &env, &[call("create", input)])[0]["result"];
    assert_eq!(answer["isError"], false, "{answer}");
    // what the watcher tells, told here: under load macOS reports a file many seconds late
    let root = s.root.canonicalize().unwrap();
    let paths = vec![root.join("Plants.md")];
    sessions.paths_changed(crate::serve::SERVE_LABEL, &root, paths, Vec::new());
    wait_for("the change is the chat's", || {
        sessions
            .changes()
            .session_summary(&chat, &s.root)
            .is_some_and(|c| c.files.iter().any(|f| f.path == "Plants.md"))
    });
    let event = |kind: &str, mut data: Value| {
        data["sessionID"] = json!(SESSION);
        server.emit(&json!({"id": "e", "created": 1, "type": kind, "data": data}).to_string());
    };
    event(
        "session.tool.success",
        json!({"assistantMessageID": "msg_1", "id": "call_1", "content": [], "metadata": {}, "executed": false}),
    );
    event("session.execution.succeeded", json!({}));
    wait_for("the turn ended", || !ended.lock().is_empty());
    let (of, files) = ended.lock().remove(0);
    assert_eq!(of, chat);
    // the vault's own files, made just before, can be reported as late as during the call
    // (`command_windows`): only those may be beside it
    let files: Vec<_> = files
        .iter()
        .map(|f| (f.kind, f.path.as_str()))
        .filter(|(_, path)| !there.contains(*path))
        .collect();
    // (no history here to say that it was not there before)
    assert_eq!(files, [(FileChangeKind::Edit, "Plants.md")]);
    gateway.shutdown();
}

/// The plugin Writer wrote for the program, loaded by Node with a `ctx` that stands for OpenCode's.
/// `writer` is this test binary, through a script that keeps what the test harness prints out of its
/// answer: as many levels below the program as OpenCode's own plugin host makes.
struct Plugin {
    dir: PathBuf,
}

/// One step: a tool call (`call`, with its `input`), or what the hooks make of a shell command or of a
/// Code Mode script.
fn step(tool: &str, call: &str, input: Value) -> Value {
    json!({"tool": tool, "id": call, "input": input})
}

const WRITER_OUT: &str = "WRITER_TEST_COMMAND_OUT";

impl Plugin {
    /// `None`: this machine has no Node.
    fn of(s: &Served, env: &Vars) -> Option<Self> {
        if !crate::test_script::installed("node") {
            assert!(std::env::var_os("CI").is_none(), "node is not installed");
            eprintln!("skipped: node is not installed");
            return None;
        }
        let dir = s.data.with_file_name("plugin");
        std::fs::create_dir_all(&dir).unwrap();
        let folder = PathBuf::from(var(env, "OPENCODE_CONFIG").unwrap()).with_extension("tools");
        let own = plugin_const(&folder, "WRITER");
        let writer = dir.join("writer");
        let (_, this) = module_path!().split_once("::").unwrap();
        write_program(
            &writer,
            &format!(
                "#!/bin/sh\nexport {WRITER_OUT}=\"$0.$$\"\n'{}' --exact {this}::the_writer_of_the_plugin --nocapture \"$@\" >/dev/null\nread -r code < \"$0.$$.code\"\n[ \"$code\" = 0 ] && cat \"$0.$$\"\nexit \"$code\"\n",
                own[0].as_str().unwrap()
            ),
        );
        let declared = |v: &Value| {
            let list = serde_json::to_string_pretty(v).unwrap();
            format!("const WRITER = {list};")
        };
        let text = std::fs::read_to_string(folder.join("server.js")).unwrap();
        assert!(text.contains(&declared(&own)));
        let text = text.replace(&declared(&own), &declared(&json!([writer, own[1]])));
        std::fs::write(dir.join("plugin.mjs"), text).unwrap();
        std::fs::write(
            dir.join("run.mjs"),
            r#"
import { readFileSync, writeFileSync } from "node:fs";
import plugin from "./plugin.mjs";
const [root, steps, out] = process.argv.slice(2);
const hooks = {};
const tools = new Map();
plugin.setup({
  tool: {
    hook: (name, f) => (hooks[name] = f),
    transform: (f) => f({ namespace: () => {}, add: (tool) => tools.set(tool.name, tool) }),
  },
  permission: { hook: () => {}, assert: async () => {} },
  session: { get: async () => ({ location: { directory: root } }) },
});
const answers = [];
for (const { tool, id, input } of JSON.parse(readFileSync(steps, "utf8"))) {
  const context = { sessionID: "ses_fake0001", messageID: "msg_1", agent: "writer", id };
  try {
    if (tools.has(tool)) {
      answers.push({ ok: (await tools.get(tool).execute(input, context)).content });
    } else {
      const event = { tool, sessionID: context.sessionID, id, input };
      await hooks["execute.before"](event);
      answers.push({ ok: event.input.command ?? event.input.code });
    }
  } catch (e) {
    answers.push({ error: e.message });
  }
}
writeFileSync(out, JSON.stringify(answers));
"#,
        )
        .unwrap();
        Some(Self { dir })
    }

    /// The command that makes `steps` with the plugin, and the file their answers are in.
    fn command(&self, s: &Served, steps: &[Value]) -> (Vec<String>, PathBuf) {
        let (file, out) = (self.dir.join("steps.json"), self.dir.join("answers.json"));
        std::fs::write(&file, json!(steps).to_string()).unwrap();
        let _ = std::fs::remove_file(&out);
        let paths = [&self.dir.join("run.mjs"), &s.root, &file, &out];
        let line = paths.iter().map(|p| p.to_string_lossy().into_owned());
        (std::iter::once("node".into()).chain(line).collect(), out)
    }

    /// The answers to `steps` made below the program, as OpenCode makes them.
    fn run(&self, s: &Served, program: &Program, steps: &[Value]) -> Vec<Value> {
        let (command, out) = self.command(s, steps);
        let line: Vec<_> = command
            .iter()
            .map(|a| crate::agent::shell_gate::quote(a))
            .collect();
        program.runs_below(&line.join(" "));
        serde_json::from_str(&std::fs::read_to_string(out).unwrap()).unwrap()
    }
}

/// Not a test of its own: `writer <line>` in a process of its own, for [`Plugin`]. What a plain run of
/// the tests starts returns at once.
#[test]
fn the_writer_of_the_plugin() {
    let Some(out) = std::env::var_os(WRITER_OUT) else {
        return;
    };
    let args: Vec<String> = std::env::args().collect();
    let own = args.iter().position(|a| a == "--nocapture").unwrap() + 1;
    let vars: Vars = std::env::vars().collect();
    let (env, _settings) = Env::for_child(&vars);
    let env = Env {
        read_stdin: Env::system().read_stdin,
        ..env
    };
    let cwd = std::env::current_dir().unwrap();
    let ran = crate::cli::execute(&args[own..], &cwd, &env);
    eprint!("{}", ran.stderr);
    std::fs::write(&out, &ran.stdout).unwrap();
    let mut code = out;
    code.push(".code");
    std::fs::write(code, format!("{}\n", ran.code)).unwrap();
}

/// Every chat-bound tool the desktop's OpenCode has is served on a server, over the same socket and
/// the same checks: each answers the call the stream showed, once, to the program's own plugin.
#[test]
fn each_chat_bound_tool_answers_the_plugin_once() {
    let (s, program) = served(true);
    s.set(
        "agent.skills.auto-create",
        ConfigValue::String("automatic".into()),
    );
    let tidy = s.root.join(".agents/skills/tidy");
    std::fs::create_dir_all(tidy.join("scripts")).unwrap();
    let text =
        "---\nname: tidy\ndescription: Tidies a note when asked.\n---\nRun scripts/run.py.\n";
    std::fs::write(tidy.join("SKILL.md"), text).unwrap();
    std::fs::write(tidy.join("scripts/run.py"), "print('tidied', 6 * 7)\n").unwrap();
    let host = s.host.clone_host();
    crate::features::approve_skill_for_tests(&host, &s.root, ".agents/skills/tidy");
    let (gateway, (chat, _said), env, server) = chatting(&s, &program);
    let Some(plugin) = Plugin::of(&s, &env) else {
        return;
    };
    let scripts = scripts_run();
    // the socket is for the agent's `writer`, not for a script of its
    let token = crate::ipc::endpoint::ipc_dir(&s.host.spawn_identity().unwrap().shared_dir);
    let token = token.join("ipc.token");
    assert!(token.is_file());
    let reads_token = format!(
        "try:\n    said = open({:?}).read()\nexcept OSError:\n    said = 'kept'\nprint('sum', 40 + 2, said)",
        token.display().to_string()
    );
    assert!(scripts || std::env::var_os("CI").is_none(), "no sandbox");
    let calls = [
        (
            "temp_write",
            json!({"path": "beds.txt", "text": "three beds"}),
            "beds.txt",
        ),
        ("temp_read", json!({"path": "beds.txt"}), "three beds"),
        ("temp_list", json!({}), "beds.txt"),
        (
            "skill_create",
            json!({"name": "water", "description": "Waters when asked.", "body": "Water."}),
            "water",
        ),
        (
            "skill_update",
            json!({"name": "water", "body": "Water twice."}),
            "water",
        ),
        ("list_secrets", json!({}), ""),
        // the user is asked, and the call waits for the answer
        (
            "ask_user_for_secret",
            json!({"name": "GARDEN_KEY", "reason": "to read the garden"}),
            "GARDEN_KEY",
        ),
        ("run_python", json!({"code": reads_token}), "sum 42 kept"),
        (
            "skill_run",
            json!({"skill": "tidy", "script": "scripts/run.py"}),
            "tidied 42",
        ),
    ];
    let bound: std::collections::BTreeSet<String> = crate::cli::registry::commands()
        .filter(|c| c.chat_bound())
        .map(|c| crate::cli::mcp::tool_name_of(c.name))
        .collect();
    assert_eq!(bound, calls.iter().map(|(n, ..)| n.to_string()).collect());
    let served: Vec<_> = calls
        .iter()
        .filter(|(n, ..)| scripts || !["run_python", "skill_run"].contains(n))
        .collect();
    let mut steps = Vec::new();
    for (tool, input, _) in &served {
        for event in called(&format!("writer_{tool}"), &format!("call_{tool}"), input) {
            server.emit(&event);
        }
        steps.push(step(tool, &format!("call_{tool}"), input.clone()));
    }
    let answers = std::thread::scope(|scope| {
        scope.spawn(|| {
            wait_for("the card for the secret", || {
                !s.sessions().open_cards(SERVE_LABEL, &chat).is_empty()
            });
            // stored from a paired desktop, which ends the card
            let put = json!({"name": "GARDEN_KEY", "value": "long-enough-value-1"});
            s.control("secrets.put", put).unwrap();
        });
        plugin.run(&s, &program, &steps)
    });
    for ((tool, _, want), answer) in served.iter().zip(&answers) {
        let said = answer["ok"]
            .as_str()
            .unwrap_or_else(|| panic!("{tool}: {answer}"));
        assert!(said.contains(want), "{tool}: {answer}");
    }
    assert!(s
        .read(".agents/skills/water/SKILL.md")
        .contains("Water twice."));
    // the same calls again, one the stream never showed, and one with other arguments
    steps.push(step("temp_list", "call_unseen", json!({})));
    server.emit(
        &called(
            "writer_temp_read",
            "call_other",
            &json!({"path": "beds.txt"}),
        )[0],
    );
    server.emit(
        &called(
            "writer_temp_read",
            "call_other",
            &json!({"path": "beds.txt"}),
        )[1],
    );
    steps.push(step("temp_read", "call_other", json!({"path": "else.txt"})));
    for (again, step) in plugin.run(&s, &program, &steps).iter().zip(&steps) {
        assert!(
            again["ok"].is_null() && again["error"].is_string(),
            "{step}: {again}"
        );
    }

    // a process outside the program's tree, with everything the plugin has: refused, and the call is
    // still the plugin's
    for event in called("writer_temp_list", "call_late", &json!({})) {
        server.emit(&event);
    }
    let late = [step("temp_list", "call_late", json!({}))];
    let (command, out) = plugin.command(&s, &late);
    let ran = std::process::Command::new(&command[0])
        .args(&command[1..])
        .envs(env.iter().map(|(k, v)| (k, v)))
        .status()
        .unwrap();
    assert!(ran.success());
    let outside = std::fs::read_to_string(out).unwrap();
    assert!(
        outside.contains("error") && !outside.contains("beds"),
        "{outside}"
    );
    let answers = plugin.run(&s, &program, &late);
    assert!(
        answers[0]["ok"].to_string().contains("beds.txt"),
        "{answers:?}"
    );
    // and with a key that is not this program's
    for event in called("writer_temp_list", "call_key", &json!({})) {
        server.emit(&event);
    }
    let key = PathBuf::from(var(&env, "OPENCODE_CONFIG").unwrap());
    let key = key.with_extension("tools").join("tool-key");
    std::fs::write(key, "another-chats-key").unwrap();
    let answers = plugin.run(&s, &program, &[step("temp_list", "call_key", json!({}))]);
    assert!(answers[0]["error"].is_string(), "{answers:?}");
    gateway.shutdown();
}

/// Does this machine have what a script needs? CI's does.
fn scripts_run() -> bool {
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    let runs = crate::pysandbox::available(&Default::default(), &find);
    if !runs {
        assert!(std::env::var_os("CI").is_none(), "no script runs here");
        eprintln!("skipped: no sandbox or no python3");
    }
    runs
}

/// On a server whose sandbox runs offline only, what needs the network is refused with the reason and
/// opens no card: no answer could run it. What stays offline runs.
#[test]
fn an_online_run_is_refused_with_no_card_where_scripts_run_offline_only() {
    let (s, program) = served(true);
    if !scripts_run() {
        return;
    }
    s.host.state_online_runs(false);
    s.set("agent.permission-mode", ConfigValue::String("auto".into()));
    s.set("agent.python.network", ConfigValue::Bool(true));
    let store = s.host.secrets().unwrap();
    store.user_set("GARDEN_KEY", "long-enough-value-1").unwrap();
    let agent = &crate::pysandbox::secrets::CONSUMER;
    store.set_access("GARDEN_KEY", agent, true).unwrap();
    let (gateway, (chat, _said), env, server) = chatting(&s, &program);
    let Some(plugin) = Plugin::of(&s, &env) else {
        return;
    };
    let code = "print('sum', 40 + 2)";
    let calls = [
        (json!({"code": code, "online": true}), false),
        (json!({"code": code, "secrets": "GARDEN_KEY"}), false),
        (json!({"code": code}), true),
    ];
    let mut steps = Vec::new();
    for (n, (input, _)) in calls.iter().enumerate() {
        let id = format!("call_{n}");
        for event in called("writer_run_python", &id, input) {
            server.emit(&event);
        }
        steps.push(step("run_python", &id, input.clone()));
    }
    // (a card would hold the calls back: nobody answers here)
    for ((input, runs), answer) in calls.iter().zip(plugin.run(&s, &program, &steps)) {
        let said = answer.to_string();
        assert_eq!(said.contains("sum 42"), *runs, "{input}: {answer}");
        let refused = said.contains("Python runs offline only here (");
        assert_eq!(refused, !*runs, "{input}: {answer}");
    }
    assert!(s.sessions().open_cards(SERVE_LABEL, &chat).is_empty());
    gateway.shutdown();
}

/// What the desktop asks about a script, a server asks too, in auto mode as well: the call opens its
/// card and waits, a yes runs the script in that same call, the stricter yes runs it with less, and a
/// no is the end of it. Nothing runs before the answer.
#[test]
fn a_run_that_needs_the_user_waits_for_its_card_and_answers_in_the_same_call() {
    use crate::agent::cards::{CardChoice, CardReply};
    let (s, program) = served(true);
    if !scripts_run() {
        return;
    }
    s.host.state_online_runs(true);
    s.set("agent.permission-mode", ConfigValue::String("auto".into()));
    s.set("agent.python.network", ConfigValue::Bool(true));
    let store = s.host.secrets().unwrap();
    store.user_set("GARDEN_KEY", "long-enough-value-1").unwrap();
    let agent = &crate::pysandbox::secrets::CONSUMER;
    store.set_access("GARDEN_KEY", agent, true).unwrap();
    let tidy = s.root.join(".agents/skills/tidy");
    std::fs::create_dir_all(tidy.join("scripts")).unwrap();
    let text =
        "---\nname: tidy\ndescription: Tidies a note when asked.\n---\nRun scripts/run.py.\n";
    std::fs::write(tidy.join("SKILL.md"), text).unwrap();
    std::fs::write(tidy.join("scripts/run.py"), "print('tidied', 6 * 7)\n").unwrap();
    // a folder a script may write to once its card says yes, with no choice of its own first
    let garden = s.host.spawn_identity().unwrap().home.join(".kube/cache");
    std::fs::create_dir_all(&garden).unwrap();
    std::fs::write(garden.join("beds.txt"), "three beds").unwrap();
    let garden = garden.canonicalize().unwrap();
    let writes = |name: &str| {
        let code = format!(
            "import os\nhere = {:?}\nsaid = open(os.path.join(here, 'beds.txt')).read()\ntry:\n    open(os.path.join(here, {name:?}), 'w').write('x')\n    said += ', wrote'\nexcept OSError:\n    said += ', kept'\nprint(said)\n",
            garden.display().to_string()
        );
        json!({"code": code, "files": "~/.kube/cache rw"})
    };
    let online = |n: u32| json!({"code": format!("print('sum', 40 + {n})"), "online": true});
    let secret = "import os\nprint('got', len(os.environ['GARDEN_KEY']))\n";
    let (yes, no) = (CardChoice::Yes, CardChoice::No);
    // each call, its card, the answer to it, and what the call says then
    let calls = [
        (
            "run_python",
            online(1),
            "uses the network",
            no,
            "don't retry it",
        ),
        ("run_python", online(2), "uses the network", yes, "sum 42"),
        (
            "run_python",
            writes("strict.txt"),
            "reads folders",
            CardChoice::YesStricter,
            "three beds, kept",
        ),
        (
            "run_python",
            writes("new.txt"),
            "reads folders",
            yes,
            "three beds, wrote",
        ),
        (
            "run_python",
            json!({"code": secret, "secrets": "GARDEN_KEY"}),
            "uses GARDEN_KEY",
            yes,
            "got 19",
        ),
        (
            "skill_run",
            json!({"skill": "tidy", "script": "scripts/run.py"}),
            "Run of skill tidy",
            yes,
            "tidied 42",
        ),
    ];
    let (gateway, (chat, _said), env, server) = chatting(&s, &program);
    let Some(plugin) = Plugin::of(&s, &env) else {
        return;
    };
    let mut steps = Vec::new();
    for (n, (tool, input, ..)) in calls.iter().enumerate() {
        let id = format!("call_{n}");
        for event in called(&format!("writer_{tool}"), &id, input) {
            server.emit(&event);
        }
        steps.push(step(tool, &id, input.clone()));
    }
    let sessions = s.sessions();
    let answers = std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut before = String::new();
            for (_, _, title, choice, _) in &calls {
                let open = || sessions.open_cards(SERVE_LABEL, &chat);
                let next = || open().into_iter().map(|(_, c)| c).find(|c| c.id != before);
                wait_for(title, || next().is_some());
                let card = next().unwrap();
                assert!(card.view.title.contains(title), "{}", card.view.title);
                assert_eq!(open().len(), 1, "one card at a time");
                if *title == "reads folders" {
                    assert!(!garden.join("new.txt").exists(), "nothing ran yet");
                }
                let reply = CardReply::Chose(*choice);
                let args = json!({"chatId": chat, "cardId": card.id, "reply": reply});
                s.control("chat.card.answer", args).unwrap();
                before = card.id;
            }
        });
        plugin.run(&s, &program, &steps)
    });
    for ((tool, _, title, choice, want), answer) in calls.iter().zip(&answers) {
        let said = answer.to_string();
        assert!(said.contains(want), "{tool}, {title}, {choice:?}: {answer}");
        assert_eq!(answer["ok"].is_string(), *choice != no, "{answer}");
    }
    assert!(garden.join("new.txt").exists() && !garden.join("strict.txt").exists());
    assert!(sessions.open_cards(SERVE_LABEL, &chat).is_empty());
    gateway.shutdown();
}

/// In auto OpenCode asks nobody about a shell command: what stops one is the plugin's hook, before it
/// runs. It is the gate of the server, also for what a Code Mode script starts.
#[test]
fn the_shell_hook_of_a_chat_in_auto_stops_what_the_gate_refuses() {
    let (s, program) = served(true);
    s.set("agent.permission-mode", ConfigValue::String("auto".into()));
    let (gateway, _chat, env, _server) = chatting(&s, &program);
    let Some(plugin) = Plugin::of(&s, &env) else {
        return;
    };
    let shared = s.host.spawn_identity().unwrap().shared_dir;
    let refused = [
        "secret-tool lookup service writer".to_string(),
        "pass show x".to_string(),
        format!("cat {}/config.json", s.data.display()),
        format!(
            "cat {}",
            crate::ipc::endpoint::ipc_dir(&shared)
                .join("ipc.token")
                .display()
        ),
        "echo x > .obsidian/app.json".to_string(),
    ];
    let runs = ["ls -la", "make all"];
    let mut steps = Vec::new();
    for command in refused.iter().map(String::as_str).chain(runs) {
        // typed, and as the inner call of a script: OpenCode runs the same hook for it
        steps.push(step("shell", "call_1", json!({"command": command})));
        let code = format!(
            "const c = {}; await tools.shell({{ command: c }});",
            json!(command)
        );
        steps.push(step("execute", "call_2", json!({"code": code})));
        steps.push(step("shell", "call_2:0", json!({"command": command})));
    }
    let answers = plugin.run(&s, &program, &steps);
    for (step, answer) in steps.iter().zip(&answers) {
        let command = step["input"]["command"].as_str();
        let stopped = command.is_some_and(|c| refused.iter().any(|r| r == c));
        assert_eq!(answer["error"].is_string(), stopped, "{step}: {answer}");
        if !stopped {
            let given = command.or(step["input"]["code"].as_str());
            assert_eq!(answer["ok"].as_str(), given, "as it was written");
        }
        let failed = answer.to_string().contains("could not check");
        assert!(!failed, "the gate answered: {step}: {answer}");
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
    let out = shell(&s, &env, &["git:status"]);
    assert_eq!(out.code, EXIT_FAIL, "the desktop's alone: {}", out.stdout);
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

/// What each route of the program answers: `writer mcp` and its shell, and the plugin for the tools of
/// its chat. Together they are every tool a desktop's chat has, but those of a feature a server does
/// not run.
#[test]
fn it_has_every_tool_on_one_route_and_follows_the_switches() {
    use std::collections::BTreeSet;
    let (s, program) = served(true);
    let (gateway, _chat, env, _server) = chatting(&s, &program);
    let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}});
    let names = |list: &Value| -> BTreeSet<String> {
        let tools = list.as_array().unwrap().iter();
        tools.map(|t| t["name"].as_str().unwrap().into()).collect()
    };
    let listed = names(&mcp(&s, &env, std::slice::from_ref(&list))[0]["result"]["tools"]);
    let folder = PathBuf::from(var(&env, "OPENCODE_CONFIG").unwrap()).with_extension("tools");
    let plugin = names(&plugin_const(&folder, "TOOLS"));
    assert!(listed.is_disjoint(&plugin));
    let has: BTreeSet<String> = listed.union(&plugin).cloned().collect();
    let desktop = Env {
        host: crate::features::HostKind::Desktop,
        ..Env::for_child(&env).0
    };
    let plan = crate::features::SHIPPED_HOST_PLAN;
    let wanted: BTreeSet<String> = crate::cli::mcp::tool_specs(&desktop)
        .into_iter()
        .filter(|c| c.feature.is_none_or(|f| plan.contains(&f)))
        .filter(|c| s.tools().contains(&crate::cli::mcp::tool_name(c)) || c.chat_bound())
        .map(crate::cli::mcp::tool_name)
        .collect();
    assert_eq!(has, wanted);
    assert_eq!(has, s.tools().into_iter().collect(), "and a Claude chat's");

    s.switch("lint", false);
    let query = json!({"path":"Projects.base","view":"Open"});
    let answers = mcp(
        &s,
        &env,
        &[
            list,
            call("base_query", query),
            call("lint", json!({"path":"Words.md"})),
        ],
    );
    let [list, rows, lint] = answers.as_slice() else {
        panic!("{answers:?}");
    };
    let tools = names(&list["result"]["tools"]);
    assert!(tools.contains("base_query") && !tools.contains("lint"));
    // the version history is in the server's own folder: the server runs the tool, and no shell does
    let asked = call("git_status", json!({}));
    let status = mcp(&s, &env, std::slice::from_ref(&asked));
    assert_eq!(status[0]["result"]["isError"], false, "{status:?}");
    assert_eq!(
        status[0]["result"]["content"][0]["text"],
        s.ok("git_status", json!({})),
        "as a Claude chat's"
    );
    // not with the mark of Writer's MCP server either, which a shell can set
    let mut marked = env.clone();
    let mark = crate::cli::mcp::NATIVE_CHAT_BOUND;
    marked.push((crate::cli::mcp::NATIVE_ENV.into(), mark.into()));
    for env in [&env, &marked] {
        let out = shell(&s, env, &["git:status"]);
        assert_eq!(out.code, EXIT_FAIL);
        assert!(out.stderr.contains("only the server"), "{}", out.stderr);
    }

    let text = |reply: &Value| reply.to_string();
    assert!(text(rows).contains("Projects/A.md") || text(rows).contains("hours"));
    assert!(text(lint).contains("turned off"), "{lint}");
    let out = shell(&s, &env, &["base:query", "path=Projects.base", "view=Open"]);
    assert_eq!(out.code, EXIT_OK, "{}", out.stderr);
    gateway.shutdown();
}

/// The plugin's gate is the host's: its private folder, its socket's token and the folders of the
/// vault nobody writes are refused. It does not know the chat's mode, so it says what no mode allows:
/// the approval a command needs in another one is asked by the host, after this.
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
        serde_json::from_str(&s.chat_gate().in_auto(true).decide(command).to_json()).unwrap()
    };
    let secret = format!("cat {}/secrets.json", s.data.display());
    let shared = s.host.spawn_identity().unwrap().shared_dir;
    let token = crate::ipc::endpoint::ipc_dir(&shared).join("ipc.token");
    assert!(token.exists());
    let token = format!("cat {}", token.display());
    let commands = [
        "ls",
        "rm -rf .git",
        "echo x > .obsidian/app.json",
        secret.as_str(),
        token.as_str(),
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
        for (command, answer) in commands.iter().zip(&got).skip(1).take(4) {
            assert_eq!(answer["kind"], "deny", "{command}: {answer}");
        }
        for answer in [&got[0], &got[5]] {
            assert_eq!(answer["kind"], "allow");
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
