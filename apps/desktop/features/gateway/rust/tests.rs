//! Gateway feature tests: the fake-transport end-to-end scenario (§6.3–§6.9) and the host
//! control/lifecycle integration (ServeHost + Features, no network).

use super::core::agent::AgentNotification;
use super::core::render::{ApprovalOutcome, ChangeEntry};
use super::core::test_support::{bare_host, sample_question, Harness};
use super::core::transport::{ConnectionMode, MessageEvent};
use crate::agent::chat_store;
use crate::agent::events::{PermissionDecision, QuestionAnswer};
use crate::ipc::registry::Rpc;
use std::sync::Arc;

const ALICE: &str = "@alice:m.example";
const BOB: &str = "@bob:m.example";
const T: u64 = 2_000;

fn sent_in(h: &Harness, room: &str) -> Vec<String> {
    h.transport
        .sent()
        .into_iter()
        .filter(|(r, _)| r == room)
        .map(|(_, b)| b)
        .collect()
}

fn config_args(value: serde_json::Value) -> crate::control::protocol::ControlArgs {
    crate::control::protocol::ControlArgs::Config(serde_json::from_value(value).unwrap())
}

fn new_chat(h: &mut Harness, now: u64) -> (String, String) {
    h.push(Harness::bound_message("!ctrl", ALICE, "/new"), now);
    let link = h
        .transport
        .sent()
        .into_iter()
        .rev()
        .find_map(|(_, body)| {
            body.strip_prefix("https://matrix.to/#/")
                .map(str::to_string)
        })
        .expect("a room link");
    let chat_id = h.agent.opened().last().unwrap().chat_id.clone();
    (chat_id, link)
}

#[test]
fn fake_transport_end_to_end_scenario_covers_sections_6_3_to_6_9() {
    let mut h = Harness::configured();
    // shell requests reach the card path only with command approvals on (the too-long-shell
    // guard below is exercised there)
    let mut cfg = h.engine.config().clone();
    cfg.command_approvals = true;
    h.engine.set_config(cfg, T);
    h.login();
    // §6.3: an encrypted invite from an unlisted user with no outstanding code is declined
    // without joining and the allowlist stays empty; unlisted messages are ignored and counted.
    h.push(Harness::invite("!unlisted", BOB, true), T);
    assert!(h.transport.joined().is_empty());
    h.push(Harness::bound_message("!unlisted", BOB, "hello"), T + 1);
    assert!(h.engine.config().allowlist.is_empty());
    assert!(h.engine.counters.ignored > 0);

    // a live code opens the pairing-only connection; the pairing room accepts /pair from an
    // unverified device once, replies "Paired." once, and becomes the control room.
    let code = h.engine.issue_pairing_code(T + 2).unwrap().code;
    assert_eq!(h.transport.mode(), ConnectionMode::PairingOnly);
    let msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {code}"),
        sent_at: None,
    };
    h.transport.set_join_messages("!ctrl", vec![msg]);
    h.push(Harness::invite("!ctrl", ALICE, true), T + 3);
    assert_eq!(
        sent_in(&h, "!ctrl"),
        super::core::test_support::paired_and_welcome()
    );
    assert_eq!(h.engine.config().allowlist, vec![ALICE]);
    assert_eq!(h.engine.state().control_room_of(ALICE), Some("!ctrl"));
    assert_eq!(h.transport.mode(), ConnectionMode::Full);

    // after pairing an unverified device is ignored (counted, no reply/forward)
    h.push(
        super::core::transport::TransportEvent::Message(MessageEvent {
            room_id: "!ctrl".into(),
            event_id: "$u".into(),
            sender: ALICE.into(),
            sender_device: Some("USERDEV".into()),
            sender_key: Some("key-USERDEV".into()),
            device_verified: false,
            encrypted: true,
            body: "/new".into(),
            sent_at: None,
        }),
        T + 4,
    );
    assert!(h.transport.created().is_empty());
    assert!(h.engine.counters.unverified > 0);

    // §6.4–§6.5: /new creates an encrypted room + a host-owned chat note, binds the room.
    let (chat_id, room) = new_chat(&mut h, T + 5);
    assert_eq!(h.transport.created().len(), 1);
    let (_, text) = chat_store::load(&h.root, &chat_id).unwrap();
    let meta = chat_store::meta_from_text(&text).unwrap().unwrap();
    assert_eq!(meta.owner.as_deref(), Some("host-device-1"));
    assert_eq!(meta.owner_epoch, Some(1));
    assert_eq!(
        h.engine.state().active_room_of(&chat_id),
        Some(room.as_str())
    );

    // commands list and room scoping
    h.push(Harness::bound_message("!ctrl", ALICE, "/chats"), T + 6);
    assert!(sent_in(&h, "!ctrl")
        .last()
        .unwrap()
        .contains(&chat_store::id8(&chat_id)));
    h.push(Harness::bound_message(&room, ALICE, "/new"), T + 7);
    assert!(sent_in(&h, &room).last().unwrap().contains("control room"));
    h.push(Harness::bound_message("!ctrl", ALICE, "/stop"), T + 7);
    assert!(sent_in(&h, "!ctrl").last().unwrap().contains("chat room"));

    // §6.6: a plain message goes to the agent; a turn's final text + Changes block is sent once.
    h.push(Harness::bound_message(&room, ALICE, "hello"), T + 8);
    assert_eq!(h.agent.sends().last().unwrap().1, "hello");
    h.agent
        .set_excerpt(&chat_id, vec!["+new".into(), "-old".into()]);
    h.notify(
        &chat_id,
        AgentNotification::Text {
            text: "Done.".into(),
        },
        T + 9,
    );
    h.notify(
        &chat_id,
        AgentNotification::TurnFinished {
            reason: crate::agent::events::TurnFinishReason::Completed,
            is_error: false,
            errors: vec![],
            result: None,
            turn_id: None,
        },
        T + 10,
    );
    h.notify(
        &chat_id,
        AgentNotification::TurnChanges {
            turn_id: "t1".into(),
            files: vec![ChangeEntry {
                path: "a.md".into(),
                added: 1,
                removed: 1,
            }],
        },
        T + 11,
    );
    let sent = sent_in(&h, &room);
    assert!(sent
        .iter()
        .any(|s| s.contains("Done.") && s.contains("Changed 1 note\n")));
    assert!(sent.iter().any(|s| s.contains("```diff")));

    // §6.7 approvals: ✅ allows once, ❌ denies, timeout denies, too-long shell auto-denies.
    h.notify(
        &chat_id,
        AgentNotification::PermissionRequest {
            request_id: "p1".into(),
            tool: "Edit".into(),
            input: serde_json::json!({"file_path": "a.md"}),
            description: None,
            shell: false,
        },
        T + 12,
    );
    let card_event = h.transport.last_event_id().unwrap();
    h.push(Harness::reaction(&room, &card_event, "✅"), T + 13);
    assert_eq!(
        h.agent.permissions().last().unwrap().2,
        PermissionDecision::Allow
    );
    h.notify(
        &chat_id,
        AgentNotification::PermissionRequest {
            request_id: "p2".into(),
            tool: "Bash".into(),
            input: serde_json::json!({"command": "a".repeat(8001)}),
            description: None,
            shell: true,
        },
        T + 14,
    );
    assert_eq!(
        sent_in(&h, &room).last().unwrap(),
        "Too long to approve from chat — run it on the desktop"
    );
    assert_eq!(
        h.agent.permissions().last().unwrap().2,
        PermissionDecision::Deny
    );
    h.notify(
        &chat_id,
        AgentNotification::PermissionRequest {
            request_id: "p3".into(),
            tool: "Edit".into(),
            input: serde_json::json!({"file_path": "b.md"}),
            description: None,
            shell: false,
        },
        T + 15,
    );
    h.tick(T + 15 + h.engine.config().approval_timeout_ms());
    assert_eq!(
        h.agent.permissions().last().unwrap().2,
        PermissionDecision::Deny
    );

    // questions: numbered options, numbered answer; secret requests name only.
    h.notify(
        &chat_id,
        AgentNotification::QuestionRequest {
            request_id: "q1".into(),
            questions: vec![sample_question()],
        },
        T + 16,
    );
    let qcard = sent_in(&h, &room).last().unwrap().clone();
    assert!(qcard.contains("1. One") && qcard.contains("2. Two"));
    h.push(Harness::bound_message(&room, ALICE, "2"), T + 17);
    let answers = h.agent.answers();
    let sent_answers: Vec<QuestionAnswer> = answers.last().unwrap().2.clone().unwrap();
    assert_eq!(sent_answers[0].answers, vec!["Two"]);
    h.notify(
        &chat_id,
        AgentNotification::SecretRequest {
            request_id: "s1".into(),
            names: vec!["github-token".into()],
        },
        T + 18,
    );
    assert_eq!(
        sent_in(&h, &room).last().unwrap(),
        "The agent needs github-token. Never send it here: open this chat on the desktop to \
         enter it, or send !stop."
    );

    // §6.9 archive: Archived. + leave + archived_rooms; /open unarchives with a new room.
    h.push(Harness::bound_message(&room, ALICE, "/archive"), T + 19);
    assert_eq!(sent_in(&h, &room).last().unwrap(), "Archived.");
    assert!(h.transport.left().contains(&room));
    assert!(h.engine.state().active_room_of(&chat_id).is_none());
    h.push(
        Harness::bound_message("!ctrl", ALICE, &format!("/open {chat_id}")),
        T + 20,
    );
    let new_room = h
        .transport
        .sent()
        .into_iter()
        .rev()
        .find_map(|(_, b)| b.strip_prefix("https://matrix.to/#/").map(str::to_string))
        .unwrap();
    assert_ne!(new_room, room);
    assert_eq!(
        h.engine.state().active_room_of(&chat_id),
        Some(new_room.as_str())
    );

    // deleted chat: Deleted. once + leave + no binding; /open NotFound.
    let abs = chat_store::find(&h.root, &chat_id).unwrap().unwrap();
    std::fs::remove_file(&abs).unwrap();
    h.engine.reconcile_chats(T + 21);
    h.pump(T + 21);
    assert!(sent_in(&h, &new_room).contains(&"Deleted.".to_string()));
    assert!(h.transport.left().contains(&new_room));
    assert!(h.engine.state().active_room_of(&chat_id).is_none());
    h.push(
        Harness::bound_message("!ctrl", ALICE, &format!("/open {chat_id}")),
        T + 22,
    );
    assert_eq!(sent_in(&h, "!ctrl").last().unwrap(), "NotFound");
}

#[test]
fn a_secret_request_carries_its_chats_canonical_project() {
    use super::core::test_support::pair_alice;
    let mut h = Harness::configured();
    let _ = pair_alice(&mut h, 1_000);
    h.make_project("Projects/Alpha", "Alpha");
    h.push(Harness::bound_message("!ctrl", ALICE, "/new Alpha"), 1_002);
    let chat_id = h.agent.opened().last().unwrap().chat_id.clone();
    h.notify(
        &chat_id,
        AgentNotification::SecretRequest {
            request_id: "s1".into(),
            names: vec!["GITHUB_TOKEN".into()],
        },
        1_003,
    );
    let expected = h
        .root
        .join("Projects/Alpha")
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        h.engine.pending_secret_targets("GITHUB_TOKEN"),
        vec![(chat_id.clone(), "s1".to_string(), Some(expected))]
    );
    assert!(h.engine.pending_secret_targets("OTHER_TOKEN").is_empty());
    // a vault-root chat resolves to the canonical vault root
    h.push(Harness::bound_message("!ctrl", ALICE, "/new"), 1_004);
    let root_chat = h.agent.opened().last().unwrap().chat_id.clone();
    h.notify(
        &root_chat,
        AgentNotification::SecretRequest {
            request_id: "s2".into(),
            names: vec!["API_KEY".into()],
        },
        1_005,
    );
    assert_eq!(
        h.engine.pending_secret_targets("API_KEY"),
        vec![(
            root_chat.clone(),
            "s2".to_string(),
            Some(h.root.to_string_lossy().into_owned())
        )]
    );
}

#[test]
fn an_invited_room_whose_joined_encryption_is_missing_never_pairs() {
    let mut h = Harness::configured();
    h.login();
    let code = h.engine.issue_pairing_code(T).unwrap().code;
    let msg = MessageEvent {
        room_id: "!unenc".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {code}"),
        sent_at: None,
    };
    h.transport.set_join_messages("!unenc", vec![msg]);
    // the stripped invite claims encryption, but the joined room reports NotEncrypted
    h.transport.set_join_unencrypted("!unenc");
    h.push(Harness::invite("!unenc", ALICE, true), T + 1);
    assert!(h.transport.declined().contains(&"!unenc".to_string()));
    assert!(h.transport.left().contains(&"!unenc".to_string()));
    assert!(h.engine.config().allowlist.is_empty());
    assert!(h.engine.pairing_live_room().is_none());
    assert!(h.engine.state().control_room_of(ALICE).is_none());
    assert!(!h.transport.sent().iter().any(|(_, body)| body == "Paired."));
}

#[test]
fn host_agent_persists_turns_to_the_chat_note_and_resumes_the_session() {
    use super::core::agent::{AgentOpen, AgentPort, AgentSink};
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeTransport, Harness as FakeHarness};
    use super::core::transport::{LoginRequest, MessageEvent};
    use super::host_agent::HostAgent;
    use crate::agent::chat_note_writer::ChatNoteWriter;
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    if !std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skipped: node not installed");
        return;
    }
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let fake = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../e2e/fixtures/agent-fake-claude/fake-claude.cjs")
        .canonicalize()
        .unwrap();
    let log = data.path().join("fake-claude.log");
    let fake_home = data.path().join("fake-claude-home");
    let wrapper = data.path().join("fake-claude.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport FAKE_CLAUDE_LOG='{}'\nexport FAKE_CLAUDE_HOME='{}'\nexport FAKE_CLAUDE_VERSION='2.1.346'\nexport FAKE_CLAUDE_RESUME_MISSING=result\nexec node '{}' \"$@\"\n",
            log.display(),
            fake_home.display(),
            fake.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut settings = crate::config::Settings::new_with_schema(
        data.path().to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    settings
        .set_global(
            "agent.binary-path",
            crate::config::ConfigValue::String(wrapper.to_string_lossy().into_owned()),
        )
        .unwrap();
    settings
        .set_global(
            "agent.effort",
            crate::config::ConfigValue::String("high".into()),
        )
        .unwrap();
    settings
        .set_global(
            "agent.default-backend",
            crate::config::ConfigValue::String("opencode".into()),
        )
        .unwrap();
    let host =
        crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let features = Arc::new(crate::features::Features::new(
        crate::features::Boot::none(),
        crate::features::registry().to_vec(),
        crate::features::HostKind::Host,
    ));
    host.set_features(Arc::clone(&features));
    host.with_settings(|s| {
        crate::features::apply_settings_host(s);
        crate::features::install_roots(&host, &features, s);
    })
    .unwrap();
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, &root).unwrap();
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let points = host.points().unwrap();
    let host_agent = Arc::new(HostAgent::new(
        host.clone_host(),
        Spawner::detached(),
        points.clone(),
    ));
    let writer = Arc::new(ChatNoteWriter::with_spawner(
        Spawner::detached(),
        root.clone(),
        Duration::from_millis(20),
        super::host_agent::host_writes_for(host.clone_host()),
        Arc::new(crate::agent::chat_store::now_ms),
        Some(device_id.clone()),
    ));
    host_agent.set_note_writer(Arc::clone(&writer));
    let transport = Arc::new(FakeTransport::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        device_id.clone(),
        transport.clone(),
        host_agent.clone(),
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let issued = engine.issue_pairing_code(2).unwrap();
    let pair_msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
        sent_at: None,
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    assert_eq!(engine.config().allowlist, vec![ALICE]);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    let chat_id = engine
        .state()
        .chats
        .keys()
        .next()
        .cloned()
        .expect("chat created");
    let room = engine.state().active_room_of(&chat_id).unwrap().to_string();
    let room_sent = |transport: &FakeTransport, room: &str| -> Vec<String> {
        transport
            .sent()
            .into_iter()
            .filter(|(r, _)| r == room)
            .map(|(_, b)| b)
            .collect()
    };
    // /model with an invalid name is refused before mutating the open state or the note (no
    // live session yet)
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "/model -x"), 5);
    engine.pump_local(5);
    assert_eq!(
        room_sent(&transport, &room).last().unwrap(),
        "Could not set the model."
    );
    let before_hello = chat_store::load(&root, &chat_id).unwrap().1;
    assert_eq!(
        chat_store::meta_from_text(&before_hello)
            .unwrap()
            .unwrap()
            .model,
        None
    );
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "hello"), 5);
    engine.pump_local(5);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut text = String::new();
    loop {
        if let Ok((_, t)) = chat_store::load(&root, &chat_id) {
            text = t;
        }
        if text.contains("hello") && text.contains("FAKE-CLAUDE-REPLY: hello") {
            break;
        }
        assert!(Instant::now() < deadline, "note never got the turn: {text}");
        std::thread::sleep(Duration::from_millis(50));
    }
    let meta = chat_store::meta_from_text(&text).unwrap().unwrap();
    assert!(meta.updated_at > 0);
    assert_eq!(meta.session_id.as_deref(), Some(chat_id.as_str()));
    // the default backend is opencode on this host, but opencode is not live: /new used claude
    assert_eq!(meta.backend.as_deref(), Some("claude"));
    assert!(text.contains("hello"));
    assert!(text.contains("FAKE-CLAUDE-REPLY: hello"));
    // a message sent while the first turn runs must not call record_send (which clears the
    // in-flight assistant events): it is queued and placed on its `message-received` receipt
    // (the accepted-send table resolves the receipt), keeping the transcript in order
    host_agent.send(&chat_id, "alpha-one [fake:slow]").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if writer
            .note(&chat_id)
            .is_some_and(|note| !note.pending.is_empty())
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the slow turn never streamed events into the note writer"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    host_agent.send(&chat_id, "bravo-two").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        text = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if text.contains("\nbravo-two\n")
            && text.contains("FAKE-CLAUDE-REPLY: bravo-two")
            && text.matches("## assistant").count() >= 3
            && host_agent.turn_state(&chat_id) == Default::default()
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the queued mid-turn message never reached the note: {text}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let pos = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("missing {needle:?} in the note: {text}"))
    };
    let p_alpha_user = pos("\nalpha-one [fake:slow]\n");
    let p_bravo_user = pos("\nbravo-two\n");
    let p_bravo_reply = pos("\nFAKE-CLAUDE-REPLY: bravo-two\n");
    let between = &text[p_alpha_user..p_bravo_user];
    assert!(
        between.contains("## assistant") && between.contains("FAKE-CLAUDE-REPLY:"),
        "the first reply must stay in the note before the queued user line: {text}"
    );
    assert!(
        p_alpha_user < p_bravo_user && p_bravo_user < p_bravo_reply,
        "the mid-turn message must keep user1, assistant1, user2, assistant2 in order: {text}"
    );
    // /model sets the chat's model (persisted to the note after the debounce) but keeps the
    // host's configured effort (high); the name is checked against the last known list
    crate::agent::model_cache::write(
        data.path(),
        "claude",
        &serde_json::from_value::<Vec<crate::agent::backend::AgentModel>>(
            serde_json::json!([{"id": "m2", "label": "m2", "supportsEffort": true,
                "effortLevels": []}]),
        )
        .unwrap(),
    )
    .unwrap();
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "/model m2"), 6);
    engine.pump_local(6);
    assert_eq!(
        host_agent.session_effort(crate::serve::SERVE_LABEL, &chat_id),
        Some(Some(crate::agent::events::Effort::High))
    );
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        text = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if chat_store::meta_from_text(&text)
            .ok()
            .flatten()
            .and_then(|m| m.model)
            .as_deref()
            == Some("m2")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "/model m2 never reached the chat note: {text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    // a bad model with a live session changes neither the open state nor the note, and the
    // next send still runs on the kept model
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "/model -x"), 6);
    engine.pump_local(6);
    assert_eq!(
        room_sent(&transport, &room).last().unwrap(),
        "Could not set the model."
    );
    assert_eq!(
        host_agent.session_effort(crate::serve::SERVE_LABEL, &chat_id),
        Some(Some(crate::agent::events::Effort::High))
    );
    std::thread::sleep(Duration::from_millis(100));
    let after_bad = chat_store::load(&root, &chat_id).unwrap().1;
    assert_eq!(
        chat_store::meta_from_text(&after_bad)
            .unwrap()
            .unwrap()
            .model
            .as_deref(),
        Some("m2")
    );
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "still-here"), 6);
    engine.pump_local(6);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let t = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if t.contains("still-here") && t.matches("FAKE-CLAUDE-REPLY:").count() >= 2 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "next send after a rejected /model failed: {t}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    // /model default clears the model choice the way the shared fold writes it
    engine.handle_transport_event(
        FakeHarness::bound_message(&room, ALICE, "/model default"),
        7,
    );
    engine.pump_local(7);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        text = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if text.contains("writer-chat-model: \"\"") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "/model default never reached the chat note: {text}"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let meta = chat_store::meta_from_text(&text).unwrap().unwrap();
    assert_eq!(meta.model, None);
    assert_eq!(
        host_agent.session_effort(crate::serve::SERVE_LABEL, &chat_id),
        Some(Some(crate::agent::events::Effort::High))
    );

    // a second HostAgent over the same vault finds the note's session missing (the fake
    // answers FAKE_CLAUDE_RESUME_MISSING=result): it replaces the session id and seeds the new
    // session from the chat note
    let host_agent2 = Arc::new(HostAgent::new(
        host.clone_host(),
        Spawner::detached(),
        points,
    ));
    let writer2 = Arc::new(ChatNoteWriter::with_spawner(
        Spawner::detached(),
        root.clone(),
        Duration::from_millis(20),
        super::host_agent::host_writes_for(host.clone_host()),
        Arc::new(crate::agent::chat_store::now_ms),
        Some(device_id.clone()),
    ));
    host_agent2.set_note_writer(writer2);
    let sink: AgentSink = Arc::new(|_| {});
    host_agent2.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat_id.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        sink,
    );
    // forget the fake CLI's saved session for this chat: `--resume` now answers with the result
    // error, and the runner replaces it with a fresh session id + replay seed
    let _ = std::fs::remove_file(fake_home.join(format!("{chat_id}.json")));
    host_agent2.send(&chat_id, "again").unwrap();
    let spawn_argv = |raw: &str| -> Vec<Vec<String>> {
        raw.lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|v| v["ev"] == "spawn")
            .filter_map(|v| {
                v["argv"].as_array().map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect()
                })
            })
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(30);
    let new_session = loop {
        let raw = std::fs::read_to_string(&log).unwrap_or_default();
        let spawns = spawn_argv(&raw);
        let resumed = spawns
            .iter()
            .any(|a| a.windows(2).any(|w| w[0] == "--resume" && w[1] == chat_id));
        let found = spawns
            .iter()
            .filter_map(|a| {
                a.windows(2)
                    .find(|w| w[0] == "--session-id" && w[1] != chat_id)
                    .map(|w| w[1].clone())
            })
            .next_back()
            .unwrap_or_default();
        if resumed && !found.is_empty() {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "missing-session replacement never spawned (new={found}): {raw}"
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    // the new session's first message is seeded from the chat note
    host_agent2.send(&chat_id, "after-replace").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let note = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        let meta = chat_store::meta_from_text(&note).unwrap().unwrap();
        if meta.session_id.as_deref() == Some(new_session.as_str())
            && note.contains("FAKE-CLAUDE-REPLY: [Resumed from notes]")
        {
            assert!(note.contains("after-replace"), "{note}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "seeded new session never reached the note (new={new_session}): {note}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_ne!(new_session, chat_id);
    // a send whose session turns terminal between the busy check and `queue_line` falls back
    // to the idle path (restart + send) instead of failing the user's message
    host_agent2.send(&chat_id, "race-slow [fake:slow]").unwrap();
    let sessions2 = host_agent2.existing_sessions().expect("sessions");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !sessions2.by_chat(&chat_id).is_some_and(|s| s.is_working()) {
        assert!(Instant::now() < deadline, "the slow turn never became busy");
        std::thread::sleep(Duration::from_millis(10));
    }
    let closer = Arc::clone(&sessions2);
    let chat_for_hook = chat_id.clone();
    let queued_state = Arc::new(Mutex::new(None));
    let (state, agent) = (Arc::clone(&queued_state), Arc::downgrade(&host_agent2));
    host_agent2.set_queue_hook(Some(Arc::new(move || {
        // the message is accepted and the slow turn still runs
        *state.lock() = agent.upgrade().map(|a| a.turn_state(&chat_for_hook));
        let _ = closer.close(crate::serve::SERVE_LABEL, &chat_for_hook);
    })));
    host_agent2
        .send(&chat_id, "after-terminal-race")
        .expect("the terminal race falls back to the idle send");
    host_agent2.set_queue_hook(None);
    let queued = queued_state.lock().take().expect("the message was queued");
    assert!(queued.running && queued.waiting, "{queued:?}");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let note = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if note.contains("after-terminal-race")
            && note.contains("FAKE-CLAUDE-REPLY: after-terminal-race")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the terminal-race message was lost: {note}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    host_agent2.shutdown();

    // archive and delete close the session (cancel + terminal close; the process exits) while an
    // open chat's session survives
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 8);
    engine.pump_local(8);
    let chat2 = engine
        .state()
        .chats
        .keys()
        .find(|id| **id != chat_id)
        .cloned()
        .expect("second chat created");
    let room2 = engine.state().active_room_of(&chat2).unwrap().to_string();
    engine.handle_transport_event(FakeHarness::bound_message(&room2, ALICE, "second"), 9);
    engine.pump_local(9);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let note = chat_store::load(&root, &chat2)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if note.contains("FAKE-CLAUDE-REPLY: second") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "second chat never got its reply: {note}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(host_agent.has_session(&chat_id));
    assert!(host_agent.has_session(&chat2));

    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "/archive"), 10);
    engine.pump_local(10);
    let deadline = Instant::now() + Duration::from_secs(30);
    while host_agent.has_session(&chat_id) {
        assert!(
            Instant::now() < deadline,
            "archived chat's session was never closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        host_agent.has_session(&chat2),
        "an open chat's session survives another chat's archive"
    );

    // archive -> /open -> a plain message is driven again: the closed (terminal) session must
    // not suppress the fresh start
    engine.handle_transport_event(
        FakeHarness::bound_message("!ctrl", ALICE, &format!("/open {chat_id}")),
        12,
    );
    engine.pump_local(12);
    let reopened_room = transport
        .sent()
        .into_iter()
        .rev()
        .find_map(|(_, b)| b.strip_prefix("https://matrix.to/#/").map(str::to_string))
        .expect("reopened room link");
    engine.handle_transport_event(
        FakeHarness::bound_message(&reopened_room, ALICE, "reopened"),
        13,
    );
    engine.pump_local(13);
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let note = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if note.contains("FAKE-CLAUDE-REPLY: reopened") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "reopened chat never answered after its session closed: {note}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        host_agent.has_session(&chat_id),
        "reopened chat has a live session again"
    );

    let note2 = chat_store::find(&root, &chat2).unwrap().unwrap();
    std::fs::remove_file(&note2).unwrap();
    engine.reconcile_chats(11);
    engine.pump_local(11);
    let deadline = Instant::now() + Duration::from_secs(30);
    while host_agent.has_session(&chat2) {
        assert!(
            Instant::now() < deadline,
            "deleted chat's session was never closed"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    host_agent.shutdown();
    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn chat_read_flushes_the_debounced_host_note_writer_before_loading() {
    use super::core::agent::{AgentNotification, AgentOpen, AgentPort, AgentSink};
    use super::core::test_support::bare_host_with;
    use crate::agent::chat_store::{self, ExpectedWriter};
    use crate::config::ConfigValue;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skipped: node not installed");
        return;
    }
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../e2e/fixtures/agent-fake-claude/fake-claude.cjs")
        .canonicalize()
        .unwrap();
    let log = data.path().join("fake-claude.log");
    let fake_home = data.path().join("fake-claude-home");
    let wrapper = data.path().join("fake-claude.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport FAKE_CLAUDE_LOG='{}'\nexport FAKE_CLAUDE_HOME='{}'\nexport FAKE_CLAUDE_VERSION='2.1.346'\nexec node '{}' \"$@\"\n",
            log.display(),
            fake_home.display(),
            fake.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // enable the gateway feature so the control command finds the runtime's own host agent
    let host = bare_host_with(
        data.path(),
        &root,
        &[
            (
                "agent.binary-path",
                ConfigValue::String(wrapper.to_string_lossy().into_owned()),
            ),
            ("agent.effort", ConfigValue::String("high".into())),
            ("features.gateway.enabled", ConfigValue::Bool(true)),
        ],
    );
    let rt = super::runtime(&host).expect("the gateway runtime started");
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let host_agent = never_write_unflushed(&rt, &host, &root, &device_id);
    let chat_id = uuid::Uuid::new_v4().to_string();
    let md = format!("---\nwriter-chat-id: \"{chat_id}\"\nwriter-chat-title: \"Resync\"\n---\n");
    chat_store::save_with(
        &root,
        &chat_id,
        &md,
        Some("Resync"),
        &ExpectedWriter::none(),
        &chat_store::Quiet,
    )
    .unwrap();
    chat_store::claim_if_unowned(&root, &chat_id, &device_id, 1_000, &chat_store::Quiet).unwrap();
    let (tx, rx) = mpsc::channel::<AgentNotification>();
    let sink: AgentSink = Arc::new(move |n| {
        let _ = tx.send(n);
    });
    host_agent.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat_id.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        sink,
    );
    host_agent.send(&chat_id, "hello").unwrap();
    // wait for the turn's finish notification: at this instant the writer slot is dirty and the
    // note on disk still lacks the reply
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(AgentNotification::TurnFinished { .. }) => break,
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                assert!(Instant::now() < deadline, "the fake turn never finished")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the sink disconnected"),
        }
    }
    let on_disk = chat_store::load(&root, &chat_id).unwrap().1;
    assert!(
        !on_disk.contains("FAKE-CLAUDE-REPLY"),
        "the writer is still debouncing: {on_disk}"
    );
    // the resync path reads the note through the control `chat.read`: it must flush the host
    // note writer first instead of returning the stale note
    let control_host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        std::sync::Arc::new(host.clone()),
        data.path().to_path_buf(),
        root.clone(),
        Vec::new(),
    ));
    let endpoint = crate::control::commands::find("chat.read").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = crate::ipc::registry::Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let reply = tokio_rt
        .block_on(crate::control::commands::ChatReadCmd.call(
            call,
            crate::control::protocol::ChatReadArgs {
                chat_id: chat_id.clone(),
            },
        ))
        .unwrap();
    assert!(
        reply.markdown.contains("FAKE-CLAUDE-REPLY"),
        "chat.read returned the stale note without flushing the writer: {}",
        reply.markdown
    );
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

/// Give the gateway's own agent a note writer that never writes by itself: a note that is on disk
/// got there because something flushed it, however long the rest of the call takes.
fn never_write_unflushed(
    rt: &super::GatewayRuntime,
    host: &crate::serve::ServeHost,
    root: &std::path::Path,
    device_id: &str,
) -> Arc<super::host_agent::HostAgent> {
    use crate::features::host::Host;
    let host_agent = rt.inner.lock().host_agent.clone().expect("the host agent");
    host_agent.set_note_writer(Arc::new(
        crate::agent::chat_note_writer::ChatNoteWriter::with_spawner(
            rt.spawner.clone(),
            root.to_path_buf(),
            std::time::Duration::from_secs(3600),
            super::host_agent::host_writes_for(host.clone_host()),
            Arc::new(crate::agent::chat_store::now_ms),
            Some(device_id.to_string()),
        ),
    ));
    host_agent
}

/// A fake-claude wrapper script for the host-agent control tests: optional `block` directory
/// makes the one-shot title/summary call (`--output-format json`) wait for `title.release`.
pub(super) fn fake_claude_test_wrapper(
    dir: &std::path::Path,
    block: Option<&std::path::Path>,
) -> std::path::PathBuf {
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../e2e/fixtures/agent-fake-claude/fake-claude.cjs")
        .canonicalize()
        .unwrap();
    let log = dir.join("fake-claude.log");
    let fake_home = dir.join("fake-claude-home");
    let wrapper = dir.join("fake-claude.sh");
    let block_script = match block {
        Some(b) => format!(
            "prev=\"\"\nfor a in \"$@\"; do\n  if [ \"$prev\" = \"--output-format\" ] && [ \"$a\" = \"json\" ]; then\n    : > '{}'\n    while [ ! -e '{}' ]; do sleep 0.02; done\n  fi\n  prev=\"$a\"\ndone\n",
            b.join("title.started").display(),
            b.join("title.release").display()
        ),
        None => String::new(),
    };
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\n{block_script}export FAKE_CLAUDE_LOG='{}'\nexport FAKE_CLAUDE_HOME='{}'\nexport FAKE_CLAUDE_VERSION='2.1.346'\nexec node '{}' \"$@\"\n",
            log.display(),
            fake_home.display(),
            fake.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    wrapper
}

pub(super) fn host_owned_fixture_note(
    root: &std::path::Path,
    data: &std::path::Path,
    device_id: &str,
) -> String {
    use crate::agent::chat_store::{self, ExpectedWriter};
    let chat_id = uuid::Uuid::new_v4().to_string();
    let md = format!("---\nwriter-chat-id: \"{chat_id}\"\nwriter-chat-title: \"Handoff\"\n---\n");
    chat_store::save_with(
        root,
        &chat_id,
        &md,
        Some("Handoff"),
        &ExpectedWriter::none(),
        &chat_store::Quiet,
    )
    .unwrap();
    chat_store::claim_if_unowned(root, &chat_id, device_id, 1_000, &chat_store::Quiet).unwrap();
    let _ = data;
    chat_id
}

#[test]
fn ownership_take_flushes_the_debounced_host_note_writer_before_loading() {
    use super::core::agent::{AgentNotification, AgentOpen, AgentPort, AgentSink};
    use super::core::test_support::bare_host_with;
    use crate::agent::chat_store;
    use crate::config::ConfigValue;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    if !std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skipped: node not installed");
        return;
    }
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let wrapper = fake_claude_test_wrapper(data.path(), None);
    let host = bare_host_with(
        data.path(),
        &root,
        &[
            (
                "agent.binary-path",
                ConfigValue::String(wrapper.to_string_lossy().into_owned()),
            ),
            ("agent.effort", ConfigValue::String("high".into())),
            ("features.gateway.enabled", ConfigValue::Bool(true)),
        ],
    );
    let rt = super::runtime(&host).expect("the gateway runtime started");
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let host_agent = never_write_unflushed(&rt, &host, &root, &device_id);
    let chat_id = host_owned_fixture_note(&root, data.path(), &device_id);
    let (tx, rx) = mpsc::channel::<AgentNotification>();
    let sink: AgentSink = Arc::new(move |n| {
        let _ = tx.send(n);
    });
    host_agent.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat_id.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        sink,
    );
    host_agent.send(&chat_id, "hello").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(AgentNotification::TurnFinished { .. }) => break,
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {
                assert!(Instant::now() < deadline, "the fake turn never finished")
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => panic!("the sink disconnected"),
        }
    }
    let on_disk = chat_store::load(&root, &chat_id).unwrap().1;
    assert!(
        !on_disk.contains("FAKE-CLAUDE-REPLY"),
        "the writer is still debouncing: {on_disk}"
    );
    // ownership.take reads the final note for the summary/handoff: it must flush the host note
    // writer first instead of handing off the stale disk note
    let control_host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        std::sync::Arc::new(host.clone()),
        data.path().to_path_buf(),
        root.clone(),
        Vec::new(),
    ));
    let endpoint = crate::control::commands::find("ownership.take").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = crate::ipc::registry::Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let reply = tokio_rt
        .block_on(crate::control::commands::OwnershipTakeCmd.call(
            call,
            crate::control::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: Some("req-flush".into()),
            },
        ))
        .unwrap();
    assert!(
        reply.markdown.contains("FAKE-CLAUDE-REPLY"),
        "ownership.take returned the stale note without flushing the writer: {}",
        reply.markdown
    );
    assert!(
        reply.markdown.contains("hello"),
        "the taken note lost the user message: {}",
        reply.markdown
    );
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn a_cancelled_ownership_take_leaves_owner_epoch_and_session_unchanged() {
    use super::core::agent::{AgentOpen, AgentPort, AgentSink};
    use super::core::test_support::bare_host_with;
    use crate::agent::chat_store;
    use crate::config::ConfigValue;
    use std::time::{Duration, Instant};

    if !std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skipped: node not installed");
        return;
    }
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let block = data.path().join("block");
    std::fs::create_dir_all(&block).unwrap();
    let wrapper = fake_claude_test_wrapper(data.path(), Some(&block));
    let host = bare_host_with(
        data.path(),
        &root,
        &[
            (
                "agent.binary-path",
                ConfigValue::String(wrapper.to_string_lossy().into_owned()),
            ),
            ("agent.effort", ConfigValue::String("high".into())),
            ("features.gateway.enabled", ConfigValue::Bool(true)),
        ],
    );
    let rt = super::runtime(&host).expect("the gateway runtime started");
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let host_agent = rt.inner.lock().host_agent.clone().expect("the host agent");
    let chat_id = host_owned_fixture_note(&root, data.path(), &device_id);
    let sink: AgentSink = Arc::new(|_| {});
    host_agent.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat_id.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        sink,
    );
    host_agent.send(&chat_id, "hello").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let note = chat_store::load(&root, &chat_id)
            .map(|(_, t)| t)
            .unwrap_or_default();
        if note.contains("FAKE-CLAUDE-REPLY: hello") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the fake turn never finished: {note}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(host_agent.has_session(&chat_id));
    let before = chat_store::load(&root, &chat_id).unwrap().1;
    let before_meta = chat_store::meta_from_text(&before).unwrap().unwrap();
    assert_eq!(before_meta.owner.as_deref(), Some(device_id.as_str()));
    assert_eq!(before_meta.owner_epoch, Some(1));
    let control_host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        std::sync::Arc::new(host.clone()),
        data.path().to_path_buf(),
        root.clone(),
        Vec::new(),
    ));
    let tokio_rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let take_endpoint = crate::control::commands::find("ownership.take").unwrap();
    let take_ctx =
        crate::control::commands::control_ctx(&control_host, root.clone(), take_endpoint);
    let take_call = crate::ipc::registry::Call::from_ctx(
        take_ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let take_args = crate::control::protocol::OwnershipTakeArgs {
        chat_id: chat_id.clone(),
        request_id: Some("req-cancel".into()),
    };
    let take = tokio_rt.spawn(async move {
        crate::control::commands::OwnershipTakeCmd
            .call(take_call, take_args)
            .await
    });
    let started = block.join("title.started");
    let deadline = Instant::now() + Duration::from_secs(30);
    while !started.exists() {
        assert!(
            Instant::now() < deadline,
            "the blocked summariser never started"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    let cancel_endpoint = crate::control::commands::find("ownership.take_cancel").unwrap();
    let cancel_ctx =
        crate::control::commands::control_ctx(&control_host, root.clone(), cancel_endpoint);
    let cancel_call = crate::ipc::registry::Call::from_ctx(
        cancel_ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let ack = tokio_rt
        .block_on(crate::control::commands::OwnershipTakeCancelCmd.call(
            cancel_call,
            crate::control::protocol::OwnershipTakeCancelArgs {
                chat_id: chat_id.clone(),
                request_id: "req-cancel".into(),
            },
        ))
        .unwrap();
    assert!(
        ack.cancelled,
        "the running take is cancelled before it writes"
    );
    std::fs::write(block.join("title.release"), b"").unwrap();
    let result = tokio_rt.block_on(take).unwrap();
    let err = result.expect_err("the cancelled take must not hand the chat off");
    assert_eq!(
        err.code,
        crate::ipc::protocol::ErrorCode::Conflict,
        "the take answers a typed cancelled error: {err:?}"
    );
    assert!(
        err.message.contains("cancelled"),
        "the error names the cancel: {err:?}"
    );
    let after = chat_store::load(&root, &chat_id).unwrap().1;
    let after_meta = chat_store::meta_from_text(&after).unwrap().unwrap();
    assert_eq!(after_meta.owner.as_deref(), Some(device_id.as_str()));
    assert_eq!(after_meta.owner_epoch, Some(1));
    assert_eq!(after, before, "a cancelled take writes nothing");
    assert!(
        host_agent.has_session(&chat_id),
        "a cancelled take leaves the host session open"
    );
    // a cancel after the take finished is not acknowledged as cancelled
    let cancel_call = crate::ipc::registry::Call::from_ctx(
        crate::control::commands::control_ctx(&control_host, root.clone(), cancel_endpoint),
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let late = tokio_rt
        .block_on(crate::control::commands::OwnershipTakeCancelCmd.call(
            cancel_call,
            crate::control::protocol::OwnershipTakeCancelArgs {
                chat_id: chat_id.clone(),
                request_id: "req-cancel".into(),
            },
        ))
        .unwrap();
    assert!(!late.cancelled);
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn card_helpers_and_unknown_commands_are_scoped() {
    use super::core::test_support::pair_alice;
    assert!(matches!(
        super::core::render::approval_card(
            "Edit",
            None,
            &serde_json::json!({"file_path": "a.md"}),
            false
        ),
        ApprovalOutcome::Card(_)
    ));
    // an unknown command gets the help in the control room and one line in a chat room (no echo)
    let mut h = Harness::configured();
    let _ = pair_alice(&mut h, 1_000);
    h.push(
        Harness::bound_message("!ctrl", ALICE, "/bogus-secret-command"),
        1_001,
    );
    let control_help = sent_in(&h, "!ctrl").last().unwrap().clone();
    assert!(control_help.contains("!new"), "{control_help}");
    assert!(!control_help.contains("bogus-secret-command"));
    let (chat_id, room) = new_chat(&mut h, 1_002);
    h.push(
        Harness::bound_message(&room, ALICE, "/bogus-secret-command"),
        1_003,
    );
    // a real prompt that starts with a path is not lost without a word either
    h.push(
        Harness::bound_message(&room, ALICE, "/notes/a.md needs a title"),
        1_004,
    );
    assert_eq!(
        sent_in(&h, &room),
        vec!["Unknown command. !help lists them."; 2]
    );
    assert!(h.agent.sends().iter().all(|(chat, _)| *chat != chat_id));
}

#[test]
fn serve_host_control_commands_configure_enable_and_stop_the_gateway() {
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let mut settings = crate::config::Settings::new_with_schema(
        data.path().to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    let host =
        crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let features = std::sync::Arc::new(crate::features::Features::new(
        crate::features::Boot::none(),
        crate::features::registry().to_vec(),
        crate::features::HostKind::Host,
    ));
    host.set_features(std::sync::Arc::clone(&features));
    host.with_settings(|s| {
        crate::features::apply_settings_host(s);
        crate::features::install_roots(&host, &features, s);
    })
    .unwrap();
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, &root).unwrap();

    // default off: config.get round-trips defaults and status is off.
    let get = crate::features::control_call(
        &host,
        "gateway.config.get",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(get["enabled"], false);
    assert_eq!(get["approvalTimeout"], 300);
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "off");
    assert!(status.get("loggedIn").is_none(), "nothing runs to ask");
    // with the feature off, a login is refused as "turned off"
    let refused = crate::features::control_call(
        &host,
        "gateway.login",
        &crate::control::protocol::ControlArgs::Login(crate::control::protocol::LoginArgs {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: Some(crate::control::protocol::SecretWire::new("pw")),
            access_token: None,
        }),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(refused.code, crate::ipc::protocol::ErrorCode::Unavailable);
    assert!(
        refused.message.contains("turned off"),
        "{}",
        refused.message
    );

    // gateway.* commands are in the control table.
    for name in [
        "gateway.config.get",
        "gateway.config.set",
        "gateway.login",
        "gateway.pairing.code",
        "gateway.status",
        "gateway.verification.accept",
        "gateway.verification.reject",
    ] {
        assert!(crate::control::commands::find(name).is_some(), "{name}");
    }

    // enabling with config.set starts the host-only feature (no network: no session yet)
    let set = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({
            "enabled": true,
            "homeserver": "https://m.example",
            "botUser": "@bot:m.example",
            "allowlist": ["@alice:m.example"],
            "commandApprovals": true,
            "approvalTimeout": 90
        })),
    )
    .unwrap()
    .unwrap();
    assert_eq!(set["enabled"], true);
    assert_eq!(set["homeserver"], "https://m.example");
    assert_eq!(set["allowlist"], serde_json::json!(["@alice:m.example"]));
    assert_eq!(set["approvalTimeout"], 90);
    assert!(crate::features::is_live_host(&host, "gateway"));
    if let Some(rt) = super::runtime(&host) {
        let inner = rt.inner.lock();
        assert_eq!(inner.init_error, None, "engine init failed");
        assert!(inner.engine.is_some(), "engine missing");
        assert_eq!(inner.root.as_deref(), Some(root.as_path()));
        assert!(
            !inner.host_agent.as_ref().expect("host agent").has_writer(),
            "an unconfigured gateway starts no chat-note writer thread"
        );
    } else {
        panic!("no runtime");
    }
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "off");
    assert_eq!(status["loggedIn"], false);
    assert_eq!(status["allowlist"], serde_json::json!(["@alice:m.example"]));

    // the control command endpoints reach the same feature through the registry
    let control_host = std::sync::Arc::new(crate::control::commands::ControlHost::new(
        std::sync::Arc::new(host.clone()),
        data.path().to_path_buf(),
        root.clone(),
        Vec::new(),
    ));
    let endpoint = crate::control::commands::find("gateway.config.get").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = crate::ipc::registry::Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "dev-test".into(),
        },
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let view = rt
        .block_on(
            crate::control::commands::GatewayConfigGetCmd
                .call(call, crate::control::commands::NoArgs {}),
        )
        .unwrap();
    assert_eq!(view.homeserver, "https://m.example");
    assert_eq!(view.allowlist, vec!["@alice:m.example".to_string()]);
    let endpoint = crate::control::commands::find("gateway.status").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = crate::ipc::registry::Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "dev-test".into(),
        },
    );
    let status = rt
        .block_on(
            crate::control::commands::GatewayStatusCmd
                .call(call, crate::control::commands::NoArgs {}),
        )
        .unwrap();
    assert_eq!(status.state, "off");
    assert_eq!(status.allowlist, vec!["@alice:m.example".to_string()]);

    // unknown fields are refused when decoding the typed ConfigSet, and the seam requires typed
    // arguments (a raw JSON value is invalid_args)
    assert!(
        serde_json::from_value::<crate::control::protocol::ConfigSet>(
            serde_json::json!({"bogus": 1})
        )
        .is_err()
    );
    let err = crate::features::control_call(
        &host,
        "gateway.config.set",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({"enabled": true})),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);

    // validation: a non-numeric login or missing credentials is refused before any network
    // (and with the feature now enabled it is no longer the "turned off" refusal)
    let err = crate::features::control_call(
        &host,
        "gateway.login",
        &crate::control::protocol::ControlArgs::Login(crate::control::protocol::LoginArgs {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: None,
            access_token: None,
        }),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);
    assert!(!err.message.contains("turned off"), "{}", err.message);

    // the host's permission mode is set and read with the rest, and is what a session starts with
    assert_eq!(get["permissionMode"], "manual");
    let set = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"permissionMode": "acceptEdits"})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(set["permissionMode"], "acceptEdits");
    assert_eq!(set["homeserver"], "https://m.example", "nothing else moved");
    assert_eq!(
        super::host_agent::host_agent_settings(&host).permission_mode,
        crate::agent::events::AgentPermissionMode::AcceptEdits
    );
    let err = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"permissionMode": "bypassPermissions"})),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);
    assert_eq!(
        super::host_agent::host_agent_settings(&host).permission_mode,
        crate::agent::events::AgentPermissionMode::AcceptEdits,
        "a refused value changes nothing"
    );

    // disabling stops the feature and status goes back to off
    let agent = {
        let rt = super::runtime(&host).expect("the live runtime");
        let agent = rt.inner.lock().host_agent.clone();
        agent.expect("the host agent")
    };
    let off = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"enabled": false})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(off["enabled"], false);
    assert!(!crate::features::is_live_host(&host, "gateway"));
    let shutdowns = || agent.shutdowns.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(shutdowns(), 1, "the scope is the one owner of the shutdown");
    // an app exit with the feature on stops it once too
    crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"enabled": true})),
    )
    .unwrap()
    .unwrap();
    let agent = {
        let rt = super::runtime(&host).expect("the live runtime");
        let agent = rt.inner.lock().host_agent.clone();
        agent.expect("the host agent")
    };
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "off");

    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
    assert_eq!(
        agent.shutdowns.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "an exit stops the gateway once"
    );
}

/// A host has no desktop command to fill the model list: the port asks the program itself, and
/// keeps the answer.
#[cfg(unix)]
#[test]
fn a_fresh_host_lists_the_models_its_agent_program_reports() {
    use super::core::agent::AgentPort;
    use crate::features::host::Host;
    use std::os::unix::fs::PermissionsExt;
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let answer = serde_json::json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": "models",
        "response": {"models": [{"value": "opus", "displayName": "Opus"}]}}});
    let program = data.path().join("claude");
    std::fs::write(
        &program,
        format!("#!/bin/sh\nread line\nprintf '%s\\n' '{answer}'\n"),
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let host = super::core::test_support::bare_host_with(
        data.path(),
        &root,
        &[(
            "agent.binary-path",
            crate::config::ConfigValue::String(program.to_string_lossy().into_owned()),
        )],
    );
    let agent = super::host_agent::HostAgent::new(
        host.clone_host(),
        crate::features::scope::Spawner::detached(),
        host.points().unwrap().clone(),
    );
    assert!(agent.list_models(Some("claude")).is_empty());
    let fetched = agent.fetch_models("claude").unwrap();
    assert_eq!(fetched.iter().map(|m| &m.id).collect::<Vec<_>>(), ["opus"]);
    assert_eq!(agent.list_models(Some("claude")), fetched);
    assert!(agent.fetch_models("no-such-agent").is_err());
    agent.shutdown();
}

/// Two first callers get the one store: a second one would take the place of the store a turn
/// already runs in, and nobody would see that turn again.
#[test]
fn the_session_store_is_built_once_however_many_ask_first() {
    use crate::features::host::Host;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let host = bare_host(data.path(), &vault.path().canonicalize().unwrap());
    let agent = super::host_agent::HostAgent::new(
        host.clone_host(),
        crate::features::scope::Spawner::detached(),
        host.points().unwrap().clone(),
    );
    assert!(agent.existing_sessions().is_none(), "asking builds nothing");
    // the first build waits for a second one, which must not come
    let builds = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&builds);
    agent.set_build_hook(Arc::new(move || {
        seen.fetch_add(1, Ordering::SeqCst);
        let until = Instant::now() + Duration::from_secs(1);
        while seen.load(Ordering::SeqCst) < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }));
    let (a, b) = std::thread::scope(|s| {
        let other = s.spawn(|| agent.ensured_sessions().unwrap());
        (agent.ensured_sessions().unwrap(), other.join().unwrap())
    });
    assert_eq!(builds.load(Ordering::SeqCst), 1);
    assert!(Arc::ptr_eq(&a, &b));
    assert!(Arc::ptr_eq(&a, &agent.existing_sessions().unwrap()));
    agent.shutdown();
}

#[test]
fn control_calls_answer_while_sync_is_blocked_on_the_transport() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::control::protocol::ControlArgs;
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            allowlist: vec![ALICE.into()],
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(super::now_ms),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    let gate = transport.block_sync();
    let rt2 = Arc::clone(&rt);
    let eng2 = Arc::clone(&engine);
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 100));
    gate.wait_entered();
    // gateway.status and gateway.config.set answer while sync_once is parked
    let (tx, rx) = std::sync::mpsc::channel();
    let rt3 = Arc::clone(&rt);
    let host3 = host.clone();
    let caller = std::thread::spawn(move || {
        let status = super::handle_control_with(
            &host3,
            Some(rt3.clone()),
            "gateway.status",
            &ControlArgs::Json(serde_json::json!({})),
        );
        let set = super::handle_control_with(
            &host3,
            Some(rt3),
            "gateway.config.set",
            &config_args(serde_json::json!({"homeserver": "https://m2.example"})),
        );
        let _ = tx.send((status.is_some(), set.is_some()));
    });
    let got = rx
        .recv_timeout(Duration::from_secs(3))
        .expect("control calls answered while sync was blocked");
    assert_eq!(got, (true, true));
    caller.join().unwrap();
    // a chat note save does not block either
    let saved = chat_store::save_with(
        &root,
        "5328964b-5fe4-4e06-8843-5cf92bdc9e7c",
        "---\nwriter-chat-id: \"5328964b-5fe4-4e06-8843-5cf92bdc9e7c\"\n---\n",
        None,
        &chat_store::ExpectedWriter::none(),
        &chat_store::Quiet,
    );
    assert!(saved.is_ok(), "{saved:?}");
    gate.release();
    assert!(worker.join().unwrap());
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[cfg(unix)]
#[test]
fn a_config_set_write_failure_answers_internal_and_changes_nothing() {
    use std::os::unix::fs::PermissionsExt;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let before = crate::features::control_call(
        &host,
        "gateway.config.get",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    let original = std::fs::metadata(data.path()).unwrap().permissions();
    let mut read_only = original.clone();
    read_only.set_mode(0o555);
    std::fs::set_permissions(data.path(), read_only).unwrap();
    let result = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"botUser": "@bot:m.example"})),
    );
    std::fs::set_permissions(data.path(), original).unwrap();
    let err = result.unwrap().unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::Internal);
    let after = crate::features::control_call(
        &host,
        "gateway.config.get",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(after, before);
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn a_failed_login_settings_write_answers_an_error_and_rolls_back_everything() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport, RecordingSettings};
    use super::core::transport::{GatewayTransport, LoginRequest};
    use super::{GatewayRuntime, RuntimeInner};
    use crate::control::protocol::{ControlArgs, LoginArgs, SecretWire};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    transport.set_login_user("@old:m.example");
    let agent = Arc::new(FakeAgent::new());
    let settings = Arc::new(RecordingSettings::default());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let notify = Arc::new(|_: String, _: AgentNotification| {});
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://old.example".into(),
            bot_user: "@old:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        "serve".into(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        Some(settings.clone()),
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://old.example".into(),
                user: "@old:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    transport.set_login_user("@new:m.example");
    *settings.fail.lock() = true;
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(super::now_ms),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    let reply = super::handle_control_with(
        &host,
        Some(rt),
        "gateway.login",
        &ControlArgs::Login(LoginArgs {
            homeserver: "https://new.example".into(),
            user: "@new:m.example".into(),
            password: Some(SecretWire::new("pw")),
            access_token: None,
        }),
    )
    .unwrap();
    let err = reply.expect_err("a failed settings write must not answer ok");
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::Internal);
    {
        let mut eng = engine.lock();
        assert_eq!(eng.config().homeserver, "https://old.example");
        assert_eq!(eng.config().bot_user, "@old:m.example");
        assert!(eng.status(2).last_error.is_some());
    }
    assert!(settings.strings.lock().is_empty());
    assert_eq!(
        transport.status().user_id.as_deref(),
        Some("@old:m.example")
    );
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn the_watcher_reconcile_flag_deletes_a_bound_chat_on_the_next_worker_pass() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport, Harness as FakeHarness};
    use super::core::transport::{LoginRequest, MessageEvent};
    use super::{GatewayRuntime, RuntimeInner};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let issued = engine.issue_pairing_code(2).unwrap();
    let pair_msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
        sent_at: None,
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    let chat_id = engine
        .state()
        .chats
        .keys()
        .next()
        .cloned()
        .expect("chat created");
    let room = engine.state().active_room_of(&chat_id).unwrap().to_string();
    let abs = chat_store::find(&root, &chat_id).unwrap().unwrap();
    std::fs::remove_file(&abs).unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(super::now_ms),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    // the watcher observer only flags; the worker pass reconciles
    rt.reconcile_on_change();
    rt.sync_pass(&engine, 100);
    let sent: Vec<String> = transport
        .sent()
        .into_iter()
        .filter(|(r, _)| r == &room)
        .map(|(_, b)| b)
        .collect();
    assert_eq!(sent, vec!["Deleted.".to_string()]);
    assert!(transport.left().contains(&room));
    assert!(engine.lock().state().active_room_of(&chat_id).is_none());
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn chat_action_archive_triggers_the_gateway_reconcile_without_the_fallback_tick() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{
        bare_host_with, FakeAgent, FakeTransport, Harness as FakeHarness,
    };
    use super::core::transport::{LoginRequest, MessageEvent};
    use crate::config::ConfigValue;
    use parking_lot::Mutex;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host_with(
        data.path(),
        &root,
        &[("features.gateway.enabled", ConfigValue::Bool(true))],
    );
    let rt = super::runtime(&host).expect("the gateway runtime started");
    // let any initial worker pass on the real (unconfigured) engine finish before swapping
    let deadline = Instant::now() + Duration::from_secs(5);
    while rt.inner.lock().worker_running {
        assert!(Instant::now() < deadline, "the initial worker did not stop");
        std::thread::sleep(Duration::from_millis(10));
    }
    let transport = Arc::new(FakeTransport::new());
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        device_id,
        transport.clone(),
        Arc::new(FakeAgent::new()),
        None,
        on_write,
        Arc::new(|_, _| {}),
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let issued = engine.issue_pairing_code(2).unwrap();
    let pair_msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
        sent_at: None,
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    let chat_id = engine.state().chats.keys().next().cloned().expect("chat");
    let room = engine
        .state()
        .active_room_of(&chat_id)
        .expect("bound room")
        .to_string();
    // set the fallback reconcile clock to now so the 30 s tick cannot account for a reconcile
    let now = crate::features::recovery::now_ms();
    engine.tick(now);
    engine.pump_local(now);
    transport.take_sent();
    let engine = Arc::new(Mutex::new(engine));
    rt.inner.lock().engine = Some(Arc::clone(&engine));
    // a sync pass with no reconcile flag does not mirror an archive
    rt.sync_pass(&engine, now);
    assert!(!transport
        .sent()
        .iter()
        .any(|(r, b)| r == &room && b == "Archived."));
    // archive through the control chat.action (marked as Writer's own write), then one pass
    let control_host = Arc::new(crate::control::commands::ControlHost::new(
        Arc::new(host.clone()),
        data.path().to_path_buf(),
        root.clone(),
        Vec::new(),
    ));
    let endpoint = crate::control::commands::find("chat.action").unwrap();
    let ctx = crate::control::commands::control_ctx(&control_host, root.clone(), endpoint);
    let call = crate::ipc::registry::Call::from_ctx(
        ctx,
        rmpv::Value::Nil,
        crate::ipc::registry::Origin::Control {
            device_id: "desk-1".into(),
        },
    );
    let tokio_rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    tokio_rt
        .block_on(crate::control::commands::ChatActionCmd.call(
            call,
            crate::control::protocol::ChatActionArgs {
                chat_id: chat_id.clone(),
                action: "archive".into(),
                title: None,
            },
        ))
        .unwrap();
    rt.sync_pass(&engine, now + 10);
    let sent = transport.sent();
    assert!(
        sent.iter().any(|(r, b)| r == &room && b == "Archived."),
        "the archive was mirrored without the 30 s tick: {sent:?}"
    );
    assert!(
        transport.left().contains(&room),
        "the archived room was left: {:?}",
        transport.left()
    );
    rt.shutdown();
    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn watcher_changes_reconcile_only_chat_notes_not_written_by_the_gateway() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport, Harness as FakeHarness};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let notify = Arc::new(|_: String, _: AgentNotification| {});
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let issued = engine.issue_pairing_code(2).unwrap();
    let pair_msg = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
        sent_at: None,
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 5);
    engine.pump_local(5);
    let chats: Vec<String> = engine.state().chats.keys().cloned().collect();
    assert_eq!(chats.len(), 2, "two bound chats");
    let chat_path = chat_store::find(&root, &chats[0]).unwrap().unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(|| 100),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    let unrelated = root.join("Notes/other.md");
    std::fs::create_dir_all(root.join("Notes")).unwrap();
    std::fs::write(&unrelated, "note").unwrap();
    // unrelated notes never flag a reconcile, own-write or not
    assert!(!rt.reconcile_on_paths(&root, std::slice::from_ref(&unrelated), &[]));
    assert!(!rt.reconcile_on_paths(
        &root,
        std::slice::from_ref(&unrelated),
        std::slice::from_ref(&unrelated)
    ));
    rt.sync_pass(&engine, 100);
    assert_eq!(engine.lock().reconcile_calls(), 0);
    // a bound chat note changed outside Writer's own write reconciles
    assert!(rt.reconcile_on_paths(&root, std::slice::from_ref(&chat_path), &[]));
    rt.sync_pass(&engine, 101);
    assert_eq!(engine.lock().reconcile_calls(), 1);
    // the gateway's own chat-note write does not trigger another reconcile
    assert!(!rt.reconcile_on_paths(
        &root,
        std::slice::from_ref(&chat_path),
        std::slice::from_ref(&chat_path)
    ));
    rt.sync_pass(&engine, 102);
    assert_eq!(engine.lock().reconcile_calls(), 1);
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

// ---- the gateway boundary (SPECs/server-mode-spec.md §6.1, §8) -------------------------------

/// The production part of a file: everything before its `#[cfg(test)] mod`.
fn gateway_production(text: &str) -> &str {
    ["#[cfg(test)]\nmod ", "#[cfg(test)]\npub(crate) mod "]
        .iter()
        .filter_map(|m| text.find(m))
        .min()
        .map_or(text, |i| &text[..i])
}

/// Scan `(relative path, source)` pairs: only `rust/matrix/` may name `matrix_sdk`/`matrix-sdk`,
/// and `rust/core/` names neither `tauri::`/`AppHandle` nor `matrix_sdk`.
fn gateway_boundary_violations(files: &[(String, String)]) -> Vec<String> {
    let mut out = Vec::new();
    for (path, raw) in files {
        let name = path.rsplit('/').next().unwrap_or(path);
        if name == "tests.rs" || name == "test_support.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        let text: String = gateway_production(raw)
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let is_matrix = path.contains("/matrix/") || path.starts_with("matrix/");
        let is_core = path.contains("/core/") || path.starts_with("core/");
        if !is_matrix && (text.contains("matrix_sdk") || text.contains("matrix-sdk")) {
            out.push(format!("{path}: matrix-sdk outside rust/matrix/"));
        }
        if is_core {
            for bad in ["tauri::", "AppHandle", "matrix_sdk"] {
                if text.contains(bad) {
                    out.push(format!("{path}: {bad} in rust/core/"));
                }
            }
        }
    }
    out
}

fn gateway_rust_files(
    dir: &std::path::Path,
    base: &std::path::Path,
    out: &mut Vec<(String, String)>,
) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            gateway_rust_files(&path, base, out);
        } else if path.extension().is_some_and(|x| x == "rs") {
            let rel = path
                .strip_prefix(base)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            out.push((rel, text));
        }
    }
}

#[test]
fn only_the_matrix_adapter_imports_matrix_sdk_and_the_core_is_tauri_free() {
    let base = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../features/gateway");
    let mut files = Vec::new();
    gateway_rust_files(&base, &base, &mut files);
    assert!(files.len() >= 15, "scanned {} gateway files", files.len());
    let violations = gateway_boundary_violations(&files);
    assert!(
        violations.is_empty(),
        "gateway boundary broken: {violations:#?}"
    );
    // non-vacuity: the same scan catches a matrix_sdk import in core and a Tauri type in core,
    // and accepts the same import under matrix/
    let sample = vec![
        (
            "rust/core/bad.rs".to_string(),
            "use matrix_sdk::Client;".to_string(),
        ),
        (
            "rust/core/tauri.rs".to_string(),
            "use tauri::AppHandle;".to_string(),
        ),
        (
            "rust/matrix/ok.rs".to_string(),
            "use matrix_sdk::Client;".to_string(),
        ),
    ];
    let found = gateway_boundary_violations(&sample);
    assert!(found.len() >= 2, "{found:#?}");
    assert!(found.iter().any(|v| v.contains("rust/core/bad.rs")));
    assert!(found.iter().any(|v| v.contains("rust/core/tauri.rs")));
    assert!(!found.iter().any(|v| v.contains("rust/matrix/ok.rs")));
    // test-only sections are stripped before the scan; a production filename proves the sample
    // passes through stripping, never through the test-file name skip
    let test_only = vec![(
        "rust/core/embedded.rs".to_string(),
        "#[cfg(test)]\nmod tests { use matrix_sdk::Client; }".to_string(),
    )];
    assert!(gateway_boundary_violations(&test_only).is_empty());
    let unstripped = vec![(
        "rust/core/embedded.rs".to_string(),
        "use matrix_sdk::Client;".to_string(),
    )];
    assert!(!gateway_boundary_violations(&unstripped).is_empty());
}

#[test]
fn a_failed_gateway_refuses_config_set_and_still_answers_status() {
    use crate::control::protocol::ControlArgs;
    use crate::features::host::Host;
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let set = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({
            "enabled": true,
            "homeserver": "https://m.example",
            "botUser": "@bot:m.example"
        })),
    )
    .unwrap()
    .unwrap();
    assert_eq!(set["homeserver"], "https://m.example");
    // mark the feature failed for the session
    crate::features::fail_ipc_command_host(&host, "gateway");
    let err = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"homeserver": "https://evil.example"})),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::FeatureOff);
    // nothing was written
    let view = crate::features::control_call(
        &host,
        "gateway.config.get",
        &ControlArgs::Json(serde_json::json!({})),
    );
    // config.get is refused too while failed; the host setting itself is unchanged
    let err = view
        .expect("the failed feature still answers the control call")
        .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::FeatureOff);
    let stored = host.global_setting("gateway.homeserver");
    assert_eq!(
        stored,
        Some(crate::config::ConfigValue::String(
            "https://m.example".into()
        ))
    );
    // status still answers, saying why
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "failed");
    assert!(status["lastError"].as_str().is_some());
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn host_agent_settings_default_to_the_agent_schema_and_list_live_backends() {
    use super::core::agent::AgentPort;
    use super::host_agent::{agent_settings_from, host_agent_settings};
    use crate::agent::events::{AgentMemory, AgentPermissionMode};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    // the schema defaults are the one source: the empty lookup and the host settings agree
    let defaults = agent_settings_from(|_| None);
    assert_eq!(defaults.effort, None);
    assert_eq!(defaults.permission_mode, AgentPermissionMode::Manual);
    assert_eq!(defaults.memory, AgentMemory::Vault);
    assert!(defaults.orchestrate && defaults.show_thinking && defaults.auto_reload);
    assert!(defaults
        .allowed_tools
        .contains(&"Bash(writer bases)".to_string()));
    assert!(defaults.disallowed_tools.is_empty());
    assert_eq!(host_agent_settings(&host), defaults);
    // the live backend list on a host with no feature started is Claude; the desktop list of
    // registered manifests includes opencode (which is not live here)
    let points = host.points().unwrap();
    assert_eq!(
        crate::features::live_agent_backends(&host, &points),
        vec!["claude".to_string()]
    );
    assert_eq!(
        super::host_agent::HostAgent::new(host.clone_host(), Spawner::detached(), points.clone())
            .list_agents(),
        vec!["claude".to_string()]
    );
    let registered = crate::features::registered_agent_backends();
    assert!(registered.contains(&"claude".to_string()));
    assert!(registered.contains(&"opencode".to_string()));
    assert_eq!(host_agent_settings(&host).effort, None);
    let _ = root;
}

#[test]
fn host_agent_writer_tools_run_through_the_host_app_link() {
    use super::core::agent::{AgentOpen, AgentPort};
    use super::host_agent::HostAgent;
    use crate::agent::chat_note_writer::ChatNoteWriter;
    use crate::agent::chat_store::{self, ExpectedWriter};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use std::time::{Duration, Instant};

    if !std::process::Command::new("node")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        eprintln!("skipped: node not installed");
        return;
    }
    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../e2e/fixtures/agent-fake-claude/fake-claude.cjs")
        .canonicalize()
        .unwrap();
    let log = data.path().join("fake-claude.log");
    let fake_home = data.path().join("fake-claude-home");
    let wrapper = data.path().join("fake-claude.sh");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nexport FAKE_CLAUDE_LOG='{}'\nexport FAKE_CLAUDE_HOME='{}'\nexport FAKE_CLAUDE_VERSION='2.1.346'\nexec node '{}' \"$@\"\n",
            log.display(),
            fake_home.display(),
            fake.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut settings = crate::config::Settings::new_with_schema(
        data.path().to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    settings
        .set_global(
            "agent.binary-path",
            crate::config::ConfigValue::String(wrapper.to_string_lossy().into_owned()),
        )
        .unwrap();
    let host =
        crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let features = Arc::new(crate::features::Features::new(
        crate::features::Boot::none(),
        crate::features::registry().to_vec(),
        crate::features::HostKind::Host,
    ));
    host.set_features(Arc::clone(&features));
    host.with_settings(|s| {
        crate::features::apply_settings_host(s);
        crate::features::install_roots(&host, &features, s);
    })
    .unwrap();
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, &root).unwrap();
    let device_id = crate::device::existing_id(data.path()).unwrap();
    let chat_id = uuid::Uuid::new_v4().to_string();
    let md = format!("---\nwriter-chat-id: \"{chat_id}\"\nwriter-chat-title: \"Tools\"\n---\n");
    chat_store::save_with(
        &root,
        &chat_id,
        &md,
        Some("Tools"),
        &ExpectedWriter::none(),
        &chat_store::Quiet,
    )
    .unwrap();
    let host_agent = Arc::new(HostAgent::new(
        host.clone_host(),
        Spawner::detached(),
        host.points().unwrap(),
    ));
    let writer = Arc::new(ChatNoteWriter::with_spawner(
        Spawner::detached(),
        root.clone(),
        Duration::from_millis(20),
        super::host_agent::host_writes_for(host.clone_host()),
        Arc::new(chat_store::now_ms),
        Some(device_id),
    ));
    host_agent.set_note_writer(writer);
    host_agent.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat_id.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        Arc::new(|_| {}),
    );
    host_agent
        .send(&chat_id, "go [fake:in-process-call]")
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut text = String::new();
    loop {
        if let Ok((_, t)) = chat_store::load(&root, &chat_id) {
            text = t;
        }
        if text.contains("IN-PROCESS:") && text.contains("is running") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the in-process tool call never reached the host app link: {text}\nlog: {}",
            std::fs::read_to_string(&log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !text.contains("is not running"),
        "the tool result said Writer is not running: {text}"
    );
    assert!(
        text.contains(root.to_string_lossy().as_ref()),
        "the status tool returned the host vault path: {text}"
    );
    host_agent.shutdown();
    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn the_host_vault_index_resolves_a_project_source_manifest() {
    use super::host_agent::HostVaultIndex;
    use crate::agent::events::NewProjectRequest;
    use crate::agent::project as projects;
    use crate::agent::project_context::{resolve_manifest, SourceIndex};
    use std::time::{Duration, Instant};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    std::fs::create_dir_all(root.join("Notes")).unwrap();
    std::fs::write(root.join("Notes/a.md"), "# A\n\nBody\n").unwrap();
    projects::create(
        &root,
        &NewProjectRequest {
            name: "Demo".into(),
            parent: Some("Projects".into()),
            description: "Desc".into(),
            inclusions: vec!["Notes".into()],
            instructions: String::new(),
        },
        1,
    )
    .unwrap();
    let project = projects::read(&root, "Projects/Demo").unwrap();
    let registry = crate::features::host::Host::index_registry(&host).unwrap();
    let index = HostVaultIndex::new(
        registry,
        crate::serve::SERVE_LABEL.to_string(),
        root.clone(),
    );
    assert!(
        !index.serves(&root)
            || index
                .query(
                    &crate::agent::project_context::SourceQuery::Folder("Notes".into()),
                    10
                )
                .is_ok(),
        "index is wired"
    );
    // wait for the vault index's first scan to contain the note
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Ok(hits) = index.query(
            &crate::agent::project_context::SourceQuery::Folder("Notes".into()),
            10,
        ) {
            if hits.files.iter().any(|f| f.path == "Notes/a.md") {
                break;
            }
        }
        assert!(Instant::now() < deadline, "index never saw Notes/a.md");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(index.serves(&root));
    let manifest = resolve_manifest(&root, &project, Some(&index));
    let entry = manifest
        .entries
        .iter()
        .find(|e| e.kind == "folder")
        .expect("folder entry");
    assert_eq!(entry.count, Some(1));
    assert_eq!(entry.samples[0].path, "Notes/a.md");
    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn every_transport_op_runs_outside_the_engine_lock() {
    use super::core::agent::AgentNotification;
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{
        sample_question, BlockedOp, FakeAgent, FakeTransport, Harness as FakeHarness,
    };
    use super::core::transport::{GatewayTransport, LoginRequest};
    use super::{GatewayRuntime, RuntimeInner};
    use crate::control::protocol::{ControlArgs, LoginArgs, SecretWire};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::Duration;

    fn assert_control_answers(rt: &Arc<GatewayRuntime>, host: &crate::serve::ServeHost) {
        let (tx, rx) = std::sync::mpsc::channel();
        let rt = Arc::clone(rt);
        let host = host.clone();
        std::thread::spawn(move || {
            let status = super::handle_control_with(
                &host,
                Some(Arc::clone(&rt)),
                "gateway.status",
                &ControlArgs::Json(serde_json::json!({})),
            );
            let set = super::handle_control_with(
                &host,
                Some(rt),
                "gateway.config.set",
                &config_args(serde_json::json!({
                    "homeserver": "https://m.example",
                    "botUser": "@bot:m.example",
                    "allowlist": [ALICE]
                })),
            );
            let _ = tx.send((status, set));
        });
        let (status, set) = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("gateway.status/config.set answered while transport op was parked");
        assert!(status.is_some(), "status answered");
        assert!(set.is_some_and(|r| r.is_ok()), "config.set answered");
    }

    fn assert_login_answers(rt: &Arc<GatewayRuntime>, host: &crate::serve::ServeHost) {
        let (tx, rx) = std::sync::mpsc::channel();
        let rt2 = Arc::clone(rt);
        let host2 = host.clone();
        std::thread::spawn(move || {
            let login = super::handle_control_with(
                &host2,
                Some(rt2),
                "gateway.login",
                &ControlArgs::Login(LoginArgs {
                    homeserver: "https://m.example".into(),
                    user: "@bot:m.example".into(),
                    password: Some(SecretWire::new("pw")),
                    access_token: None,
                }),
            );
            let _ = tx.send(login.is_some_and(|r| r.is_ok()));
        });
        assert!(rx
            .recv_timeout(Duration::from_secs(1))
            .expect("gateway.login answered while transport I/O was parked"));
    }

    fn assert_verification_answers(rt: &Arc<GatewayRuntime>, host: &crate::serve::ServeHost) {
        let (tx, rx) = std::sync::mpsc::channel();
        let rt2 = Arc::clone(rt);
        let host2 = host.clone();
        std::thread::spawn(move || {
            let verify = super::handle_control_with(
                &host2,
                Some(rt2),
                "gateway.verification.accept",
                &ControlArgs::Flow(crate::control::protocol::GatewayFlowArgs {
                    flow_id: "flow-1".into(),
                }),
            );
            let _ = tx.send(verify.is_some_and(|r| r.is_ok()));
        });
        assert!(rx
            .recv_timeout(Duration::from_secs(1))
            .expect("gateway.verification.accept answered while transport I/O was parked"));
    }

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent.clone(),
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    // pair Alice and create a chat (setup only)
    let issued = engine.issue_pairing_code(2).unwrap();
    let pair = MessageEvent {
        room_id: "!ctrl".into(),
        event_id: "$pair".into(),
        sender: ALICE.into(),
        sender_device: Some("PHONE".into()),
        sender_key: Some("key-PHONE".into()),
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
        sent_at: None,
    };
    transport.set_join_messages("!ctrl", vec![pair]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    let (chat_id, room) = {
        let chat = engine.state().chats.keys().next().cloned().expect("chat");
        let room = engine.state().active_room_of(&chat).unwrap().to_string();
        (chat, room)
    };
    let engine = Arc::new(Mutex::new(engine));
    let clock_val = Arc::new(std::sync::atomic::AtomicU64::new(1_000));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue: Arc::clone(&queue),
        reconcile_pending: AtomicBool::new(false),
        clock: {
            let c = Arc::clone(&clock_val);
            Arc::new(move || c.load(std::sync::atomic::Ordering::SeqCst))
        },
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: true,
            init_error: None,
        }),
    });

    // send_message parked: status/config.set and verification/login still answer
    clock_val.store(1_000, std::sync::atomic::Ordering::SeqCst);
    let gate = transport.block_op(BlockedOp::SendMessage);
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::QuestionRequest {
            request_id: "q-parked".into(),
            questions: vec![sample_question()],
        },
    ));
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 1_000));
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    assert_login_answers(&rt, &host);
    assert_verification_answers(&rt, &host);
    gate.release();
    worker.join().unwrap();

    // create_encrypted_room parked
    clock_val.store(2_000, std::sync::atomic::Ordering::SeqCst);
    let gate = transport.block_op(BlockedOp::CreateRoom);
    transport.queue_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"));
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 2_000));
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    gate.release();
    worker.join().unwrap();

    // join_room parked
    clock_val.store(2_500, std::sync::atomic::Ordering::SeqCst);
    let gate = transport.block_op(BlockedOp::JoinRoom);
    let issued = engine.lock().issue_pairing_code(2_500).unwrap();
    assert!(!issued.code.is_empty());
    transport.queue_event(FakeHarness::invite("!pair-parked", BOB, true));
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 2_500));
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    gate.release();
    worker.join().unwrap();

    // edit_message parked: a permission card times out and its edit parks
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::PermissionRequest {
            request_id: "p-edit".into(),
            tool: "Edit".into(),
            input: serde_json::json!({"file_path": "a.md"}),
            description: None,
            shell: false,
        },
    ));
    clock_val.store(3_000, std::sync::atomic::Ordering::SeqCst);
    rt.sync_pass(&engine, 3_000);
    let timeout = engine.lock().config().approval_timeout_ms();
    clock_val.store(3_000 + timeout + 1, std::sync::atomic::Ordering::SeqCst);
    let gate = transport.block_op(BlockedOp::EditMessage);
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 3_000 + timeout + 1));
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    gate.release();
    worker.join().unwrap();

    // changes_excerpt runs outside the engine lock: status/config.set answer while it parks
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::Text {
            text: "excerpt".into(),
        },
    ));
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::TurnFinished {
            reason: crate::agent::events::TurnFinishReason::Completed,
            is_error: false,
            errors: vec![],
            result: None,
            turn_id: None,
        },
    ));
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::TurnChanges {
            turn_id: "t-park".into(),
            files: vec![ChangeEntry {
                path: "a.md".into(),
                added: 1,
                removed: 1,
            }],
        },
    ));
    agent.set_excerpt(&chat_id, vec!["+x".into()]);
    clock_val.store(350_000, std::sync::atomic::Ordering::SeqCst);
    let excerpt_gate = agent.block_excerpt();
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 350_000));
    excerpt_gate.wait_entered();
    assert_control_answers(&rt, &host);
    excerpt_gate.release();
    worker.join().unwrap();
    assert!(agent.excerpt_calls().contains(&"t-park".to_string()));

    // one pump drains FIFO: a parked delivery keeps a later action from running first
    {
        let mut eng = engine.lock();
        eng.on_agent_notification(
            &chat_id,
            AgentNotification::SecretRequest {
                request_id: "s-pump".into(),
                names: vec!["GITHUB_TOKEN".into()],
            },
            360_000,
        );
    }
    rt.sync_pass(&engine, 360_000);
    assert!(agent.secret_rows().is_empty());
    engine.lock().handle_transport_event(
        FakeHarness::bound_message("!ctrl", ALICE, "/chats"),
        360_001,
    );
    let gate = transport.block_op(BlockedOp::SendMessage);
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.pump(&eng2, 360_001));
    gate.wait_entered();
    let rt3 = Arc::clone(&rt);
    let caller = std::thread::spawn(move || rt3.answer_secret("GITHUB_TOKEN"));
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        agent.secret_rows().is_empty(),
        "a later action ran while the queued delivery was parked"
    );
    gate.release();
    worker.join().unwrap();
    assert!(caller.join().unwrap());
    assert_eq!(agent.secret_rows().len(), 1);

    // leave_room parked: archiving posts "Archived." then parks on the leave
    clock_val.store(400_000, std::sync::atomic::Ordering::SeqCst);
    let gate = transport.block_op(BlockedOp::LeaveRoom);
    transport.queue_event(FakeHarness::bound_message(&room, ALICE, "/archive"));
    let (rt2, eng2) = (Arc::clone(&rt), Arc::clone(&engine));
    let worker = std::thread::spawn(move || rt2.sync_pass(&eng2, 400_000));
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    gate.release();
    worker.join().unwrap();

    // accept_verification parked: status/config.set and login still answer
    let gate = transport.block_op(BlockedOp::AcceptVerification);
    let (rt2, host2) = (Arc::clone(&rt), host.clone());
    let caller = std::thread::spawn(move || {
        super::handle_control_with(
            &host2,
            Some(rt2),
            "gateway.verification.accept",
            &ControlArgs::Flow(crate::control::protocol::GatewayFlowArgs {
                flow_id: "flow-1".into(),
            }),
        )
    });
    gate.wait_entered();
    assert_control_answers(&rt, &host);
    assert_login_answers(&rt, &host);
    gate.release();
    assert!(caller.join().unwrap().is_some());

    // verification arguments are the typed Flow shape: a raw JSON value is invalid_args and a
    // typed flow reaches the transport's flow-mismatch refusal
    let err = super::handle_control_with(
        &host,
        Some(Arc::clone(&rt)),
        "gateway.verification.accept",
        &ControlArgs::Json(serde_json::json!({"flowId": "flow-1"})),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);
    let mut sas = super::core::test_support::sample_sas();
    sas.flow_id = Some("flow-a".into());
    transport.set_sas(Some(sas));
    let before_verify = transport.verification();
    let err = super::handle_control_with(
        &host,
        Some(Arc::clone(&rt)),
        "gateway.verification.accept",
        &ControlArgs::Flow(crate::control::protocol::GatewayFlowArgs {
            flow_id: "flow-b".into(),
        }),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::Unavailable);
    assert!(err.message.contains("refused"), "{}", err.message);
    assert_eq!(transport.verification(), before_verify);
    transport.set_sas(None);

    // gateway.login is single-flight: a concurrent login fails fast while the first runs
    let before_logins = transport.login_requests().len();
    let gate = transport.block_op(BlockedOp::Login);
    let rt2 = Arc::clone(&rt);
    let host2 = host.clone();
    let first = std::thread::spawn(move || {
        super::handle_control_with(
            &host2,
            Some(rt2),
            "gateway.login",
            &ControlArgs::Login(LoginArgs {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some(SecretWire::new("pw")),
                access_token: None,
            }),
        )
    });
    gate.wait_entered();
    assert_eq!(transport.login_requests().len(), before_logins + 1);
    let before_homeserver = host.global_setting("gateway.homeserver");
    let before_bot = host.global_setting("gateway.bot-user");
    let before_config = engine.lock().config().clone();
    let err = super::handle_control_with(
        &host,
        Some(Arc::clone(&rt)),
        "gateway.login",
        &ControlArgs::Login(LoginArgs {
            homeserver: "https://other.example".into(),
            user: "@other:m.example".into(),
            password: Some(SecretWire::new("pw")),
            access_token: None,
        }),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::Unavailable);
    assert!(err.message.contains("in progress"), "{}", err.message);
    assert_eq!(
        transport.login_requests().len(),
        before_logins + 1,
        "the concurrent login never reached the transport"
    );
    assert_eq!(
        host.global_setting("gateway.homeserver"),
        before_homeserver,
        "the refused concurrent login changed no setting"
    );
    assert_eq!(host.global_setting("gateway.bot-user"), before_bot);
    assert_eq!(engine.lock().config(), &before_config);
    gate.release();
    assert!(first.join().unwrap().is_some_and(|r| r.is_ok()));
    assert_eq!(transport.login_requests().len(), before_logins + 1);

    // a slow login that fails answers its error class and leaves settings/config/session alone
    let before_error_homeserver = host.global_setting("gateway.homeserver");
    let before_error_bot = host.global_setting("gateway.bot-user");
    let before_error_config = engine.lock().config().clone();
    let before_error_logged_in = transport.status().logged_in;
    transport.set_login_fail(true);
    let gate = transport.block_op(BlockedOp::Login);
    let rt2 = Arc::clone(&rt);
    let host2 = host.clone();
    let failing = std::thread::spawn(move || {
        super::handle_control_with(
            &host2,
            Some(rt2),
            "gateway.login",
            &ControlArgs::Login(LoginArgs {
                homeserver: "https://fail.example".into(),
                user: "@fail:m.example".into(),
                password: Some(SecretWire::new("pw")),
                access_token: None,
            }),
        )
    });
    gate.wait_entered();
    gate.release();
    let err = failing.join().unwrap().unwrap().unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::Unavailable);
    assert!(
        err.message.contains("login failed: auth"),
        "{}",
        err.message
    );
    assert_eq!(
        host.global_setting("gateway.homeserver"),
        before_error_homeserver
    );
    assert_eq!(host.global_setting("gateway.bot-user"), before_error_bot);
    assert_eq!(engine.lock().config(), &before_error_config);
    assert_eq!(transport.status().logged_in, before_error_logged_in);
    transport.set_login_fail(false);

    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn a_corrupt_gateway_state_surfaces_the_init_error_and_clears_on_rebuild() {
    use crate::control::protocol::{ControlArgs, LoginArgs, SecretWire};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    std::fs::create_dir_all(data.path().join("gateway")).unwrap();
    std::fs::write(data.path().join("gateway").join("state.json"), "{bad").unwrap();
    let mut settings = crate::config::Settings::new_with_schema(
        data.path().to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    let host =
        crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings).unwrap();
    let features = Arc::new(crate::features::Features::new(
        crate::features::Boot::none(),
        crate::features::registry().to_vec(),
        crate::features::HostKind::Host,
    ));
    host.set_features(Arc::clone(&features));
    host.with_settings(|s| {
        crate::features::apply_settings_host(s);
        crate::features::install_roots(&host, &features, s);
    })
    .unwrap();
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, &root).unwrap();
    let set = crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({
            "enabled": true,
            "homeserver": "https://m.example",
            "botUser": "@bot:m.example"
        })),
    )
    .unwrap()
    .unwrap();
    assert_eq!(set["enabled"], true);
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "failed");
    let last = status["lastError"].as_str().unwrap_or_default();
    assert!(last.contains("corrupt"), "{status}");
    let err = crate::features::control_call(
        &host,
        "gateway.login",
        &ControlArgs::Login(LoginArgs {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: Some(SecretWire::new("pw")),
            access_token: None,
        }),
    )
    .unwrap()
    .unwrap_err();
    assert!(
        matches!(
            err.code,
            crate::ipc::protocol::ErrorCode::Internal
                | crate::ipc::protocol::ErrorCode::Unavailable
        ),
        "{err:?}"
    );
    assert!(err.message.contains("could not start"), "{}", err.message);
    assert!(!err.message.contains("turned off"), "{}", err.message);

    // repairing the state and writing config rebuilds the engine and clears the init error
    std::fs::remove_file(data.path().join("gateway").join("state.json")).unwrap();
    crate::features::control_call(
        &host,
        "gateway.config.set",
        &config_args(serde_json::json!({"enabled": true})),
    )
    .unwrap()
    .unwrap();
    let status = crate::features::control_call(
        &host,
        "gateway.status",
        &ControlArgs::Json(serde_json::json!({})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(status["state"], "off");
    assert!(status.get("lastError").is_none(), "{status}");
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn a_permission_card_uses_the_post_sync_clock() {
    use super::core::agent::AgentNotification;
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport, Harness as FakeHarness};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            approval_timeout_secs: 10,
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent.clone(),
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    // pair Alice and create a chat
    let issued = engine.issue_pairing_code(2).unwrap();
    transport.set_join_messages(
        "!ctrl",
        vec![MessageEvent {
            room_id: "!ctrl".into(),
            event_id: "$pair".into(),
            sender: ALICE.into(),
            sender_device: Some("PHONE".into()),
            sender_key: Some("key-PHONE".into()),
            device_verified: false,
            encrypted: true,
            body: format!("/pair {}", issued.code),
            sent_at: None,
        }],
    );
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.pump_local(3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    engine.pump_local(4);
    let chat_id = engine
        .state()
        .chats
        .keys()
        .next()
        .cloned()
        .expect("chat created");
    let engine = Arc::new(Mutex::new(engine));
    let clock_val = Arc::new(AtomicU64::new(1_000));
    let clock_for_rt = Arc::clone(&clock_val);
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue: Arc::clone(&queue),
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(move || clock_for_rt.load(Ordering::SeqCst)),
        worker_starts: AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: true,
            init_error: None,
        }),
    });
    // sync_once advances the fake clock 20 s past the 10 s approval timeout
    transport.set_sync_hook({
        let clock = Arc::clone(&clock_val);
        Arc::new(move || clock.store(30_000, Ordering::SeqCst))
    });
    queue.lock().push_back((
        chat_id.clone(),
        AgentNotification::PermissionRequest {
            request_id: "p-fresh".into(),
            tool: "Edit".into(),
            input: serde_json::json!({"file_path": "a.md"}),
            description: None,
            shell: false,
        },
    ));
    rt.sync_pass(&engine, 1_000);
    // expires_at is 30_000 + 10_000, never the pre-sync 1_000 + 10_000
    {
        let mut e = engine.lock();
        e.tick(30_001);
        e.pump_local(30_001);
    }
    assert!(
        agent.permissions().is_empty(),
        "the card must not be expired by the stale pre-sync time"
    );
    {
        let mut e = engine.lock();
        e.tick(40_000);
        e.pump_local(40_000);
    }
    assert!(agent
        .permissions()
        .iter()
        .any(|(c, r, d)| c == &chat_id && r == "p-fresh" && *d == PermissionDecision::Deny));
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn a_leaving_worker_never_clears_a_replacement_worker() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, super::core::agent::AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(
        move |chat: String, n: super::core::agent::AgentNotification| {
            q2.lock().push_back((chat, n));
        },
    );
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            allowlist: vec![ALICE.into()],
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(|| 1_000),
        worker_starts: AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: true,
            worker_generation: 1,
            stopped: false,
            init_error: None,
        }),
    });
    // the old worker set worker_running=false as it left; a control call spawns replacement #2
    rt.inner.lock().worker_running = false;
    rt.ensure_worker();
    assert_eq!(rt.worker_starts.load(Ordering::SeqCst), 1);
    assert_eq!(rt.inner.lock().worker_generation, 2);
    assert!(rt.inner.lock().worker_running);
    // the old worker's trailing clear must not clobber generation 2's flag
    rt.finish_worker(1);
    assert!(
        rt.inner.lock().worker_running,
        "old worker tail cleared the replacement's flag"
    );
    rt.ensure_worker();
    assert_eq!(
        rt.worker_starts.load(Ordering::SeqCst),
        1,
        "no second worker starts while the replacement is running"
    );
    rt.shutdown();
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn gateway_counters_log_counts_only_without_text_or_ids() {
    use super::core::test_support::pair_alice;
    use super::core::transport::{MessageEvent, TransportEvent};

    let lines = crate::features::containment_tests::captured_log(|| {
        let mut h = Harness::configured();
        let _ = pair_alice(&mut h, 1_000);
        let (_chat_id, room) = new_chat(&mut h, 1_001);
        // an ignored message from an unknown room with a sentinel body/id/sender
        h.push(
            TransportEvent::Message(MessageEvent {
                room_id: "!unknown-room-xyz".into(),
                event_id: "$sentinel-event-id".into(),
                sender: BOB.into(),
                sender_device: Some("BOBDEV".into()),
                sender_key: Some("key-BOBDEV".into()),
                device_verified: true,
                encrypted: true,
                body: "SENTINEL-TEXT-XYZ".into(),
                sent_at: None,
            }),
            1_002,
        );
        // a pairing refusal
        let issued = h.engine.issue_pairing_code(1_003).unwrap();
        let wrong = if issued.code == "ABCDEFGH" {
            "23ABCDEF".to_string()
        } else {
            "ABCDEFGH".to_string()
        };
        h.transport.set_join_messages(
            "!wrong-room-xyz",
            vec![MessageEvent {
                room_id: "!wrong-room-xyz".into(),
                event_id: "$pair".into(),
                sender: BOB.into(),
                sender_device: Some("PHONE".into()),
                sender_key: Some("key-PHONE".into()),
                device_verified: false,
                encrypted: true,
                body: format!("/pair {wrong}"),
                sent_at: None,
            }],
        );
        h.push(Harness::invite("!wrong-room-xyz", BOB, true), 1_004);
        // an archive
        h.push(Harness::bound_message(&room, ALICE, "/archive"), 1_005);
    });
    let count_lines: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("gateway: counts"))
        .collect();
    assert!(!count_lines.is_empty(), "{lines:?}");
    let joined = count_lines
        .iter()
        .map(|s| s.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("ignored="), "{joined}");
    assert!(joined.contains("pairing_refused="), "{joined}");
    assert!(joined.contains("archived="), "{joined}");
    for forbidden in [
        "SENTINEL-TEXT-XYZ",
        "sentinel-event-id",
        "unknown-room-xyz",
        "wrong-room-xyz",
        "@bob",
        "@alice",
        "!ctrl",
    ] {
        assert!(!joined.contains(forbidden), "{forbidden}: {joined}");
    }
}

/// P7-N18: the stop is seen between the parts of one message, not only between messages.
#[test]
fn turning_the_gateway_off_stops_a_long_answer_between_its_parts() {
    use super::core::agent::AgentNotification;
    use super::core::test_support::{pair_alice, BlockedOp};
    use parking_lot::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    let mut h = Harness::configured();
    let _ = pair_alice(&mut h, 1_000);
    let (chat_id, room) = new_chat(&mut h, 1_001);
    let text = vec!["a line of a long answer"; 3_000].join("\n");
    h.engine
        .on_agent_notification(&chat_id, AgentNotification::Text { text }, 1_002);
    h.engine.on_agent_notification(
        &chat_id,
        AgentNotification::TurnFinished {
            reason: crate::agent::events::TurnFinishReason::Completed,
            is_error: false,
            errors: vec![],
            result: None,
            turn_id: None,
        },
        1_003,
    );
    h.engine.tick(2_000);
    let transport = h.transport.clone();
    let gate = transport.block_op(BlockedOp::SendMessage);
    let engine = Arc::new(Mutex::new(h.engine));
    let stopped = Arc::new(AtomicBool::new(false));
    let worker = {
        let stopped = Arc::clone(&stopped);
        std::thread::spawn(move || {
            super::pump_engine(
                &engine,
                &Mutex::new(()),
                &|| stopped.load(Ordering::SeqCst),
                2_000,
            );
        })
    };
    gate.wait_entered();
    stopped.store(true, Ordering::SeqCst);
    gate.release();
    worker.join().unwrap();
    let parts: Vec<String> = transport
        .sent()
        .into_iter()
        .filter(|(r, _)| *r == room)
        .map(|(_, body)| body)
        .collect();
    assert_eq!(parts.len(), 1, "a part was sent after the stop");
    assert!(parts[0].starts_with("(1/"), "the answer has several parts");
}

/// M5/M8: a stopped runtime executes no further queued action, and a second login while one is
/// in progress fails with a bounded answer instead of waiting forever.
#[test]
fn a_stopped_runtime_drains_no_more_actions_and_a_second_login_is_bounded() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport};
    use super::core::transport::{InviteEvent, TransportEvent};
    use super::{pump_engine, GatewayRuntime, RuntimeInner};
    use crate::control::protocol::{ControlArgs, LoginArgs, SecretWire};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig::default(),
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        Arc::new(|_, _| {}),
    )
    .unwrap();
    engine.handle_transport_event(
        TransportEvent::Invite(InviteEvent {
            room_id: "!gone".into(),
            sender: "@u:m.example".into(),
            encrypted: false,
            is_direct: false,
        }),
        1,
    );
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue: Arc::new(Mutex::new(VecDeque::new())),
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(super::now_ms),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    rt.cancelled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    pump_engine(&engine, &rt.pump_lock, &|| rt.stopped(), 1);
    assert!(
        transport.declined().is_empty(),
        "a stopped runtime ran a queued action"
    );
    rt.cancelled
        .store(false, std::sync::atomic::Ordering::SeqCst);
    pump_engine(&engine, &rt.pump_lock, &|| rt.stopped(), 1);
    assert_eq!(transport.declined(), vec!["!gone".to_string()]);

    // a concurrent login while one is in progress fails fast
    let _held = rt.login_lock.lock();
    let res = super::handle_control_with(
        &host,
        Some(Arc::clone(&rt)),
        "gateway.login",
        &ControlArgs::Login(LoginArgs {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: Some(SecretWire::new("pw")),
            access_token: None,
        }),
    )
    .unwrap()
    .unwrap_err();
    assert!(res.message.contains("in progress"), "{}", res.message);
}

/// M3: a notification queued while the worker is stopped restarts a worker and is handled; an
/// unopened chat's content notifications are dropped by the guard while the internal ownership
/// answer still applies.
#[test]
fn a_notification_restarts_a_stopped_gateway_worker_and_is_handled() {
    use super::core::agent::AgentNotification;
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicBool;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    // the room is somebody's: nothing is sent to one that is not
    let gateway_dir = data.path().join("gateway");
    super::core::store::ensure_gateway_dir(&gateway_dir).unwrap();
    let mut state = super::core::store::GatewayState::default();
    state.bind_control("@alice:m.example", "!room");
    state.save(&gateway_dir).unwrap();
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            allowlist: vec!["@alice:m.example".into()],
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        Arc::clone(&agent) as Arc<dyn super::core::agent::AgentPort>,
        None,
        on_write,
        Arc::new(|_, _| {}),
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        spawner: Spawner::detached(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue: Arc::clone(&queue),
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(super::now_ms),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    rt.ensure_worker();
    assert!(rt.inner.lock().worker_running, "the worker started");
    transport.set_logged_in(false);
    let deadline = Instant::now() + Duration::from_secs(5);
    while rt.inner.lock().worker_running {
        assert!(Instant::now() < deadline, "the worker never stopped");
        std::thread::sleep(Duration::from_millis(10));
    }
    // the internal ownership answer raised after the worker stopped: the notification restarts
    // it and its delivery runs, now that a session can carry it
    transport.set_logged_in(true);
    rt.on_notification(
        "chat-1".into(),
        AgentNotification::OwnershipAnswered {
            room_id: "!room".into(),
            owner_device_id: "desk-9".into(),
            result: super::core::agent::OwnershipRequestResult::Offline,
        },
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if transport
            .sent()
            .iter()
            .any(|(room, body)| room == "!room" && body.contains("offline"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the late notification was not handled"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    rt.shutdown();
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

/// S17: a host without the agent schema reads a one-line `agent.disallowed-tools` as a string;
/// the gateway's settings adapter still exposes it as a one-entry list.
#[test]
fn a_single_line_agent_tool_setting_on_a_host_parses_as_a_list_entry() {
    use crate::config::ConfigValue;
    let settings = super::host_agent::agent_settings_from(|key| match key {
        "agent.disallowed-tools" => Some(ConfigValue::String("Bash(rm *)".into())),
        "agent.allowed-tools" => Some(ConfigValue::String("Bash(writer search *)".into())),
        _ => None,
    });
    assert_eq!(settings.disallowed_tools, vec!["Bash(rm *)".to_string()]);
    assert_eq!(
        settings.allowed_tools,
        vec!["Bash(writer search *)".to_string()]
    );
}

#[test]
fn replacing_a_live_pairing_code_retries_a_failed_leave_of_the_old_room() {
    use super::core::config::GatewayConfig;
    use super::core::engine::Engine;
    use super::core::test_support::{FakeAgent, FakeTransport};
    use super::core::transport::LoginRequest;
    use super::{GatewayRuntime, RuntimeInner};
    use crate::control::protocol::ControlArgs;
    use crate::features::host::Host;
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let host = bare_host(data.path(), &root);
    let transport = Arc::new(FakeTransport::new());
    let agent = Arc::new(FakeAgent::new());
    let queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>> =
        Arc::new(Mutex::new(VecDeque::new()));
    let q2 = Arc::clone(&queue);
    let notify = Arc::new(move |chat: String, n: AgentNotification| {
        q2.lock().push_back((chat, n));
    });
    let on_write: Arc<dyn Fn(&std::path::Path) + Send + Sync> = Arc::new(|_| {});
    let mut engine = Engine::new(
        GatewayConfig {
            homeserver: "https://m.example".into(),
            bot_user: "@bot:m.example".into(),
            ..Default::default()
        },
        data.path(),
        root.clone(),
        crate::serve::SERVE_LABEL.to_string(),
        "host-device-1".into(),
        transport.clone(),
        agent,
        None,
        on_write,
        notify,
    )
    .unwrap();
    engine
        .login(
            LoginRequest {
                homeserver: "https://m.example".into(),
                user: "@bot:m.example".into(),
                password: Some("pw".into()),
                access_token: None,
            },
            1,
        )
        .unwrap();
    let engine = Arc::new(Mutex::new(engine));
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock2 = Arc::clone(&clock);
    let rt = Arc::new(GatewayRuntime {
        host: host.clone_host(),
        // refusing spawner: this test drives sync passes by hand, no worker thread races it
        spawner: Spawner::refusing(),
        pump_lock: Mutex::new(()),
        cancelled: AtomicBool::new(false),
        login_lock: Mutex::new(()),
        queue,
        reconcile_pending: AtomicBool::new(false),
        clock: Arc::new(move || clock2.load(Ordering::SeqCst)),
        worker_starts: std::sync::atomic::AtomicU64::new(0),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
            worker_generation: 0,
            stopped: false,
            init_error: None,
        }),
    });
    let code_call = || {
        super::handle_control_with(
            &host,
            Some(Arc::clone(&rt)),
            "gateway.pairing.code",
            &ControlArgs::Json(serde_json::json!({})),
        )
        .unwrap()
        .unwrap()
    };
    let first = code_call();
    transport.queue_event(super::core::test_support::Harness::invite_direct(
        "!pair-old",
        ALICE,
        true,
        true,
    ));
    rt.sync_pass(&engine, 1_001);
    assert_eq!(engine.lock().pairing_live_room(), Some("!pair-old"));
    // replacing the code: the old room's leave fails once
    transport.fail_next_leaves(1);
    clock.store(2_000, Ordering::SeqCst);
    let second = code_call();
    assert_ne!(second["code"], first["code"], "the new code was issued");
    assert!(transport.left().is_empty(), "the first leave failed");
    assert_eq!(
        super::core::test_support::pairing_rooms(engine.lock().state()),
        ["!pair-old"],
        "the old room stays persisted until its leave succeeds"
    );
    // the next tick retries the persisted leave and it succeeds
    clock.store(2_400, Ordering::SeqCst);
    rt.sync_pass(&engine, 2_400);
    assert!(
        transport.left().contains(&"!pair-old".to_string()),
        "the old pairing room was left on the retry: {:?}",
        transport.left()
    );
    assert!(engine.lock().state().pairing_rooms.is_empty());
    assert_eq!(engine.lock().pairing_live_room(), None);
    rt.shutdown();
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}

#[test]
fn stopping_the_scope_interrupts_a_blocked_ownership_ask() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    struct WaitingHost {
        entered: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
    }

    impl crate::features::host::Host for WaitingHost {
        fn app_data_dir(&self) -> Option<std::path::PathBuf> {
            None
        }
        fn app_version(&self) -> String {
            "test".into()
        }
        fn setting(&self, _: &str, _: &str) -> Option<crate::config::ConfigValue> {
            None
        }
        fn global_setting(&self, _: &str) -> Option<crate::config::ConfigValue> {
            None
        }
        fn workspace_root(&self, _: &str) -> Option<std::path::PathBuf> {
            None
        }
        fn open_windows(&self) -> Vec<(String, std::path::PathBuf)> {
            Vec::new()
        }
        fn emit_to(&self, _: &str, _: &str, _: serde_json::Value) {}
        fn emit(&self, _: &str, _: serde_json::Value) {}
        fn features(&self) -> Option<Arc<crate::features::runtime::Features>> {
            None
        }
        fn clone_host(&self) -> Arc<dyn crate::features::host::Host> {
            Arc::new(self.clone())
        }
        fn ask_device(
            &self,
            _device_id: &str,
            _cmd: &str,
            _args: serde_json::Value,
            _timeout: Duration,
            cancel: &crate::features::scope::CancelToken,
        ) -> Result<serde_json::Value, String> {
            self.entered.store(true, Ordering::SeqCst);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !cancel.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(cancel.is_cancelled(), "the scope token reached the ask");
            self.cancelled.store(true, Ordering::SeqCst);
            Err("offline".into())
        }
    }

    let entered = Arc::new(AtomicBool::new(false));
    let cancelled = Arc::new(AtomicBool::new(false));
    let host = Arc::new(WaitingHost {
        entered: Arc::clone(&entered),
        cancelled: Arc::clone(&cancelled),
    });
    let scope = crate::features::scope::FeatureScope::new("gateway", None);
    let agent = Arc::new(super::host_agent::HostAgent::new(
        host,
        scope.spawner(),
        crate::features::points::Points::default(),
    ));
    let spawned_agent = Arc::clone(&agent);
    scope
        .spawner()
        .spawn("gateway-takeover", move |token| {
            let _ = super::core::agent::AgentPort::request_ownership(
                spawned_agent.as_ref(),
                "chat-1",
                "host-device-1",
                "desk-9",
                &token,
            );
        })
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !entered.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(entered.load(Ordering::SeqCst), "the ask reached the host");
    let start = Instant::now();
    let left = scope.shutdown(crate::features::scope::JOIN_WAIT);
    assert!(
        start.elapsed() < crate::features::scope::JOIN_WAIT,
        "shutdown waited {:?}",
        start.elapsed()
    );
    assert!(
        left.is_empty(),
        "live resources left: {}",
        crate::features::scope::describe(&left)
    );
    assert!(cancelled.load(Ordering::SeqCst));
}

/// Finding 3: a logged-out host with a persisted pairing room keeps it armed but starts no
/// worker at open_workspace (no 5 Hz loop while logged out).
#[test]
fn a_logged_out_persisted_pairing_room_does_not_start_a_gateway_worker() {
    use super::core::test_support::bare_host_with;
    use crate::config::ConfigValue;
    use std::sync::atomic::Ordering;

    let _g = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    std::fs::create_dir_all(data.path().join("gateway")).unwrap();
    std::fs::write(
        data.path().join("gateway/state.json"),
        serde_json::json!({
            "chats": {},
            "users": {},
            "rooms": {},
            "pairing_room": "!orphan"
        })
        .to_string(),
    )
    .unwrap();
    let host = bare_host_with(
        data.path(),
        &root,
        &[
            ("features.gateway.enabled", ConfigValue::Bool(true)),
            (
                "gateway.homeserver",
                ConfigValue::String("https://m.example".into()),
            ),
            (
                "gateway.bot-user",
                ConfigValue::String("@bot:m.example".into()),
            ),
        ],
    );
    let rt = super::runtime(&host).expect("the gateway runtime started");
    assert!(
        rt.inner.lock().engine.is_some(),
        "the gateway engine was built for the open workspace"
    );
    assert_eq!(
        rt.worker_starts.load(Ordering::SeqCst),
        0,
        "logged out with a persisted pairing room must not start the worker"
    );
    assert!(!rt.inner.lock().worker_running);
    rt.shutdown();
    let until = std::time::Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(
        &host,
        crate::serve::SERVE_LABEL,
        &root,
        crate::close::Limit::until(until),
    );
    crate::features::lifecycle::exit_until(&host, until);
}
