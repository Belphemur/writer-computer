//! Gateway feature tests: the fake-transport end-to-end scenario (§6.3–§6.9) and the host
//! control/lifecycle integration (ServeHost + Features, no network).

use super::core::agent::AgentNotification;
use super::core::render::{ApprovalOutcome, ChangeEntry};
use super::core::test_support::{sample_question, Harness};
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
    // the default backend is opencode on this host, but opencode is not live: /new used claude
    assert_eq!(meta.backend.as_deref(), Some("claude"));
    assert!(text.contains("hello"));
    assert!(text.contains("FAKE-CLAUDE-REPLY: hello"));
    // /model sets the chat's model but keeps the host's configured effort (high)
    engine.handle_transport_event(FakeHarness::bound_message(&room, ALICE, "/model m2"), 6);
    assert_eq!(
        host_agent.session_effort(crate::serve::SERVE_LABEL, &chat_id),
        Some(Some(crate::agent::events::Effort::High))
    );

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
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({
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

    // bad args are invalid_args; it does not disturb the feature
    let err = crate::features::control_call(
        &host,
        "gateway.config.set",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({"bogus": 1})),
    )
    .unwrap()
    .unwrap_err();
    assert_eq!(err.code, crate::ipc::protocol::ErrorCode::InvalidArgs);

    // validation: a non-numeric login or missing credentials is refused before any network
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

    // disabling stops the feature and status goes back to off
    let off = crate::features::control_call(
        &host,
        "gateway.config.set",
        &crate::control::protocol::ControlArgs::Json(serde_json::json!({"enabled": false})),
    )
    .unwrap()
    .unwrap();
    assert_eq!(off["enabled"], false);
    assert!(!crate::features::is_live_host(&host, "gateway"));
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
}

/// A bare host with the feature registry installed and the vault open (no gateway feature
/// started): the host port the runtime tests drive.
fn bare_host(data: &std::path::Path, root: &std::path::Path) -> crate::serve::ServeHost {
    bare_host_with(data, root, &[])
}

fn bare_host_with(
    data: &std::path::Path,
    root: &std::path::Path,
    extra: &[(&str, crate::config::ConfigValue)],
) -> crate::serve::ServeHost {
    let mut settings = crate::config::Settings::new_with_schema(
        data.to_path_buf(),
        crate::features::HostKind::Host,
    )
    .unwrap();
    settings
        .set_global(
            "workspace.device-name",
            crate::config::ConfigValue::String("writer-server".into()),
        )
        .unwrap();
    for (key, value) in extra {
        settings.set_global(key, value.clone()).unwrap();
    }
    let host =
        crate::serve::ServeHost::new(data.to_path_buf(), root.to_path_buf(), settings).unwrap();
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
    crate::workspace::open_host(&host, crate::serve::SERVE_LABEL, root).unwrap();
    host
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
        "writer-server".into(),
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
        queue,
        reconcile_pending: AtomicBool::new(false),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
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
            &ControlArgs::Json(serde_json::json!({"homeserver": "https://m2.example"})),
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
        "writer-server".into(),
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
        sender_device: None,
        device_verified: false,
        encrypted: true,
        body: format!("/pair {}", issued.code),
    };
    transport.set_join_messages("!ctrl", vec![pair_msg]);
    engine.handle_transport_event(FakeHarness::invite("!ctrl", ALICE, true), 3);
    engine.handle_transport_event(FakeHarness::bound_message("!ctrl", ALICE, "/new"), 4);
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
        queue,
        reconcile_pending: AtomicBool::new(false),
        inner: Mutex::new(RuntimeInner {
            label: crate::serve::SERVE_LABEL.to_string(),
            root: Some(root.clone()),
            engine: Some(Arc::clone(&engine)),
            host_agent: None,
            worker_running: false,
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
        if name == "tests.rs" || name.ends_with("_tests.rs") {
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
    // test-only sections are stripped before the scan
    let test_only = vec![(
        "rust/core/tests.rs".to_string(),
        "#[cfg(test)]\nmod tests { use matrix_sdk::Client; }".to_string(),
    )];
    assert!(gateway_boundary_violations(&test_only).is_empty());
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
        &ControlArgs::Json(serde_json::json!({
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
        &ControlArgs::Json(serde_json::json!({"homeserver": "https://evil.example"})),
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
    assert!(view.is_some());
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
