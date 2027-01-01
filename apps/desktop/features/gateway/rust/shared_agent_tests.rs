//! The gateway over the host's one agent, on a real host started as `writer serve` starts it: the
//! feature itself is switched on and off (with no homeserver set it never reaches a network), and a
//! room is a sink that keeps what it hears.

use super::core::agent::{
    AgentNotification, AgentOpen, AgentPort, AgentSink, HostMessage, SendFailure, SendRefused,
};
use super::core::config::GatewayConfig;
use super::core::engine::Engine;
use super::core::store;
use super::core::test_support::FakeTransport;
use super::host_agent::HostAgent;
use crate::agent::backend::AgentModel;
use crate::agent::chat_store::{self, ExpectedWriter, Quiet};
use crate::agent::files::{FileKind, FileRefused, NewFile};
use crate::agent::model_cache;
use crate::agent::session::SessionOrigin;
use crate::features::host::Host;
use crate::features::lifecycle;
use crate::serve::agent_host_tests::{agent_host, AgentHost};
use crate::serve::feature_tests::wait_for;
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;

const ALICE: &str = "@alice:m.example";

/// The agent seam of the running gateway.
fn gateway(h: &AgentHost) -> Arc<HostAgent> {
    let runtime = super::runtime(&h.served.host).expect("the gateway is on");
    let agent = runtime.inner.lock().host_agent.clone();
    agent.unwrap()
}

fn room() -> (AgentSink, Arc<Mutex<Vec<AgentNotification>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&heard);
    (Arc::new(move |n| into.lock().push(n)), heard)
}

/// One store for the feature and the gateway, whatever is switched: turning the gateway off ends
/// the chats with a room, their notes whole, and no other.
#[test]
fn a_gateway_that_stops_and_starts_leaves_the_other_chats_of_the_host_alone() {
    let Some(h) = agent_host() else { return };
    let features = h.served.host.features().unwrap();
    let store = || crate::features::agent_sessions(&features).unwrap();
    let first = store();
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    assert!(Arc::ptr_eq(agent.running().unwrap().sessions(), &first));

    let (plain, with_room) = (h.chat(), h.chat());
    let (sink, heard) = room();
    agent.open(with_room.clone(), sink);
    agent
        .send(
            &with_room.chat_id,
            HostMessage::text("[fake:slow] the one with a room"),
        )
        .unwrap();
    let reply = "FAKE-CLAUDE-REPLY: the one with a room";
    wait_for("the room hears its chat", || {
        heard
            .lock()
            .iter()
            .any(|n| matches!(n, AgentNotification::Text { text } if text.contains(reply)))
    });
    // the last to start, so its turn runs when the gateway goes
    h.send(&plain, "[fake:slow] the plain one");
    let session = |id: &str| first.by_chat(id).filter(|s| !s.is_terminal());
    let running = session(&plain.chat_id).unwrap();
    wait_for("its turn runs", || running.is_working());

    h.served.switch("gateway", false);
    assert!(!lifecycle::is_started(&features, "gateway"));
    assert!(session(&with_room.chat_id).is_none(), "it ended");
    assert!(
        h.note(&with_room).contains(reply),
        "its note was written before it went"
    );
    assert!(session(&plain.chat_id).is_some(), "the other goes on");
    h.written(&plain, "FAKE-CLAUDE-REPLY: the plain one");
    h.send(&plain, "with the gateway off");
    // (the fake never connects to Writer's tools, so its second message carries the note about it)
    wait_for("the second turn is over", || {
        h.note(&plain).matches("## assistant").count() == 2
    });

    h.served.switch("gateway", true);
    assert!(Arc::ptr_eq(&store(), &first), "the store was never rebuilt");
    let again = gateway(&h);
    assert!(!Arc::ptr_eq(&again, &agent));
    assert!(!again.is_open(&plain.chat_id));
    assert!(session(&plain.chat_id).is_some());
    let (sink, _heard) = room();
    again.open(with_room.clone(), sink);
    again
        .send(&with_room.chat_id, HostMessage::text("back again"))
        .unwrap();
    h.written(&with_room, "FAKE-CLAUDE-REPLY: back again");
}

/// A room's picture is the chat's as any other: saved in the vault, named in the note and sent once. A
/// model that reads none is known before anything is fetched, and the send says the same.
#[test]
fn a_rooms_picture_is_saved_and_named_in_the_note_once() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    let words_only = AgentModel {
        id: "words".into(),
        resolves_to: None,
        label: "words".into(),
        description: None,
        supports_effort: false,
        effort_levels: Vec::new(),
        images: Some(false),
        pdfs: Some(false),
    };
    model_cache::write(&h.served.data, "claude", &[words_only]).unwrap();
    let chat = h.chat();
    agent.open(chat.clone(), room().0);
    let bytes = b"\x89PNG\r\n\x1a\nzqMARKERqz".to_vec();
    let message = || HostMessage {
        files: vec![NewFile {
            name: "photo-2026-12-31-1.png".into(),
            bytes: bytes.clone(),
        }],
        ..HostMessage::text("what is this?")
    };
    agent
        .takes_files(&chat.chat_id, &[FileKind::Image])
        .unwrap();
    let first = message();
    let again = HostMessage {
        id: first.id.clone(),
        ..message()
    };
    let path = ".writer/chats/assets/photo-2026-12-31-1.png";
    let saved = [FileKind::Image.context_ref(path.into())];
    assert_eq!(agent.send(&chat.chat_id, first).unwrap(), saved);
    assert_eq!(agent.send(&chat.chat_id, again).unwrap(), saved);
    let note = h.written(&chat, "FAKE-CLAUDE-REPLY: what is this?");
    assert_eq!(note.matches(&format!("![[{path}]]")).count(), 1, "{note}");
    assert_eq!(note.matches("## user").count(), 1, "{note}");
    assert_eq!(std::fs::read(h.served.root.join(path)).unwrap(), bytes);

    // named again by what the send answered: nothing more is saved
    let reply = HostMessage {
        context: saved.to_vec(),
        ..HostMessage::text("and its colour?")
    };
    assert_eq!(agent.send(&chat.chat_id, reply).unwrap(), []);
    let note = h.written(&chat, "and its colour?");
    assert!(note.contains(&format!("![[{path}]]\n\nand its colour?")));
    let assets = h.served.root.join(".writer/chats/assets");
    assert_eq!(std::fs::read_dir(assets).unwrap().count(), 1);

    let chat = h.chat();
    agent.open(chat.clone(), room().0);
    agent.set_model(&chat.chat_id, Some("words")).unwrap();
    let why = FileRefused::CannotRead {
        model: "words".into(),
        kind: FileKind::Image,
    };
    let kinds = [FileKind::Image];
    assert_eq!(agent.takes_files(&chat.chat_id, &kinds), Err(why.clone()));
    match agent.send(&chat.chat_id, message()) {
        Err(SendRefused::File(said)) => assert_eq!(said, why),
        other => panic!("{other:?}"),
    }
}

/// The lines of a desktop's messages that the room heard.
fn from_desktop(heard: &Mutex<Vec<AgentNotification>>) -> Vec<(String, Vec<FileKind>)> {
    let heard = heard.lock();
    let lines = heard.iter().filter_map(|n| match n {
        AgentNotification::FromDesktop { text, files } => Some((text.clone(), files.clone())),
        _ => None,
    });
    lines.collect()
}

/// What `chat.send` of a paired desktop does.
fn desktop_writes(h: &AgentHost, chat: &AgentOpen, message: HostMessage) {
    let door = SessionOrigin::HostControl;
    h.chats().send(chat, door, None, message).unwrap();
}

/// The room hears the message that starts the chat too, each once however often it is sent, and none
/// of its own. A chat with no room tells nobody, and an agent that was switched off and on is heard
/// again.
#[test]
fn a_room_hears_what_a_desktop_writes_to_its_chat_once() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    let (chat, plain) = (h.chat(), h.chat());
    let (sink, heard) = room();
    agent.open(chat.clone(), sink);
    assert!(h.chats().sessions().by_chat(&chat.chat_id).is_none());

    let file = |name: &str, bytes: &[u8]| NewFile {
        name: name.into(),
        bytes: bytes.to_vec(),
    };
    let look = HostMessage {
        files: vec![
            file("a.pdf", b"%PDF-1.7\nzq"),
            file("b.png", b"\x89PNG\r\n\x1a\nzq"),
        ],
        ..HostMessage::text("look")
    };
    desktop_writes(&h, &chat, look.clone());
    desktop_writes(&h, &chat, look);
    let kinds = vec![FileKind::Document, FileKind::Image];
    assert_eq!(from_desktop(&heard), [("look".to_string(), kinds)]);

    agent
        .send(&chat.chat_id, HostMessage::text("from the room"))
        .unwrap();
    desktop_writes(&h, &plain, HostMessage::text("no room"));
    assert_eq!(from_desktop(&heard).len(), 1);

    h.served.switch("agent", false);
    h.served.switch("agent", true);
    assert!(!agent.is_open(&chat.chat_id), "it is another agent");
    let (sink, heard) = room();
    agent.open(chat.clone(), sink);
    assert!(agent.is_open(&chat.chat_id));
    desktop_writes(&h, &chat, HostMessage::text("again"));
    assert_eq!(from_desktop(&heard), [("again".to_string(), vec![])]);
}

/// A chat with a room of an earlier run.
fn bind(h: &AgentHost, chat: &AgentOpen) {
    let dir = h.served.data.join("gateway");
    store::ensure_gateway_dir(&dir).unwrap();
    let mut state = store::GatewayState::load(&dir).unwrap();
    state.bind_chat(&chat.chat_id, "!room", ALICE);
    state.save(&dir).unwrap();
}

/// The running gateway over a homeserver whose bot is logged in.
fn log_in(h: &AgentHost) -> (Arc<super::GatewayRuntime>, Arc<FakeTransport>) {
    let runtime = super::runtime(&h.served.host).unwrap();
    let transport = Arc::new(FakeTransport::new());
    transport.set_logged_in(true);
    let weak = Arc::downgrade(&runtime);
    let config = GatewayConfig {
        homeserver: "https://m.example".into(),
        bot_user: "@bot:m.example".into(),
        allowlist: vec![ALICE.into()],
        ..Default::default()
    };
    let engine = Engine::new(
        config,
        &h.served.data,
        h.served.root.clone(),
        crate::serve::SERVE_LABEL.into(),
        crate::device::existing_id(&h.served.data).unwrap(),
        transport.clone(),
        gateway(h),
        None,
        Arc::new(|_| {}),
        Arc::new(move |chat, n| {
            if let Some(runtime) = weak.upgrade() {
                runtime.on_notification(chat, n);
            }
        }),
    );
    runtime.inner.lock().engine = Some(Arc::new(Mutex::new(engine.unwrap())));
    (runtime, transport)
}

/// A gateway that starts on the rooms of an earlier run hears their chats once its bot is logged in;
/// until then nobody reads them.
#[test]
fn a_gateway_that_starts_hears_the_chats_of_its_rooms() {
    let Some(h) = agent_host() else { return };
    let (chat, plain) = (h.chat(), h.chat());
    bind(&h, &chat);
    h.served.switch("gateway", true);
    assert!(!h.chats().is_heard(&chat.chat_id), "nobody is logged in");
    log_in(&h);
    assert!(h.chats().is_heard(&chat.chat_id));
    assert!(!h.chats().is_heard(&plain.chat_id));
    assert!(!h.chats().has_writer(), "nothing is started for it");
}

/// Who changes the engine may have news for the queue, and another thread may start a worker then:
/// neither waits for the other.
#[test]
fn news_told_with_the_engine_in_hand_waits_for_no_worker() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let (runtime, _transport) = log_in(&h);
    let engine = runtime.engine().unwrap();
    let held = engine.lock();
    let starts = Arc::clone(&runtime);
    let starter = std::thread::spawn(move || starts.ensure_worker());
    // long enough to reach the engine; less would only make this test pass
    std::thread::sleep(Duration::from_millis(100));
    let (told, heard) = std::sync::mpsc::channel();
    let tells = Arc::clone(&runtime);
    std::thread::spawn(move || {
        tells.on_notification("no-chat".into(), AgentNotification::Received);
        told.send(()).unwrap();
    });
    assert!(heard.recv_timeout(crate::test_script::PATIENCE).is_ok());
    drop(held);
    starter.join().unwrap();
}

/// A turn is the chat's, whoever asked for it: with the gateway off it ends, its note whole.
#[test]
fn a_gateway_that_stops_ends_the_turn_a_desktop_started_in_a_chat_with_a_room() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    bind(&h, &chat);
    h.served.switch("gateway", true);
    log_in(&h);
    desktop_writes(&h, &chat, HostMessage::text("[fake:slow] from the desk"));
    let chats = h.chats();
    wait_for("its turn runs", || chats.turn(&chat.chat_id).running);
    h.served.switch("gateway", false);
    let session = chats.sessions().by_chat(&chat.chat_id);
    assert!(session.is_none_or(|s| s.is_terminal()));
    assert!(!chats.is_heard(&chat.chat_id));
    assert!(h.note(&chat).contains("from the desk"));
    desktop_writes(&h, &chat, HostMessage::text("and again"));
    h.written(&chat, "FAKE-CLAUDE-REPLY: and again");
}

/// A gateway that stops while a chat is opened for its room leaves no listener.
#[test]
fn a_stopped_gateway_opens_no_chat() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    // one with no note: its listener hears at once that it is not saved
    let chat = AgentOpen {
        chat_id: uuid::Uuid::new_v4().to_string(),
        ..h.chat()
    };
    h.chats().set_model(&chat).unwrap();
    let (weak, id) = (Arc::downgrade(&agent), chat.chat_id.clone());
    let leaves: AgentSink = Arc::new(move |_| weak.upgrade().unwrap().forget_room(&id));
    agent.open(chat.clone(), leaves);
    assert!(!h.chats().is_heard(&chat.chat_id));

    agent.shutdown();
    agent.open(chat.clone(), room().0);
    assert!(!agent.is_open(&chat.chat_id));
    assert!(!h.chats().is_heard(&chat.chat_id));
}

/// The write of the note is Writer's own, so no watcher tells the gateway: it is told, and what the
/// desktop that gave the chat writes next is in the room, whatever the worker is doing.
#[test]
fn a_chat_given_to_this_host_is_heard_in_its_room_at_once() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    bind(&h, &chat);
    let host = crate::device::existing_id(&h.served.data).unwrap();
    let hand = |from: &str, to: &str| {
        let meta = chat_store::meta_from_text(&h.note(&chat)).unwrap().unwrap();
        let comment = chat_store::HandoffComment {
            from: from.into(),
            from_name: None,
            to: to.into(),
            epoch: 0,
            at: 0,
            source: chat_store::HandoffSource::Replay,
            reason: None,
            summary: "The plants are watered.".into(),
        };
        let expected = ExpectedWriter::from_meta(&meta);
        let (root, id) = (&h.served.root, &chat.chat_id);
        chat_store::handoff(root, id, &expected, to, comment, 5_000, &Quiet).unwrap()
    };
    hand(&host, "desk-1");
    h.served.switch("gateway", true);
    let (runtime, transport) = log_in(&h);
    let parked = transport.block_sync();
    runtime.ensure_worker();
    parked.wait_entered();
    assert!(!h.chats().is_heard(&chat.chat_id), "it is the desktop's");
    let (markdown, epoch) = hand("desk-1", &host);
    let args = serde_json::json!({
        "chatId": chat.chat_id, "markdown": markdown, "epoch": epoch,
    });
    let given = h.served.control("ownership.give", args).unwrap();
    assert_eq!(given["accepted"], true, "{given}");
    assert!(h.chats().is_heard(&chat.chat_id));
    desktop_writes(&h, &chat, HostMessage::text("hello"));
    parked.release();
    let line = "From the desktop:\n\nhello";
    wait_for("the room shows it", || {
        let sent = transport.sent();
        sent.iter().any(|(to, text)| to == "!room" && text == line)
    });
}

/// With the agent switched off a room hears the line it always had for that; switched on again,
/// the gateway finds the new store without a restart of its own.
#[test]
fn a_room_hears_that_the_agent_is_off_and_goes_on_when_it_is_back() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    let chat = h.chat();
    let (sink, _heard) = room();
    agent.open(chat.clone(), sink);
    h.served.switch("agent", false);
    let why = agent
        .send(&chat.chat_id, HostMessage::text("hello"))
        .unwrap_err()
        .to_string();
    assert_eq!(SendFailure::of(&why), SendFailure::AgentOff, "{why}");
    assert!(agent.turn_state(&chat.chat_id) == Default::default());
    // no note could keep the choice, so it is not said to be made
    let note = h.note(&chat);
    let why = agent.set_model(&chat.chat_id, Some("haiku")).unwrap_err();
    assert_eq!(SendFailure::of(&why), SendFailure::AgentOff, "{why}");
    assert_eq!(h.note(&chat), note);
    h.served.switch("agent", true);
    agent
        .send(&chat.chat_id, HostMessage::text("hello again"))
        .unwrap();
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello again");
}

/// The gateway stops while a chat's first message is about to start its session: the message is
/// refused and no session is left, whether the stop saw the send or came before the agent knew it.
#[test]
fn a_first_message_a_stopping_gateway_overtakes_leaves_no_session() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    let chats = h.chats();
    let stops: [fn(&HostAgent, &str); 2] = [
        |agent, _| agent.shutdown(),
        |agent, chat_id| agent.forget_room(chat_id),
    ];
    for stop in stops {
        let chat = h.chat();
        agent.open(chat.clone(), room().0);
        let (weak, id) = (Arc::downgrade(&agent), chat.chat_id.clone());
        chats.set_start_hook(Some(Arc::new(move || stop(&weak.upgrade().unwrap(), &id))));
        assert!(agent
            .send(&chat.chat_id, HostMessage::text("too late"))
            .is_err());
        chats.set_start_hook(None);
        wait_for("no session is left", || {
            chats.sessions().by_chat(&chat.chat_id).is_none()
        });
        // and the chat goes on when it has a room again, which a stopped gateway gives to none
        let (host, points) = (h.served.host.clone_host(), h.served.host.points());
        let agent = HostAgent::new(host, points.unwrap());
        agent.open(chat.clone(), room().0);
        agent
            .send(&chat.chat_id, HostMessage::text("in time"))
            .unwrap();
        h.written(&chat, "FAKE-CLAUDE-REPLY: in time");
    }
}
