//! The `agent` feature and its children on a real host (`feature_tests::Served`), with the gateway
//! off: a chat the host runs itself through the fake `claude`, its note, its launch, and what a
//! paired desktop may do with it over the control commands.

use super::feature_tests::{wait_for, Served};
use super::*;
use crate::agent::cards::{CardChoice, CardEnd, CardKind, CardPlace, CardReply, OpenCard};
use crate::agent::chat_store::{self, ExpectedWriter, Quiet};
use crate::agent::events::AgentEvent;
use crate::agent::host_chats::{ChatNews, ChatSink, HostChat, HostChats, HostMessage, SendRefused};
use crate::agent::session::SessionOrigin;
use crate::config::ConfigValue;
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
    pub(super) log: PathBuf,
    child_env: PathBuf,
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
    })
}

impl AgentHost {
    pub(crate) fn chats(&self) -> Arc<HostChats> {
        crate::features::host_chats(&self.served.host.features().unwrap()).expect("the agent is on")
    }

    fn device(&self) -> String {
        device(&self.served)
    }

    pub(crate) fn chat(&self) -> HostChat {
        chat_of(&self.served)
    }

    /// Send `text` to the chat; what the chat says from then on is the answer, an error in it too.
    pub(crate) fn send(&self, chat: &HostChat, text: &str) -> Arc<parking_lot::Mutex<String>> {
        self.send_message(chat, HostMessage::text(text))
    }

    pub(crate) fn send_message(
        &self,
        chat: &HostChat,
        message: HostMessage,
    ) -> Arc<parking_lot::Mutex<String>> {
        let said = Arc::new(parking_lot::Mutex::new(String::new()));
        let into = Arc::clone(&said);
        let sink: ChatSink = Arc::new(move |news| match news {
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
        if let Err(e) = send_to(&self.chats(), chat, Some(sink), message) {
            panic!("{e}: {}", said.lock());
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
        let answer = self.answer_to(chat, || {
            self.send(chat, &format!("[fake:in-process-call] {call}"));
        });
        (answer, began.elapsed())
    }

    /// What the tool call of the chat answers once `act` was done, at the end of its turn.
    fn answer_to(&self, chat: &HostChat, act: impl FnOnce()) -> String {
        let answers = || self.note(chat).matches("IN-PROCESS:").count();
        let before = answers();
        act();
        wait_for("the call answered", || answers() > before);
        wait_for("the turn ended", || {
            !self.chats().turn(&chat.chat_id).running
        });
        let note = self.note(chat);
        note.rsplit("IN-PROCESS:").next().unwrap().to_string()
    }

    fn open_cards(&self, chat: &HostChat) -> Vec<OpenCard> {
        let chats = self.chats();
        let open = chats.sessions().open_cards(SERVE_LABEL, &chat.chat_id);
        open.into_iter().map(|(_, card)| card).collect()
    }

    /// Call a tool that waits for the user: the one card it opened.
    fn asks(&self, chat: &HostChat, name: &str, arguments: &Value) -> OpenCard {
        let call = json!({"name": name, "arguments": arguments});
        let answers = || self.note(chat).matches("IN-PROCESS:").count();
        let before = answers();
        self.send(chat, &format!("[fake:in-process-call] {call}"));
        wait_for(&format!("the card of {name}"), || {
            // an answer with no card says why there is none
            assert_eq!(answers(), before, "{name}: {}", self.note(chat));
            !self.open_cards(chat).is_empty()
        });
        let mut cards = self.open_cards(chat);
        assert_eq!(cards.len(), 1, "{name}");
        assert!(self.chats().turn(&chat.chat_id).running, "{name} waits");
        cards.remove(0)
    }

    /// The answer of a desktop that follows the chat.
    fn choose(&self, chat: &HostChat, card: &OpenCard, c: CardChoice) -> Result<CardEnd, IpcError> {
        let reply = CardReply::Chose(c);
        let args = json!({"chatId": chat.chat_id, "cardId": card.id, "reply": reply});
        let given = self.control("chat.card.answer", args)?;
        Ok(serde_json::from_value(given["end"].clone()).unwrap())
    }

    /// How the agent's process was started, the last time: its arguments and its environment.
    pub(super) fn launch(&self) -> (Vec<String>, String) {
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
        self.served.control(command, args)
    }
}

fn device(served: &Served) -> String {
    crate::device::existing_id(&served.data).unwrap()
}

/// A chat this host owns, with its note and no message.
pub(crate) fn chat_of(served: &Served) -> HostChat {
    let root = &served.root;
    let chat_id = uuid::Uuid::new_v4().to_string();
    let note = format!("---\nwriter-chat-id: \"{chat_id}\"\nwriter-chat-title: \"Plans\"\n---\n");
    chat_store::save_with(
        root,
        &chat_id,
        &note,
        Some("Plans"),
        &ExpectedWriter::none(),
        &Quiet,
    )
    .unwrap();
    chat_store::claim_if_unowned(root, &chat_id, &device(served), 1_000, &Quiet).unwrap();
    HostChat {
        root: root.clone(),
        label: SERVE_LABEL.into(),
        chat_id,
        project_path: None,
        backend: None,
        model: None,
    }
}

/// A message as a paired desktop's: no caller but this names whose session it starts.
pub(crate) fn send_to(
    chats: &HostChats,
    chat: &HostChat,
    sink: Option<ChatSink>,
    message: HostMessage,
) -> Result<(), SendRefused> {
    chats.send(chat, SessionOrigin::HostControl, sink, message)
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

/// The launch of a host chat: Writer's bundle, the rules of its tools, the agent's own folders, and
/// the published settings. What Writer keeps for the chat stays in the host's folder, which the
/// agent's confinement closes to it, and its tools follow that folder's settings.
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

/// The skills of the vault are handed to a host chat, as links the agent can follow, and its tools
/// list them; so do the tools of the chat's temp storage and of the projects.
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

/// What only the user allows waits for them on a host, whatever tool asks: the card is open for the
/// room and for a desktop, nothing is done before the answer, and the answer is the call's.
#[test]
fn a_call_that_needs_the_user_waits_for_their_answer_on_a_host() {
    let Some(h) = agent_host() else { return };
    tidy(&h);
    h.served
        .set("agent.python.network", ConfigValue::Bool(true));
    let chat = h.chat();
    // the one open card of the chat, once `tool` asked for it
    let ask = |tool: &str, args: &Value| -> OpenCard {
        let card = h.asks(&chat, tool, args);
        // a desktop that starts to follow the chat now is told of it, and can read all of it
        let followed = h
            .control("follow.subscribe", json!({"chatId": chat.chat_id}))
            .unwrap();
        assert_eq!(followed["openCards"].as_array().unwrap().len(), 1, "{tool}");
        let id = json!({"chatId": chat.chat_id, "cardId": card.id});
        let seen = h.control("chat.card.view", id).unwrap();
        assert_eq!(seen["view"], serde_json::to_value(&card.view).unwrap());
        card
    };
    // answers it, and what the call then said
    let answer = |card: &OpenCard, choice: CardChoice| -> (CardEnd, String) {
        let mut end = None;
        let said = h.answer_to(&chat, || {
            let given = h.choose(&chat, card, choice);
            end = Some(given.unwrap_or_else(|e| panic!("{}: {e:?}", card.view.title)));
            // the same answer again finds no card
            let twice = h.choose(&chat, card, choice).unwrap_err();
            assert_eq!(twice.code, crate::ipc::protocol::ErrorCode::Conflict);
            assert_eq!(twice.message, "Already answered");
        });
        let followed = h
            .control("follow.subscribe", json!({"chatId": chat.chat_id}))
            .unwrap();
        assert_eq!(followed["openCards"], json!([]));
        (end.unwrap(), said)
    };
    let skill = |name: &str| {
        h.served
            .root
            .join(format!(".agents/skills/{name}/SKILL.md"))
    };
    let new = json!({"name": "water", "description": "Waters when asked.", "body": "Water."});
    // the agent has no right to make a skill by itself here: the user is asked
    let card = ask("skill_create", &new);
    assert_eq!(card.kind, CardKind::Review);
    assert_eq!(card.view.title, "New skill water");
    assert!(!skill("water").exists());
    let (end, said) = answer(&card, CardChoice::No);
    assert_eq!(end, CardEnd::Denied);
    assert!(!said.contains("Created"), "{said}");
    assert!(!skill("water").exists());
    let card = ask("skill_create", &new);
    let (end, said) = answer(&card, CardChoice::Yes);
    assert_eq!(end, CardEnd::Allowed);
    assert!(said.contains("Created skill water"), "{said}");
    assert!(skill("water").exists());
    let card = ask("skill_update", &json!({"name": "tidy", "body": "Other."}));
    assert_eq!(card.view.title, "Update of skill tidy");
    answer(&card, CardChoice::Yes);
    let text = h.served.read(&format!("{TIDY}/SKILL.md"));
    assert!(text.contains("Other."), "{text}");
    if !python_runs() {
        return;
    }
    let run = json!({"skill": "tidy", "script": "scripts/run.py"});
    let card = ask("skill_run", &run);
    assert_eq!(card.view.title, "Run of skill tidy");
    // the skill is trusted as it is: the same run asks no more
    let (end, said) = answer(&card, CardChoice::Yes);
    assert_eq!(end, CardEnd::Allowed);
    assert!(said.contains("tidied 42"), "{said}");
    let (again, _) = h.tool(&chat, "skill_run", run);
    assert!(again.contains("tidied 42"), "{again}");
    let card = ask(
        "run_python",
        &json!({"code": "print('sum', 40 + 2)", "online": true}),
    );
    assert_eq!(card.kind, CardKind::Run);
    // it can send out what it reads, the whole vault: kept for the chat, never for the project
    let (end, said) = answer(&card, CardChoice::ForChat);
    assert_eq!(end, CardEnd::AllowedForChat);
    assert!(said.contains("sum 42"), "{said}");
    let (again, _) = h.tool(
        &chat,
        "run_python",
        json!({"code": "print('sum', 40 + 3)", "online": true}),
    );
    assert!(again.contains("sum 43"), "{again}");
    let card = ask(
        "ask_user_for_secret",
        &json!({"name": "GARDEN_KEY", "reason": "to read the garden"}),
    );
    assert_eq!(card.kind, CardKind::Secret);
    assert_eq!(card.view.wants, ["GARDEN_KEY"]);
    let (end, said) = answer(&card, CardChoice::No);
    assert_eq!(end, CardEnd::Skipped);
    assert!(said.contains("did not add"), "{said}");
}

/// Stop from the desktop that follows the chat: the call ends, its card closes, and an answer that
/// comes later finds nothing. A desktop that comes back is told of no card.
#[test]
fn a_desktop_stops_a_chat_that_waits_for_the_user() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let chats = h.chats();
    let id = json!({"chatId": chat.chat_id});
    let stop = json!({"chatId": chat.chat_id, "action": "stop"});
    // with nothing to stop it is left as it is
    h.control("chat.action", stop.clone()).unwrap();
    let new = json!({"name": "water", "description": "Waters when asked.", "body": "Water."});
    let card = h.asks(&chat, "skill_create", &new);
    h.control("chat.action", stop).unwrap();
    wait_for("the turn ended", || !chats.turn(&chat.chat_id).running);
    let followed = h.control("follow.subscribe", id).unwrap();
    assert_eq!(followed["openCards"], json!([]));
    let late = h.choose(&chat, &card, CardChoice::Yes).unwrap_err();
    assert_eq!(late.message, "Already answered");
    let written = h.served.root.join(".agents/skills/water/SKILL.md");
    assert!(!written.exists());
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

/// What opens a card, in the mode that asks and in the one that does not: what changes a skill, a
/// script that gets the network, and a secret the agent asks for. Nothing else stops the chat. (A
/// script that gets a secret: the test below.)
#[test]
fn the_same_calls_open_a_card_in_auto_mode_as_in_manual() {
    use crate::agent::events::AgentPermissionMode;
    let Some(h) = agent_host() else { return };
    tidy(&h);
    h.served
        .set("agent.python.network", ConfigValue::Bool(true));
    let scripts = python_runs();
    for (name, mode) in [
        ("manual", AgentPermissionMode::Manual),
        ("auto", AgentPermissionMode::Auto),
    ] {
        h.served
            .set("agent.permission-mode", ConfigValue::String(name.into()));
        let set = crate::agent::host_settings::host_permission_mode(&h.served.host);
        assert_eq!(set, mode);
        let note = format!("Beds {name}.md");
        let mut table = vec![
            (
                "create",
                json!({"path": note, "content": "Three beds."}),
                None,
            ),
            ("read", json!({"path": note}), None),
            ("append", json!({"path": note, "content": "Four."}), None),
            ("search", json!({"query": "beds"}), None),
            ("temp_write", json!({"path": "a.txt", "text": "a"}), None),
            ("skill_list", json!({}), None),
            (
                "skill_create",
                json!({"name": "water", "description": "Waters when asked.", "body": "Water."}),
                Some("New skill water"),
            ),
            (
                "skill_update",
                json!({"name": "tidy", "body": "Other."}),
                Some("Update of skill tidy"),
            ),
        ];
        if scripts {
            table.extend([
                ("run_python", json!({"code": "print(1)"}), None),
                (
                    "run_python",
                    json!({"code": "print(1)", "online": true}),
                    Some("Python run"),
                ),
                (
                    "ask_user_for_secret",
                    json!({"name": "GARDEN_KEY", "reason": "to read the garden"}),
                    Some("GARDEN_KEY"),
                ),
            ]);
        }
        let chat = h.chat();
        for (tool, args, title) in table {
            let Some(title) = title else {
                let (said, _) = h.tool(&chat, tool, args);
                assert!(h.open_cards(&chat).is_empty(), "{name} {tool}: {said}");
                continue;
            };
            let card = h.asks(&chat, tool, &args);
            assert!(card.view.title.contains(title), "{}", card.view.title);
            h.answer_to(&chat, || {
                h.choose(&chat, &card, CardChoice::No).unwrap();
            });
        }
        assert!(h.served.read(&note).contains("Four."));
    }
}

/// In auto mode too a script with a secret asks. The value the user stored for it is in no card, no
/// answer and no note. A lasting yes to a skill counts the same from the room and from a desktop:
/// neither skill asks again, in another chat, after the agent and its skills were stopped and
/// started.
#[test]
fn a_secret_is_never_shown_and_a_lasting_yes_from_either_place_outlives_a_restart() {
    const VALUE: &str = "marker-Zq93-VALUE-of-the-garden";
    let Some(h) = agent_host() else { return };
    if !python_runs() {
        return;
    }
    h.served
        .set("agent.permission-mode", ConfigValue::String("auto".into()));
    h.served
        .set("agent.python.network", ConfigValue::Bool(true));
    let code = "import os\nprint('got', len(os.environ['GARDEN_KEY']), os.environ['GARDEN_KEY'])\n";
    let got = format!("got {}", VALUE.len());
    let skills = ["beds", "weeds"];
    for name in skills {
        let dir = h.served.root.join(".agents/skills").join(name);
        std::fs::create_dir_all(dir.join("scripts")).unwrap();
        let text = format!("---\nname: {name}\ndescription: Does {name} when asked.\nmetadata:\n  writer-secrets: \"GARDEN_KEY\"\n---\nRun scripts/run.py.\n");
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
        std::fs::write(dir.join("scripts/run.py"), code).unwrap();
    }
    let run = |skill: &str| json!({"skill": skill, "script": "scripts/run.py"});
    let mut shown = String::new();
    let chat = h.chat();
    let ask = json!({"name": "GARDEN_KEY", "reason": "to read the garden"});
    let card = h.asks(&chat, "ask_user_for_secret", &ask);
    shown.push_str(&format!("{card:?}"));
    let said = h.answer_to(&chat, || {
        let put = json!({"name": "GARDEN_KEY", "value": VALUE});
        h.control("secrets.put", put).unwrap();
    });
    assert!(said.contains("added"), "{said}");

    // not a skill's script, which would be that skill's run
    let own = format!("{code}print('mine')\n");
    let args = json!({"code": own, "secrets": "GARDEN_KEY"});
    let card = h.asks(&chat, "run_python", &args);
    assert_eq!(card.view.title, "Python run uses GARDEN_KEY");
    shown.push_str(&format!("{card:?}"));
    let said = h.answer_to(&chat, || {
        h.choose(&chat, &card, CardChoice::Yes).unwrap();
    });
    assert!(said.contains(&got), "it ran, with the value");

    for (skill, room) in skills.into_iter().zip([true, false]) {
        let card = h.asks(&chat, "skill_run", &run(skill));
        shown.push_str(&format!("{card:?}"));
        let said = h.answer_to(&chat, || {
            let end = if room {
                let reply = CardReply::Chose(CardChoice::Always);
                let (chats, id) = (h.chats(), &chat.chat_id);
                chats
                    .sessions()
                    .answer_card(SERVE_LABEL, id, &card.id, &reply, CardPlace::Room)
                    .unwrap_or_else(|e| panic!("{skill}: {}", e.0))
            } else {
                h.choose(&chat, &card, CardChoice::Always).unwrap()
            };
            assert_eq!(end, CardEnd::AlwaysAllowed, "{skill}");
        });
        assert!(said.contains(&got), "{skill} ran");
    }
    shown.push_str(&h.note(&chat));

    h.served.switch("agent", false);
    h.served.switch("agent", true);
    let chat = h.chat();
    for skill in skills {
        let (said, _) = h.tool(&chat, "skill_run", run(skill));
        assert!(said.contains(&got), "{skill} asked again");
    }
    shown.push_str(&h.note(&chat));
    // no text in the failure: it would hold the value
    assert!(!shown.contains(VALUE), "the value is shown somewhere");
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

/// A server whose agents have folders of their own, as in the image: a script is refused in one line
/// on every route, and nothing offers, promises or sends to one.
#[test]
fn no_script_runs_on_a_server_that_refuses_them() {
    use crate::pysandbox::on_host::REFUSAL;
    let s = Served::as_identity(
        |_| {},
        |own| {
            Some(crate::spawn_identity::SpawnIdentity {
                runs_scripts: false,
                ..own
            })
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
            let message = HostMessage::text(text);
            let sent = h
                .chats()
                .send(&chat, origin, Some(Arc::clone(&sink)), message);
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
    let message = HostMessage::text("too late");
    let sent = chats.send(&chat, SessionOrigin::HostControl, None, message);
    chats.set_start_hook(None);
    assert_eq!(sent, Err(SendRefused::Ended));
    wait_for("no session is left", || {
        chats.sessions().by_chat(&chat.chat_id).is_none()
    });
    h.send(&chat, "in time");
    h.written(&chat, "FAKE-CLAUDE-REPLY: in time");
}
