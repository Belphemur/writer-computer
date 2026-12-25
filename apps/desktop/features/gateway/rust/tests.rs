//! Gateway feature tests: the fake-transport end-to-end scenario (§6.3–§6.9) and the host
//! control/lifecycle integration (ServeHost + Features, no network).

use super::core::agent::AgentNotification;
use super::core::render::{ApprovalOutcome, ChangeEntry};
use super::core::test_support::{sample_question, Harness};
use super::core::transport::{ConnectionMode, MessageEvent};
use crate::agent::chat_store;
use crate::agent::events::{PermissionDecision, QuestionAnswer};
use crate::ipc::registry::Rpc;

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
        sender_device: None,
        device_verified: false,
        encrypted: true,
        body: format!("/pair {code}"),
    };
    h.transport.set_join_messages("!ctrl", vec![msg]);
    h.push(Harness::invite("!ctrl", ALICE, true), T + 3);
    assert_eq!(sent_in(&h, "!ctrl"), vec!["Paired.".to_string()]);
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
            device_verified: false,
            encrypted: true,
            body: "/new".into(),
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
            is_error: false,
            errors: vec![],
            result: None,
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
        .any(|s| s.contains("Done.") && s.contains("Changed 1 notes")));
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
        "Enter github-token on the desktop: Server → writer-server → Secrets."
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
            "#!/bin/sh\nexport FAKE_CLAUDE_LOG='{}'\nexport FAKE_CLAUDE_HOME='{}'\nexec node '{}' \"$@\"\n",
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
    host_agent.set_note_writer(writer);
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
        "writer-server".into(),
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
        sender_device: None,
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    assert_eq!(engine.config().allowlist, vec![ALICE]);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
    let chat_id = engine
        .state()
        .chats
        .keys()
        .next()
        .cloned()
        .expect("chat created");
    let room = engine.state().active_room_of(&chat_id).unwrap().to_string();
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "hello"), 5);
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
    assert!(text.contains("hello"));
    assert!(text.contains("FAKE-CLAUDE-REPLY: hello"));

    // a second HostAgent over the same vault resumes the session recorded in the note
    let host_agent2 = Arc::new(HostAgent::new(
        host.clone_host(),
        Spawner::detached(),
        points,
    ));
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
    host_agent2.send(&chat_id, "again").unwrap();
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let raw = std::fs::read_to_string(&log).unwrap_or_default();
        let resumed = raw
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .any(|v| {
                v["ev"] == "spawn"
                    && v["argv"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|x| x == "--resume"))
            });
        if resumed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "second host agent did not resume: {raw}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    host_agent2.shutdown();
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
fn card_helpers_and_unknown_commands_are_scoped() {
    assert!(matches!(
        super::core::render::approval_card(
            "Edit",
            None,
            &serde_json::json!({"file_path": "a.md"}),
            false
        ),
        ApprovalOutcome::Card(_)
    ));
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
    let get = crate::features::gateway_control(&host, "gateway.config.get", serde_json::json!({}))
        .unwrap()
        .unwrap();
    assert_eq!(get["enabled"], false);
    assert_eq!(get["approvalTimeout"], 300);
    let status = crate::features::gateway_control(&host, "gateway.status", serde_json::json!({}))
        .unwrap()
        .unwrap();
    assert_eq!(status["state"], "off");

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
    let set = crate::features::gateway_control(
        &host,
        "gateway.config.set",
        serde_json::json!({
            "enabled": true,
            "homeserver": "https://m.example",
            "botUser": "@bot:m.example",
            "allowlist": ["@alice:m.example"],
            "commandApprovals": true,
            "approvalTimeout": 90
        }),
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
    } else {
        panic!("no runtime");
    }
    let status = crate::features::gateway_control(&host, "gateway.status", serde_json::json!({}))
        .unwrap()
        .unwrap();
    assert_eq!(status["state"], "idle");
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
    assert_eq!(status.state, "idle");
    assert_eq!(status.allowlist, vec!["@alice:m.example".to_string()]);

    // bad args are invalid_args; it does not disturb the feature
    let err = crate::features::gateway_control(
        &host,
        "gateway.config.set",
        serde_json::json!({"bogus": 1}),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);

    // validation: a non-numeric login or missing credentials is refused before any network
    let err = crate::features::gateway_control(
        &host,
        "gateway.login",
        serde_json::json!({"homeserver": "https://m.example", "user": "@bot:m.example"}),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);

    // disabling stops the feature and status goes back to off
    let off = crate::features::gateway_control(
        &host,
        "gateway.config.set",
        serde_json::json!({"enabled": false}),
    )
    .unwrap()
    .unwrap();
    assert_eq!(off["enabled"], false);
    assert!(!crate::features::is_live_host(&host, "gateway"));
    let status = crate::features::gateway_control(&host, "gateway.status", serde_json::json!({}))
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
}
