//! OpenCode on a headless host, over a real [`super::ServeHost`] composed as `writer serve` composes
//! it: the backend behind the gateway's own agent port, a process only once something asks, the files
//! and the environment that process gets, Writer's tools as its `writer` commands see them, and the
//! end of the process with the vault and with the host. The program is a script in a temporary
//! folder that stands for `opencode`; the server it announces is the fake one of the feature's own
//! tests. No real CLI and no network.
#![cfg(unix)]

use super::feature_tests::{wait_for, Served};
use super::SERVE_LABEL;
use crate::cli::{Env, Outcome, EXIT_FAIL, EXIT_OK};
use crate::config::ConfigValue;
use crate::features::gateway::core::agent::{AgentOpen, AgentPort};
use crate::features::gateway::host_agent::HostAgent;
use crate::features::host::Host;
use crate::features::lifecycle;
use crate::features::opencode::fake_server_tests::FakeServer;
use crate::features::opencode::opencode_api::MIN_VERSION;
use crate::features::scope::FeatureScope;
use crate::settings_snapshot::SNAPSHOT_ENV;
use serde_json::{json, Value};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

type Vars = Vec<(String, String)>;

fn var<'a>(env: &'a Vars, name: &str) -> Option<&'a str> {
    let (_, v) = env.iter().find(|(k, _)| k == name)?;
    Some(v)
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// The program: it answers `--version`, writes its environment next to itself, waits for the port
/// the test's server listens on, says the ready line and stays.
struct Program(PathBuf);

impl Program {
    fn in_folder(dir: &Path) -> Self {
        std::fs::create_dir_all(dir).unwrap();
        let program = Self(dir.join("opencode"));
        let script = format!(
            r#"#!/bin/sh
me=$0
[ "$1" = "--version" ] && {{ echo "{MIN_VERSION}"; exit 0; }}
echo $$ > "$me.pid"
env > "$me.tmp" && mv "$me.tmp" "$me.env"
while [ ! -s "$me.port" ]; do sleep 0.05; done
echo "server listening on http://127.0.0.1:$(cat "$me.port")"
exec sleep 600
"#
        );
        std::fs::write(&program.0, script).unwrap();
        std::fs::set_permissions(&program.0, std::fs::Permissions::from_mode(0o755)).unwrap();
        program
    }

    fn file(&self, ext: &str) -> PathBuf {
        PathBuf::from(format!("{}.{ext}", self.0.display()))
    }

    fn was_started(&self) -> bool {
        self.file("pid").exists()
    }

    /// Answers the next start from another thread, as the program's own server would.
    fn serve(&self) -> std::thread::JoinHandle<(Vars, Arc<FakeServer>)> {
        let (env, port, tmp) = (self.file("env"), self.file("port"), self.file("port-tmp"));
        std::thread::spawn(move || {
            wait_for("the program starts", || env.exists());
            let vars: Vars = std::fs::read_to_string(&env)
                .unwrap()
                .lines()
                .filter_map(|l| l.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect();
            let server = FakeServer::of_env(MIN_VERSION, &vars);
            std::fs::write(&tmp, server.port.to_string()).unwrap();
            std::fs::rename(&tmp, &port).unwrap();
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
    // asked once a run and slow with some shells: before anything here waits for a start
    crate::plugin_env::login_path();
    let s = Served::over(container, |_| {});
    let program = Program::in_folder(&match s.host.spawn_identity() {
        Some(identity) => identity.bin_dir,
        None => s.data.with_file_name("programs"),
    });
    if !container {
        let path = program.0.to_string_lossy().into_owned();
        s.set("agent.opencode.binary-path", ConfigValue::String(path));
    }
    (s, program)
}

/// The gateway's agent port with the scope it lives in, made as its feature makes them.
struct Gateway {
    agent: HostAgent,
    _scope: FeatureScope,
}

impl std::ops::Deref for Gateway {
    type Target = HostAgent;
    fn deref(&self) -> &HostAgent {
        &self.agent
    }
}

fn gateway(s: &Served) -> Gateway {
    let scope = lifecycle::for_agents(FeatureScope::new("a-gateway", None), &s.host);
    let points = s.host.points().unwrap();
    Gateway {
        agent: HostAgent::new(s.host.clone_host(), scope.spawner(), points),
        _scope: scope,
    }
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
    for (name, value) in s.host.spawn_identity().into_iter().flat_map(|i| i.env) {
        assert_eq!(var(env, &name), Some(value.as_str()), "{name}");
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
    let sessions = gateway.ensured_sessions().unwrap();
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
                assert_eq!((mode(&folder), mode(&config)), (0o750, 0o640));
                assert_eq!(mode(&wrapper), 0o750);
            }
            None => {
                assert_eq!(folder, s.data.join("opencode"));
                assert_eq!(mode(&config), 0o600);
                assert_eq!(mode(&wrapper), 0o700);
            }
        }
        close(&s);
        wait_for("the program ends", || !program.runs());
    }
}

/// `/new <project> opencode` and a first message: the chat's own start, with the skills of the host,
/// and the prompt reaches the program. It ends when the host does.
#[test]
fn a_chat_of_the_gateway_runs_on_it_and_the_hosts_exit_ends_it() {
    let (s, program) = served(true);
    let serving = program.serve();
    let gateway = gateway(&s);
    let chat = uuid::Uuid::new_v4().to_string();
    gateway.open(
        AgentOpen {
            root: s.root.clone(),
            label: SERVE_LABEL.into(),
            chat_id: chat.clone(),
            project_path: None,
            backend: Some("opencode".into()),
            model: None,
        },
        Arc::new(|_| {}),
    );
    assert!(!program.was_started(), "an open chat starts nothing");
    gateway.send(&chat, "water the plants").unwrap();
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
    assert_eq!(mode(&plugin), 0o750);
    assert_eq!(mode(&plugin.join("server.js")), 0o640);
    assert!(!plugin.join("tool-key").exists(), "no route, no key to it");
    let config = std::fs::read_to_string(config).unwrap();
    let config: Value = serde_json::from_str(&config).unwrap();
    let bundle = s.host.skills_bundle_home().unwrap();
    let skills: Vec<PathBuf> = serde_json::from_value(config["skills"].clone()).unwrap();
    let ours: Vec<_> = skills.iter().filter(|p| p.starts_with(&bundle)).collect();
    assert!(!ours.is_empty(), "{skills:?} below {}", bundle.display());
    let skill = ours.iter().map(|p| p.join("writer-bases/SKILL.md"));
    let skill = skill.into_iter().find(|p| p.is_file()).expect("a skill");
    // the agent is another user: every folder down to it lets them in, by the way it is named and
    // by the way it really is
    for path in [skill.clone(), skill.canonicalize().unwrap()] {
        let home = [bundle.clone(), bundle.canonicalize().unwrap()];
        let below = path
            .ancestors()
            .take_while(|p| !home.contains(&p.to_path_buf()));
        for (i, p) in below.enumerate() {
            let needs = if i == 0 { 0o004 } else { 0o005 };
            assert_eq!(mode(p) & needs, needs, "{}", p.display());
        }
    }
    // nothing is said of the tools it does not have (Python's, once a host runs it)
    assert!(!config.to_string().contains("run_python"));
    gateway.shutdown();
    assert!(program.runs(), "the server is the vault's, not the chat's");
    lifecycle::exit_until(&s.host, Instant::now() + crate::close::CLOSE_TOTAL);
    wait_for("the program ends", || !program.runs());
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
    let after = gateway.fetch_models("opencode").unwrap();
    assert_eq!(after, before[1..], "only {off} is gone");
    assert_eq!(gateway.list_models(Some("opencode")), after);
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
        let source = crate::agent::shell_gate::OriginGateSource {
            inner: s.host.gate_source(),
            origin: crate::agent::session::SessionOrigin::HostGateway,
        };
        let (root, cwd) = (s.root.clone(), s.root.clone());
        let gate = crate::agent::shell_gate::ShellGate::new(
            Arc::new(source),
            root,
            cwd,
            false,
            Vec::new(),
        );
        serde_json::from_str(&gate.decide(command).to_json()).unwrap()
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

/// The program's user reads every file Writer gave it and changes none (the image's own users).
#[test]
fn the_agent_reads_opencodes_files_and_changes_none_of_them() {
    use crate::spawn_identity::{run_as_agent, tests_support, ChildFiles, SpawnIdentity};
    if !tests_support::skip_unless_host_ids(
        "the_agent_reads_opencodes_files_and_changes_none_of_them",
    ) {
        return;
    }
    let tmp = tests_support::host_test_tempdir();
    let id = SpawnIdentity::for_host_data_dir(&tmp.path().join("writer"));
    let files = ChildFiles::new(Some(&id), &id.data_dir).unwrap();
    let dir = files.dir().join("opencode");
    files.make_folder(&dir).unwrap();
    for (name, mode) in [
        ("vault.json", files.file_mode()),
        ("writer-shell", files.program_mode()),
    ] {
        crate::plugins::write_atomic_mode(&dir, name, b"#!/bin/sh\necho ran\n", mode).unwrap();
        // the host's own group on the image; root runs this test with another
        std::os::unix::fs::chown(dir.join(name), None, Some(id.gid)).unwrap();
    }
    let args = [dir.as_os_str()];
    let agent = |script: &str| run_as_agent(&id, script, &args, Duration::from_secs(30)).unwrap();
    assert!(agent("cat \"$1/vault.json\"").status.success());
    assert_eq!(agent("\"$1/writer-shell\"").stdout, b"ran\n");
    // SAFETY: geteuid is an always-safe libc call.
    if unsafe { libc::geteuid() } == id.uid {
        return; // the agent itself runs the test: it owns the folder
    }
    for script in [
        "echo x >> \"$1/vault.json\"",
        "echo x >> \"$1/writer-shell\"",
        "rm -f \"$1/vault.json\"",
        "echo x > \"$1/new\"",
        "mv \"$1\" \"$1.old\"",
    ] {
        assert!(!agent(script).status.success(), "{script}");
    }
}
