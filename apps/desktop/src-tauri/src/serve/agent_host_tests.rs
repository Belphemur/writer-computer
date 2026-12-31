//! The `agent` feature and its children on a real host (`feature_tests::Served`), with the gateway
//! off: a chat the host runs itself through the fake `claude`, its note, its launch, and what a
//! paired desktop may do with it over the control commands.

use super::feature_tests::{wait_for, Served};
use super::*;
use crate::agent::chat_store::{self, ExpectedWriter, Quiet};
use crate::agent::events::AgentEvent;
use crate::agent::host_chats::{ChatNews, ChatSink, HostChat, HostChats};
use crate::agent::session::SessionOrigin;
use crate::config::ConfigValue;
use crate::control::commands::{find, ControlHost};
use crate::features::host::Host as FeatureHost;
use crate::ipc::protocol::IpcError;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const DESK: &str = "desk-1";

/// The host with the fake `claude` as its agent program, which notes how it was started.
pub(crate) struct AgentHost {
    pub(crate) served: Served,
    log: PathBuf,
    child_env: PathBuf,
    /// The cards its chats showed ([`AgentHost::send`]).
    cards: Arc<parking_lot::Mutex<Vec<String>>>,
}

/// This machine lacks what a test needs. CI has it all: there it is a failure, never a silent pass.
fn skip(why: &str) {
    assert!(std::env::var_os("CI").is_none(), "cannot run on CI: {why}");
    eprintln!("skipped: {why}");
}

/// `None`: the fake agent needs `node`, which is not installed.
pub(crate) fn agent_host() -> Option<AgentHost> {
    agent_host_in(true, |_| {})
}

fn agent_host_in(container: bool, before: impl FnOnce(&Path)) -> Option<AgentHost> {
    if !crate::test_script::installed("node") {
        skip("node is not installed");
        return None;
    }
    let mut made = None;
    let served = Served::over(container, |data| {
        let dir = data.parent().unwrap().join("fake");
        std::fs::create_dir_all(&dir).unwrap();
        let (log, child_env) = (dir.join("log"), dir.join("env"));
        let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../e2e/fixtures/agent-fake-claude/fake-claude.cjs")
            .canonicalize()
            .unwrap();
        // the version is answered with no `node` started: its probe is bounded, and a loaded
        // machine is slow to start one
        let program = dir.join("claude");
        crate::test_script::write_program(
            &program,
            &format!(
                "#!/bin/sh\ncase \"$*\" in --version) echo '2.1.346 (Claude Code)'; exit;; *stream-json*) env > '{}';; esac\nexport FAKE_CLAUDE_LOG='{}' FAKE_CLAUDE_HOME='{}' FAKE_CLAUDE_VERSION='2.1.346'\nexec node '{}' \"$@\"\n",
                child_env.display(),
                log.display(),
                dir.join("home").display(),
                fake.display()
            ),
        );
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        let line = format!("agent.binary-path = {}\n", program.display());
        std::fs::write(data.join("config"), line).unwrap();
        before(data);
        made = Some((log, child_env));
    });
    let (log, child_env) = made.unwrap();
    Some(AgentHost {
        served,
        log,
        child_env,
        cards: Arc::default(),
    })
}

impl AgentHost {
    pub(crate) fn chats(&self) -> Arc<HostChats> {
        crate::features::host_chats(&self.served.host.features().unwrap()).expect("the agent is on")
    }

    fn device(&self) -> String {
        crate::device::existing_id(&self.served.data).unwrap()
    }

    /// A chat this host owns, with its note and no message.
    pub(crate) fn chat(&self) -> HostChat {
        let root = &self.served.root;
        let chat_id = uuid::Uuid::new_v4().to_string();
        let note =
            format!("---\nwriter-chat-id: \"{chat_id}\"\nwriter-chat-title: \"Plans\"\n---\n");
        chat_store::save_with(
            root,
            &chat_id,
            &note,
            Some("Plans"),
            &ExpectedWriter::none(),
            &Quiet,
        )
        .unwrap();
        chat_store::claim_if_unowned(root, &chat_id, &self.device(), 1_000, &Quiet).unwrap();
        HostChat {
            root: root.clone(),
            label: SERVE_LABEL.into(),
            chat_id,
            project_path: None,
            backend: None,
            model: None,
        }
    }

    /// Send `text` to the chat; what the chat says from then on is the answer, an error in it too.
    pub(crate) fn send(&self, chat: &HostChat, text: &str) -> Arc<parking_lot::Mutex<String>> {
        let said = Arc::new(parking_lot::Mutex::new(String::new()));
        let (into, cards) = (Arc::clone(&said), Arc::clone(&self.cards));
        let sink: ChatSink = Arc::new(move |news| match news {
            ChatNews::Event {
                event:
                    event @ (AgentEvent::PermissionRequest { .. }
                    | AgentEvent::SecretRequest { .. }
                    | AgentEvent::SecretRunRequest { .. }
                    | AgentEvent::CardWaiting { .. }),
                ..
            } => cards.lock().push(format!("{event:?}")),
            ChatNews::Event {
                event: AgentEvent::Error { kind, message, .. },
                ..
            } => into.lock().push_str(&format!("{kind:?}: {message}\n")),
            ChatNews::Event {
                event: AgentEvent::Text { text, .. },
                ..
            } => into.lock().push_str(text),
            _ => {}
        });
        if let Err(e) = self
            .chats()
            .send(chat, SessionOrigin::HostControl, Some(sink), text)
        {
            panic!("{text}: {e}: {}", said.lock());
        }
        said
    }

    pub(crate) fn note(&self, chat: &HostChat) -> String {
        chat_store::load(&self.served.root, &chat.chat_id)
            .unwrap()
            .1
    }

    pub(crate) fn written(&self, chat: &HostChat, what: &str) -> String {
        let end = std::time::Instant::now() + crate::test_script::PATIENCE;
        loop {
            let note = self.note(chat);
            if note.contains(what) {
                return note;
            }
            assert!(std::time::Instant::now() < end, "no {what} in {note}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Call one of Writer's tools from inside the chat: the running agent asks for it over its own
    /// stream, and its answer is the reply. How long that took is the second value.
    fn tool(&self, chat: &HostChat, name: &str, arguments: Value) -> (String, Duration) {
        let call = json!({"name": name, "arguments": arguments});
        let began = std::time::Instant::now();
        let before = self.note(chat).matches("IN-PROCESS:").count();
        self.send(chat, &format!("[fake:in-process-call] {call}"));
        let answers = || self.note(chat).matches("IN-PROCESS:").count();
        wait_for(&format!("{name} answered"), || answers() > before);
        let took = began.elapsed();
        wait_for("the turn ended", || {
            !self.chats().turn(&chat.chat_id).running
        });
        let note = self.note(chat);
        let answer = note.rsplit("IN-PROCESS:").next().unwrap();
        (answer.to_string(), took)
    }

    /// How the agent's process was started, the last time: its arguments and its environment.
    fn launch(&self) -> (Vec<String>, String) {
        let log = std::fs::read_to_string(&self.log).unwrap();
        let argv = log
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .rfind(|v| v["ev"] == "spawn")
            .expect("a chat's process");
        let argv = argv["argv"].as_array().unwrap();
        let argv = argv.iter().map(|a| a.as_str().unwrap().into()).collect();
        (argv, std::fs::read_to_string(&self.child_env).unwrap())
    }

    fn control(&self, command: &str, args: Value) -> Result<Value, IpcError> {
        let host = Arc::new(ControlHost::new(
            Arc::new(self.served.host.clone()),
            self.served.data.clone(),
            self.served.root.clone(),
            Vec::new(),
        ));
        let args = crate::ipc::protocol::to_wire(&args).unwrap();
        let reply = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(crate::control::server::dispatch_endpoint(
                find(command).unwrap(),
                &host,
                DESK,
                args,
                crate::test_script::PATIENCE,
            ))?;
        Ok(crate::cli::cmd_app::wire_to_json(reply))
    }
}

fn values_of<'a>(argv: &'a [String], flag: &str) -> Vec<&'a str> {
    argv.windows(2)
        .filter(|w| w[0] == flag)
        .map(|w| w[1].as_str())
        .collect()
}

#[test]
fn a_chat_of_the_host_is_written_followed_and_handed_over_with_the_gateway_off() {
    let Some(h) = agent_host() else { return };
    let features = h.served.host.features().unwrap();
    assert!(!crate::features::lifecycle::is_started(
        &features, "gateway"
    ));
    assert!(!h.chats().has_writer(), "an idle host has no writer thread");
    let chat = h.chat();
    h.send(&chat, "water the plants");
    h.written(&chat, "FAKE-CLAUDE-REPLY: water the plants");

    let sessions = crate::features::control_chat_sessions(&h.served.host).unwrap();
    assert!(Arc::ptr_eq(&sessions, h.chats().sessions()));
    assert!(Arc::ptr_eq(
        &sessions,
        &crate::features::agent_sessions(&features).unwrap()
    ));

    let id = json!({"chatId": chat.chat_id});
    let followed = h.control("follow.subscribe", id.clone()).unwrap();
    assert_eq!(followed["ownerDeviceId"], json!(h.device()));
    assert!(followed["afterSeq"].as_u64().unwrap() > 0, "{followed}");
    let renamed = h
        .control(
            "chat.action",
            json!({"chatId": chat.chat_id, "action": "rename", "title": "Garden"}),
        )
        .unwrap();
    assert_eq!(renamed["summary"]["title"], "Garden");

    let taken = h.control("ownership.take", id).unwrap();
    let markdown = taken["markdown"].as_str().unwrap();
    assert!(markdown.contains("FAKE-CLAUDE-REPLY: water the plants"));
    wait_for("the host's process is gone", || {
        h.chats().sessions().by_chat(&chat.chat_id).is_none()
    });

    // and back: the host goes on with the chat the desktop gave it
    let desk = chat_store::meta_from_text(&h.note(&chat)).unwrap().unwrap();
    assert_eq!(desk.owner.as_deref(), Some(DESK));
    let handed = chat_store::handoff(
        &h.served.root,
        &chat.chat_id,
        &ExpectedWriter::from_meta(&desk),
        &h.device(),
        chat_store::HandoffComment {
            from: DESK.into(),
            from_name: None,
            to: h.device(),
            epoch: 0,
            at: 0,
            source: chat_store::HandoffSource::Replay,
            reason: None,
            summary: "The plants are watered.".into(),
        },
        5_000,
        &Quiet,
    )
    .unwrap();
    let given = h
        .control(
            "ownership.give",
            json!({"chatId": chat.chat_id, "markdown": handed.0, "epoch": handed.1}),
        )
        .unwrap();
    assert_eq!(given["accepted"], true, "{given}");
    h.send(&chat, "and the garden");
    // what was done on the desktop is told to the agent with its first message here
    let told = "FAKE-CLAUDE-REPLY: [Handed off from desk-1] The plants are watered.";
    h.written(&chat, told);

    h.control(
        "chat.action",
        json!({"chatId": chat.chat_id, "action": "archive"}),
    )
    .unwrap();
}

/// What a turn had said when the agent is switched off is in the note, and what it is switched on
/// again with is another store that goes on with the same chat.
#[test]
fn switching_the_agent_off_ends_its_chats_with_their_notes_whole() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let writer = crate::agent::chat_note_writer::ChatNoteWriter::new(
        h.served.root.clone(),
        Duration::from_secs(600),
        crate::agent::host_chats::host_writes_for(FeatureHost::clone_host(&h.served.host)),
        Some(h.device()),
    );
    h.chats().set_note_writer(&h.served.root, Arc::new(writer));
    let said = h.send(&chat, "[fake:slow] half an answer");
    // said, and not in the note yet: the turn goes on, and a note waits before it is written
    let reply = "FAKE-CLAUDE-REPLY: half an answer";
    wait_for("the agent said it", || said.lock().contains(reply));
    assert!(h.chats().turn(&chat.chat_id).running);
    assert!(!h.note(&chat).contains(reply));
    let first = Arc::downgrade(&h.chats());
    h.served.switch("agent", false);
    assert!(first.upgrade().is_none(), "nothing keeps the store");
    let note = h.note(&chat);
    assert!(note.contains(reply), "{note}");
    assert!(crate::features::control_chat_sessions(&h.served.host).is_none());
    h.served.switch("agent", true);
    h.send(&chat, "once more");
    h.written(&chat, "FAKE-CLAUDE-REPLY: once more");
}

/// The launch of a host chat: Writer's bundle, the rules of its tools, the agent's own user and
/// folders, and the published settings. What Writer keeps for the chat stays in the host's folder,
/// which the agent's user cannot read, and its tools follow that folder's settings.
#[test]
fn a_chat_of_the_host_starts_with_the_bundle_the_guidance_and_the_agents_own_folders() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    h.send(&chat, "hello");
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello");
    let (argv, env) = h.launch();
    let identity = FeatureHost::spawn_identity(&h.served.host).unwrap();
    let plugins = values_of(&argv, "--plugin-dir");
    assert!(
        plugins
            .iter()
            .any(|p| Path::new(p).starts_with(&identity.skills_dir)),
        "{plugins:?}"
    );
    let prompt = values_of(&argv, "--append-system-prompt").join("\n");
    assert!(
        prompt.contains("skill_create"),
        "the features' rules: {prompt}"
    );
    let has = |name: &str, value: &Path| {
        let line = format!("{name}={}", value.display());
        assert!(env.lines().any(|l| l == line), "{line} is not in\n{env}");
    };
    has("HOME", &identity.home);
    has("CLAUDE_CONFIG_DIR", &identity.claude_dir);
    let copy = FeatureHost::settings_snapshot(&h.served.host).unwrap();
    has(crate::settings_snapshot::SNAPSHOT_ENV, &copy);
    let launcher = crate::agent::cli_launcher::folder(Some(&identity), &h.served.data);
    assert!(env
        .lines()
        .any(|l| l.starts_with(&format!("PATH={}:", launcher.display()))));

    let agents = identity.bin_dir.parent().unwrap();
    assert!(
        h.served.data.join("python").is_dir(),
        "the chat's temp folder"
    );
    assert!(!agents.join("python").exists());
    assert!(!agents.join("agent-route.json").exists());

    h.served.switch("icons", false);
    let (answer, _) = h.tool(&chat, "icon_get", json!({"path": "Words.md"}));
    assert!(
        answer.contains("the icons feature is turned off"),
        "{answer}"
    );
}

/// The image's check runs the launcher and starts no chat, so it is made with the feature.
#[test]
fn the_launcher_is_there_before_the_first_chat() {
    let s = Served::over(true, |_| {});
    let identity = FeatureHost::spawn_identity(&s.host).unwrap();
    let folder = crate::agent::cli_launcher::folder(Some(&identity), &s.data);
    assert!(folder.starts_with(&identity.shared_dir));
    let launcher = folder.join(crate::agent::cli_launcher::LAUNCHER_NAME);
    assert_eq!(
        std::fs::read_link(launcher).unwrap(),
        std::env::current_exe().unwrap()
    );
}

/// The agent's settings are in the host's schema: what is not set is the schema's default, and a
/// list written as one line in the config file is a list, before and after the host writes the
/// file itself, in the host and in what its agents read.
#[test]
fn the_hosts_agent_settings_are_the_schemas() {
    let line = "agent.disallowed-tools = Bash(rm *)\n";
    let s = Served::over(true, |data| {
        std::fs::write(data.join("config"), line).unwrap();
    });
    let keys = crate::agent::backend::claude().ops().setting_keys();
    let read = || crate::agent::host_settings::host_agent_settings(&s.host, keys);
    assert!(read()
        .allowed_tools
        .contains(&"Bash(writer bases)".to_string()));
    let denied = Some(ConfigValue::List(vec!["Bash(rm *)".into()]));
    let stored = || FeatureHost::global_setting(&s.host, "agent.disallowed-tools");
    assert_eq!(stored(), denied);
    s.set("agent.effort", ConfigValue::String("high".into()));
    assert_eq!(stored(), denied);
    assert_eq!(read().disallowed_tools, ["Bash(rm *)"]);
    // a caller that writes a string under the key is read as a list all the same
    s.set(
        "agent.disallowed-tools",
        ConfigValue::String("Bash(mv *)".into()),
    );
    assert_eq!(read().disallowed_tools, ["Bash(mv *)"]);
}

const TIDY: &str = ".agents/skills/tidy";

/// A skill of the vault with one script.
fn tidy(h: &AgentHost) {
    let dir = h.served.root.join(TIDY);
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    let text =
        "---\nname: tidy\ndescription: Tidies a note when asked.\n---\nRun scripts/run.py.\n";
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
    std::fs::write(dir.join("scripts/run.py"), "print('tidied', 6 * 7)\n").unwrap();
}

/// The skills of the vault are handed to a host chat, as links the agent's user can follow, and
/// its tools list them; so do the tools of the chat's temp storage and of the projects.
#[test]
fn a_chat_of_the_host_has_the_vaults_skills_its_temp_storage_and_the_projects() {
    let Some(h) = agent_host() else { return };
    tidy(&h);
    let project = "---\ncopilot-project-id: garden\ncopilot-project-name: Garden\n---\n";
    std::fs::create_dir_all(h.served.root.join("Projects/Garden")).unwrap();
    std::fs::write(h.served.root.join("Projects/Garden/project.md"), project).unwrap();
    let chat = h.chat();
    let (listed, _) = h.tool(&chat, "skill_list", json!({}));
    assert!(listed.contains("tidy"), "{listed}");
    let (argv, _) = h.launch();
    let handed = values_of(&argv, "--plugin-dir")
        .into_iter()
        .map(|p| Path::new(p).join("skills/tidy"))
        .find(|p| p.join("SKILL.md").is_file())
        .unwrap_or_else(|| panic!("no folder with the skill in {argv:?}"));
    assert_eq!(
        std::fs::read_link(handed).unwrap(),
        h.served.root.join(TIDY)
    );

    let (wrote, _) = h.tool(
        &chat,
        "temp_write",
        json!({"path": "beds.txt", "text": "three beds"}),
    );
    assert!(wrote.contains("beds.txt"), "{wrote}");
    let (kept, _) = h.tool(&chat, "temp_read", json!({"path": "beds.txt"}));
    assert!(kept.contains("three beds"), "{kept}");
    let archived = h
        .served
        .ok("project_archive", json!({"path": "Projects/Garden"}));
    assert!(archived.contains("Garden"), "{archived}");
    assert!(!h.served.root.join("Projects/Garden").exists());

    h.served.switch("skills", false);
    let next = h.chat();
    h.send(&next, "hello");
    h.written(&next, "FAKE-CLAUDE-REPLY: hello");
    let (argv, _) = h.launch();
    let none = values_of(&argv, "--plugin-dir")
        .iter()
        .all(|p| !Path::new(p).join("skills/tidy").exists());
    assert!(none, "{argv:?}");
}

/// What only a card allows is refused at once, in the same words whatever the tool, and leaves
/// nothing open or written.
#[test]
fn a_call_that_needs_a_card_is_refused_at_once_on_a_host() {
    let Some(h) = agent_host() else { return };
    tidy(&h);
    h.served
        .set("agent.python.network", ConfigValue::Bool(true));
    let chat = h.chat();
    // the agent's process is up: what follows times the calls alone
    h.tool(&chat, "status", json!({}));
    let before = std::fs::read_to_string(h.served.root.join(TIDY).join("SKILL.md")).unwrap();
    let new = json!({"name": "water", "description": "Waters when asked.", "body": "Water."});
    let mut calls = vec![
        ("skill_create", new),
        ("skill_update", json!({"name": "tidy", "body": "Other."})),
    ];
    if python_runs() {
        calls.extend([
            (
                "skill_run",
                json!({"skill": "tidy", "script": "scripts/run.py"}),
            ),
            ("run_python", json!({"code": "print(1)", "online": true})),
            (
                "ask_user_for_secret",
                json!({"name": "GARDEN_KEY", "reason": "to read the garden"}),
            ),
        ]);
    }
    for (tool, args) in calls {
        let (answer, took) = h.tool(&chat, tool, args);
        assert!(
            answer.contains(crate::ipc::NO_CARDS_TEXT),
            "{tool}: {answer}"
        );
        assert!(took < Duration::from_secs(5), "{tool} took {took:?}");
    }
    let ask = crate::agent::api::CardsAsk {
        root: h.served.root.clone(),
        chat_id: chat.chat_id.clone(),
    };
    let points = &h.served.host.features().unwrap().points;
    assert_eq!(points.ask(&crate::agent::api::CARDS_OPEN, &ask), None);
    assert_eq!(*h.cards.lock(), [""; 0], "no card was shown");
    assert!(!h.served.root.join(".agents/skills/water").exists());
    let after = std::fs::read_to_string(h.served.root.join(TIDY).join("SKILL.md")).unwrap();
    assert_eq!(before, after);
}

/// What needs no card goes on working: a skill the server's owner lets the agent make by itself, a
/// script with no network and no secret, and a skill that was approved as it is.
#[test]
fn what_needs_no_card_works_on_a_host() {
    let Some(h) = agent_host() else { return };
    tidy(&h);
    h.served.set(
        "agent.skills.auto-create",
        ConfigValue::String("automatic".into()),
    );
    // a call reads the settings of its own host, not of the Writer that last started here
    assert!(h.served.host.ipc_host().feature_host().is_some());
    let chat = h.chat();
    let new = json!({"name": "water", "description": "Waters when asked.", "body": "Water."});
    let (made, _) = h.tool(&chat, "skill_create", new);
    assert!(!made.contains(crate::ipc::NO_CARDS_TEXT), "{made}");
    let file = h.served.root.join(".agents/skills/water/SKILL.md");
    assert!(file.exists(), "{made}");
    assert!(
        h.served
            .read(".agents/skills/water/SKILL.md")
            .contains("Water."),
        "{made}"
    );
    if !python_runs() {
        return;
    }
    let (ran, _) = h.tool(&chat, "run_python", json!({"code": "print('sum', 40 + 2)"}));
    assert!(ran.contains("sum 42"), "{ran}");
    let host = FeatureHost::clone_host(&h.served.host);
    crate::features::approve_skill_for_tests(&host, &h.served.root, TIDY);
    let (ran, _) = h.tool(
        &chat,
        "skill_run",
        json!({"skill": "tidy", "script": "scripts/run.py"}),
    );
    assert!(ran.contains("tidied 42"), "{ran}");
}

/// Does this machine have what a script needs? Said once when not.
fn python_runs() -> bool {
    let find = |name: &str| crate::plugin_env::which(name).ok().flatten();
    let runs = crate::pysandbox::available(&Default::default(), &find);
    if !runs {
        skip("no sandbox or no python3 (the part with scripts)");
    }
    runs
}

/// A host whose agents run as another user than its own, as in the image: a script is refused in
/// one line on every route, and nothing offers, promises or sends to one.
#[test]
fn no_script_runs_on_a_host_whose_agents_are_another_user() {
    use crate::pysandbox::on_host::REFUSAL;
    let s = Served::as_identity(
        |_| {},
        |own| {
            let uid = own.uid + 1;
            Some(crate::spawn_identity::SpawnIdentity { uid, ..own })
        },
    );
    let ran = |code: &str| s.call("run_python", json!({"code": code}));
    assert_eq!(ran("print(1)"), Err(REFUSAL.into()));
    let tools = s.tools();
    for tool in ["run_python", "skill_run", "list_secrets"] {
        assert!(!tools.iter().any(|t| t == tool), "{tool}");
        assert!(s.call(tool, json!({})).is_err(), "{tool}");
    }
    assert!(tools.iter().any(|t| t == "skill_list"));
    let silent = |what: &str, text: &str| {
        for tool in ["run_python", "skill_run"] {
            assert!(!text.contains(tool), "{what} names {tool}: {text}");
        }
    };
    let served = s.message("tools/list", json!({}));
    for tool in served["result"]["tools"].as_array().unwrap() {
        silent(tool["name"].as_str().unwrap(), &tool.to_string());
    }
    let hello = s.message("initialize", json!({}));
    let told = hello["result"]["instructions"].as_str().unwrap();
    assert!(told.contains("skill_create"), "{told}");
    silent("the server", told);
    wait_for("the bundle", || {
        s.skills().iter().any(|n| n == "writer-skills")
    });
    assert!(!s.skills().iter().any(|n| n == "writer-python"));
    let out = s.shell(&["run_python", "code=print(1)"]);
    assert_eq!(out.stderr, format!("writer: {REFUSAL}\n"));

    // the layer below, which a skill's script reaches too
    let refused = crate::pysandbox::app_run::engine_of(&*s.host.ipc_host());
    let refused = refused.err().unwrap();
    assert_eq!(refused.message, REFUSAL);

    let find = |name: &str| Some(PathBuf::from("/usr/bin").join(name));
    let said =
        |dir: &Path| crate::features::agent_guidance(dir, &find, crate::features::HostKind::Host);
    let rules = said(&s.data);
    assert!(rules.shell_denied.is_empty(), "{:?}", rules.shell_denied);
    assert!(!rules.shell_instructions.is_empty());
    silent("the rules", &rules.instructions.join(" "));
    silent("the shell's rules", &rules.shell_instructions.join(" "));
    silent("the late route", &rules.shell_route.join(" "));
    let (child, _settings) = crate::cli::Env::for_child(&s.child_env());
    assert!(said(&child.data_dir().unwrap()).shell_denied.is_empty());
}

/// On a bare machine too a chat is handed Writer's bundle and the vault's skills, from the data
/// folder as on the desktop.
#[test]
fn a_chat_of_a_bare_host_has_the_bundle_and_the_vaults_skills() {
    let Some(h) = agent_host_in(false, |_| {}) else {
        return;
    };
    assert!(FeatureHost::spawn_identity(&h.served.host).is_none());
    tidy(&h);
    wait_for("the bundle", || {
        h.served.skills().iter().any(|n| n == "writer-skills")
    });
    let chat = h.chat();
    h.send(&chat, "hello");
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello");
    let (argv, _) = h.launch();
    let plugins = values_of(&argv, "--plugin-dir");
    for skill in ["writer-skills", "tidy"] {
        let held = plugins.iter().any(|p| {
            Path::new(p).starts_with(&h.served.data)
                && Path::new(p)
                    .join("skills")
                    .join(skill)
                    .join("SKILL.md")
                    .is_file()
        });
        assert!(held, "{skill}: {plugins:?}");
    }
}

/// The skills of a home folder are the desktop's: a host hands none over, so it lists none.
#[test]
fn a_host_lists_no_skill_of_a_home_folder() {
    let home = tempfile::tempdir().unwrap();
    let dir = home.path().join(".agents/skills/attic");
    std::fs::create_dir_all(&dir).unwrap();
    let text = "---\nname: attic\ndescription: Sorts the attic when asked.\n---\nSort.\n";
    std::fs::write(dir.join("SKILL.md"), text).unwrap();
    crate::plugin_env::with_home(home.path(), || {
        let s = Served::over(false, |_| {});
        let listed = s.ok("skill_list", json!({}));
        assert!(!listed.contains("attic"), "{listed}");
        // the same call of the desktop finds it: the skill is one that would be listed
        let env = crate::cli::Env {
            host: crate::features::HostKind::Desktop,
            ..crate::cli::Env::for_child(&s.child_env()).0
        };
        let line = ["skill_list".to_string()];
        let out = crate::cli::execute(&line, &s.root, &env);
        assert!(out.stdout.contains("attic"), "{}{}", out.stdout, out.stderr);
    });
}

/// A chat whose note cannot be read says so to whoever listens first, even when that was known
/// before anyone did, and once to each.
#[test]
fn who_listens_first_hears_that_the_chat_is_not_saved() {
    let Some(h) = agent_host() else { return };
    let chat = HostChat {
        chat_id: uuid::Uuid::new_v4().to_string(),
        ..h.chat()
    };
    h.chats().set_model(&chat).unwrap();
    let unsaved = || {
        let told = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let into = Arc::clone(&told);
        let sink: ChatSink = Arc::new(move |news| {
            if let ChatNews::Saving(failed) = news {
                into.lock().push(failed.is_some());
            }
        });
        (told, sink)
    };
    for _ in 0..2 {
        let (told, sink) = unsaved();
        for text in ["one", "two"] {
            let origin = SessionOrigin::HostControl;
            let sent = h.chats().send(&chat, origin, Some(Arc::clone(&sink)), text);
            sent.unwrap();
        }
        assert_eq!(*told.lock(), [true]);
        h.chats().close(SERVE_LABEL, &chat.chat_id);
    }
}

/// The agent stops while a chat's first message is about to start its session: the message is
/// refused, never taken with no note to keep it.
#[test]
fn a_first_message_the_stopping_agent_overtakes_is_refused() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let weak = Arc::downgrade(&chats);
    chats.set_start_hook(Some(Arc::new(move || {
        weak.upgrade().unwrap().close_vault(SERVE_LABEL);
    })));
    let sent = chats.send(&chat, SessionOrigin::HostControl, None, "too late");
    chats.set_start_hook(None);
    assert_eq!(
        sent,
        Err("the chat ended before the message was sent".into())
    );
    wait_for("no session is left", || {
        chats.sessions().by_chat(&chat.chat_id).is_none()
    });
    h.send(&chat, "in time");
    h.written(&chat, "FAKE-CLAUDE-REPLY: in time");
}
