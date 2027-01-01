//! Identity, TLS pinning and `src/control/` boundary tests (protocol and pairing tests live
//! beside their modules).

const OPENCODE_MIN: &str = crate::features::opencode::opencode_api::MIN_VERSION;

use super::*;
use crate::control::protocol::{ControlError, ControlFrame, Ping, Pong};
use crate::control::tls;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn identity_is_created_once_private_and_byte_stable() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let first = identity::load_or_create(dir.path()).unwrap();
    assert!(identity::is_host_id(&first.host_id), "{}", first.host_id);
    assert_eq!(first.host_id.len(), 32);
    assert!(first
        .host_id
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert_eq!(first.name, crate::device::name());
    assert!(!first.name.is_empty());
    assert_eq!(first.pin, tls::cert_pin(&first.cert_der));
    assert_eq!(first.pin.len(), 64);
    assert!(first
        .pin
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
    assert!(!first.cert_pem.is_empty() && !first.key_pem.is_empty());

    let control = dir.path().join("control");
    let tls_dir = control.join("tls");
    assert_eq!(mode(&control), 0o700);
    assert_eq!(mode(&tls_dir), 0o700);
    assert_eq!(mode(&identity::identity_path(dir.path())), 0o600);
    assert_eq!(mode(&identity::key_path(dir.path())), 0o600);
    assert_eq!(mode(&identity::cert_path(dir.path())), 0o644);

    // identity.json holds exactly hostId and name, no device id
    let doc: serde_json::Value =
        serde_json::from_slice(&std::fs::read(identity::identity_path(dir.path())).unwrap())
            .unwrap();
    let obj = doc.as_object().unwrap();
    assert_eq!(obj.len(), 2, "{doc}");
    assert_eq!(obj["hostId"].as_str(), Some(first.host_id.as_str()));
    assert_eq!(obj["name"].as_str(), Some(first.name.as_str()));
    assert!(!doc
        .to_string()
        .contains(&crate::device::id(dir.path()).unwrap()));

    // second call loads the same pair, byte for byte (no rotation)
    let cert_before = std::fs::read(identity::cert_path(dir.path())).unwrap();
    let key_before = std::fs::read(identity::key_path(dir.path())).unwrap();
    let doc_before = std::fs::read(identity::identity_path(dir.path())).unwrap();
    let second = identity::load_or_create(dir.path()).unwrap();
    assert_eq!(second, first);
    assert_eq!(
        std::fs::read(identity::cert_path(dir.path())).unwrap(),
        cert_before
    );
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        key_before
    );
    assert_eq!(
        std::fs::read(identity::identity_path(dir.path())).unwrap(),
        doc_before
    );
    assert_eq!(identity::load(dir.path()).unwrap(), first);
}

#[test]
fn concurrent_first_start_produces_one_complete_identity() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let root = root.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            identity::load_or_create(&root)
        }));
    }
    let results: Vec<Result<identity::ControlIdentity, String>> =
        handles.into_iter().map(|h| h.join().unwrap()).collect();
    let first = results[0].as_ref().unwrap();
    for result in &results {
        let id = result.as_ref().unwrap();
        assert_eq!(id.host_id, first.host_id);
        assert_eq!(id.name, first.name);
        assert_eq!(id.pin, first.pin);
        assert_eq!(id.cert_der, first.cert_der);
        assert_eq!(id.key_der, first.key_der);
    }
    let loaded = identity::load(dir.path()).unwrap();
    assert_eq!(&loaded, first);
    tls::server_config(&loaded.cert_der, &loaded.key_der).unwrap();
    let lock = dir.path().join("control").join(".identity.lock");
    assert!(
        lock.is_file(),
        "the creation lock file stays in place as a plain inode"
    );
    assert_eq!(mode(&lock), 0o600);
}

#[test]
fn a_complete_identity_loads_lock_free_and_a_pre_existing_lock_file_does_not_block() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let first = identity::load_or_create(dir.path()).unwrap();
    let lock = dir.path().join("control").join(".identity.lock");
    assert!(lock.is_file());
    // Remove the lock file to prove the complete fast path never creates one.
    std::fs::remove_file(&lock).unwrap();
    let second = identity::load_or_create(dir.path()).unwrap();
    assert_eq!(second, first);
    assert!(
        !lock.exists(),
        "a complete identity loads without creating the lock file"
    );

    // A lock file left by a crashed creator (old mtime) neither blocks nor wedges: the kernel
    // released its lock, and four contenders still produce one complete identity.
    let fresh = tempfile::tempdir().unwrap();
    let control = fresh.path().join("control");
    std::fs::create_dir_all(&control).unwrap();
    let stale_lock = control.join(".identity.lock");
    std::fs::write(&stale_lock, b"").unwrap();
    let stale = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
    std::fs::File::options()
        .write(true)
        .open(&stale_lock)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(stale))
        .unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();
    for _ in 0..4 {
        let root = fresh.path().to_path_buf();
        let barrier = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            identity::load_or_create(&root)
        }));
    }
    let results: Vec<Result<identity::ControlIdentity, String>> =
        handles.into_iter().map(|h| h.join().unwrap()).collect();
    let winner = results[0].as_ref().unwrap();
    for result in &results {
        let id = result.as_ref().unwrap();
        assert_eq!(id.host_id, winner.host_id);
        assert_eq!(id.pin, winner.pin);
        assert_eq!(id.cert_der, winner.cert_der);
        assert_eq!(id.key_der, winner.key_der);
    }
    assert!(identity::is_host_id(&winner.host_id));
    tls::server_config(&winner.cert_der, &winner.key_der).unwrap();
    assert_eq!(identity::load(fresh.path()).unwrap(), *winner);
    assert_eq!(mode(&stale_lock), 0o600);
}

#[test]
fn a_held_identity_lock_waits_and_times_out_within_the_bound() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("control");
    std::fs::create_dir_all(&control).unwrap();
    let lock_path = control.join(".identity.lock");
    let holder = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    holder.try_lock().unwrap();
    let root = dir.path().to_path_buf();
    let started = std::time::Instant::now();
    let result = std::thread::spawn(move || {
        identity::load_or_create_with_limits(
            &root,
            &crate::host_secret::HostSecret::new(crate::host_secret::TLS_KEY, &root, None),
            std::time::Duration::from_millis(150),
            std::time::Duration::from_millis(10),
        )
    })
    .join()
    .unwrap();
    let elapsed = started.elapsed();
    let error = result.unwrap_err();
    assert!(error.contains("in time"), "{error}");
    assert!(
        elapsed >= std::time::Duration::from_millis(100)
            && elapsed < std::time::Duration::from_secs(2),
        "the wait bound fired at {elapsed:?}"
    );
    assert!(
        !identity::identity_path(dir.path()).exists(),
        "a waiter never generates while another process holds the lock"
    );
    drop(holder);
    let created = identity::load_or_create(dir.path()).unwrap();
    assert_eq!(identity::load(dir.path()).unwrap(), created);
}

#[cfg(unix)]
#[test]
fn a_symlinked_identity_lock_is_refused_without_touching_the_target() {
    let _g = crate::device::lock_globals();
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("control");
    std::fs::create_dir_all(&control).unwrap();
    let outside = dir.path().join("outside.lock");
    std::fs::write(&outside, b"keep").unwrap();
    symlink(&outside, control.join(".identity.lock")).unwrap();
    let err = identity::load_or_create(dir.path()).unwrap_err();
    assert!(err.contains("not a plain file"), "{err}");
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    assert!(!identity::identity_path(dir.path()).exists());
}

/// What a follower is told of cards, over the wire and back: a question that is open, and how one
/// was answered elsewhere.
#[test]
fn the_card_events_of_a_snapshot_cross_the_wire() {
    use crate::agent::cards::{CardEnd, CardPlace};
    use crate::agent::events::{AgentEvent, Question, QuestionOption};
    let option = |label: &str| QuestionOption {
        label: label.into(),
        description: String::new(),
        preview: None,
    };
    let events = vec![
        AgentEvent::QuestionRequest {
            request_id: "q".into(),
            tool_call_id: None,
            questions: vec![Question {
                question: "Which?".into(),
                header: "Pick".into(),
                multi_select: false,
                options: vec![option("A"), option("B")],
            }],
            by: None,
        },
        AgentEvent::CardAnswered {
            card_id: "q".into(),
            end: CardEnd::Answered { text: "B".into() },
            place: CardPlace::Device {
                name: "Desk".into(),
            },
        },
        AgentEvent::CardAnswered {
            card_id: "p".into(),
            end: CardEnd::AlwaysAllowed,
            place: CardPlace::Room,
        },
    ];
    let reply = std::collections::BTreeMap::from([("openCards".to_string(), events)]);
    let wire = crate::ipc::protocol::to_wire(&reply).unwrap();
    let back: std::collections::BTreeMap<String, Vec<AgentEvent>> =
        crate::ipc::protocol::from_wire(wire).unwrap();
    assert_eq!(back, reply);
}

/// The card frames of the shared vectors are read by the types each side reads them with.
#[test]
fn the_card_vectors_are_read_as_cards() {
    use crate::agent::cards::{CardChoice, CardEnd, CardReply};
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../../shared/control-vectors.json")).unwrap();
    let find = |name: &str| -> ControlFrame {
        let frames = doc["frames"].as_array().unwrap();
        let case = frames.iter().find(|case| case["name"] == name).unwrap();
        serde_json::from_value(case["frame"].clone()).unwrap()
    };
    let answer = |name: &str| -> CardReply {
        let ControlFrame::Call(call) = find(name) else {
            panic!("{name}: not a call");
        };
        let args: protocol::ChatCardAnswerArgs =
            crate::ipc::protocol::from_wire(call.args).unwrap();
        assert_eq!((&*args.chat_id, &*args.card_id), ("chat-1", "card-1"));
        args.reply
    };
    assert_eq!(
        answer("card answer call: a choice"),
        CardReply::Chose(CardChoice::ForChat)
    );
    assert_eq!(
        answer("card answer call: an option"),
        CardReply::Chose(CardChoice::Option(2))
    );
    assert_eq!(
        answer("card answer call: a question"),
        CardReply::Picked(vec![vec![0, 2], vec![1]])
    );
    let ok = |name: &str| -> rmpv::Value {
        let ControlFrame::Reply(reply) = find(name) else {
            panic!("{name}: not a reply");
        };
        reply.outcome.unwrap()
    };
    let view: protocol::ChatCardReply =
        crate::ipc::protocol::from_wire(ok("card view reply")).unwrap();
    let view = view.view.unwrap();
    assert_eq!(view.offers[1].choice, CardChoice::Option(2));
    assert_eq!(view.wants, ["API_TOKEN"]);
    let end: protocol::ChatCardAnswerReply =
        crate::ipc::protocol::from_wire(ok("card answer reply")).unwrap();
    assert_eq!(
        end.end,
        CardEnd::Answered {
            text: "First".into()
        }
    );
}

/// The frames of a desktop's message and its files are read by the types of both sides.
#[test]
fn the_send_vectors_are_read_as_messages() {
    use crate::ipc::protocol::from_wire;
    use protocol::{
        ChatFileGetArgs, ChatFileGetReply, ChatFilePutArgs, ChatFilePutReply, ChatSendArgs,
        ChatSendReply,
    };
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../../shared/control-vectors.json")).unwrap();
    let wire = |name: &str| -> rmpv::Value {
        let frames = doc["frames"].as_array().unwrap();
        let case = frames.iter().find(|case| case["name"] == name).unwrap();
        match serde_json::from_value(case["frame"].clone()).unwrap() {
            ControlFrame::Call(call) => call.args,
            ControlFrame::Reply(reply) => reply.outcome.unwrap(),
            ControlFrame::Subscribed(subscribed) => subscribed.snapshot,
            _ => panic!("{name}: neither a call nor a reply"),
        }
    };
    let takes = |name: &str| {
        let snapshot: protocol::FollowSnapshot = from_wire(wire(name)).unwrap();
        snapshot.takes.unwrap()
    };
    let reads = takes("follow snapshot: what the chat takes");
    assert_eq!(reads.no_images.as_deref(), Some("words cannot read images"));
    assert_eq!((reads.no_pdfs, reads.no_messages), (None, None));
    let now = takes("follow snapshot: nothing can be sent now");
    assert_eq!(now, protocol::ChatTakes::not_known_now());
    let put: ChatFilePutArgs = from_wire(wire("file put call: a piece")).unwrap();
    assert_eq!((put.size, put.offset), (8, 4));
    assert_eq!(put.bytes, b"\r\n\x1a\n");
    let put = |name: &str| -> ChatFilePutReply { from_wire(wire(name)).unwrap() };
    assert_eq!(put("file put reply: more"), ChatFilePutReply::More);
    assert_eq!(
        put("file put reply: whole"),
        ChatFilePutReply::Whole {
            file_id: "up-1".into()
        }
    );
    assert!(matches!(
        put("file put reply: refused"),
        ChatFilePutReply::Refused { .. }
    ));
    let sent: ChatSendArgs = from_wire(wire("chat send call")).unwrap();
    assert_eq!(sent.files, ["up-1"]);
    assert_eq!(sent.context.len(), 1);
    assert!(sent.prompt.is_some());
    let sent_id = sent.message_id;
    let sent = |name: &str| -> ChatSendReply { from_wire(wire(name)).unwrap() };
    assert_eq!(sent("chat send reply: taken"), ChatSendReply::Taken);
    assert!(matches!(
        sent("chat send reply: refused"),
        ChatSendReply::Refused { .. }
    ));
    let back: protocol::ChatFileDropArgs = from_wire(wire("file drop call")).unwrap();
    assert_eq!(back.message_id, sent_id);
    let get: ChatFileGetArgs = from_wire(wire("file get call")).unwrap();
    assert_eq!((&*get.path, get.offset), ("assets/a.png", 0));
    let got: ChatFileGetReply = from_wire(wire("file get reply")).unwrap();
    assert_eq!((got.size, &*got.bytes), (4, &b"\x89PNG"[..]));
}

#[test]
fn control_frame_vectors_pin_the_shared_contract() {
    let raw = include_str!("../../../shared/control-vectors.json");
    let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
    let frames = doc["frames"].as_array().unwrap();
    assert!(!frames.is_empty());
    let mut names = std::collections::BTreeSet::new();
    for case in frames {
        let name = case["name"].as_str().unwrap();
        assert!(names.insert(name.to_string()), "duplicate vector {name}");
        let frame: ControlFrame =
            serde_json::from_value(case["frame"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
        let bytes = rmp_serde::to_vec_named(&frame).unwrap();
        let back: ControlFrame = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(back, frame, "{name}");
        let value = rmpv::decode::read_value(&mut &bytes[..]).unwrap();
        let rmpv::Value::Map(entries) = &value else {
            panic!("{name}: frame is not a map");
        };
        assert_eq!(entries[0].0.as_str(), Some("frame"), "{name}");
        assert_eq!(entries[0].1.as_str(), Some(frame.tag()), "{name}");
        let framed = protocol::encode_frame(&frame).unwrap();
        assert_eq!(
            protocol::decode_frame_bytes(&framed, MAX_CONTROL_FRAME_BYTES).unwrap(),
            frame,
            "{name}"
        );
    }
    let find = |name: &str| -> ControlFrame {
        let case = frames
            .iter()
            .find(|case| case["name"].as_str() == Some(name))
            .unwrap();
        serde_json::from_value(case["frame"].clone()).unwrap()
    };
    // every frame kind is there (`tag` and `from_value` name the same ones), with real content
    let tags: std::collections::BTreeSet<&str> = frames
        .iter()
        .map(|case| case["frame"]["frame"].as_str().unwrap())
        .collect();
    assert_eq!(
        tags,
        [
            "ask",
            "call",
            "event",
            "hello",
            "pair_issued",
            "ping",
            "pong",
            "reply",
            "subscribe",
            "subscribed",
            "unsubscribe",
            "welcome"
        ]
        .into()
    );
    use crate::ipc::protocol::from_wire;
    match (find("ask"), find("subscribe")) {
        (ControlFrame::Ask(ask), ControlFrame::Subscribe(sub)) => {
            assert_eq!(ask.cmd, "ownership.request");
            from_wire::<super::protocol::OwnershipRequestArgs>(ask.args).unwrap();
            assert_eq!(sub.topic, "follow");
            from_wire::<super::protocol::FollowSubscribeArgs>(sub.args).unwrap();
        }
        _ => panic!("expected an Ask and a Subscribe"),
    }
    match (find("subscribed"), find("event")) {
        (ControlFrame::Subscribed(sub), ControlFrame::Event(event)) => {
            from_wire::<super::protocol::FollowSnapshot>(sub.snapshot).unwrap();
            from_wire::<crate::agent::events::AgentEvent>(event.event).unwrap();
        }
        _ => panic!("expected a Subscribed and an Event"),
    }
    let ControlFrame::Hello(persistent) = find("hello of the persistent connection") else {
        panic!("expected a Hello");
    };
    assert!(persistent.persistent);
    assert_eq!(persistent.replaced_ids, ["desk-1"]);
    // Call id 1 and Ask id 1 both in flight: `Reply { id, to }` routes each to its own waiter.
    match (
        find("reply discriminator collision: call id 1"),
        find("reply discriminator collision: ask id 1"),
    ) {
        (ControlFrame::Reply(call), ControlFrame::Reply(ask)) => {
            assert_eq!((call.id, call.to), (1, super::protocol::ReplyTo::Call));
            assert_eq!((ask.id, ask.to), (1, super::protocol::ReplyTo::Ask));
            assert_ne!(call.to, ask.to);
        }
        _ => panic!("expected two Reply frames"),
    }
    match (find("hello with token"), find("hello with pair_code")) {
        (ControlFrame::Hello(token), ControlFrame::Hello(code)) => {
            assert!(matches!(
                token.auth().unwrap(),
                super::protocol::HelloAuth::Token(_)
            ));
            assert!(matches!(
                code.auth().unwrap(),
                super::protocol::HelloAuth::PairCode(_)
            ));
        }
        _ => panic!("expected two Hello frames"),
    }
}

#[test]
fn identity_tls_and_pairing_debug_redact_secrets() {
    let sentinel = "sentinel-Zq93-secret";
    let identity = identity::ControlIdentity {
        host_id: "0123456789abcdef0123456789abcdef".into(),
        name: "Host".into(),
        cert_pem: "cert".into(),
        key_pem: sentinel.into(),
        cert_der: vec![1, 2],
        key_der: sentinel.as_bytes().to_vec(),
        pin: "pin".into(),
    };
    let debug = format!("{identity:?}");
    assert!(
        !debug.contains(sentinel),
        "identity Debug leaks the sentinel"
    );
    assert!(
        debug.contains("<redacted>"),
        "identity Debug redacts secrets"
    );
    assert!(
        debug.contains("0123456789abcdef0123456789abcdef"),
        "identity Debug keeps the host id"
    );
    let cert = tls::GeneratedCert {
        cert_pem: "cert".into(),
        key_pem: sentinel.into(),
        cert_der: vec![1, 2],
        key_der: sentinel.as_bytes().to_vec(),
    };
    let debug = format!("{cert:?}");
    assert!(!debug.contains(sentinel), "cert Debug leaks the sentinel");
    assert!(debug.contains("<redacted>"), "cert Debug redacts secrets");
    let pairing = pairing::IssuedPairing {
        code: sentinel.into(),
        expires_at: 1234,
    };
    let debug = format!("{pairing:?}");
    assert!(
        !debug.contains(sentinel),
        "pairing Debug leaks the sentinel"
    );
    assert!(
        debug.contains("<redacted>"),
        "pairing Debug redacts the code"
    );
    assert!(debug.contains("1234"), "pairing Debug keeps the expiry");
}

#[test]
fn corrupt_or_partial_identity_is_an_error_never_rotated() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let first = identity::load_or_create(dir.path()).unwrap();
    let key_before = std::fs::read(identity::key_path(dir.path())).unwrap();

    // corrupt certificate: load fails, load_or_create fails, key untouched
    let cert_path = identity::cert_path(dir.path());
    let good_cert = std::fs::read(&cert_path).unwrap();
    std::fs::write(&cert_path, b"not a certificate").unwrap();
    assert!(identity::load(dir.path()).is_err());
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        key_before
    );
    assert_eq!(std::fs::read(&cert_path).unwrap(), b"not a certificate");

    // corrupt key
    std::fs::write(&cert_path, &good_cert).unwrap();
    std::fs::write(identity::key_path(dir.path()), b"garbage").unwrap();
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(
        std::fs::read(identity::key_path(dir.path())).unwrap(),
        b"garbage"
    );

    // partial: missing key
    let dir2 = tempfile::tempdir().unwrap();
    identity::load_or_create(dir2.path()).unwrap();
    std::fs::remove_file(identity::key_path(dir2.path())).unwrap();
    let err = identity::load_or_create(dir2.path()).unwrap_err();
    assert!(err.contains("incomplete"), "{err}");
    assert!(
        !identity::key_path(dir2.path()).exists(),
        "a partial pair is not completed silently"
    );
    // missing identity document with a pair present is incomplete too
    let dir3 = tempfile::tempdir().unwrap();
    identity::load_or_create(dir3.path()).unwrap();
    std::fs::remove_file(identity::identity_path(dir3.path())).unwrap();
    assert!(identity::load_or_create(dir3.path()).is_err());

    // missing everything: load never creates
    let empty = tempfile::tempdir().unwrap();
    assert!(identity::load(empty.path()).is_err());
    assert!(!empty.path().join("control").exists());

    // host id validation
    assert!(identity::is_host_id(&first.host_id));
    assert!(!identity::is_host_id(&"A".repeat(32)));
    assert!(!identity::is_host_id("abc"));
}

/// On a server with an encrypted store the key is never a file, `pair` works without it, and a
/// store that lost it is an error, not a new identity.
#[test]
fn a_key_in_the_store_is_in_no_file_and_pairing_does_not_need_it() {
    use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(PluginSecrets::new(Box::new(MemoryBackend::default())));
    let made = identity::load_or_create_in(dir.path(), Some(Arc::clone(&store))).unwrap();
    assert!(!identity::key_path(dir.path()).exists());
    assert_eq!(
        store.host_entry(crate::host_secret::TLS_KEY.key).unwrap(),
        Some(made.key_pem.clone())
    );
    let again = identity::load_or_create_in(dir.path(), Some(store)).unwrap();
    assert_eq!(again, made);
    let public = identity::public_or_create(dir.path()).unwrap();
    assert_eq!(public, made.into());
    let empty = Arc::new(PluginSecrets::new(Box::new(MemoryBackend::default())));
    let err = identity::load_or_create_in(dir.path(), Some(empty)).unwrap_err();
    assert!(err.contains("incomplete"), "{err}");
    assert_eq!(identity::load_public(dir.path()).unwrap(), public);
}

#[cfg(unix)]
#[test]
fn symlinked_control_files_are_refused_without_touching_the_target() {
    let _g = crate::device::lock_globals();
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    identity::load_or_create(dir.path()).unwrap();
    let outside = dir.path().join("outside.pem");
    std::fs::write(&outside, b"keep").unwrap();
    std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o644)).unwrap();
    let cert = identity::cert_path(dir.path());
    std::fs::remove_file(&cert).unwrap();
    symlink(&outside, &cert).unwrap();
    assert!(identity::load(dir.path()).is_err());
    assert!(identity::load_or_create(dir.path()).is_err());
    assert_eq!(std::fs::read(&outside).unwrap(), b"keep");
    assert_eq!(mode(&outside), 0o644);
}

#[cfg(unix)]
#[test]
fn symlinked_control_or_tls_directories_are_refused_on_read() {
    use std::os::unix::fs::symlink;
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    identity::load_or_create(dir.path()).unwrap();
    let outside = tempfile::tempdir().unwrap();
    let real_control = dir.path().join("control");
    let moved_control = outside.path().join("control");
    std::fs::rename(&real_control, &moved_control).unwrap();
    symlink(&moved_control, &real_control).unwrap();
    let err = identity::load(dir.path()).unwrap_err();
    assert!(err.contains("not a plain directory"), "{err}");
    assert!(!err.contains(&dir.path().to_string_lossy().to_string()));
    assert!(identity::load_or_create(dir.path()).is_err());
    assert!(moved_control.join("identity.json").exists());

    std::fs::remove_file(&real_control).unwrap();
    std::fs::rename(&moved_control, &real_control).unwrap();
    let real_tls = real_control.join("tls");
    let moved_tls = outside.path().join("tls");
    std::fs::rename(&real_tls, &moved_tls).unwrap();
    symlink(&moved_tls, &real_tls).unwrap();
    let err = identity::load(dir.path()).unwrap_err();
    assert!(err.contains("not a plain directory"), "{err}");
    assert!(identity::load_or_create(dir.path()).is_err());
    assert!(moved_tls.join("cert.pem").exists());
}

#[test]
fn pem_decode_refuses_other_blocks_and_garbage() {
    let _g = crate::device::GlobalsGuard::new();
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    let cert = tls::pem_decode(&id.cert_pem, "CERTIFICATE").unwrap();
    assert_eq!(cert, id.cert_der);
    let key = tls::pem_decode(&id.key_pem, "PRIVATE KEY").unwrap();
    assert_eq!(key, id.key_der);
    assert!(tls::pem_decode(&id.cert_pem, "PRIVATE KEY").is_err());
    assert!(tls::pem_decode(&id.key_pem, "CERTIFICATE").is_err());
    assert!(tls::pem_decode("", "CERTIFICATE").is_err());
    assert!(tls::pem_decode(
        "-----BEGIN CERTIFICATE-----\n!!!\n-----END CERTIFICATE-----\n",
        "CERTIFICATE"
    )
    .is_err());
    assert!(tls::pem_decode("-----BEGIN CERTIFICATE-----\nAAAA\n", "CERTIFICATE").is_err());
    assert!(tls::pem_decode(&format!("garbage\n{}", id.cert_pem), "CERTIFICATE").is_err());
    for (pem, label) in [(&id.cert_pem, "CERTIFICATE"), (&id.key_pem, "PRIVATE KEY")] {
        let trailing_garbage = format!("{pem}\ngarbage\n");
        let err = tls::pem_decode(&trailing_garbage, label).unwrap_err();
        assert!(err.contains("after the block"), "{err}");
        let second_block = format!("{pem}\n{pem}");
        let err = tls::pem_decode(&second_block, label).unwrap_err();
        assert!(err.contains("after the block"), "{err}");
        let foreign_after =
            format!("{pem}\n-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n");
        assert!(tls::pem_decode(&foreign_after, label).is_err());
    }
}

fn test_pin_for(id: &identity::ControlIdentity) -> String {
    id.pin.clone()
}

#[test]
fn tls_handshake_succeeds_with_the_pinned_certificate_and_fails_with_another_pin() {
    let _g = crate::device::lock_globals();
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    let server_cfg = tls::server_config(&id.cert_der, &id.key_der).unwrap();
    let client_cfg = tls::client_config(&test_pin_for(&id)).unwrap();
    let name = tls::server_name(&id.host_id).unwrap();
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg.clone());
        let server = tokio::spawn(async move {
            let mut stream = acceptor
                .accept(server_io)
                .await
                .map_err(|e| e.to_string())?;
            let frame = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
                .await
                .map_err(|e| e.to_string())?
                .expect("client ping");
            assert_eq!(frame, ControlFrame::Ping(Ping { nonce: 7 }));
            protocol::write_frame(&mut stream, &ControlFrame::Pong(Pong { nonce: 7 }))
                .await
                .map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        });
        let connector = tokio_rustls::TlsConnector::from(client_cfg);
        let mut client = connector
            .connect(name.clone(), client_io)
            .await
            .expect("pinned handshake");
        protocol::write_frame(&mut client, &ControlFrame::Ping(Ping { nonce: 7 }))
            .await
            .unwrap();
        let pong = protocol::read_frame(&mut client, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pong, ControlFrame::Pong(Pong { nonce: 7 }));
        server.await.unwrap().unwrap();

        // wrong pin: flip one hex character; the handshake must fail closed
        let mut wrong = id.pin.clone();
        let first = wrong.remove(0);
        wrong.insert(0, if first == '0' { '1' } else { '0' });
        assert_ne!(wrong, id.pin);
        let bad_cfg = tls::client_config(&wrong).unwrap();
        let (client_io, server_io) = tokio::io::duplex(64 * 1024);
        let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
        let server = tokio::spawn(async move {
            let _ = acceptor.accept(server_io).await;
        });
        let connector = tokio_rustls::TlsConnector::from(bad_cfg);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            connector.connect(name, client_io),
        )
        .await
        .expect("the handshake does not hang");
        assert!(result.is_err(), "a different certificate pin is refused");
        let _ = server.await;
    });
}

#[test]
fn a_malformed_pin_is_refused_before_connecting() {
    let _g = crate::device::GlobalsGuard::new();
    assert!(tls::client_config("nothex").is_err());
    assert!(tls::client_config(&"a".repeat(63)).is_err());
    assert!(tls::client_config(&"g".repeat(64)).is_err());
    assert!(
        tls::client_config(&"A".repeat(64)).is_ok(),
        "case is normalised"
    );
    let dir = tempfile::tempdir().unwrap();
    let id = identity::load_or_create(dir.path()).unwrap();
    // a key that does not match the certificate fails to build a server config
    let other_dir = tempfile::tempdir().unwrap();
    let other = identity::load_or_create(other_dir.path()).unwrap();
    assert!(tls::server_config(&id.cert_der, &other.key_der).is_err());
}

/// Recursively collect the Rust sources under `dir`.
fn rust_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

fn production_files() -> Vec<std::path::PathBuf> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/control");
    let mut files = Vec::new();
    rust_files(&dir, &mut files);
    files.retain(|p| p.file_name().is_some_and(|n| n != "tests.rs"));
    files.sort();
    assert!(!files.is_empty());
    files
}

#[test]
fn control_never_names_a_tauri_type_cli_or_process_command() {
    let forbidden = [
        concat!("tau", "ri::"),
        concat!("App", "Handle"),
        concat!("W", "ry"),
        concat!("crate::", "cli::"),
        concat!("std::process::", "Command"),
        "Command::new",
    ];
    for path in production_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        for word in forbidden {
            assert!(!source.contains(word), "{}: names {word}", path.display());
        }
    }
}

#[test]
fn control_never_names_a_feature_id_literally() {
    for path in production_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        let found = crate::features::core_names_no_feature_tests::literal_feature_calls(&source);
        assert!(
            found.is_empty(),
            "{} names a feature id: {found:?}",
            path.display()
        );
    }
}

/// The next module segment after each `crate::features::` that is not one of the neutral
/// generic feature modules.
fn named_feature_modules(source: &str) -> Vec<String> {
    const ALLOWED: &[&str] = &[
        "host",
        "mod",
        "points",
        "scope",
        "runtime",
        "recovery",
        "lifecycle",
        "ipc",
    ];
    let mut out = Vec::new();
    for segment in source.split("crate::features::").skip(1) {
        let ident: String = segment
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let rest = &segment[ident.len()..];
        if !ident.is_empty() && rest.starts_with("::") && !ALLOWED.contains(&ident.as_str()) {
            out.push(ident);
        }
    }
    out
}

#[test]
fn control_never_names_a_feature_module() {
    for path in production_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        let found = named_feature_modules(&source);
        assert!(
            found.is_empty(),
            "{} names a feature module: {found:?}",
            path.display()
        );
    }
    assert_eq!(
        named_feature_modules("use crate::features::gateway::core::control::ConfigSet;"),
        ["gateway"]
    );
    assert!(named_feature_modules("use crate::features::scope::Spawner;").is_empty());
    assert!(named_feature_modules("crate::features::registry()").is_empty());
}

#[path = "secrets_import_tests.rs"]
mod secrets_import;

// ----- control server / client integration (loopback) -----

use crate::control::client::{Connected, ControlClient};
use crate::control::commands::{self, ControlHost, EmptyReply, NoArgs};
use crate::control::devices;
use crate::control::identity::ControlIdentity;
use crate::control::protocol::{ControlErrorCode, Hello, Reply};
use crate::control::server::{dispatch_endpoint, ControlServer, ServerLimits, Throttle};
use crate::ipc::host::{BoxFuture, Host as IpcHost};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{Adapted, Call, CommandDescriptor, Endpoint, Origin, Rpc, VaultRule};
use crate::plugin_secrets::PluginSecrets;
use crate::serve::secrets::FileBackend;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

struct TestHost {
    version: String,
    secrets: Option<PluginSecrets>,
    live_features: Vec<String>,
    declared_secrets: Vec<String>,
    spawn_identity: std::sync::Mutex<Option<crate::spawn_identity::SpawnIdentity>>,
    /// (name, chat_id, request_id, project) pending agent secret targets.
    pending_secrets: std::sync::Mutex<Vec<(String, String, String, String)>>,
    answered_secrets: std::sync::Mutex<Vec<String>>,
    chat_sessions: std::sync::Mutex<Option<std::sync::Arc<crate::agent::session::AgentSessions>>>,
    /// How often the store was asked for in the way that builds one.
    store_builds: std::sync::atomic::AtomicUsize,
    open_vaults: std::sync::Mutex<Vec<std::path::PathBuf>>,
    workspace_state: Option<std::sync::Arc<crate::state::WorkspaceState>>,
}

impl TestHost {
    fn set_spawn_identity(&self, identity: crate::spawn_identity::SpawnIdentity) {
        *self
            .spawn_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(identity);
    }

    fn set_pending_secret(&self, name: &str, project: &str) {
        let mut pending = self
            .pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.retain(|(n, _, _, _)| n != name);
        pending.push((
            name.to_string(),
            "chat-a".into(),
            "req-a".into(),
            project.to_string(),
        ));
    }

    fn set_pending_secret_target(
        &self,
        name: &str,
        chat_id: &str,
        request_id: &str,
        project: &str,
    ) {
        self.pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((
                name.to_string(),
                chat_id.to_string(),
                request_id.to_string(),
                project.to_string(),
            ));
    }

    fn clear_pending_secret(&self, name: &str) {
        self.pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(n, _, _, _)| n != name);
    }

    fn answered_secrets(&self) -> Vec<String> {
        self.answered_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_chat_sessions(&self, sessions: std::sync::Arc<crate::agent::session::AgentSessions>) {
        *self.chat_sessions.lock().unwrap_or_else(|e| e.into_inner()) = Some(sessions);
    }

    fn set_vault_open(&self, root: &Path, open: bool) {
        let mut vaults = self.open_vaults.lock().unwrap_or_else(|e| e.into_inner());
        vaults.clear();
        if open {
            vaults.push(root.to_path_buf());
        }
    }
}

impl IpcHost for TestHost {
    fn declared_host_secrets(&self) -> Vec<String> {
        self.declared_secrets.clone()
    }

    fn app_version(&self) -> String {
        self.version.clone()
    }

    fn open_vaults(&self) -> Vec<std::path::PathBuf> {
        self.open_vaults
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn feature_live(&self, id: &str) -> bool {
        self.live_features.iter().any(|feature| feature == id)
    }

    fn command_panicked(&self, _feature: Option<&'static str>) {}

    fn open_vault_window<'a>(
        &'a self,
        _root: &'a Path,
        _focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async { Err(IpcError::new(ErrorCode::Unavailable, "test host")) })
    }

    fn ask_window<'a>(
        &'a self,
        _root: &'a Path,
        _topic: &'a str,
        _payload: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, IpcError>> {
        Box::pin(async { Err(IpcError::new(ErrorCode::Unavailable, "test host")) })
    }

    fn secrets(&self) -> Option<&PluginSecrets> {
        self.secrets.as_ref()
    }

    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.spawn_identity
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn pending_secret_names(&self) -> Vec<String> {
        let pending = self
            .pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut names: Vec<String> = pending.iter().map(|(n, _, _, _)| n.clone()).collect();
        names.sort();
        names.dedup();
        names
    }

    fn pending_secret_targets(&self, name: &str) -> Vec<(String, String, Option<String>)> {
        let pending = self
            .pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut targets: Vec<_> = pending
            .iter()
            .filter(|(n, _, _, _)| n == name)
            .map(|(_, chat, req, project)| (chat.clone(), req.clone(), Some(project.clone())))
            .collect();
        targets.sort();
        targets
    }

    fn answer_agent_secret(&self, name: &str) -> bool {
        let mut pending = self
            .pending_secrets
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = pending.len();
        pending.retain(|(n, _, _, _)| n != name);
        let had = pending.len() != before;
        if had {
            self.answered_secrets
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(name.to_string());
        }
        had
    }

    fn control_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        self.store_builds
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.existing_chat_sessions()
    }

    fn existing_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        self.chat_sessions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn host_workspace_state(
        &self,
        _label: &str,
    ) -> Option<std::sync::Arc<crate::state::WorkspaceState>> {
        self.workspace_state.clone()
    }
}

struct Setup {
    dir: tempfile::TempDir,
    data_dir: std::path::PathBuf,
    _vault: std::path::PathBuf,
    identity: ControlIdentity,
    test_host: Arc<TestHost>,
    host: Arc<ControlHost>,
    addr: SocketAddr,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    join: tokio::task::JoinHandle<Result<(), String>>,
}

impl Setup {
    async fn shutdown(mut self) {
        if let Some(tx) = self.stop.take() {
            let _ = tx.send(());
        }
        let joined = tokio::time::timeout(Duration::from_secs(5), &mut self.join).await;
        assert!(joined.is_ok(), "the control server stops on shutdown");
        assert!(joined.unwrap().unwrap().is_ok());
        drop(self.dir);
    }

    fn now(&self) -> u64 {
        crate::features::recovery::now_ms()
    }
}

async fn setup_with(limits: ServerLimits, version: &str) -> Setup {
    setup_with_declared(limits, version, Vec::new()).await
}

async fn setup_with_declared(
    limits: ServerLimits,
    version: &str,
    declared_secrets: Vec<String>,
) -> Setup {
    setup_with_live_features(limits, version, declared_secrets, Vec::new()).await
}

async fn setup_with_live_features(
    limits: ServerLimits,
    version: &str,
    declared_secrets: Vec<String>,
    live_features: Vec<String>,
) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let identity = {
        let _g = crate::device::lock_globals();
        crate::device::identity_pinned(&data_dir).unwrap();
        identity::load_or_create(&data_dir).unwrap()
    };
    let vault = dir.path().join("vault");
    std::fs::create_dir_all(&vault).unwrap();
    let vault = vault.canonicalize().unwrap();
    let store = PluginSecrets::new(Box::new(FileBackend::new(
        data_dir.join(crate::serve::secrets::SECRETS_FILE),
    )));
    // Hermetic discovery (B19): every control test host searches its own temp identity dirs,
    // never the developer's real CLIs or HOME.
    let spawn_identity = crate::spawn_identity::tests_support::host_identity(&data_dir);
    crate::spawn_identity::tests_support::host_identity_dirs(&spawn_identity).unwrap();
    let test_host = Arc::new(TestHost {
        version: version.to_string(),
        secrets: Some(store),
        live_features,
        declared_secrets,
        spawn_identity: std::sync::Mutex::new(Some(spawn_identity)),
        pending_secrets: std::sync::Mutex::new(Vec::new()),
        answered_secrets: std::sync::Mutex::new(Vec::new()),
        chat_sessions: std::sync::Mutex::new(None),
        store_builds: std::sync::atomic::AtomicUsize::new(0),
        open_vaults: std::sync::Mutex::new(vec![vault.clone()]),
        workspace_state: None,
    });
    let host = Arc::new(ControlHost::over(
        test_host.clone(),
        data_dir.clone(),
        vault.clone(),
    ));
    let server = ControlServer::bind(
        "127.0.0.1:0".parse().unwrap(),
        Arc::clone(&host),
        limits,
        &identity,
    )
    .unwrap();
    let addr = server.local_addr();
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let join = tokio::spawn(async move {
        server
            .run(async move {
                let _ = rx.await;
            })
            .await
    });
    Setup {
        dir,
        data_dir,
        _vault: vault,
        identity,
        test_host,
        host,
        addr,
        stop: Some(tx),
        join,
    }
}

async fn setup() -> Setup {
    setup_with(ServerLimits::default(), "9.9.9").await
}

fn rt() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn to_json(value: rmpv::Value) -> serde_json::Value {
    let bytes = rmp_serde::to_vec_named(&value).unwrap();
    rmp_serde::from_slice(&bytes).unwrap()
}

fn empty_args() -> rmpv::Value {
    rmpv::Value::Map(Vec::new())
}

fn map_args(pairs: Vec<(&str, rmpv::Value)>) -> rmpv::Value {
    rmpv::Value::Map(
        pairs
            .into_iter()
            .map(|(k, v)| (rmpv::Value::String(k.into()), v))
            .collect(),
    )
}

#[test]
fn pair_flow_issues_a_token_and_authenticated_commands_answer() {
    rt().block_on(async {
        let setup = setup().await;
        let now = setup.now();
        let issued = pairing::issue(&setup.data_dir, now).unwrap();
        let connected = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-1", "Desk", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
        let connected_debug = format!("{connected:?}");
        let Connected::PairIssued {
            mut client,
            issued: pair_issued,
        } = connected
        else {
            panic!("expected PairIssued");
        };
        assert_eq!(pair_issued.token.len(), 64);
        assert!(
            !connected_debug.contains(&pair_issued.token),
            "Connected Debug redacts the issued token"
        );
        assert!(
            connected_debug.contains("<redacted>"),
            "Connected Debug redacts"
        );
        let host_device_id = crate::device::existing_id(&setup.data_dir).unwrap();
        assert_eq!(pair_issued.device_id, host_device_id);
        // pairing is single use
        assert!(ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-2", "Desk 2", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .is_err());

        // host.info on the freshly paired connection
        let info = to_json(client.call_empty("host.info").await.unwrap());
        assert_eq!(info["version"], "9.9.9");
        assert_eq!(info["hostId"], setup.identity.host_id);
        assert_eq!(info["hostName"], setup.identity.name);
        assert_eq!(info["deviceId"], host_device_id);
        assert_ne!(info["hostId"], info["deviceId"]);
        assert_eq!(info["vault"], "vault");
        assert_eq!(info["features"], serde_json::json!([]));
        let agents = info["agents"].as_array().unwrap();
        assert_eq!(agents.len(), 2);
        assert_eq!(agents[0]["backend"], "claude");
        assert_eq!(agents[1]["backend"], "opencode");
        // the OpenCode version rule reaches host.info even though its feature is not started on
        // this host: the minimum is always reported (supported/issue only once a version is found)
        assert_eq!(agents[1]["minVersion"], OPENCODE_MIN);
        for a in agents {
            if a["installed"].as_bool() == Some(true) {
                assert!(a["version"].is_string(), "{a}");
            } else {
                assert!(
                    a.get("version").is_none(),
                    "version omitted when not installed: {a}"
                );
            }
        }
        assert_eq!(info["gateway"]["state"], "off");
        assert_eq!(info["pairedDevices"], 1);

        // devices.list shows the paired desktop, marked as thisDevice on its own connection
        let devices = to_json(client.call_empty("devices.list").await.unwrap());
        let list = devices.as_array().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0]["deviceId"], "desk-1");
        assert_eq!(list[0]["name"], "Desk");
        assert_eq!(list[0]["thisDevice"], true);
        assert!(list[0]["createdAt"].as_u64().unwrap() > 0);

        // vault.info: a plain folder is not a git repository yet
        let vault = to_json(client.call_empty("vault.info").await.unwrap());
        assert_eq!(vault["name"], "vault");
        assert!(vault["branch"].is_null());
        assert_eq!(vault["remoteConfigured"], false);
        assert_eq!(vault["dirty"], false);

        // logs.tail returns the matching target's lines from <data-dir>/logs
        let logs = setup.data_dir.join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let line = serde_json::json!({
            "timestamp": "2026-01-01T00:00:00Z",
            "level": "INFO",
            "target": "control",
            "fields": {"message": "hello from the host"}
        });
        let untagged = serde_json::json!({
            "timestamp": "2026-01-01T00:00:01Z",
            "level": "ERROR",
            "target": "desktop_lib::workspace",
            "fields": {"message": "the watcher failed"}
        });
        std::fs::write(
            logs.join("writer.2026-01-01.log"),
            format!("{line}\n{untagged}\n"),
        )
        .unwrap();
        let tailed = to_json(
            client
                .call(
                    "logs.tail",
                    map_args(vec![
                        ("target", rmpv::Value::String("control".into())),
                        ("limit", rmpv::Value::Integer(10.into())),
                    ]),
                )
                .await
                .unwrap(),
        );
        let lines = tailed.as_array().unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["message"], "hello from the host");
        assert_eq!(lines[0]["target"], "control");
        // without a target: every line of the host's log
        let all = to_json(client.call_empty("logs.tail").await.unwrap());
        assert_eq!(all.as_array().unwrap().len(), 2, "{all}");
        assert_eq!(all[1]["message"], "the watcher failed");
        let error = client
            .call(
                "logs.tail",
                map_args(vec![("target", rmpv::Value::String("nope".into()))]),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);

        // unknown command and unknown args are refused explicitly
        let error = client.call_empty("bogus.command").await.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::UnknownCommand);
        let error = client
            .call("host.info", map_args(vec![("bogus", rmpv::Value::Nil)]))
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);
        assert!(error.message.contains("unknown field"), "{}", error.message);

        // token auth on a fresh connection: Welcome and ping
        let Connected::Welcome {
            client: mut client2,
            welcome,
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &pair_issued.token),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected Welcome");
        };
        assert!(welcome.paired);
        assert_eq!(welcome.v, super::PROTOCOL_VERSION);
        assert_eq!(welcome.host_id, setup.identity.host_id);
        assert_eq!(welcome.host_name, setup.identity.name);
        assert_eq!(welcome.host_version, "9.9.9");
        assert_eq!(welcome.device_id, host_device_id);
        client2.ping().await.unwrap();

        // an unknown subscription topic is refused explicitly with a fixed message; the follow
        // topic validates its typed args through the one command table (missing chatId)
        let err = client2.subscribe("other", empty_args()).await.unwrap_err();
        assert_eq!(err.code, ControlErrorCode::UnknownCommand);
        assert_eq!(err.message, "no subscription topic");
        let err = client2.subscribe("follow", empty_args()).await.unwrap_err();
        assert_eq!(err.code, ControlErrorCode::InvalidArgs);

        // revoke is idempotent: an unknown or already-revoked device still returns {}
        // while the calling device stays paired and its calls keep working
        for _ in 0..2 {
            let revoked = client2
                .call(
                    "devices.revoke",
                    map_args(vec![("deviceId", rmpv::Value::String("not-paired".into()))]),
                )
                .await
                .unwrap();
            assert_eq!(to_json(revoked), serde_json::json!({}));
        }
        assert_eq!(
            to_json(client2.call_empty("host.info").await.unwrap())["deviceId"],
            host_device_id
        );
        // revoke the paired device: its live session's next Call is refused and closed, and
        // its token is refused on the next connection
        let revoked = client2
            .call(
                "devices.revoke",
                map_args(vec![("deviceId", rmpv::Value::String("desk-1".into()))]),
            )
            .await
            .unwrap();
        assert_eq!(to_json(revoked), serde_json::json!({}));
        let error = client2.call_empty("host.info").await.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert_eq!(error.message, "unauthorized");
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &pair_issued.token),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        drop(client);
        setup.shutdown().await;
    });
}

#[test]
fn auth_version_and_pin_failures_close_before_any_command() {
    rt().block_on(async {
        let setup = setup().await;
        // a paired device for token tests
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();

        // wrong token
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", "wrong"),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert_eq!(error.message, "unauthorized");
        // token of another device id
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-2", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        // wrong protocol version
        let mut hello = Hello::with_token("desk-1", "Desk", &token);
        hello.v = 99;
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            hello,
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::UnsupportedVersion);
        // wrong certificate pin: the TLS handshake fails closed
        let mut wrong_pin = setup.identity.pin.clone();
        let first = wrong_pin.remove(0);
        wrong_pin.insert(0, if first == '0' { '1' } else { '0' });
        let error = ControlClient::connect(
            setup.addr,
            &wrong_pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);

        // raw TLS session: a Ping (or Call) before Hello is refused as unauthorized and closed
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Ping(super::protocol::Ping { nonce: 1 }),
        )
        .await
        .unwrap();
        let reply = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let ControlFrame::Reply(Reply {
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert!(protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .is_none());

        // raw TLS session: a Call before Hello is refused too (no command answered pre-auth)
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Call(super::protocol::Call {
                id: 5,
                cmd: "host.info".into(),
                args: empty_args(),
            }),
        )
        .await
        .unwrap();
        let reply = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let ControlFrame::Reply(Reply {
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        setup.shutdown().await;
    });
}

#[test]
fn a_hello_timeout_gets_one_timeout_reply_and_the_stream_closes() {
    rt().block_on(async {
        let limits = ServerLimits {
            hello_timeout: Duration::from_millis(300),
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        let reply = tokio::time::timeout(
            Duration::from_secs(2),
            protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        .expect("the timeout reply arrives")
        .unwrap()
        .unwrap();
        let ControlFrame::Reply(Reply {
            id,
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(id, 0);
        assert_eq!(error.code, ControlErrorCode::Timeout);
        assert_eq!(error.message, "the hello was not received in time");
        assert!(protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .is_none());
        setup.shutdown().await;
    });
}

#[test]
fn a_declared_frame_over_the_control_cap_is_refused_before_allocation() {
    rt().block_on(async {
        let setup = setup().await;
        use tokio::io::AsyncWriteExt;
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        stream
            .write_all(&((MAX_CONTROL_FRAME_BYTES + 1) as u32).to_le_bytes())
            .await
            .unwrap();
        let reply = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let ControlFrame::Reply(Reply {
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(error.code, ControlErrorCode::TooLarge);
        assert_eq!(error.message, "the frame is too large");
        setup.shutdown().await;
    });
}

#[test]
fn idle_connections_close_and_excess_connections_are_refused() {
    rt().block_on(async {
        let limits = ServerLimits {
            idle_timeout: Duration::from_millis(200),
            max_connections: 1,
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        // a second connection beyond the cap is closed before TLS completes
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(
                error.code,
                ControlErrorCode::Unavailable | ControlErrorCode::Unauthorized
            ),
            "{error:?}"
        );
        // idle past the timeout: the server closes the connection
        tokio::time::sleep(Duration::from_millis(450)).await;
        assert!(client.ping().await.is_err());
        // the slot is free again after the idle close
        let Connected::Welcome { client: _c2, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        setup.shutdown().await;
    });
}

#[test]
fn the_command_table_is_unique_typed_and_refuses_unknown_fields() {
    rt().block_on(async {
        let setup = setup().await;
        let mut names = std::collections::BTreeSet::new();
        for endpoint in commands::table() {
            let name = endpoint.name();
            assert!(names.insert(name), "duplicate command {name}");
            assert!(commands::find(name).is_some());
            // every command's Args refuses an unknown field before the handler runs
            let error = dispatch_endpoint(
                *endpoint,
                &setup.host,
                "desk-1",
                map_args(vec![("__not_a_field__", rmpv::Value::Nil)]),
                Duration::from_millis(500),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::InvalidArgs, "{name}: {error:?}");
            assert!(
                error.message.contains("unknown field"),
                "{name}: {}",
                error.message
            );
        }
        assert!(names.contains("host.info"));
        assert!(names.contains("vault.info"));
        assert!(names.contains("logs.tail"));
        assert!(names.contains("devices.list"));
        assert!(names.contains("devices.revoke"));
        assert!(commands::find("nope").is_none());
        assert_eq!(ControlErrorCode::Conflict.as_str(), "conflict");
        setup.shutdown().await;
    });
}

struct InspectArgs {
    secret_key: Option<String>,
}

impl<'de> serde::Deserialize<'de> for InspectArgs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            #[serde(default, rename = "secretKey")]
            secret_key: Option<String>,
        }
        let raw = Raw::deserialize(d)?;
        Ok(Self {
            secret_key: raw.secret_key,
        })
    }
}

impl serde::Serialize for InspectArgs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        #[derive(serde::Serialize)]
        struct Raw<'a> {
            #[serde(rename = "secretKey")]
            secret_key: &'a Option<String>,
        }
        Raw {
            secret_key: &self.secret_key,
        }
        .serialize(s)
    }
}

struct InspectReply {
    origin_control: bool,
    device_id: String,
    args_nil: bool,
    routing_default: bool,
    vault_open: bool,
}

impl serde::Serialize for InspectReply {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("InspectReply", 5)?;
        st.serialize_field("originControl", &self.origin_control)?;
        st.serialize_field("deviceId", &self.device_id)?;
        st.serialize_field("argsNil", &self.args_nil)?;
        st.serialize_field("routingDefault", &self.routing_default)?;
        st.serialize_field("vaultOpen", &self.vault_open)?;
        st.end()
    }
}

struct InspectCmd;

impl Rpc for InspectCmd {
    type Args = InspectArgs;
    type Reply = InspectReply;

    fn name(&self) -> &'static str {
        "test.inspect"
    }

    fn call(
        &self,
        ctx: Call,
        _args: InspectArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let (origin_control, device_id) = match ctx.origin {
                Origin::Control { device_id } => (true, device_id),
                _ => (false, String::new()),
            };
            Ok(InspectReply {
                origin_control,
                device_id,
                args_nil: ctx.args == rmpv::Value::Nil,
                routing_default: ctx.routing == crate::ipc::protocol::Routing::default(),
                vault_open: ctx.vault.as_ref().is_some_and(|v| v.open),
            })
        })
    }
}

struct PanicArgs {
    #[allow(dead_code)]
    secret: super::protocol::SecretWire,
}

impl<'de> serde::Deserialize<'de> for PanicArgs {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            secret: super::protocol::SecretWire,
        }
        let raw = Raw::deserialize(d)?;
        Ok(Self { secret: raw.secret })
    }
}

impl serde::Serialize for PanicArgs {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.secret.serialize(s)
    }
}

struct PanicCmd;

impl Rpc for PanicCmd {
    type Args = PanicArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "test.panic"
    }

    fn call(
        &self,
        _ctx: Call,
        _args: PanicArgs,
    ) -> BoxFuture<'static, Result<EmptyReply, IpcError>> {
        Box::pin(async move {
            panic!("boom");
        })
    }
}

struct SlowCmd;

impl Rpc for SlowCmd {
    type Args = NoArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "test.slow"
    }

    fn call(&self, _ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<EmptyReply, IpcError>> {
        Box::pin(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(EmptyReply {})
        })
    }
}

fn leak_endpoint<T: Rpc>(rpc: T, timeout: Duration) -> &'static dyn Endpoint {
    let descriptor = CommandDescriptor {
        vault: VaultRule::Optional,
        timeout,
        feature: None,
        tools: &[],
    };
    Box::leak(Box::new(Adapted::new(rpc, descriptor)))
}

#[test]
fn control_descriptors_cover_their_handlers_internal_bounds() {
    let timeout = |name: &str| commands::find(name).unwrap().descriptor().timeout;
    let probe = crate::agent::binary::PROBE_TIMEOUT;
    let import = crate::serve::agents::AUTH_IMPORT_TIMEOUT;
    let install = crate::serve::agents::INSTALL_TIMEOUT;
    assert!(
        timeout("credentials.put") >= import + Duration::from_secs(5),
        "credentials.put deadline must cover the auth import"
    );
    assert!(
        timeout("host.info") >= probe * 3 + Duration::from_secs(5),
        "host.info deadline must cover the sequential probes"
    );
    for name in ["agents.install", "agents.update"] {
        assert!(
            timeout(name) >= install + probe * 3 + import + Duration::from_secs(5),
            "{name} deadline must cover install + probes + auth import"
        );
    }
    assert!(timeout("credentials.put") > commands::DEFAULT_CALL_TIMEOUT);
    assert!(timeout("host.info") >= commands::DEFAULT_CALL_TIMEOUT);
    let login_timeout = crate::features::gateway::matrix::matrix_transport::LOGIN_TIMEOUT_BOUND;
    assert!(
        timeout("gateway.login") >= login_timeout + Duration::from_secs(5),
        "gateway.login deadline must cover the transport login timeout"
    );
}

/// A slow `opencode auth import` (past the old 10 s default deadline, under the handler's own
/// 30 s bound and its 40 s descriptor) finishes with a normal reply, never a mid-work timeout.
#[test]
fn credentials_put_waits_for_a_slow_auth_import_within_its_deadline() {
    rt().block_on(async {
        let setup = setup().await;
        let identity =
            crate::spawn_identity::tests_support::host_identity(&setup.data_dir);
        crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
        setup.test_host.set_spawn_identity(identity.clone());
        let opencode = identity.bin_dir.join("opencode");
        crate::test_script::write_program(&opencode, &format!("#!/bin/sh\nif [ \"$1 $2\" = \"auth import\" ]; then sleep 11; cat >/dev/null; exit 0; fi\necho '{}'\n", OPENCODE_MIN));
        let endpoint = commands::find("credentials.put").unwrap();
        let args = map_args(vec![
            ("backend", rmpv::Value::String("opencode".into())),
            ("kind", rmpv::Value::String("auth-export".into())),
            ("value", rmpv::Value::String("{\"providers\":{}}".into())),
        ]);
        let began = std::time::Instant::now();
        let _reply = dispatch_endpoint(
            endpoint,
            &setup.host,
            "desk-42",
            args,
            endpoint.descriptor().timeout,
        )
        .await
        .expect("the handler finishes inside its descriptor deadline");
        let elapsed = began.elapsed();
        assert!(
            elapsed >= Duration::from_secs(10),
            "the fake import really slept past the old 10 s default: {elapsed:?}"
        );
        setup.shutdown().await;
    });
}

#[test]
fn control_calls_use_origin_control_nil_args_and_contain_panics_and_timeouts() {
    rt().block_on(async {
        let setup = setup().await;
        let inspect = leak_endpoint(InspectCmd, Duration::from_secs(1));
        let reply = dispatch_endpoint(
            inspect,
            &setup.host,
            "desk-42",
            map_args(vec![(
                "secretKey",
                rmpv::Value::String("sentinel-Zq93".into()),
            )]),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        let json = to_json(reply);
        assert_eq!(json["originControl"], true);
        assert_eq!(json["deviceId"], "desk-42");
        assert_eq!(json["argsNil"], true, "control Call.args is Nil");
        assert_eq!(json["routingDefault"], true);
        assert_eq!(json["vaultOpen"], true);

        // a panicking handler answers internal and the server keeps running
        let panicking = leak_endpoint(PanicCmd, Duration::from_secs(1));
        let error = dispatch_endpoint(
            panicking,
            &setup.host,
            "desk-42",
            map_args(vec![(
                "secret",
                rmpv::Value::String("sentinel-Zq93".into()),
            )]),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Internal);
        assert!(!error.message.contains("sentinel"), "{}", error.message);
        // the host's table still answers after the panic
        let info = dispatch_endpoint(
            commands::find("host.info").unwrap(),
            &setup.host,
            "desk-42",
            empty_args(),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(
            to_json(info)["deviceId"],
            crate::device::existing_id(&setup.data_dir).unwrap()
        );

        // a handler that outlives its deadline answers timeout
        let slow = leak_endpoint(SlowCmd, Duration::from_secs(5));
        let error = dispatch_endpoint(
            slow,
            &setup.host,
            "desk-42",
            empty_args(),
            Duration::from_millis(50),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ErrorCode::Timeout);
        setup.shutdown().await;
    });
}

#[test]
fn a_real_serve_host_drives_host_info_through_adapted_with_origin_control() {
    let _g = crate::device::GlobalsGuard::new();
    rt().block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let data_dir = dir.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        let settings = crate::config::Settings::new_with_schema(
            data_dir.clone(),
            crate::features::HostKind::Host,
        )
        .unwrap();
        let serve_host =
            crate::serve::ServeHost::new(data_dir.clone(), vault.clone(), settings).unwrap();
        let identity = identity::load_or_create(&data_dir).unwrap();
        let host = Arc::new(ControlHost::over(
            Arc::new(serve_host),
            data_dir.clone(),
            vault.clone(),
        ));
        let reply = dispatch_endpoint(
            commands::find("host.info").unwrap(),
            &host,
            "desk-1",
            empty_args(),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
        let json = to_json(reply);
        let host_device = crate::device::id(&data_dir).unwrap();
        assert_eq!(json["deviceId"], host_device);
        assert_eq!(json["hostId"], identity.host_id);
        assert_ne!(json["deviceId"], json["hostId"]);
        assert_eq!(json["vault"], "vault");
        assert_eq!(json["version"], crate::version::build_version());
    });
}

/// The real `ServeHost` composition answers the OpenCode version rule in `host.info` without
/// any injected `Points`, its feature started or a Tauri app: a fake `opencode` in the host bin
/// dir is refused when too old or of a newer major and accepted at the contract's minimum.
#[test]
fn a_real_serve_host_host_info_carries_the_opencode_version_rule() {
    use crate::spawn_identity::tests_support::{host_identity, host_identity_dirs};

    let _g = crate::device::GlobalsGuard::new();
    rt().block_on(async {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let vault = tmp.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault = vault.canonicalize().unwrap();
        let spawn_identity = host_identity(&data_dir);
        host_identity_dirs(&spawn_identity).unwrap();
        let settings = crate::config::Settings::new_with_schema(
            data_dir.clone(),
            crate::features::HostKind::Host,
        )
        .unwrap();
        let serve_host = crate::serve::ServeHost::with_agents(
            data_dir.clone(),
            vault.clone(),
            settings,
            None,
            Some(spawn_identity.clone()),
        )
        .unwrap();
        let host = Arc::new(ControlHost::over(
            Arc::new(serve_host),
            data_dir.clone(),
            vault.clone(),
        ));
        identity::load_or_create(&data_dir).unwrap();
        let opencode = spawn_identity.bin_dir.join("opencode");
        for (version, supported, issue) in [
            (
                "1.0.0",
                false,
                Some(format!("Not supported: update to {OPENCODE_MIN} or newer")),
            ),
            ("3.0.0", false, Some("Not supported yet".to_string())),
            (OPENCODE_MIN, true, None),
        ] {
            crate::test_script::write_program(&opencode, &format!("#!/bin/sh\necho '{version}'\n"));
            let reply = dispatch_endpoint(
                commands::find("host.info").unwrap(),
                &host,
                "desk-1",
                empty_args(),
                Duration::from_secs(10),
            )
            .await
            .unwrap();
            let json = to_json(reply);
            let row = json["agents"]
                .as_array()
                .unwrap()
                .iter()
                .find(|a| a["backend"] == "opencode")
                .expect("the opencode row");
            assert_eq!(row["version"], version);
            assert_eq!(row["minVersion"], OPENCODE_MIN);
            assert_eq!(row["supported"], supported);
            match issue {
                Some(text) => assert_eq!(row["versionIssue"], text),
                None => assert!(row["versionIssue"].is_null(), "{row}"),
            }
        }
    });
}

#[test]
fn secrets_put_answers_every_waiting_chat_and_unions_the_project_scopes() {
    rt().block_on(async {
        let setup = setup().await;
        setup
            .test_host
            .set_pending_secret_target("GITHUB_TOKEN", "chat-a", "req-a", "/vault/A");
        setup
            .test_host
            .set_pending_secret_target("GITHUB_TOKEN", "chat-b", "req-b", "/vault/B");
        let sentinel = "sentinel-github-Zq93-value";
        let args = map_args(vec![
            ("name", rmpv::Value::String("GITHUB_TOKEN".into())),
            ("value", rmpv::Value::String(sentinel.into())),
        ]);
        dispatch_endpoint(
            commands::find("secrets.put").unwrap(),
            &setup.host,
            "desk-1",
            args,
            Duration::from_secs(2),
        )
        .await
        .unwrap();
        let host_secrets = IpcHost::secrets(setup.host.as_ref()).unwrap();
        for project in ["/vault/A", "/vault/B"] {
            let lookup = host_secrets
                .values_for(
                    &crate::pysandbox::secrets::CONSUMER,
                    Some(project),
                    &["GITHUB_TOKEN".into()],
                )
                .unwrap();
            assert_eq!(
                lookup.values.0.get("GITHUB_TOKEN").map(String::as_str),
                Some(sentinel),
                "{project}"
            );
        }
        let raw: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
                .unwrap(),
        )
        .unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(raw["secrets:v2"].as_str().unwrap()).unwrap();
        assert_eq!(
            doc["agent_projects"]["GITHUB_TOKEN"],
            serde_json::json!(["/vault/A", "/vault/B"])
        );
        assert_eq!(setup.test_host.answered_secrets(), vec!["GITHUB_TOKEN"]);
        assert!(setup
            .test_host
            .pending_secret_targets("GITHUB_TOKEN")
            .is_empty());
        setup.shutdown().await;
    });
}

#[test]
fn host_info_features_list_only_registry_live_host_features() {
    rt().block_on(async {
        // code-files is a real host feature; pdf runs in a window only and not-a-feature is unknown;
        // agent is a host feature that is not live in this fixture.
        let setup = setup_with_live_features(
            ServerLimits::default(),
            "9.9.9",
            Vec::new(),
            vec![
                "code-files".to_string(),
                "pdf".to_string(),
                "not-a-feature".to_string(),
            ],
        )
        .await;
        let reply = dispatch_endpoint(
            commands::find("host.info").unwrap(),
            &setup.host,
            "desk-1",
            empty_args(),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        let json = to_json(reply);
        assert_eq!(json["features"], serde_json::json!(["code-files"]));
        setup.shutdown().await;

        // No live host feature: the list is empty.
        let setup = setup_with_live_features(
            ServerLimits::default(),
            "9.9.9",
            Vec::new(),
            vec!["pdf".to_string()],
        )
        .await;
        let reply = dispatch_endpoint(
            commands::find("host.info").unwrap(),
            &setup.host,
            "desk-1",
            empty_args(),
            Duration::from_secs(1),
        )
        .await
        .unwrap();
        assert_eq!(to_json(reply)["features"], serde_json::json!([]));
        setup.shutdown().await;
    });
}

#[test]
fn secrets_and_credentials_commands_use_the_host_file_store_and_declared_names() {
    rt().block_on(async {
        let declared = vec!["features.test.token".to_string()];
        let setup = setup_with_declared(ServerLimits::default(), "9.9.9", declared).await;
        setup
            .test_host
            .set_spawn_identity(crate::spawn_identity::tests_support::host_identity(
                &setup.data_dir,
            ));
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            // (a login that is taken back starts programs)
            Duration::from_secs(30),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };

        // empty at first; names only
        assert_eq!(
            to_json(client.call_empty("secrets.list").await.unwrap()),
            serde_json::json!([])
        );
        // undeclared names are refused and errors never carry the value
        let sentinel = "sentinel-Zq93-secret-value";
        let error = client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("features.unknown".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);
        assert_eq!(error.message, "unknown secret name");
        assert!(!error.message.contains(sentinel));
        assert!(!format!("{error:?}").contains(sentinel));

        // put / list / delete round trip through <data-dir>/secrets.json
        let put = client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("features.test.token".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(to_json(put), serde_json::json!({}));
        assert_eq!(
            to_json(client.call_empty("secrets.list").await.unwrap()),
            serde_json::json!([{"name": "features.test.token", "set": true, "waiting": false}])
        );
        let raw = std::fs::read_to_string(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
            .unwrap();
        assert!(raw.contains(sentinel), "the value is persisted on disk");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        let deleted = client
            .call(
                "secrets.delete",
                map_args(vec![(
                    "name",
                    rmpv::Value::String("features.test.token".into()),
                )]),
            )
            .await
            .unwrap();
        assert_eq!(to_json(deleted), serde_json::json!({}));
        assert_eq!(
            to_json(client.call_empty("secrets.list").await.unwrap()),
            serde_json::json!([])
        );

        // credentials.status / credentials.put: never values, fixed account ids
        let status = to_json(
            client
                .call(
                    "credentials.status",
                    map_args(vec![("backend", rmpv::Value::String("claude".into()))]),
                )
                .await
                .unwrap(),
        );
        assert_eq!(status, serde_json::json!({"configured": false}));
        let token_sentinel = "sk-ant-sentinel-claude-oauth-Zq93";
        client
            .call(
                "credentials.put",
                map_args(vec![
                    ("backend", rmpv::Value::String("claude".into())),
                    ("kind", rmpv::Value::String("oauth-token".into())),
                    ("value", rmpv::Value::String(token_sentinel.into())),
                ]),
            )
            .await
            .unwrap();
        let status = client
            .call(
                "credentials.status",
                map_args(vec![("backend", rmpv::Value::String("claude".into()))]),
            )
            .await
            .unwrap();
        let status_json = to_json(status);
        assert_eq!(status_json, serde_json::json!({"configured": true}));
        assert!(!status_json.to_string().contains(token_sentinel));
        // opencode remains unconfigured until its own kind is stored
        assert_eq!(
            to_json(
                client
                    .call(
                        "credentials.status",
                        map_args(vec![("backend", rmpv::Value::String("opencode".into()))]),
                    )
                    .await
                    .unwrap()
            ),
            serde_json::json!({"configured": false})
        );
        client
            .call(
                "credentials.put",
                map_args(vec![
                    ("backend", rmpv::Value::String("opencode".into())),
                    ("kind", rmpv::Value::String("auth-export".into())),
                    ("value", rmpv::Value::String("{\"provider\":\"x\"}".into())),
                ]),
            )
            .await
            .unwrap();
        // stored-but-not-imported is not configured: no OpenCode is installed in this test host
        assert_eq!(
            to_json(
                client
                    .call(
                        "credentials.status",
                        map_args(vec![("backend", rmpv::Value::String("opencode".into()))]),
                    )
                    .await
                    .unwrap()
            ),
            serde_json::json!({"configured": false})
        );
        // wrong kind and unknown backend are invalid_args, never echoing the value
        let error = client
            .call(
                "credentials.put",
                map_args(vec![
                    ("backend", rmpv::Value::String("claude".into())),
                    ("kind", rmpv::Value::String("auth-export".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);
        assert!(!error.message.contains(sentinel));
        let error = client
            .call(
                "credentials.status",
                map_args(vec![("backend", rmpv::Value::String("other".into()))]),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);

        // Args Debug prints <redacted>, not the sentinel
        let put_args: commands::SecretsPutArgs = crate::ipc::protocol::from_wire(map_args(vec![
            ("name", rmpv::Value::String("features.test.token".into())),
            ("value", rmpv::Value::String(sentinel.into())),
        ]))
        .unwrap();
        let debug = format!("{put_args:?}");
        assert!(debug.contains("<redacted>"), "args Debug redacts");
        assert!(!debug.contains(sentinel), "args Debug leaks the sentinel");
        let cred_args: commands::CredentialsPutArgs =
            crate::ipc::protocol::from_wire(map_args(vec![
                ("backend", rmpv::Value::String("claude".into())),
                ("kind", rmpv::Value::String("oauth-token".into())),
                ("value", rmpv::Value::String(sentinel.into())),
            ]))
            .unwrap();
        let debug = format!("{cred_args:?}");
        assert!(debug.contains("<redacted>"), "args Debug redacts");
        assert!(!debug.contains(sentinel), "args Debug leaks the sentinel");

        // the values survive in the file for a new store instance (fresh cache)
        let fresh = PluginSecrets::new(Box::new(FileBackend::new(
            setup.data_dir.join(crate::serve::secrets::SECRETS_FILE),
        )));
        assert_eq!(
            fresh
                .feature_get(commands::CREDENTIAL_CLAUDE_KEY)
                .unwrap()
                .as_deref(),
            Some(token_sentinel)
        );
        assert_eq!(
            fresh
                .feature_get(commands::CREDENTIAL_OPENCODE_KEY)
                .unwrap()
                .as_deref(),
            Some("{\"provider\":\"x\"}")
        );

        // a login is taken back, twice without an error; OpenCode's own copy goes with it
        let opencode_data = setup
            .test_host
            .spawn_identity()
            .unwrap()
            .agents_data_home()
            .join("opencode");
        std::fs::create_dir_all(&opencode_data).unwrap();
        std::fs::write(opencode_data.join("auth.json"), "imported").unwrap();
        for backend in ["claude", "opencode", "claude", "opencode"] {
            let backend = || map_args(vec![("backend", rmpv::Value::String(backend.into()))]);
            client.call("credentials.delete", backend()).await.unwrap();
            assert_eq!(
                to_json(client.call("credentials.status", backend()).await.unwrap()),
                serde_json::json!({"configured": false})
            );
        }
        assert!(!opencode_data.exists());
        let raw = std::fs::read_to_string(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
            .unwrap();
        assert!(!raw.contains(token_sentinel) && !raw.contains("provider"));
        let error = client
            .call(
                "credentials.delete",
                map_args(vec![("backend", rmpv::Value::String("other".into()))]),
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::InvalidArgs);

        // an agent-asked secret name (a pending SecretRequest) is listed, accepted and stored,
        // validated like the desktop path, scoped to its chat's project, and answered
        setup
            .test_host
            .set_pending_secret("github-token", "/vault/A");
        assert_eq!(
            to_json(client.call_empty("secrets.list").await.unwrap()),
            serde_json::json!([{"name": "github-token", "set": false, "waiting": true}])
        );
        // a non-env name is refused as invalid_args with nothing stored or answered
        let err = client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("github-token".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::InvalidArgs);
        assert!(!err.message.contains(sentinel));
        assert!(!err.message.contains("github-token"));
        assert!(setup.test_host.answered_secrets().is_empty());
        setup.test_host.clear_pending_secret("github-token");

        setup
            .test_host
            .set_pending_secret("GITHUB_TOKEN", "/vault/A");
        // a too-short value is refused as invalid_args too, nothing stored or answered
        let err = client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("GITHUB_TOKEN".into())),
                    ("value", rmpv::Value::String("short".into())),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::InvalidArgs);
        assert!(setup.test_host.answered_secrets().is_empty());
        let host_secrets = IpcHost::secrets(setup.host.as_ref()).unwrap();
        assert!(host_secrets
            .values_for(
                &crate::pysandbox::secrets::CONSUMER,
                Some("/vault/A"),
                &["GITHUB_TOKEN".into()],
            )
            .unwrap()
            .values
            .0
            .is_empty());
        client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("GITHUB_TOKEN".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap();
        assert_eq!(setup.test_host.answered_secrets(), vec!["GITHUB_TOKEN"]);
        let granted = host_secrets
            .load_granted(crate::secret_consumers::AGENT)
            .unwrap();
        assert_eq!(
            granted.get("GITHUB_TOKEN").map(String::as_str),
            Some(sentinel)
        );
        let raw: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
                .unwrap(),
        )
        .unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(raw["secrets:v2"].as_str().unwrap()).unwrap();
        assert_eq!(
            doc["agent_projects"]["GITHUB_TOKEN"],
            serde_json::json!(["/vault/A"])
        );
        let lookup = host_secrets
            .values_for(
                &crate::pysandbox::secrets::CONSUMER,
                Some("/vault/B"),
                &["GITHUB_TOKEN".into()],
            )
            .unwrap();
        assert_eq!(lookup.refused, ["GITHUB_TOKEN"]);
        assert!(lookup.values.0.is_empty());
        assert_eq!(
            host_secrets
                .values_for(
                    &crate::pysandbox::secrets::CONSUMER,
                    Some("/vault/A"),
                    &["GITHUB_TOKEN".into()],
                )
                .unwrap()
                .values
                .0
                .get("GITHUB_TOKEN")
                .map(String::as_str),
            Some(sentinel)
        );
        // the resolved agent secret stays listed and replaceable without widening its project; a
        // chat of another project that asks for it again waits although it has a value
        for waiting in [true, false] {
            if waiting {
                setup
                    .test_host
                    .set_pending_secret("GITHUB_TOKEN", "/vault/B");
            } else {
                setup.test_host.clear_pending_secret("GITHUB_TOKEN");
            }
            let listed = to_json(client.call_empty("secrets.list").await.unwrap());
            assert_eq!(
                listed,
                serde_json::json!([{"name": "GITHUB_TOKEN", "set": true, "waiting": waiting}])
            );
            assert!(!listed.to_string().contains(sentinel));
        }
        let second = "sentinel-second-Zq93-value";
        client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("GITHUB_TOKEN".into())),
                    ("value", rmpv::Value::String(second.into())),
                ]),
            )
            .await
            .unwrap();
        let raw: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(setup.data_dir.join(crate::serve::secrets::SECRETS_FILE))
                .unwrap(),
        )
        .unwrap();
        let doc: serde_json::Value =
            serde_json::from_str(raw["secrets:v2"].as_str().unwrap()).unwrap();
        assert_eq!(
            doc["agent_projects"]["GITHUB_TOKEN"],
            serde_json::json!(["/vault/A"])
        );
        assert_eq!(
            host_secrets
                .values_for(
                    &crate::pysandbox::secrets::CONSUMER,
                    Some("/vault/B"),
                    &["GITHUB_TOKEN".into()],
                )
                .unwrap()
                .refused,
            ["GITHUB_TOKEN"]
        );
        assert_eq!(
            host_secrets
                .values_for(
                    &crate::pysandbox::secrets::CONSUMER,
                    Some("/vault/A"),
                    &["GITHUB_TOKEN".into()],
                )
                .unwrap()
                .values
                .0
                .get("GITHUB_TOKEN")
                .map(String::as_str),
            Some(second)
        );
        // and deletable; an undeclared name stays unknown
        client
            .call(
                "secrets.delete",
                map_args(vec![("name", rmpv::Value::String("GITHUB_TOKEN".into()))]),
            )
            .await
            .unwrap();
        assert_eq!(
            to_json(client.call_empty("secrets.list").await.unwrap()),
            serde_json::json!([])
        );
        let err = client
            .call(
                "secrets.put",
                map_args(vec![
                    ("name", rmpv::Value::String("undeclared-token".into())),
                    ("value", rmpv::Value::String(sentinel.into())),
                ]),
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, ControlErrorCode::InvalidArgs);
        assert_eq!(err.message, "unknown secret name");
        setup.shutdown().await;
    });
}

#[test]
fn per_peer_throttle_counts_failures_in_a_sliding_window_with_a_peer_cap() {
    use std::net::{IpAddr, Ipv4Addr};
    use std::time::{Duration, Instant};
    let ip = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1));
    let other = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2));
    let t0 = Instant::now();
    let window = Duration::from_secs(60);
    let mut th = Throttle::new(window, 5, 2);
    for i in 0..4 {
        assert!(!th.record_failure(ip, t0 + Duration::from_secs(i)));
        assert!(!th.is_blocked(ip, t0 + Duration::from_secs(i)));
    }
    assert!(th.record_failure(ip, t0 + Duration::from_secs(4)));
    assert!(th.is_blocked(ip, t0 + Duration::from_secs(4)));
    assert!(th.is_blocked(ip, t0 + Duration::from_secs(59)));
    assert!(
        !th.is_blocked(ip, t0 + window),
        "failures outside the one-minute window no longer count"
    );
    // a success clears the peer's record
    let mut cleared = Throttle::new(window, 5, 2);
    for i in 0..4 {
        assert!(!cleared.record_failure(ip, t0 + Duration::from_secs(i)));
    }
    cleared.record_success(ip);
    for i in 0..4 {
        assert!(!cleared.record_failure(ip, t0 + Duration::from_secs(10 + i)));
    }
    assert!(cleared.record_failure(ip, t0 + Duration::from_secs(14)));
    // old failures do not add up with new ones
    let mut spread = Throttle::new(window, 5, 2);
    for _ in 0..4 {
        assert!(!spread.record_failure(ip, t0));
    }
    assert!(!spread.record_failure(ip, t0 + window + Duration::from_secs(1)));
    assert!(!spread.is_blocked(ip, t0 + window + Duration::from_secs(1)));
    // the peer cap evicts the least recently failing peer
    let mut capped = Throttle::new(window, 1, 2);
    assert!(capped.record_failure(ip, t0));
    assert!(capped.record_failure(other, t0 + Duration::from_secs(1)));
    let third = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 3));
    assert!(capped.record_failure(third, t0 + Duration::from_secs(2)));
    assert!(!capped.is_blocked(ip, t0 + Duration::from_secs(2)));
    assert!(capped.is_blocked(other, t0 + Duration::from_secs(2)));
    assert!(capped.is_blocked(third, t0 + Duration::from_secs(2)));
}

#[test]
fn server_limits_failed_pairing_attempts_but_never_locks_out_a_paired_device() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        for _ in 0..5 {
            let error = ControlClient::connect(
                setup.addr,
                &setup.identity.pin,
                &setup.identity.host_id,
                Hello::with_pair_code("new-device", "New", "AAAAAAAA-AAAAAAAA"),
                Duration::from_secs(3),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ControlErrorCode::Unauthorized);
            assert_eq!(error.message, "unauthorized");
        }
        // the sixth pairing attempt from the same peer address is refused (the throttle is
        // on pairing codes only)
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("new-device", "New", "AAAAAAAA-AAAAAAAA"),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unavailable, "{error:?}");
        assert_eq!(error.message, "too many failed pairing attempts");
        // an already-paired device behind the same address is NOT locked out
        let Connected::Welcome { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        setup.shutdown().await;
    });
}

#[test]
fn a_pairing_attempt_at_the_cap_reports_it_and_keeps_the_code_usable() {
    rt().block_on(async {
        let setup = setup().await;
        for i in 0..devices::MAX_DEVICES {
            devices::add(
                &setup.data_dir,
                &format!("d{i}"),
                "Desk",
                &devices::new_token(),
                i as u64,
            )
            .unwrap();
        }
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("new-device", "New", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unavailable);
        assert_eq!(error.message, "too many paired devices");
        assert!(
            pairing::pairing_path(&setup.data_dir).exists(),
            "the code is restored after the cap refusal"
        );
        assert!(pairing::verify_and_consume(&setup.data_dir, &issued.code, setup.now()).is_ok());

        // replacing an existing device at the cap is allowed and consumes the code
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued {
            issued: pair_issued,
            ..
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("d0", "Replaced", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected PairIssued");
        };
        assert_eq!(pair_issued.token.len(), 64);
        let list = devices::list(&setup.data_dir).unwrap();
        assert_eq!(list.len(), devices::MAX_DEVICES);
        assert_eq!(list[0].device_id, "d0");
        assert_eq!(list[0].name, "Replaced");
        assert!(!pairing::pairing_path(&setup.data_dir).exists());
        setup.shutdown().await;
    });
}

#[test]
fn a_device_store_failure_restores_the_pairing_code() {
    rt().block_on(async {
        let setup = setup().await;
        let control = setup.data_dir.join("control");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::write(control.join(devices::DEVICES_FILE), b"{not json").unwrap();
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-1", "Desk", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Internal);
        assert!(
            pairing::pairing_path(&setup.data_dir).exists(),
            "the code stays usable after the device store failed"
        );
        assert!(pairing::verify_and_consume(&setup.data_dir, &issued.code, setup.now()).is_ok());
        setup.shutdown().await;
    });
}

#[test]
fn an_invalid_pair_device_id_is_unauthorized_and_leaves_the_code_active() {
    rt().block_on(async {
        let setup = setup().await;
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        for id in ["bad id!", host_device.as_str()] {
            let hello = Hello::with_pair_code(id, "Desk", &issued.code);
            let error = connect_hello(&setup, hello).await.unwrap_err();
            assert_eq!(error.code, ControlErrorCode::Unauthorized);
            assert_eq!(error.message, "unauthorized");
            assert!(pairing::pairing_path(&setup.data_dir).exists());
        }
        let Connected::PairIssued { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-1", "Desk", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected PairIssued");
        };
        setup.shutdown().await;
    });
}

#[test]
fn a_concurrent_double_pair_allows_exactly_one_device() {
    rt().block_on(async {
        let setup = setup().await;
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let a = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-a", "A", &issued.code),
            Duration::from_secs(3),
        );
        let b = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-b", "B", &issued.code),
            Duration::from_secs(3),
        );
        let (ra, rb) = tokio::join!(a, b);
        let wins = [ra.as_ref().is_ok(), rb.as_ref().is_ok()]
            .into_iter()
            .filter(|ok| *ok)
            .count();
        assert_eq!(wins, 1, "exactly one concurrent pair succeeds");
        for result in [ra, rb] {
            if let Err(error) = result {
                assert_eq!(error.code, ControlErrorCode::Unauthorized);
            }
        }
        let list = devices::list(&setup.data_dir).unwrap();
        assert_eq!(list.len(), 1);
        assert!(matches!(list[0].device_id.as_str(), "desk-a" | "desk-b"));
        assert!(!pairing::pairing_path(&setup.data_dir).exists());
        setup.shutdown().await;
    });
}

#[test]
fn revoking_a_device_ends_its_live_session_and_other_paired_devices_keep_working() {
    rt().block_on(async {
        let setup = setup().await;
        let first = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued {
            client: mut client_a,
            ..
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-a", "A", &first.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected PairIssued");
        };
        let second = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued {
            client: mut client_b,
            ..
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-b", "B", &second.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected PairIssued");
        };

        let revoked = client_b
            .call(
                "devices.revoke",
                map_args(vec![("deviceId", rmpv::Value::String("desk-a".into()))]),
            )
            .await
            .unwrap();
        assert_eq!(to_json(revoked), serde_json::json!({}));

        let error = client_a.call_empty("host.info").await.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert_eq!(error.message, "unauthorized");
        assert!(
            client_a.ping().await.is_err(),
            "the revoked session is closed"
        );

        // the still-paired device keeps working and revoke stays idempotent
        assert_eq!(
            to_json(client_b.call_empty("host.info").await.unwrap())["deviceId"],
            crate::device::existing_id(&setup.data_dir).unwrap()
        );
        let again = client_b
            .call(
                "devices.revoke",
                map_args(vec![("deviceId", rmpv::Value::String("desk-a".into()))]),
            )
            .await
            .unwrap();
        assert_eq!(to_json(again), serde_json::json!({}));
        setup.shutdown().await;
    });
}

#[test]
fn a_revoked_device_that_only_pings_is_refused_on_the_next_ping() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-ping", "Ping", &token, 1).unwrap();
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Hello(Hello::with_token("desk-ping", "Ping", &token)),
        )
        .await
        .unwrap();
        let first = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first, ControlFrame::Welcome(_)));
        // Ping keeps the session alive before revocation.
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Ping(super::protocol::Ping { nonce: 1 }),
        )
        .await
        .unwrap();
        let pong = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pong, ControlFrame::Pong(Pong { nonce: 1 }));
        devices::revoke(&setup.data_dir, "desk-ping").unwrap();
        // The next Ping alone ends the revoked session with one unauthorized reply and close.
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Ping(super::protocol::Ping { nonce: 2 }),
        )
        .await
        .unwrap();
        let reply = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        let ControlFrame::Reply(Reply {
            id,
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(id, 0);
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert_eq!(error.message, "unauthorized");
        assert!(protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .is_none());
        setup.shutdown().await;
    });
}

#[test]
fn revoking_and_repairing_the_same_device_id_does_not_revive_the_old_session() {
    rt().block_on(async {
        let setup = setup().await;
        let first = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued {
            client: mut old,
            issued: old_issued,
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-same", "Desk 1", &first.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected PairIssued");
        };
        old.ping().await.unwrap();
        devices::revoke(&setup.data_dir, "desk-same").unwrap();
        let second = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued {
            client: mut fresh,
            issued: fresh_issued,
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("desk-same", "Desk 2", &second.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected PairIssued");
        };
        assert_ne!(old_issued.token, fresh_issued.token);
        // The old session authenticated with the old token hash: it is refused and closed.
        let error = old.call_empty("host.info").await.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert_eq!(error.message, "unauthorized");
        assert!(old.ping().await.is_err());
        // The re-paired session works normally.
        assert_eq!(
            to_json(fresh.call_empty("host.info").await.unwrap())["deviceId"],
            crate::device::existing_id(&setup.data_dir).unwrap()
        );
        setup.shutdown().await;
    });
}

#[test]
fn the_fifth_failed_pairing_is_counted_before_the_refusal_is_read() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        for _ in 0..4 {
            let error = ControlClient::connect(
                setup.addr,
                &setup.identity.pin,
                &setup.identity.host_id,
                Hello::with_pair_code("new-device", "New", "AAAAAAAA-AAAAAAAA"),
                Duration::from_secs(3),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ControlErrorCode::Unauthorized);
        }
        // Send the 5th bad pairing Hello and never read its refusal: the peer is blocked
        // for pairing anyway.
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Hello(Hello::with_pair_code(
                "new-device",
                "New",
                "AAAAAAAA-AAAAAAAA",
            )),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("new-device", "New", "AAAAAAAA-AAAAAAAA"),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unavailable, "{error:?}");
        // the paired device token still connects
        let Connected::Welcome { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        drop(stream);
        setup.shutdown().await;
    });
}

async fn first_frame_refusal(setup: &Setup, frame: ControlFrame) -> ControlError {
    let cfg = tls::client_config(&setup.identity.pin).unwrap();
    let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
    let mut stream = tokio_rustls::TlsConnector::from(cfg)
        .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
        .await
        .unwrap();
    protocol::write_frame(&mut stream, &frame).await.unwrap();
    let reply = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
        .await
        .unwrap()
        .unwrap();
    let ControlFrame::Reply(Reply {
        id,
        to,
        outcome: Err(error),
    }) = reply
    else {
        panic!("expected an error reply");
    };
    assert_eq!(id, 0);
    assert_eq!(to, super::protocol::ReplyTo::Call);
    assert!(
        protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .is_none(),
        "the refusal closes the connection"
    );
    error
}

#[test]
fn a_non_hello_first_frame_is_refused_without_tripping_the_pairing_throttle() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        for _ in 0..5 {
            let error = first_frame_refusal(
                &setup,
                ControlFrame::Ping(super::protocol::Ping { nonce: 1 }),
            )
            .await;
            assert_eq!(error.code, ControlErrorCode::Unauthorized);
            assert_eq!(error.message, "unauthorized");
        }
        // non-Hello frames do not count as pairing failures: a valid pairing still works and a
        // wrong pairing code is the first counted failure (Unauthorized, not blocked)
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("new-device", "New", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected PairIssued");
        };
        let error = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("other-device", "Other", "AAAAAAAA-AAAAAAAA"),
            Duration::from_secs(3),
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized, "{error:?}");
        setup.shutdown().await;
    });
}

#[test]
fn a_malformed_hello_credential_shape_does_not_trip_the_pairing_throttle() {
    rt().block_on(async {
        let setup = setup().await;
        for i in 0..5 {
            let hello = if i % 2 == 0 {
                Hello {
                    token: Some("a".into()),
                    pair_code: Some("B".into()),
                    ..Hello::with_token("desk-1", "Desk", "")
                }
            } else {
                Hello {
                    token: None,
                    pair_code: None,
                    ..Hello::with_token("desk-1", "Desk", "")
                }
            };
            let error = first_frame_refusal(&setup, ControlFrame::Hello(hello)).await;
            assert_eq!(error.code, ControlErrorCode::InvalidArgs);
        }
        // no pairing failures were counted: a pairing code still works
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_pair_code("new-device", "New", &issued.code),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected PairIssued");
        };
        setup.shutdown().await;
    });
}

#[test]
fn post_auth_stray_pong_and_answer_frames_are_ignored() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Hello(Hello::with_token("desk-1", "Desk", &token)),
        )
        .await
        .unwrap();
        let first = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(first, ControlFrame::Welcome(_)));
        for stray in [
            ControlFrame::Pong(Pong { nonce: 1 }),
            ControlFrame::Event(super::protocol::Event {
                id: 1,
                seq: 1,
                event: rmpv::Value::Nil,
            }),
            ControlFrame::Subscribed(super::protocol::Subscribed {
                id: 1,
                snapshot: rmpv::Value::Nil,
            }),
            ControlFrame::Unsubscribe(super::protocol::Unsubscribe { id: 1 }),
        ] {
            protocol::write_frame(&mut stream, &stray).await.unwrap();
        }
        protocol::write_frame(
            &mut stream,
            &ControlFrame::Ping(super::protocol::Ping { nonce: 9 }),
        )
        .await
        .unwrap();
        let pong = protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(pong, ControlFrame::Pong(Pong { nonce: 9 }));
        setup.shutdown().await;
    });
}

#[test]
fn client_wait_loops_share_one_overall_deadline_under_a_ping_flood() {
    let _g = crate::device::GlobalsGuard::new();
    rt().block_on(async {
        for method in ["call", "ping", "subscribe"] {
            let dir = tempfile::tempdir().unwrap();
            let id = identity::load_or_create(dir.path()).unwrap();
            let server_cfg = tls::server_config(&id.cert_der, &id.key_der).unwrap();
            let acceptor = tokio_rustls::TlsAcceptor::from(server_cfg);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let host_id = id.host_id.clone();
            let server_host_id = host_id.clone();
            let pin = id.pin.clone();
            let server = tokio::spawn(async move {
                let (tcp, _) = listener.accept().await.unwrap();
                let stream = acceptor.accept(tcp).await.unwrap();
                let (mut rd, mut wr) = tokio::io::split(stream);
                let _hello = protocol::read_frame(&mut rd, MAX_CONTROL_FRAME_BYTES)
                    .await
                    .unwrap();
                protocol::write_frame(
                    &mut wr,
                    &ControlFrame::Welcome(super::protocol::Welcome {
                        v: super::PROTOCOL_VERSION,
                        host_id: server_host_id,
                        host_name: "Flood".into(),
                        host_version: "0".into(),
                        device_id: "host-device".into(),
                        paired: true,
                    }),
                )
                .await
                .unwrap();
                let mut nonce = 1u64;
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    if protocol::write_frame(&mut wr, &ControlFrame::Ping(Ping { nonce }))
                        .await
                        .is_err()
                    {
                        break;
                    }
                    nonce += 1;
                }
            });
            let timeout = Duration::from_millis(250);
            let Connected::Welcome { mut client, .. } = ControlClient::connect(
                addr,
                &pin,
                &host_id,
                Hello::with_token("d", "D", "t"),
                timeout,
            )
            .await
            .unwrap() else {
                panic!("expected Welcome");
            };
            let started = std::time::Instant::now();
            let error = match method {
                "call" => client.call_empty("host.info").await.unwrap_err(),
                "ping" => client.ping().await.unwrap_err(),
                "subscribe" => client.subscribe("follow", empty_args()).await.unwrap_err(),
                _ => unreachable!(),
            };
            assert_eq!(error.code, ControlErrorCode::Timeout, "{method}: {error:?}");
            let elapsed = started.elapsed();
            assert!(
                elapsed >= Duration::from_millis(150) && elapsed < Duration::from_secs(2),
                "{method}: the overall deadline fired at {elapsed:?}"
            );
            server.abort();
        }
    });
}

/// `host.info` reports the detected versions for fixture binaries in the host bin dir (not a
/// vacuous field check: missing binaries omit `version`).
#[test]
fn host_info_reports_installed_agent_versions_from_fixture_binaries() {
    rt().block_on(async {
        let setup = setup().await;
        let identity = crate::spawn_identity::tests_support::host_identity(&setup.data_dir);
        crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
        setup.test_host.set_spawn_identity(identity.clone());
        let claude = identity.bin_dir.join("claude");
        crate::test_script::write_program(&claude, "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo '2.1.325 (Claude Code)'; exit 0; fi\necho '{\"loggedIn\":false,\"authMethod\":\"none\"}'\n");
        let opencode = identity.bin_dir.join("opencode");
        crate::test_script::write_program(&opencode, &format!("#!/bin/sh\necho '{OPENCODE_MIN}'\n"));
        let reply = dispatch_endpoint(
            commands::find("host.info").unwrap(),
            &setup.host,
            "desk-42",
            empty_args(),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        let info = to_json(reply);
        let agents = info["agents"].as_array().unwrap();
        let claude = agents.iter().find(|a| a["backend"] == "claude").unwrap();
        assert_eq!(claude["installed"], true);
        assert_eq!(claude["version"], "2.1.325");
        let opencode = agents.iter().find(|a| a["backend"] == "opencode").unwrap();
        assert_eq!(opencode["installed"], true);
        assert_eq!(opencode["version"], OPENCODE_MIN);
        setup.shutdown().await;
    });
}

/// Malformed credential values are rejected before storing; valid ones reach `credentials.status`.
#[test]
fn credentials_put_validates_values_before_storing() {
    use crate::ipc::Host as IpcHost;
    rt().block_on(async {
        let setup = setup().await;
        setup
            .test_host
            .set_spawn_identity(crate::spawn_identity::tests_support::host_identity(
                &setup.data_dir,
            ));
        let put = |backend: &str, kind: &str, value: &str| {
            let args = map_args(vec![
                ("backend", rmpv::Value::String(backend.into())),
                ("kind", rmpv::Value::String(kind.into())),
                ("value", rmpv::Value::String(value.into())),
            ]);
            dispatch_endpoint(
                commands::find("credentials.put").unwrap(),
                &setup.host,
                "desk-42",
                args,
                Duration::from_secs(5),
            )
        };
        let invalid = [
            ("opencode", "auth-export", "not json"),
            ("opencode", "auth-export", "[]"),
            ("opencode", "auth-export", "\"x\""),
            ("claude", "oauth-token", "stray output line"),
            ("claude", "oauth-token", "sk-ant-"),
            ("claude", "oauth-token", "sk-ant-has space"),
            ("claude", "oauth-token", "   "),
            ("claude", "oauth-token", "\n\t"),
        ];
        for (backend, kind, value) in invalid {
            let err = put(backend, kind, value).await.unwrap_err();
            assert_eq!(
                err.code,
                ErrorCode::InvalidArgs,
                "{backend}/{kind}/{value:?}"
            );
        }
        // M8: an export over the 2048-byte store cap is invalid_args naming the limit, never stored
        let big = format!("{{\"providers\":{{\"x\":\"{}\"}}}}", "a".repeat(3000));
        let err = put("opencode", "auth-export", &big).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgs);
        assert!(err.message.contains("2048"), "{}", err.message);
        // N8: an over-2048 Claude token is invalid_args naming the limit too
        let big_token = format!("sk-ant-{}", "a".repeat(2049 - "sk-ant-".len()));
        let err = put("claude", "oauth-token", &big_token).await.unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgs);
        assert!(err.message.contains("2048"), "{}", err.message);
        let secrets = IpcHost::secrets(setup.host.as_ref()).unwrap();
        assert!(secrets
            .feature_get(commands::CREDENTIAL_OPENCODE_KEY)
            .unwrap()
            .is_none());
        assert!(secrets
            .feature_get(commands::CREDENTIAL_CLAUDE_KEY)
            .unwrap()
            .is_none());
        put("opencode", "auth-export", "{\"providers\":{}}")
            .await
            .unwrap();
        assert_eq!(
            secrets
                .feature_get(commands::CREDENTIAL_OPENCODE_KEY)
                .unwrap()
                .as_deref(),
            Some("{\"providers\":{}}")
        );
        put("claude", "oauth-token", "sk-ant-oat01-abc")
            .await
            .unwrap();
        assert_eq!(
            secrets
                .feature_get(commands::CREDENTIAL_CLAUDE_KEY)
                .unwrap()
                .as_deref(),
            Some("sk-ant-oat01-abc")
        );
        // surrounding whitespace is trimmed before storing, never injected as part of the token
        put("claude", "oauth-token", "  sk-ant-oat01-ws \n")
            .await
            .unwrap();
        assert_eq!(
            secrets
                .feature_get(commands::CREDENTIAL_CLAUDE_KEY)
                .unwrap()
                .as_deref(),
            Some("sk-ant-oat01-ws")
        );
        setup.shutdown().await;
    });
}

/// An OpenCode auth import that exits non-zero is an error on `credentials.put` and
/// `agents.update`, and `credentials.status` stays unconfigured until an import succeeds.
#[test]
fn opencode_import_failures_are_errors_and_status_stays_unconfigured() {
    rt().block_on(async {
        let setup = setup().await;
        let identity =
            crate::spawn_identity::tests_support::host_identity(&setup.data_dir);
        crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
        setup.test_host.set_spawn_identity(identity.clone());
        let flag = setup.data_dir.join("import-fails");
        std::fs::write(&flag, b"fail").unwrap();
        let opencode = identity.bin_dir.join("opencode");
        crate::test_script::write_program(&opencode, &format!(
                "#!/bin/sh\nif [ \"$1 $2\" = \"auth import\" ]; then\n  cat >/dev/null\n  if [ -e '{}' ]; then exit 1; fi\n  exit 0\nfi\nif [ \"$1\" = \"upgrade\" ]; then\n  cp \"$0\" \"$0.new\" && printf '\\n# upgraded\\n' >> \"$0.new\" && chmod 0755 \"$0.new\" && mv \"$0.new\" \"$0\"\n  exit 0\nfi\necho '{}'\n",
                flag.display(),
                OPENCODE_MIN
            ));
        // each command has the time it has on a server: a scanned Mac takes a second and more for
        // every program one of them starts, and they start several
        let call = |cmd: &'static str, args: Vec<(&'static str, rmpv::Value)>| {
            let command = commands::find(cmd).unwrap();
            let limit = command.descriptor().timeout;
            dispatch_endpoint(command, &setup.host, "desk-42", map_args(args), limit)
        };
        let backend = || ("backend", rmpv::Value::String("opencode".into()));
        let put = || {
            call(
                "credentials.put",
                vec![
                    backend(),
                    ("kind", rmpv::Value::String("auth-export".into())),
                    ("value", rmpv::Value::String("{\"providers\":{}}".into())),
                ],
            )
        };
        let update = || call("agents.update", vec![backend()]);
        let status = || async {
            let reply = call("credentials.status", vec![backend()]).await.unwrap();
            to_json(reply)["configured"].as_bool().unwrap()
        };
        let err = put().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal, "{}", err.message);
        assert!(err.message.contains("auth import failed"), "{}", err.message);
        assert!(!status().await, "stored but not imported is not configured");

        // what it can run follows its login and its program: the kept list goes with each change
        let keep = || {
            let model = serde_json::json!({"id": "a/b", "label": "B", "supportsEffort": false, "effortLevels": []});
            let list = [serde_json::from_value(model).unwrap()];
            crate::agent::model_cache::write(&setup.data_dir, "opencode", &list).unwrap();
        };
        let kept = || crate::agent::model_cache::read(&setup.data_dir, "opencode").is_some();
        keep();
        assert!(kept());

        std::fs::remove_file(&flag).unwrap();
        put().await.unwrap();
        assert!(status().await, "a successful import is configured");
        assert!(!kept());
        keep();

        std::fs::write(&flag, b"fail").unwrap();
        let err = update().await.unwrap_err();
        assert_eq!(err.code, ErrorCode::Internal, "{}", err.message);
        assert!(err.message.contains("could not be imported"), "{}", err.message);
        assert!(!status().await, "a failed re-import clears configured");
        assert!(!kept(), "the program is a new one all the same");

        std::fs::remove_file(&flag).unwrap();
        let reply = update().await.unwrap();
        assert_eq!(to_json(reply)["version"], OPENCODE_MIN);
        assert!(status().await);
        keep();
        let _ = call("credentials.delete", vec![backend()]).await;
        assert!(!kept());
        setup.shutdown().await;
    });
}

#[test]
fn idle_tcp_connections_do_not_starve_a_paired_device() {
    rt().block_on(async {
        let limits = ServerLimits {
            hello_timeout: Duration::from_millis(800),
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        // 16 idle TCP connections (no TLS, no Hello) must not take a session slot
        let mut idle = Vec::new();
        for _ in 0..16 {
            idle.push(tokio::net::TcpStream::connect(setup.addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        let Connected::Welcome { .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        drop(idle);
        setup.shutdown().await;
    });
}

#[test]
fn a_first_frame_over_the_pre_auth_cap_is_refused_before_its_payload_is_read() {
    rt().block_on(async {
        let setup = setup().await;
        use tokio::io::AsyncWriteExt;
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut stream = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        // declare a payload over the 4 KiB pre-auth cap and send no payload at all
        stream
            .write_all(&((PRE_AUTH_FRAME_BYTES + 1) as u32).to_le_bytes())
            .await
            .unwrap();
        let reply = tokio::time::timeout(
            Duration::from_secs(2),
            protocol::read_frame(&mut stream, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        .expect("the refusal arrives before the payload is read")
        .unwrap()
        .unwrap();
        let ControlFrame::Reply(Reply {
            outcome: Err(error),
            ..
        }) = reply
        else {
            panic!("expected an error reply");
        };
        assert_eq!(error.code, ControlErrorCode::TooLarge);
        assert_eq!(error.message, "the frame is too large");
        setup.shutdown().await;
    });
}

#[test]
fn an_unread_large_reply_releases_the_slot_within_the_write_deadline_and_on_revoke() {
    rt().block_on(async {
        let limits = ServerLimits {
            max_connections: 1,
            write_timeout: Duration::from_millis(250),
            ..ServerLimits::default()
        };
        // a large host.info version makes the reply larger than the socket buffers
        let big_version = "v".repeat(1_000_000);
        let setup = setup_with(limits, &big_version).await;
        let token_a = devices::new_token();
        let token_b = devices::new_token();
        devices::add(&setup.data_dir, "desk-a", "A", &token_a, 1).unwrap();
        devices::add(&setup.data_dir, "desk-b", "B", &token_b, 2).unwrap();
        // desk-a authenticates, asks host.info and never reads the huge reply
        let cfg = tls::client_config(&setup.identity.pin).unwrap();
        let tcp = tokio::net::TcpStream::connect(setup.addr).await.unwrap();
        let mut blocked = tokio_rustls::TlsConnector::from(cfg)
            .connect(tls::server_name(&setup.identity.host_id).unwrap(), tcp)
            .await
            .unwrap();
        protocol::write_frame(
            &mut blocked,
            &ControlFrame::Hello(Hello::with_token("desk-a", "A", &token_a)),
        )
        .await
        .unwrap();
        let welcome = protocol::read_frame(&mut blocked, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(welcome, ControlFrame::Welcome(_)));
        protocol::write_frame(
            &mut blocked,
            &ControlFrame::Call(super::protocol::Call {
                id: 1,
                cmd: "host.info".into(),
                args: rmpv::Value::Map(Vec::new()),
            }),
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        // revoking the device frees its slot despite the unread reply
        devices::revoke(&setup.data_dir, "desk-a").unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let connected = loop {
            match ControlClient::connect(
                setup.addr,
                &setup.identity.pin,
                &setup.identity.host_id,
                Hello::with_token("desk-b", "B", &token_b),
                Duration::from_secs(2),
            )
            .await
            {
                Ok(Connected::Welcome { .. }) => break true,
                Ok(_) => break false,
                Err(_) if tokio::time::Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Err(_) => break false,
            }
        };
        assert!(
            connected,
            "the unread reply kept the only session slot after revoke"
        );
        drop(blocked);
        setup.shutdown().await;
    });
}

// ----- server mode phase 8: follow / chat / ownership control rows -----

fn fixture_note() -> (String, String) {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../tests/fixtures/agent-chat-notes/basic.md"),
    )
    .unwrap();
    let meta = crate::agent::chat_store::meta_from_text(&text)
        .unwrap()
        .unwrap();
    (meta.chat_id, text)
}

fn host_owned_note(setup: &Setup, owner: &str) -> String {
    let (chat_id, text) = fixture_note();
    std::fs::create_dir_all(setup._vault.join("Projects/Demo")).unwrap();
    crate::agent::chat_store::save(&setup._vault, &chat_id, &text, None).unwrap();
    crate::agent::chat_store::claim_if_unowned(
        &setup._vault,
        &chat_id,
        owner,
        setup.now() as i64,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap();
    chat_id
}

fn wire<T: serde::Serialize>(args: &T) -> rmpv::Value {
    crate::ipc::protocol::to_wire(args).unwrap()
}

async fn call_cmd(
    setup: &Setup,
    cmd: &str,
    device: &str,
    args: rmpv::Value,
) -> Result<rmpv::Value, crate::ipc::protocol::IpcError> {
    let endpoint = commands::find(cmd).unwrap();
    dispatch_endpoint(
        endpoint,
        &setup.host,
        device,
        args,
        endpoint.descriptor().timeout,
    )
    .await
}

#[test]
fn ownership_and_follow_descriptors_cover_their_handlers() {
    let timeout = |name: &str| commands::find(name).unwrap().descriptor().timeout;
    for name in [
        "follow.subscribe",
        "follow.unsubscribe",
        "chat.read",
        "chat.action",
        "chat.card.view",
        "chat.card.answer",
        "chat.file.put",
        "chat.send",
        "chat.file.drop",
        "chat.file.get",
        "ownership.take",
        "ownership.take_cancel",
        "ownership.give",
    ] {
        let endpoint = commands::find(name).unwrap_or_else(|| panic!("{name} missing"));
        assert_eq!(endpoint.descriptor().feature, None);
    }
    assert!(timeout("ownership.take") >= std::time::Duration::from_secs(185));
}

#[test]
fn follow_snapshot_shape_and_non_owner_refusals() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);

        let reply = call_cmd(
            &setup,
            "follow.subscribe",
            "desk-1",
            wire(&super::protocol::FollowSubscribeArgs {
                chat_id: chat_id.clone(),
                after_seq: None,
                stream: None,
            }),
        )
        .await
        .unwrap();
        let json = to_json(reply.clone());
        assert_eq!(json["chatId"], chat_id);
        assert_eq!(json["ownerDeviceId"], host_device);
        assert_eq!(json["ownerEpoch"], 1);
        assert!(json["summary"].is_object());
        assert_eq!(json["state"], "ended");
        assert_eq!(json["afterSeq"], 0);
        assert_eq!(json["events"].as_array().unwrap().len(), 0);
        assert_eq!(json["resync"], false);

        // a follower ahead of an empty history asks for a resync, answered with the host head (0)
        let ahead = call_cmd(
            &setup,
            "follow.subscribe",
            "desk-1",
            wire(&super::protocol::FollowSubscribeArgs {
                chat_id: chat_id.clone(),
                after_seq: Some(50),
                stream: None,
            }),
        )
        .await
        .unwrap();
        let ahead = to_json(ahead);
        assert_eq!(ahead["resync"], true);
        assert_eq!(ahead["afterSeq"], 0);

        // a non-host-owned chat is refused with bad_request: create a second note in the same
        // vault with another chat id by replacing the fixture id
        let (_, other_text) = fixture_note();
        let other_chat = uuid::Uuid::new_v4().to_string();
        let other_md = other_text.replace(
            &format!("writer-chat-id: {}", chat_id),
            &format!("writer-chat-id: {}", other_chat),
        );
        crate::agent::chat_store::save(&setup._vault, &other_chat, &other_md, None).unwrap();
        crate::agent::chat_store::claim_if_unowned(
            &setup._vault,
            &other_chat,
            "other-device",
            setup.now() as i64,
            &crate::agent::chat_store::Quiet,
        )
        .unwrap();
        for cmd in ["follow.subscribe", "chat.read", "ownership.take"] {
            let args = if cmd == "chat.read" {
                wire(&super::protocol::ChatReadArgs {
                    chat_id: other_chat.clone(),
                })
            } else if cmd == "ownership.take" {
                wire(&super::protocol::OwnershipTakeArgs {
                    chat_id: other_chat.clone(),
                    request_id: None,
                })
            } else {
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: other_chat.clone(),
                    after_seq: None,
                    stream: None,
                })
            };
            let err = call_cmd(&setup, cmd, "desk-1", args).await.unwrap_err();
            assert_eq!(
                err.code,
                crate::ipc::protocol::ErrorCode::BadRequest,
                "{cmd}: {err:?}"
            );
            assert!(err.message.contains("not owned"), "{cmd}: {}", err.message);
        }
        let err = call_cmd(
            &setup,
            "chat.action",
            "desk-1",
            wire(&super::protocol::ChatActionArgs {
                chat_id: other_chat.clone(),
                action: "archive".into(),
                title: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, crate::ipc::protocol::ErrorCode::BadRequest);

        // a missing note is not_found
        let missing = call_cmd(
            &setup,
            "chat.read",
            "desk-1",
            wire(&super::protocol::ChatReadArgs {
                chat_id: uuid::Uuid::new_v4().to_string(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(missing.code, crate::ipc::protocol::ErrorCode::NotFound);

        // a vault that is away is no deleted chat, and the answer names no path
        let away = setup._vault.with_extension("unplugged");
        std::fs::rename(&setup._vault, &away).unwrap();
        std::fs::create_dir(&setup._vault).unwrap();
        let read = wire(&super::protocol::ChatReadArgs {
            chat_id: chat_id.clone(),
        });
        let action = wire(&super::protocol::ChatActionArgs {
            chat_id: chat_id.clone(),
            action: "archive".into(),
            title: None,
        });
        let mut answers = Vec::new();
        for (cmd, args) in [("chat.read", read), ("chat.action", action)] {
            answers.push((
                cmd,
                call_cmd(&setup, cmd, "desk-1", args).await.unwrap_err(),
            ));
        }
        std::fs::remove_dir_all(&setup._vault).unwrap();
        std::fs::rename(&away, &setup._vault).unwrap();
        for (cmd, err) in answers {
            assert_eq!(
                (err.code, err.message.as_str()),
                (
                    crate::ipc::protocol::ErrorCode::Internal,
                    crate::agent::chat_store::VAULT_UNREADABLE
                ),
                "{cmd}"
            );
        }
        setup.shutdown().await;
    });
}

#[test]
fn follow_subscribe_without_after_seq_starts_at_the_published_head() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let sink: crate::agent::session::Sink = std::sync::Arc::new(|_| {});
        let session = crate::agent::transport_tests::open_test_session(
            &sessions,
            crate::serve::SERVE_LABEL,
            &chat_id,
            &setup._vault,
            sink,
        );
        session.log.push(crate::agent::events::AgentEvent::Notice {
            text: "already in the note".into(),
            lasting: false,
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while session.log.head() < 1 {
            assert!(
                std::time::Instant::now() < deadline,
                "the event did not publish"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let head = session.log.head();
        let reply = call_cmd(
            &setup,
            "follow.subscribe",
            "desk-1",
            wire(&super::protocol::FollowSubscribeArgs {
                chat_id: chat_id.clone(),
                after_seq: None,
                stream: None,
            }),
        )
        .await
        .unwrap();
        let json = to_json(reply);
        assert_eq!(json["afterSeq"], head);
        assert_eq!(json["events"].as_array().unwrap().len(), 0, "{json}");
        assert_eq!(json["resync"], false);
        // resuming with an explicit seq still replays the ring
        let resumed = call_cmd(
            &setup,
            "follow.subscribe",
            "desk-1",
            wire(&super::protocol::FollowSubscribeArgs {
                chat_id,
                after_seq: Some(0),
                stream: None,
            }),
        )
        .await
        .unwrap();
        let resumed = to_json(resumed);
        assert_eq!(resumed["events"].as_array().unwrap().len(), 1);
        assert_eq!(resumed["afterSeq"], head);
        setup.shutdown().await;
    });
}

/// What an update of this host asks before it stops it.
#[test]
fn host_info_says_whether_a_turn_is_running() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let ask = || call_cmd(&setup, "host.info", "desk-1", empty_args());
        // no chat ran here yet: a plain no, and asking makes no session store
        assert_eq!(to_json(ask().await.unwrap())["turnRunning"], false);
        let sessions = empty_sessions(&setup);
        assert_eq!(to_json(ask().await.unwrap())["turnRunning"], false);
        let session = crate::agent::transport_tests::open_test_session(
            &sessions,
            crate::serve::SERVE_LABEL,
            &chat_id,
            &setup._vault,
            Arc::new(|_| {}),
        );
        session
            .send(crate::agent::files::Outgoing::text("hello"))
            .unwrap();
        assert_eq!(to_json(ask().await.unwrap())["turnRunning"], true);
        let builds = &setup.test_host.store_builds;
        assert_eq!(builds.load(std::sync::atomic::Ordering::SeqCst), 0);
        setup.shutdown().await;
    });
}

#[test]
fn chat_read_and_actions_on_a_host_owned_chat() {
    let _host = crate::features::HostGuard::host();
    rt().block_on(async {
        let setup = setup().await;
        std::fs::create_dir(setup._vault.join(".writer")).unwrap();
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);

        let read = call_cmd(
            &setup,
            "chat.read",
            "desk-1",
            wire(&super::protocol::ChatReadArgs {
                chat_id: chat_id.clone(),
            }),
        )
        .await
        .unwrap();
        let json = to_json(read);
        assert!(json["markdown"]
            .as_str()
            .unwrap()
            .contains("writer-chat-id"));
        assert_eq!(json["summary"]["owner"], host_device);

        // rename, pin, archive, unarchive, delete
        for (action, title, expect_title) in [
            ("rename", Some("Renamed onsite"), Some("Renamed onsite")),
            ("pin", None, None),
            ("archive", None, None),
            ("unarchive", None, None),
        ] {
            let reply = call_cmd(
                &setup,
                "chat.action",
                "desk-1",
                wire(&super::protocol::ChatActionArgs {
                    chat_id: chat_id.clone(),
                    action: action.into(),
                    title: title.map(str::to_string),
                }),
            )
            .await
            .unwrap();
            let json = to_json(reply);
            if let Some(expected) = expect_title {
                assert_eq!(json["summary"]["title"], expected);
            }
            if action == "archive" {
                assert_eq!(json["summary"]["archived"], true);
            }
            if action == "unarchive" {
                assert_eq!(json["summary"]["archived"], false);
            }
        }
        let note = crate::agent::chat_store::find(&setup._vault, &chat_id)
            .unwrap()
            .unwrap();
        let text = std::fs::read(&note).unwrap();
        let deleted = call_cmd(
            &setup,
            "chat.action",
            "desk-1",
            wire(&super::protocol::ChatActionArgs {
                chat_id: chat_id.clone(),
                action: "delete".into(),
                title: None,
            }),
        )
        .await
        .unwrap();
        assert!(to_json(deleted).get("summary").is_none());
        assert!(crate::agent::chat_store::load(&setup._vault, &chat_id).is_err());
        // it is in the vault's trash, like every other delete on a host, and no chat any more there
        let trash = setup._vault.join(crate::open_folder::OWN_TRASH);
        let kept: Vec<_> = std::fs::read_dir(trash)
            .unwrap()
            .map(|run| run.unwrap().path().join(note.file_name().unwrap()))
            .collect();
        assert_eq!(kept.len(), 1);
        assert_eq!(std::fs::read(&kept[0]).unwrap(), text);
        crate::agent::chat_store::forget_location(&setup._vault, &chat_id);
        assert!(crate::agent::chat_store::is_gone(&setup._vault, &chat_id).unwrap());
        let unknown = call_cmd(
            &setup,
            "chat.action",
            "desk-1",
            wire(&super::protocol::ChatActionArgs {
                chat_id: chat_id.clone(),
                action: "explode".into(),
                title: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(unknown.code, crate::ipc::protocol::ErrorCode::InvalidArgs);
        setup.shutdown().await;
    });
}

#[test]
fn ownership_take_writes_the_requesting_owner_and_give_adopts_idempotently() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);

        let taken = call_cmd(
            &setup,
            "ownership.take",
            "desk-1",
            wire(&super::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: None,
            }),
        )
        .await
        .unwrap();
        let json = to_json(taken.clone());
        let markdown = json["markdown"].as_str().unwrap().to_string();
        let epoch = json["epoch"].as_u64().unwrap() as u32;
        assert_eq!(epoch, 2);
        let meta = crate::agent::chat_store::meta_from_text(&markdown)
            .unwrap()
            .unwrap();
        assert_eq!(meta.owner.as_deref(), Some("desk-1"));
        assert_eq!(meta.owner_epoch, Some(2));
        assert!(markdown.contains("<!-- writer:handoff "));
        assert!(markdown.contains("\"to\":\"desk-1\""));
        // never a session id after a handoff
        assert!(meta.session_id.is_none());
        // the vault note is now desk-1 owned
        let (summary, disk) = crate::agent::chat_store::load(&setup._vault, &chat_id).unwrap();
        assert_eq!(summary.owner.as_deref(), Some("desk-1"));
        assert_eq!(disk, markdown);

        // desk-1 hands it back to the host: write a host-owned note from desk-1 and give it
        let disk_meta = crate::agent::chat_store::meta_from_text(&disk)
            .unwrap()
            .unwrap();
        let expected = crate::agent::chat_store::ExpectedWriter::from_meta(&disk_meta);
        let (handed_back, epoch3) = crate::agent::chat_store::handoff(
            &setup._vault,
            &chat_id,
            &expected,
            &host_device,
            crate::agent::chat_store::HandoffComment {
                from: "desk-1".into(),
                from_name: Some("Desk".into()),
                to: host_device.clone(),
                epoch: 0,
                at: 0,
                source: crate::agent::chat_store::HandoffSource::Replay,
                reason: None,
                summary: "summary".into(),
            },
            setup.now() as i64,
            &crate::agent::chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(epoch3, 3);
        // the in-memory handoff wrote the host-owned note; put desk-1's note back on disk so the
        // give adopts across the lower-epoch fence (and a non-owner caller is refused first)
        std::fs::write(
            crate::agent::chat_store::find(&setup._vault, &chat_id)
                .unwrap()
                .unwrap(),
            &disk,
        )
        .unwrap();
        let disk_before = crate::agent::chat_store::load(&setup._vault, &chat_id)
            .unwrap()
            .1;
        assert_eq!(disk_before, disk);
        // a non-owner paired device cannot overwrite desk-1's chat
        let foreign = call_cmd(
            &setup,
            "ownership.give",
            "desk-2",
            wire(&super::protocol::OwnershipGiveArgs {
                chat_id: chat_id.clone(),
                markdown: handed_back.clone(),
                epoch: epoch3,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            to_json(foreign),
            serde_json::json!({ "accepted": false, "reason": "not-taken" })
        );
        assert_eq!(
            crate::agent::chat_store::load(&setup._vault, &chat_id)
                .unwrap()
                .1,
            disk_before,
            "the note is unchanged by a non-owner give"
        );
        let given = call_cmd(
            &setup,
            "ownership.give",
            "desk-1",
            wire(&super::protocol::OwnershipGiveArgs {
                chat_id: chat_id.clone(),
                markdown: handed_back.clone(),
                epoch: epoch3,
            }),
        )
        .await
        .unwrap();
        assert_eq!(to_json(given), serde_json::json!({ "accepted": true }));
        let (after, after_disk) = crate::agent::chat_store::load(&setup._vault, &chat_id).unwrap();
        assert_eq!(after.owner.as_deref(), Some(host_device.as_str()));
        assert_eq!(after.owner_epoch, Some(3));
        assert_eq!(after_disk, handed_back);

        // idempotent same-epoch replay accepted; different bytes at the same epoch refused
        let again = call_cmd(
            &setup,
            "ownership.give",
            "desk-1",
            wire(&super::protocol::OwnershipGiveArgs {
                chat_id: chat_id.clone(),
                markdown: handed_back.clone(),
                epoch: epoch3,
            }),
        )
        .await
        .unwrap();
        assert_eq!(to_json(again)["accepted"], true);
        let bad = call_cmd(
            &setup,
            "ownership.give",
            "desk-1",
            wire(&super::protocol::OwnershipGiveArgs {
                chat_id: chat_id.clone(),
                markdown: handed_back.replace("writer-chat-title:", "writer-chat-title: x"),
                epoch: epoch3,
            }),
        )
        .await
        .unwrap();
        assert_eq!(
            to_json(bad),
            serde_json::json!({ "accepted": false, "reason": "moved-on" })
        );
        // the host refuses to take a chat it does not own
        // host owns it again after the give, and desk-2 can take it
        let taken2 = call_cmd(
            &setup,
            "ownership.take",
            "desk-2",
            wire(&super::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(to_json(taken2)["epoch"], 4);
        setup.shutdown().await;
    });
}

#[test]
fn ownership_take_conflicts_while_a_handoff_gate_is_held() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let gate = sessions.begin_handoff(&chat_id).expect("gate");
        let err = call_cmd(
            &setup,
            "ownership.take",
            "desk-1",
            wire(&super::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: None,
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.code,
            crate::ipc::protocol::ErrorCode::Conflict,
            "{err:?}"
        );
        drop(gate);
        // released: the take proceeds once and moves ownership
        let reply = call_cmd(
            &setup,
            "ownership.take",
            "desk-1",
            wire(&super::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: None,
            }),
        )
        .await
        .unwrap();
        assert_eq!(to_json(reply)["epoch"], 2);
        setup.shutdown().await;
    });
}

#[test]
fn a_slow_follower_that_fills_its_queue_is_sent_a_resync_snapshot() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        let (sub_id, _snapshot) = client
            .subscribe(
                "follow",
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: None,
                    stream: None,
                }),
            )
            .await
            .unwrap();
        let hub = sessions.follow_hub();
        // do not read: the socket write blocks while the sink fills the 256-event queue
        let big = "x".repeat(64 * 1024);
        for seq in 1..=300u64 {
            hub.publish(&crate::agent::events::AgentEventEnvelope {
                chat_id: chat_id.clone(),
                seq,
                event: crate::agent::events::AgentEvent::Notice {
                    text: big.clone(),
                    lasting: false,
                },
            });
        }
        let mut saw_resync = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            let frame = tokio::time::timeout(Duration::from_secs(5), client.next_frame())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for the resync notice"))
                .unwrap()
                .unwrap();
            match frame {
                ControlFrame::Event(_) => continue,
                ControlFrame::Subscribed(sub) if sub.id == sub_id => {
                    let snap = to_json(sub.snapshot);
                    assert_eq!(snap["resync"], true, "{snap}");
                    saw_resync = true;
                    break;
                }
                other => panic!("unexpected frame while draining: {other:?}"),
            }
        }
        assert!(
            saw_resync,
            "the dropped follower received a resync snapshot"
        );
        setup.shutdown().await;
    });
}

#[test]
fn ownership_request_ask_reaches_a_paired_desktop_and_offline_answers_offline() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        // the ask hub knows no connection until a desktop authenticates
        assert_eq!(
            setup
                .host
                .ask_hub()
                .ask(
                    "desk-1",
                    "ownership.request",
                    serde_json::json!({"chatId": "c"}),
                    Duration::from_millis(50),
                )
                .unwrap_err(),
            super::server::AskError::Offline
        );
        let chat_id = host_owned_note(&setup, &host_device);
        // desktop-owned note on disk
        let (_, text) = crate::agent::chat_store::load(&setup._vault, &chat_id).unwrap();
        let meta = crate::agent::chat_store::meta_from_text(&text)
            .unwrap()
            .unwrap();
        let expected = crate::agent::chat_store::ExpectedWriter::from_meta(&meta);
        let (desk_text, _) = crate::agent::chat_store::handoff(
            &setup._vault,
            &chat_id,
            &expected,
            "desk-1",
            crate::agent::chat_store::HandoffComment {
                from: host_device.clone(),
                from_name: None,
                to: "desk-1".into(),
                epoch: 0,
                at: 0,
                source: crate::agent::chat_store::HandoffSource::Replay,
                reason: None,
                summary: "summary".into(),
            },
            setup.now() as i64,
            &crate::agent::chat_store::Quiet,
        )
        .unwrap();
        let desk_meta = crate::agent::chat_store::meta_from_text(&desk_text)
            .unwrap()
            .unwrap();
        let expected_back = crate::agent::chat_store::ExpectedWriter::from_meta(&desk_meta);
        let (back, back_epoch) = crate::agent::chat_store::handoff(
            &setup._vault,
            &chat_id,
            &expected_back,
            &host_device,
            crate::agent::chat_store::HandoffComment {
                from: "desk-1".into(),
                from_name: None,
                to: host_device.clone(),
                epoch: 0,
                at: 0,
                source: crate::agent::chat_store::HandoffSource::Replay,
                reason: None,
                summary: "summary".into(),
            },
            setup.now() as i64,
            &crate::agent::chat_store::Quiet,
        )
        .unwrap();
        // restore the desktop-owned note: the host must adopt the reply's bytes
        std::fs::write(
            crate::agent::chat_store::find(&setup._vault, &chat_id)
                .unwrap()
                .unwrap(),
            &desk_text,
        )
        .unwrap();
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token).persistent(),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        let hub = setup.host.ask_hub();
        let chat_arg = chat_id.clone();
        let ask_thread = std::thread::spawn(move || {
            hub.ask(
                "desk-1",
                "ownership.request",
                serde_json::json!({
                    "chatId": chat_arg,
                    "hostDeviceId": "host-1",
                    "requester": "host"
                }),
                Duration::from_secs(5),
            )
        });
        let ask = loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), client.next_frame())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match frame {
                ControlFrame::Ask(ask) => break ask,
                ControlFrame::Ping(ping) => {
                    client.pong(ping.nonce).await.unwrap();
                }
                other => panic!("expected Ask, got {other:?}"),
            }
        };
        assert_eq!(ask.cmd, "ownership.request");
        let args = to_json(ask.args);
        assert_eq!(args["chatId"], chat_id);
        assert_eq!(args["requester"], "host");
        client
            .reply_ask(
                ask.id,
                Ok(wire(&serde_json::json!({
                    "accepted": true,
                    "markdown": back,
                    "epoch": back_epoch
                }))),
            )
            .await
            .unwrap();
        let reply = tokio::task::spawn_blocking(move || ask_thread.join().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["accepted"], true);
        assert_eq!(reply["epoch"], back_epoch);
        let markdown = reply["markdown"].as_str().unwrap();
        let summary = crate::agent::chat_store::adopt_owned_handoff(
            &setup._vault,
            &chat_id,
            &host_device,
            markdown,
            back_epoch,
            &crate::agent::chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(summary.owner.as_deref(), Some(host_device.as_str()));
        assert_eq!(summary.owner_epoch, Some(back_epoch));
        assert_eq!(
            crate::agent::chat_store::load(&setup._vault, &chat_id)
                .unwrap()
                .1,
            back
        );
        setup.shutdown().await;
    });
}

#[test]
fn a_one_shot_control_session_does_not_evict_the_persistent_ask_target() {
    rt().block_on(async {
        let setup = setup().await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome {
            client: mut persistent,
            ..
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token).persistent(),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected Welcome");
        };
        // the on-demand one-shot connection `server_test_connection` opens
        let Connected::Welcome {
            client: mut on_demand,
            ..
        } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap()
        else {
            panic!("expected Welcome");
        };
        let info = to_json(on_demand.call_empty("host.info").await.unwrap());
        assert_eq!(info["version"], "9.9.9");
        // the one-shot session is still open here; the ask must still reach the persistent one
        let hub = setup.host.ask_hub();
        let ask_thread = std::thread::spawn(move || {
            hub.ask(
                "desk-1",
                "ownership.request",
                serde_json::json!({
                    "chatId": "c",
                    "hostDeviceId": "h",
                    "requester": "host"
                }),
                Duration::from_secs(5),
            )
        });
        let ask = loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), persistent.next_frame())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match frame {
                ControlFrame::Ask(ask) => break ask,
                ControlFrame::Ping(ping) => {
                    persistent.pong(ping.nonce).await.unwrap();
                }
                other => panic!("expected Ask on the persistent session, got {other:?}"),
            }
        };
        assert_eq!(ask.cmd, "ownership.request");
        persistent
            .reply_ask(ask.id, Ok(wire(&serde_json::json!({"accepted": true}))))
            .await
            .unwrap();
        let reply = tokio::task::spawn_blocking(move || ask_thread.join().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["accepted"], true);
        // closing the one-shot session leaves the persistent Ask target registered
        drop(on_demand);
        tokio::time::sleep(Duration::from_millis(50)).await;
        let hub = setup.host.ask_hub();
        let ask_thread = std::thread::spawn(move || {
            hub.ask(
                "desk-1",
                "ownership.request",
                serde_json::json!({
                    "chatId": "c",
                    "hostDeviceId": "h",
                    "requester": "host"
                }),
                Duration::from_secs(5),
            )
        });
        let ask = loop {
            let frame = tokio::time::timeout(Duration::from_secs(2), persistent.next_frame())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            match frame {
                ControlFrame::Ask(ask) => break ask,
                ControlFrame::Ping(ping) => {
                    persistent.pong(ping.nonce).await.unwrap();
                }
                other => panic!("expected Ask after the one-shot left, got {other:?}"),
            }
        };
        persistent
            .reply_ask(ask.id, Ok(wire(&serde_json::json!({"accepted": true}))))
            .await
            .unwrap();
        let reply = tokio::task::spawn_blocking(move || ask_thread.join().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply["accepted"], true);
        setup.shutdown().await;
    });
}

#[test]
fn chat_read_with_a_closed_vault_answers_vault_not_open() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        setup.test_host.set_vault_open(&setup._vault, false);
        let err = call_cmd(
            &setup,
            "chat.read",
            "desk-1",
            wire(&super::protocol::ChatReadArgs {
                chat_id: chat_id.clone(),
            }),
        )
        .await
        .unwrap_err();
        assert_eq!(
            err.code,
            crate::ipc::protocol::ErrorCode::VaultNotOpen,
            "{err:?}"
        );
        setup.test_host.set_vault_open(&setup._vault, true);
        let ok = call_cmd(
            &setup,
            "chat.read",
            "desk-1",
            wire(&super::protocol::ChatReadArgs { chat_id }),
        )
        .await
        .unwrap();
        assert!(to_json(ok)["markdown"].is_string());
        setup.shutdown().await;
    });
}

#[test]
fn follow_subscription_pushes_events_in_order_and_unsubscribe_stops_them() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        let (sub_id, snapshot) = client
            .subscribe(
                "follow",
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: None,
                    stream: None,
                }),
            )
            .await
            .unwrap();
        let snap = to_json(snapshot);
        assert_eq!(snap["chatId"], chat_id);
        assert_eq!(snap["ownerDeviceId"], host_device);
        assert_eq!(snap["resync"], false);

        let hub = sessions.follow_hub();
        let env = |seq: u64| crate::agent::events::AgentEventEnvelope {
            chat_id: chat_id.clone(),
            seq,
            event: crate::agent::events::AgentEvent::Notice {
                text: format!("event {seq}"),
                lasting: false,
            },
        };
        hub.publish(&env(1));
        let frame = tokio::time::timeout(Duration::from_secs(2), client.next_frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match frame {
            ControlFrame::Event(ev) => {
                assert_eq!(ev.id, sub_id);
                assert_eq!(ev.seq, 1);
                assert_eq!(
                    to_json(ev.event)["type"],
                    "notice",
                    "the event payload is the shared AgentEvent shape"
                );
            }
            other => panic!("expected Event, got {other:?}"),
        }
        hub.publish(&env(2));
        let frame = tokio::time::timeout(Duration::from_secs(2), client.next_frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        match frame {
            ControlFrame::Event(ev) => assert_eq!((ev.id, ev.seq), (sub_id, 2)),
            other => panic!("expected Event, got {other:?}"),
        }
        client.unsubscribe(sub_id).await.unwrap();
        // wait for the server to consume the Unsubscribe frame, then publish again; a ping
        // answer must be the next frame (no stray event)
        hub.publish(&env(3));
        client.ping().await.unwrap();
        // the subscription is gone from the hub (once the frame was handled)
        let mut gone = false;
        for _ in 0..40 {
            if hub.subscriber_count(&chat_id) == 0 {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(gone, "the server removed the hub subscriber");

        // a from-now subscribe: events [], afterSeq head, resync false
        let (_id2, snapshot2) = client
            .subscribe(
                "follow",
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: None,
                    stream: None,
                }),
            )
            .await
            .unwrap();
        let snapshot2 = to_json(snapshot2);
        assert_eq!(snapshot2["resync"], false, "{snapshot2}");
        assert_eq!(snapshot2["events"].as_array().unwrap().len(), 0);
        assert_eq!(snapshot2["afterSeq"], 0);
        setup.shutdown().await;
    });
}

// ----- server mode phase 8 fix round 9: control session multiplexing and follow bounds -----

async fn connected_io(
    setup: &Setup,
    device: &str,
    name: &str,
    token: &str,
) -> crate::control::client::ClientIo {
    let Connected::Welcome { client, .. } = ControlClient::connect(
        setup.addr,
        &setup.identity.pin,
        &setup.identity.host_id,
        Hello::with_token(device, name, token),
        Duration::from_secs(3),
    )
    .await
    .unwrap() else {
        panic!("expected Welcome");
    };
    client.into_io()
}

fn install_slow_opencode(setup: &Setup, seconds: u32, marker: &Path) {
    let identity = crate::spawn_identity::tests_support::host_identity(&setup.data_dir);
    crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
    setup.test_host.set_spawn_identity(identity.clone());
    let opencode = identity.bin_dir.join("opencode");
    let script = format!(
        "#!/bin/sh\nif [ \"$1 $2\" = \"auth import\" ]; then\n  : > '{}'\n  sleep {}\n  cat >/dev/null\n  exit 0\nfi\necho '{}'\n",
        marker.display(),
        seconds,
        OPENCODE_MIN
    );
    crate::test_script::write_program(&opencode, &script);
}

fn slow_open_credential_args() -> rmpv::Value {
    map_args(vec![
        ("backend", rmpv::Value::String("opencode".into())),
        ("kind", rmpv::Value::String("auth-export".into())),
        ("value", rmpv::Value::String("{\"providers\":{}}".into())),
    ])
}

#[test]
fn a_long_call_does_not_block_follow_events_on_the_session() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let marker = setup.dir.path().join("slow-call-started");
        install_slow_opencode(&setup, 2, &marker);
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let io = connected_io(&setup, "desk-1", "Desk", &token).await;
        let mut reader = io.reader;
        let mut writer = io.writer;
        protocol::write_frame(
            &mut writer,
            &ControlFrame::Subscribe(super::protocol::Subscribe {
                id: 1,
                topic: "follow".into(),
                args: wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: None,
                    stream: None,
                }),
            }),
        )
        .await
        .unwrap();
        let subscribed = protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES)
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(subscribed, ControlFrame::Subscribed(ref sub) if sub.id == 1),
            "expected Subscribed, got {subscribed:?}"
        );
        protocol::write_frame(
            &mut writer,
            &ControlFrame::Call(super::protocol::Call {
                id: 2,
                cmd: "credentials.put".into(),
                args: slow_open_credential_args(),
            }),
        )
        .await
        .unwrap();
        // only the fake's own start is waited for: seconds on a busy Mac that scans programs
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the slow call did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        sessions
            .follow_hub()
            .publish(&crate::agent::events::AgentEventEnvelope {
                chat_id: chat_id.clone(),
                seq: 1,
                event: crate::agent::events::AgentEvent::Notice {
                    text: "during the call".into(),
                    lasting: false,
                },
            });
        let mut saw_event = false;
        loop {
            let frame = tokio::time::timeout(
                Duration::from_secs(10),
                protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
            )
            .await
            .expect("a frame arrives")
            .unwrap()
            .unwrap();
            match frame {
                ControlFrame::Event(ev) => {
                    assert_eq!((ev.id, ev.seq), (1, 1));
                    assert!(!saw_event, "duplicate event");
                    saw_event = true;
                }
                ControlFrame::Reply(reply) if reply.id == 2 => {
                    assert!(
                        saw_event,
                        "the follow Event must arrive before the slow call's Reply"
                    );
                    break;
                }
                other => panic!("unexpected frame {other:?}"),
            }
        }
        setup.shutdown().await;
    });
}

#[test]
fn a_long_call_does_not_delay_revocation_of_the_session() {
    rt().block_on(async {
        let setup = setup().await;
        let marker = setup.dir.path().join("slow-revoke-call-started");
        install_slow_opencode(&setup, 3, &marker);
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let io = connected_io(&setup, "desk-1", "Desk", &token).await;
        let mut reader = io.reader;
        let mut writer = io.writer;
        protocol::write_frame(
            &mut writer,
            &ControlFrame::Call(super::protocol::Call {
                id: 2,
                cmd: "credentials.put".into(),
                args: slow_open_credential_args(),
            }),
        )
        .await
        .unwrap();
        // only the fake's own start is waited for: seconds on a busy Mac that scans programs
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while !marker.exists() {
            assert!(
                std::time::Instant::now() < deadline,
                "the slow call did not start"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        devices::revoke(&setup.data_dir, "desk-1").unwrap();
        let started = std::time::Instant::now();
        let mut closed = false;
        while started.elapsed() < Duration::from_secs(2) {
            match tokio::time::timeout(
                Duration::from_millis(500),
                protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
            )
            .await
            {
                Ok(Ok(Some(ControlFrame::Reply(reply)))) if reply.id == 0 => {
                    assert_eq!(
                        reply.outcome.unwrap_err().code,
                        ControlErrorCode::Unauthorized
                    );
                    closed = true;
                    break;
                }
                Ok(Ok(None)) | Ok(Err(_)) => {
                    closed = true;
                    break;
                }
                Ok(Ok(Some(_))) => continue,
                Err(_) => break,
            }
        }
        assert!(
            closed,
            "the revoked session closed while the call was running"
        );
        assert!(
            started.elapsed() < Duration::from_millis(1500),
            "revocation waited on the long call: {:?}",
            started.elapsed()
        );
        setup.shutdown().await;
    });
}

#[test]
fn follow_snapshot_is_bounded_under_the_control_frame_cap_and_resyncs() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let sink: crate::agent::session::Sink = std::sync::Arc::new(|_| {});
        let session = crate::agent::transport_tests::open_test_session(
            &sessions,
            crate::serve::SERVE_LABEL,
            &chat_id,
            &setup._vault,
            sink,
        );
        let big = "x".repeat(8 * 1024);
        let count = 600usize;
        // the card is long out of the events that fit, and still told
        let card = crate::agent::events::AgentEvent::PermissionRequest {
            request_id: "p".into(),
            tool: "Edit".into(),
            display_name: None,
            // alone it is longer than a whole frame
            input: serde_json::json!({
                "content": "x".repeat(crate::control::MAX_CONTROL_FRAME_BYTES)
            }),
            description: None,
            decision_reason: None,
            suggestions: Vec::new(),
            by: None,
            foreign: false,
            tool_call_id: None,
        };
        session.log.push(card.clone());
        for _ in 1..count {
            session.log.push(crate::agent::events::AgentEvent::Notice {
                text: big.clone(),
                lasting: false,
            });
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while session.log.head() < count as u64 {
            assert!(
                std::time::Instant::now() < deadline,
                "the large ring events did not publish"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let reply = call_cmd(
            &setup,
            "follow.subscribe",
            "desk-1",
            wire(&super::protocol::FollowSubscribeArgs {
                chat_id: chat_id.clone(),
                after_seq: Some(0),
                stream: None,
            }),
        )
        .await
        .unwrap();
        let snapshot =
            crate::ipc::protocol::from_wire::<super::protocol::FollowSnapshot>(reply.clone())
                .unwrap();
        assert!(
            snapshot.resync,
            "a trimmed snapshot asks the follower to resync"
        );
        assert_eq!(
            snapshot.open_cards,
            Some(vec![crate::agent::cards::listed_opening(card)])
        );
        assert!(
            snapshot.events.len() < count,
            "the oldest events were dropped: {} of {count}",
            snapshot.events.len()
        );
        assert_eq!(
            snapshot.after_seq,
            snapshot.events.last().unwrap().seq,
            "after_seq is the last included event"
        );
        assert_eq!(snapshot.events.last().unwrap().seq, count as u64);
        assert!(snapshot.events.first().unwrap().seq > 1);
        for frame in [
            ControlFrame::Reply(crate::control::protocol::Reply {
                id: 1,
                to: crate::control::protocol::ReplyTo::Call,
                outcome: Ok(reply.clone()),
            }),
            ControlFrame::Subscribed(super::protocol::Subscribed {
                id: 1,
                snapshot: reply.clone(),
            }),
        ] {
            protocol::encode_frame(&frame).expect("the trimmed snapshot fits the control cap");
        }
        setup.shutdown().await;
    });
}

#[test]
fn a_lagged_followers_failed_resync_snapshot_still_sends_a_resync_subscribed() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = std::sync::Arc::new(crate::agent::session::AgentSessions::with_timing(
            crate::agent::session::Timing::default(),
        ));
        setup
            .test_host
            .set_chat_sessions(std::sync::Arc::clone(&sessions));
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let Connected::Welcome { mut client, .. } = ControlClient::connect(
            setup.addr,
            &setup.identity.pin,
            &setup.identity.host_id,
            Hello::with_token("desk-1", "Desk", &token),
            Duration::from_secs(3),
        )
        .await
        .unwrap() else {
            panic!("expected Welcome");
        };
        let (sub_id, _snapshot) = client
            .subscribe(
                "follow",
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: None,
                    stream: None,
                }),
            )
            .await
            .unwrap();
        // the chat note is gone before the slow follower's queue fills, so the resync
        // follow.subscribe fails (not_found)
        let path = crate::agent::chat_store::find(&setup._vault, &chat_id)
            .unwrap()
            .unwrap();
        std::fs::remove_file(path).unwrap();
        let hub = sessions.follow_hub();
        for seq in 1..=300u64 {
            hub.publish(&crate::agent::events::AgentEventEnvelope {
                chat_id: chat_id.clone(),
                seq,
                event: crate::agent::events::AgentEvent::Notice {
                    text: format!("event {seq}"),
                    lasting: false,
                },
            });
        }
        let mut saw_resync = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        while std::time::Instant::now() < deadline {
            let frame = tokio::time::timeout(Duration::from_secs(5), client.next_frame())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for the failed resync notice"))
                .unwrap()
                .unwrap();
            match frame {
                ControlFrame::Event(_) => continue,
                ControlFrame::Subscribed(sub) if sub.id == sub_id => {
                    let snap = to_json(sub.snapshot);
                    assert_eq!(snap["resync"], true, "{snap}");
                    assert_eq!(snap["events"], serde_json::json!([]));
                    saw_resync = true;
                    break;
                }
                other => panic!("unexpected frame while draining: {other:?}"),
            }
        }
        assert!(
            saw_resync,
            "a failed resync snapshot still surfaces a resync Subscribed"
        );
        setup.shutdown().await;
    });
}

#[test]
// the pairing guard is intentionally held across awaits to block the wrong-code claim
#[allow(clippy::await_holding_lock)]
fn a_wrong_pairing_code_does_not_take_a_session_permit_before_verification() {
    rt().block_on(async {
        let limits = ServerLimits {
            max_connections: 1,
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let token = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &token, 1).unwrap();
        let _issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let addr = setup.addr;
        let pin = setup.identity.pin.clone();
        let host_id = setup.identity.host_id.clone();
        // hold the pairing lock so the wrong-code claim is in flight (blocked before verify)
        let guard = pairing::lock_pairing_for_test();
        let wrong = tokio::spawn(async move {
            ControlClient::connect(
                addr,
                &pin,
                &host_id,
                Hello::with_pair_code("new-device", "New", "AAAAAAAA-AAAAAAAA"),
                Duration::from_secs(3),
            )
            .await
        });
        tokio::time::sleep(Duration::from_millis(500)).await;
        // with max_connections = 1 a paired desktop still connects: the wrong-code claim never
        // held the only session permit
        let paired = tokio::time::timeout(
            Duration::from_secs(3),
            ControlClient::connect(
                setup.addr,
                &setup.identity.pin,
                &setup.identity.host_id,
                Hello::with_token("desk-1", "Desk", &token),
                Duration::from_secs(2),
            ),
        )
        .await
        .expect("the paired connect does not time out")
        .expect("a paired desktop connects while a wrong-code claim is blocked");
        assert!(matches!(paired, Connected::Welcome { .. }));
        drop(guard);
        let wrong = tokio::time::timeout(Duration::from_secs(3), wrong)
            .await
            .expect("the wrong-code attempt finishes after the pairing lock is released")
            .unwrap();
        let error = wrong.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized, "{error:?}");
        setup.shutdown().await;
    });
}

// ----- round 3 fix lane: helpers -----

/// Pair `device` with a fresh token (straight into the store) and return the token.
fn paired_token(setup: &Setup, device: &str) -> String {
    let token = devices::new_token();
    devices::add(&setup.data_dir, device, "Desk", &token, 1).unwrap();
    token
}

async fn connect_hello(setup: &Setup, hello: Hello) -> Result<Connected, protocol::ControlError> {
    ControlClient::connect(
        setup.addr,
        &setup.identity.pin,
        &setup.identity.host_id,
        hello,
        Duration::from_secs(3),
    )
    .await
}

async fn welcomed(setup: &Setup, hello: Hello) -> ControlClient {
    match connect_hello(setup, hello).await {
        Ok(Connected::Welcome { client, .. }) => client,
        other => panic!("expected Welcome, got {other:?}"),
    }
}

/// An update that fails goes back to the old image, which needs the plain secret files: a desktop that
/// connects and asks, as an update does while it checks, removes none of them, and neither does its
/// word while the vault is not open.
#[test]
fn the_plain_secrets_stay_until_the_desktop_keeps_a_server_whose_vault_is_open() {
    use crate::host_secret;
    use crate::plugin_secrets::{MemoryBackend, SecretBackend};
    use crate::serve::secret_move::{take_files, Removal};
    rt().block_on(async {
        let setup = setup().await;
        let data = tempfile::tempdir().unwrap();
        let mut files = vec![data.path().join(crate::serve::secrets::SECRETS_FILE)];
        files.extend(host_secret::ALL.map(|place| data.path().join(place.file)));
        for file in &files {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "{}").unwrap();
        }
        let left = || files.iter().filter(|f| f.exists()).count();
        let store = MemoryBackend::default();
        let open = || Box::new(store.clone()) as Box<dyn SecretBackend>;
        take_files(data.path(), &open, 1).unwrap();
        let removal = Arc::new(Removal::of(data.path()));
        let said = Arc::clone(&removal);
        setup.host.when_accepted(move || said.accept());

        let token = paired_token(&setup, "desk");
        let mut client = welcomed(&setup, Hello::with_token("desk", "Desk", &token)).await;
        client.call_empty("host.info").await.unwrap();
        removal.look(true, 2);
        assert_eq!(left(), 3, "a desktop that connects proves nothing");

        client.call_empty("host.accept").await.unwrap();
        removal.look(false, 2);
        assert_eq!(left(), 3, "the vault did not open");
        removal.look(true, 2);
        assert_eq!(left(), 0);
        setup.shutdown().await;
    });
}

/// An empty session registry set on the test host.
fn empty_sessions(setup: &Setup) -> Arc<crate::agent::session::AgentSessions> {
    let sessions = Arc::new(crate::agent::session::AgentSessions::with_timing(
        crate::agent::session::Timing::default(),
    ));
    setup.test_host.set_chat_sessions(Arc::clone(&sessions));
    sessions
}

fn notice(text: &str) -> crate::agent::events::AgentEvent {
    crate::agent::events::AgentEvent::Notice {
        text: text.into(),
        lasting: false,
    }
}

fn notice_env(chat_id: &str, seq: u64) -> crate::agent::events::AgentEventEnvelope {
    crate::agent::events::AgentEventEnvelope {
        chat_id: chat_id.into(),
        seq,
        event: notice(&format!("event {seq}")),
    }
}

fn follow_args(chat_id: &str, after_seq: Option<u64>) -> rmpv::Value {
    wire(&super::protocol::FollowSubscribeArgs {
        chat_id: chat_id.into(),
        after_seq,
        stream: None,
    })
}

/// The next frame that is not a pushed follow event, within `wait`.
async fn next_reply_frame<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    wait: Duration,
) -> Option<ControlFrame> {
    tokio::time::timeout(wait, async {
        loop {
            match protocol::read_frame(reader, super::MAX_CONTROL_FRAME_BYTES).await {
                Ok(Some(ControlFrame::Event(_))) => {}
                Ok(frame) => return frame,
                Err(e) => panic!("the host's frames stay in step: {e}"),
            }
        }
    })
    .await
    .ok()
    .flatten()
}

// ----- P8R-N1: a frame that arrives in pieces survives the session's other work -----

#[test]
fn a_give_that_arrives_in_two_halves_survives_a_follow_event_in_between() {
    use tokio::io::AsyncWriteExt as _;
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = empty_sessions(&setup);
        let token = paired_token(&setup, "desk-1");
        let mut client = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        client
            .subscribe("follow", follow_args(&chat_id, None))
            .await
            .unwrap();
        let io = client.into_io();
        let (mut reader, mut writer) = (io.reader, io.writer);
        let bytes = protocol::encode_frame(&ControlFrame::Call(super::protocol::Call {
            id: 7,
            cmd: "ownership.give".into(),
            args: wire(&super::protocol::OwnershipGiveArgs {
                chat_id: chat_id.clone(),
                markdown: "x".repeat(300_000),
                epoch: 9,
            }),
        }))
        .unwrap();
        let half = bytes.len() / 2;
        writer.write_all(&bytes[..half]).await.unwrap();
        writer.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        sessions.follow_hub().publish(&notice_env(&chat_id, 1));
        tokio::time::sleep(Duration::from_millis(200)).await;
        writer.write_all(&bytes[half..]).await.unwrap();
        writer.flush().await.unwrap();
        match next_reply_frame(&mut reader, Duration::from_secs(5)).await {
            Some(ControlFrame::Reply(reply)) => assert_eq!(reply.id, 7, "{reply:?}"),
            other => panic!("expected the give's own reply, got {other:?}"),
        }
        setup.shutdown().await;
    });
}

#[test]
fn a_silent_session_ends_at_the_idle_limit_while_events_keep_going_out() {
    rt().block_on(async {
        let limits = ServerLimits {
            idle_timeout: Duration::from_millis(600),
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = empty_sessions(&setup);
        let token = paired_token(&setup, "desk-1");
        let mut client = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        client
            .subscribe("follow", follow_args(&chat_id, None))
            .await
            .unwrap();
        let started = std::time::Instant::now();
        let mut closed = false;
        for seq in 1..=30u64 {
            sessions.follow_hub().publish(&notice_env(&chat_id, seq));
            tokio::time::sleep(Duration::from_millis(100)).await;
            if sessions.follow_hub().subscriber_count(&chat_id) == 0 {
                closed = true;
                break;
            }
        }
        assert!(
            closed,
            "outgoing events kept a silent session open for {:?}",
            started.elapsed()
        );
        setup.shutdown().await;
    });
}

// ----- P8R-N2: a take can be asked again, and a timed-out take never commits -----

#[test]
// the sessions guard is intentionally held across awaits to keep the take waiting
#[allow(clippy::await_holding_lock)]
fn a_take_that_answered_timeout_does_not_move_ownership_later() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let endpoint = commands::find("ownership.take").unwrap();
        // the command's blocking closure waits here, as it would on a slow summary
        let held = setup.test_host.chat_sessions.lock().unwrap();
        let err = dispatch_endpoint(
            endpoint,
            &setup.host,
            "desk-1",
            wire(&super::protocol::OwnershipTakeArgs {
                chat_id: chat_id.clone(),
                request_id: Some("late".into()),
            }),
            Duration::from_millis(200),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout, "{err:?}");
        drop(held);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let (summary, _) = crate::agent::chat_store::load(&setup._vault, &chat_id).unwrap();
        assert_eq!(summary.owner.as_deref(), Some(host_device.as_str()));
        setup.shutdown().await;
    });
}

#[test]
fn a_repeated_take_answers_the_same_bytes_and_leaves_the_note_alone() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let take = |device: &'static str| {
            call_cmd(
                &setup,
                "ownership.take",
                device,
                wire(&super::protocol::OwnershipTakeArgs {
                    chat_id: chat_id.clone(),
                    request_id: None,
                }),
            )
        };
        let first = to_json(take("desk-1").await.unwrap());
        let on_disk = crate::agent::chat_store::load(&setup._vault, &chat_id)
            .unwrap()
            .1;
        let again = to_json(take("desk-1").await.expect("the same answer again"));
        assert_eq!(again, first);
        assert_eq!(
            crate::agent::chat_store::load(&setup._vault, &chat_id)
                .unwrap()
                .1,
            on_disk
        );
        let other = take("desk-2").await.unwrap_err();
        assert_eq!(other.code, ErrorCode::BadRequest, "{other:?}");
        setup.shutdown().await;
    });
}

// ----- CTL-N2: a desktop whose host name changed keeps its pairing -----

/// The note `owner` hands to the host, made on the desktop's own copy: the host's copy still
/// names `owner`.
fn handed_to_the_host(
    setup: &Setup,
    chat_id: &str,
    owner: &str,
) -> crate::agent::handoff::HandoffOutcome {
    let copy = tempfile::tempdir().unwrap();
    let root = copy.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    let vault = setup._vault.canonicalize().unwrap();
    let path = crate::agent::chat_store::find(&vault, chat_id)
        .unwrap()
        .unwrap();
    let there = root.join(path.strip_prefix(&vault).unwrap());
    std::fs::create_dir_all(there.parent().unwrap()).unwrap();
    std::fs::copy(&path, there).unwrap();
    crate::agent::handoff::desktop_handoff(
        Err(crate::agent::branch::Fallback::Unavailable),
        &root,
        chat_id,
        owner,
        None,
        &crate::device::existing_id(&setup.data_dir).unwrap(),
        5_000,
        &crate::agent::chat_store::Quiet,
    )
    .unwrap()
}

/// Every way in that takes a device id, tried by a second paired desktop with each id the first
/// one has or had. Over real connections: a call has no other id than its session's.
#[test]
fn a_paired_desktop_never_stands_for_another_ones_current_or_earlier_id() {
    rt().block_on(async {
        let setup = setup().await;
        let token_a = paired_token(&setup, "desk-a");
        let token_b = paired_token(&setup, "desk-b");
        // A's computer is renamed twice
        for (new, old) in [("desk-a2", "desk-a"), ("desk-a3", "desk-a2")] {
            let hello = Hello::with_token(new, "Desk", &token_a).replacing(vec![old.into()]);
            welcomed(&setup, hello).await;
        }
        let ids_of_a = ["desk-a3", "desk-a2", "desk-a"];
        let before = devices::list(&setup.data_dir).unwrap();
        for id in ids_of_a {
            // the id alone, a re-key from B's own id, and a claim on A's
            for claimed in [vec![], vec!["desk-b"], vec!["desk-b", "desk-a3", "desk-a"]] {
                let claimed: Vec<String> = claimed.into_iter().map(str::to_string).collect();
                let hello = Hello::with_token(id, "Desk", &token_b).replacing(claimed.clone());
                match connect_hello(&setup, hello).await {
                    Err(e) => assert_eq!(e.code, ControlErrorCode::Unauthorized, "{e:?}"),
                    Ok(_) => panic!("desk-b came in as {id}, claiming {claimed:?}"),
                }
            }
            assert_eq!(devices::list(&setup.data_dir).unwrap(), before, "{id}");
            // whom the host asks about a chat of that id
            assert_eq!(devices::current_id(&setup.data_dir, id).unwrap(), "desk-a3");
        }

        let mut a = welcomed(&setup, Hello::with_token("desk-a3", "Desk", &token_a)).await;
        let mut b = welcomed(&setup, Hello::with_token("desk-b", "Desk", &token_b)).await;
        for id in ids_of_a {
            let chat_id = host_owned_note(&setup, id);
            let take = || {
                wire(&super::protocol::OwnershipTakeArgs {
                    chat_id: chat_id.clone(),
                    request_id: None,
                })
            };
            let handed = handed_to_the_host(&setup, &chat_id, id);
            let give = || {
                wire(&super::protocol::OwnershipGiveArgs {
                    chat_id: chat_id.clone(),
                    markdown: handed.markdown.clone(),
                    epoch: handed.epoch,
                })
            };
            let on_disk = || {
                crate::agent::chat_store::load(&setup._vault, &chat_id)
                    .unwrap()
                    .1
            };
            let untouched = on_disk();
            let refused = b.call("ownership.take", take()).await.unwrap_err();
            assert_eq!(refused.code, ControlErrorCode::BadRequest, "{id}");
            let given = b.call("ownership.give", give()).await.unwrap();
            assert_eq!(to_json(given)["accepted"], false, "{id}");
            // a chat of A's is not the host's to follow, for anyone
            assert!(b
                .call("follow.subscribe", follow_args(&chat_id, None))
                .await
                .is_err());
            assert_eq!(on_disk(), untouched, "{id}");

            // A moves the same chat to the host and back, whichever of its ids the note names
            let given = a.call("ownership.give", give()).await.unwrap();
            assert_eq!(to_json(given)["accepted"], true, "{id}");
            a.call("ownership.take", take()).await.unwrap();
            assert!(b.call("ownership.take", take()).await.is_err());
            a.call("ownership.take", take())
                .await
                .expect("a repeated take of A's own");
            let path = crate::agent::chat_store::find(&setup._vault, &chat_id)
                .unwrap()
                .unwrap();
            std::fs::remove_file(path).unwrap();
        }

        // A going back to an id it had: refused without a claim on its record, else re-keyed
        let bare = Hello::with_token("desk-a", "Desk", &token_a);
        assert!(connect_hello(&setup, bare.clone()).await.is_err());
        welcomed(&setup, bare.replacing(vec!["desk-a3".into()])).await;
        for id in ids_of_a {
            assert_eq!(devices::current_id(&setup.data_dir, id).unwrap(), "desk-a");
        }
        setup.shutdown().await;
    });
}

#[test]
fn a_rotated_desktop_id_is_re_keyed_by_its_token_and_keeps_its_chats() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let token = paired_token(&setup, "desk-old");
        let other = paired_token(&setup, "desk-other");
        let before = devices::list(&setup.data_dir).unwrap();
        let claims = |id: &str, old: &str| {
            Hello::with_token(id, "Desk", &token).replacing(vec!["desk-older".into(), old.into()])
        };
        for refused in [
            Hello::with_token("desk-new", "Desk", &token),
            claims("desk-new", "desk-unrelated"),
            claims(&host_device, "desk-old"),
            claims("desk-other", "desk-old"),
            claims("not a device id", "desk-old"),
            Hello::with_token("desk-new", "Desk", "wrong").replacing(vec!["desk-old".into()]),
        ] {
            let error = connect_hello(&setup, refused).await.unwrap_err();
            assert_eq!(error.code, ControlErrorCode::Unauthorized, "{error:?}");
        }
        assert_eq!(devices::list(&setup.data_dir).unwrap(), before);

        // a chat whose host copy still names the old id
        let chat_id = host_owned_note(&setup, "desk-old");
        welcomed(&setup, claims("desk-new", "desk-old")).await;
        let ids: Vec<String> = devices::list(&setup.data_dir)
            .unwrap()
            .into_iter()
            .map(|d| d.device_id)
            .collect();
        assert_eq!(ids, ["desk-new", "desk-other"]);
        assert_eq!(
            devices::replaced_ids(&setup.data_dir, "desk-new").unwrap(),
            ["desk-old"],
            "only the id the token proved, never the rest of the list"
        );
        for (asked, answers) in [
            ("desk-old", "desk-new"),
            ("desk-new", "desk-new"),
            ("desk-older", "desk-older"),
        ] {
            assert_eq!(
                devices::current_id(&setup.data_dir, asked).unwrap(),
                answers
            );
        }
        // the new id connects without the list from now on
        welcomed(&setup, Hello::with_token("desk-new", "Desk", &token)).await;
        welcomed(&setup, Hello::with_token("desk-other", "Desk", &other)).await;

        // the chat moves to the server although the host's copy names the old id
        let markdown = handed_to_the_host(&setup, &chat_id, "desk-old");
        let give = |device: &'static str| {
            call_cmd(
                &setup,
                "ownership.give",
                device,
                wire(&super::protocol::OwnershipGiveArgs {
                    chat_id: chat_id.clone(),
                    markdown: markdown.markdown.clone(),
                    epoch: markdown.epoch,
                }),
            )
        };
        assert_eq!(
            to_json(give("desk-other").await.unwrap())["accepted"],
            false
        );
        assert_eq!(to_json(give("desk-new").await.unwrap())["accepted"], true);
        setup.shutdown().await;
    });
}

// ----- CTL-N3: silent connections make room -----

#[test]
fn silent_connections_do_not_lock_out_a_paired_desktop() {
    rt().block_on(async {
        let setup = setup().await;
        let token = paired_token(&setup, "desk-1");
        let mut idle = Vec::new();
        for _ in 0..64 {
            idle.push(tokio::net::TcpStream::connect(setup.addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let res = connect_hello(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        assert!(
            res.is_ok(),
            "64 silent connections lock out a paired desktop"
        );
        setup.shutdown().await;
    });
}

#[test]
fn an_authenticated_session_leaves_the_pre_auth_pool() {
    rt().block_on(async {
        let limits = ServerLimits {
            max_connections: 1,
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let token = paired_token(&setup, "desk-1");
        let mut client = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        // more than the pool holds: it is the oldest of these that goes, never the session
        let mut idle = Vec::new();
        for _ in 0..8 {
            idle.push(tokio::net::TcpStream::connect(setup.addr).await.unwrap());
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        client.ping().await.expect("the session is still there");
        setup.shutdown().await;
    });
}

// ----- CTL-N10 / P34-8: pairing at the session limit -----

#[test]
fn pairing_at_the_session_limit_keeps_the_code_and_the_device_list() {
    rt().block_on(async {
        let limits = ServerLimits {
            max_connections: 1,
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let token = paired_token(&setup, "desk-1");
        let kept = paired_token(&setup, "desk-3");
        let live = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        let issued = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        for device in ["desk-2", "desk-3"] {
            let error = connect_hello(
                &setup,
                Hello::with_pair_code(device, "Second", &issued.code),
            )
            .await
            .unwrap_err();
            assert_eq!(error.code, ControlErrorCode::Unavailable, "{error:?}");
        }
        assert_eq!(
            devices::list(&setup.data_dir).unwrap().len(),
            2,
            "no device is stored"
        );
        assert!(
            pairing::pairing_path(&setup.data_dir).exists(),
            "the code is restored"
        );
        drop(live);
        tokio::time::sleep(Duration::from_millis(300)).await;
        drop(welcomed(&setup, Hello::with_token("desk-3", "Desk", &kept)).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let retry = connect_hello(
            &setup,
            Hello::with_pair_code("desk-2", "Second", &issued.code),
        )
        .await;
        assert!(
            matches!(retry, Ok(Connected::PairIssued { .. })),
            "{retry:?}"
        );
        setup.shutdown().await;
    });
}

/// More silent connections than a pre-auth pool of `max_connections: 1` holds.
async fn flood(setup: &Setup) -> Vec<tokio::net::TcpStream> {
    let mut idle = Vec::new();
    for _ in 0..8 {
        idle.push(tokio::net::TcpStream::connect(setup.addr).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    idle
}

/// `desk-1` pairs again with `code`, in a task of its own.
fn pair_again(
    setup: &Setup,
    code: &str,
) -> tokio::task::JoinHandle<Result<Connected, protocol::ControlError>> {
    let (addr, pin) = (setup.addr, setup.identity.pin.clone());
    let host_id = setup.identity.host_id.clone();
    let hello = Hello::with_pair_code("desk-1", "Desk", code);
    tokio::spawn(async move {
        ControlClient::connect(addr, &pin, &host_id, hello, Duration::from_secs(10)).await
    })
}

fn one_session() -> ServerLimits {
    ServerLimits {
        max_connections: 1,
        ..ServerLimits::default()
    }
}

#[test]
// the pairing guard is intentionally held across awaits to keep the code unverified
#[allow(clippy::await_holding_lock)]
fn a_pairing_cut_before_its_code_is_verified_keeps_the_code_and_the_old_token() {
    rt().block_on(async {
        let setup = setup_with(one_session(), "9.9.9").await;
        let token = paired_token(&setup, "desk-1");
        let before = devices::list(&setup.data_dir).unwrap();
        let code = pairing::issue(&setup.data_dir, setup.now()).unwrap().code;
        let guard = pairing::lock_pairing_for_test();
        let attempt = pair_again(&setup, &code);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _idle = flood(&setup).await;
        drop(guard);
        assert!(attempt.await.unwrap().is_err(), "the pool cut it");
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(devices::list(&setup.data_dir).unwrap(), before);
        assert!(devices::authenticate(&setup.data_dir, &token)
            .unwrap()
            .is_some());
        pairing::verify_and_consume(&setup.data_dir, &code, setup.now())
            .expect("the code is still good");
        setup.shutdown().await;
    });
}

#[test]
// the device store's guard is intentionally held across awaits to keep the device unstored
#[allow(clippy::await_holding_lock)]
fn a_pairing_whose_code_is_verified_is_never_cut_by_other_connections() {
    rt().block_on(async {
        let setup = setup_with(one_session(), "9.9.9").await;
        let old = paired_token(&setup, "desk-1");
        let code = pairing::issue(&setup.data_dir, setup.now()).unwrap().code;
        let guard = devices::lock_devices_for_test();
        let attempt = pair_again(&setup, &code);
        let code_file = pairing::pairing_path(&setup.data_dir);
        let until = tokio::time::Instant::now() + crate::test_script::PATIENCE;
        while code_file.exists() && tokio::time::Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!code_file.exists(), "the code is claimed");
        let _idle = flood(&setup).await;
        drop(guard);
        let issued = match attempt.await.unwrap() {
            Ok(Connected::PairIssued { issued, .. }) => issued,
            other => panic!("the desktop never got its token: {other:?}"),
        };
        let opens = |token: &str| {
            devices::authenticate(&setup.data_dir, token)
                .unwrap()
                .is_some()
        };
        assert!(opens(&issued.token) && opens(&old));
        drop(welcomed(&setup, Hello::with_token("desk-1", "Desk", &issued.token)).await);
        assert!(opens(&issued.token) && !opens(&old));
        setup.shutdown().await;
    });
}

/// The answer with the new token is lost on its way: the desktop goes on with the one it has, and
/// needs no third pairing. One that did get the answer uses it, and the old token is over.
#[test]
fn a_desktop_whose_new_token_was_lost_goes_on_with_the_old_one() {
    rt().block_on(async {
        let setup = setup().await;
        let old = paired_token(&setup, "desk-1");
        let hello = |token: &str| Hello::with_token("desk-1", "Desk", token);
        let mut open = welcomed(&setup, hello(&old)).await;
        let pair = async || {
            let code = pairing::issue(&setup.data_dir, setup.now()).unwrap().code;
            match pair_again(&setup, &code).await.unwrap().unwrap() {
                Connected::PairIssued { issued, .. } => issued.token,
                other => panic!("expected PairIssued: {other:?}"),
            }
        };
        let _lost = pair().await;
        open.call_empty("devices.list").await.unwrap();
        drop(welcomed(&setup, hello(&old)).await);
        let arrived = pair().await;
        let mut again = welcomed(&setup, hello(&arrived)).await;
        assert!(open.call_empty("devices.list").await.is_err());
        let refused = connect_hello(&setup, hello(&old)).await.unwrap_err();
        assert_eq!(refused.code, ControlErrorCode::Unauthorized);
        again.call_empty("devices.list").await.unwrap();
        setup.shutdown().await;
    });
}

// ----- CTL-N11: using a new token ends the sessions of the old one -----

#[test]
fn using_a_new_token_ends_a_silent_session_of_the_replaced_one() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = empty_sessions(&setup);
        let token = paired_token(&setup, "desk-1");
        let mut client = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        client
            .subscribe("follow", follow_args(&chat_id, None))
            .await
            .unwrap();
        let mut reader = client.into_io().reader;
        let fresh = devices::new_token();
        devices::add(&setup.data_dir, "desk-1", "Desk", &fresh, 2).unwrap();
        drop(welcomed(&setup, Hello::with_token("desk-1", "Desk", &fresh)).await);
        tokio::time::sleep(Duration::from_millis(300)).await;
        for seq in 1..=3u64 {
            sessions.follow_hub().publish(&notice_env(&chat_id, seq));
        }
        let mut received = 0;
        while let Ok(Ok(Some(frame))) = tokio::time::timeout(
            Duration::from_secs(1),
            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        {
            received += usize::from(matches!(frame, ControlFrame::Event(_)));
        }
        assert_eq!(received, 0);
        setup.shutdown().await;
    });
}

// ----- CTL-N13: an answer over the frame cap fails its call only -----

#[test]
fn an_answer_that_is_too_large_fails_its_call_and_keeps_the_session() {
    rt().block_on(async {
        let setup = setup_with(ServerLimits::default(), &"v".repeat(5_000_000)).await;
        let code = pairing::issue(&setup.data_dir, setup.now()).unwrap();
        let Connected::PairIssued { client, .. } =
            connect_hello(&setup, Hello::with_pair_code("desk-2", "Desk", &code.code))
                .await
                .unwrap()
        else {
            panic!("expected PairIssued");
        };
        let io = client.into_io();
        let (mut reader, mut writer) = (io.reader, io.writer);
        for frame in [
            ControlFrame::Call(super::protocol::Call {
                id: 7,
                cmd: "host.info".into(),
                args: empty_args(),
            }),
            ControlFrame::Ping(Ping { nonce: 9 }),
        ] {
            protocol::write_frame(&mut writer, &frame).await.unwrap();
        }
        let mut answers = Vec::new();
        for _ in 0..2 {
            answers.push(next_reply_frame(&mut reader, Duration::from_secs(10)).await);
        }
        assert!(
            answers
                .iter()
                .flatten()
                .any(|f| matches!(f, ControlFrame::Reply(r)
                if r.id == 7
                    && matches!(&r.outcome, Err(e) if e.code == ControlErrorCode::TooLarge))),
            "{answers:?}"
        );
        assert!(answers.contains(&Some(ControlFrame::Pong(Pong { nonce: 9 }))));
        setup.shutdown().await;
    });
}

// ----- CTL-N12: a session's calls are bounded -----

#[test]
// the sessions guard is intentionally held across awaits to keep the calls waiting
#[allow(clippy::await_holding_lock)]
fn a_session_runs_a_bounded_number_of_calls_at_once() {
    rt().block_on(async {
        let limits = ServerLimits {
            max_calls: 2,
            ..ServerLimits::default()
        };
        let setup = setup_with(limits, "9.9.9").await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let token = paired_token(&setup, "desk-1");
        let io = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token))
            .await
            .into_io();
        let (mut reader, mut writer) = (io.reader, io.writer);
        let call = |id: u64| {
            ControlFrame::Call(super::protocol::Call {
                id,
                cmd: "follow.subscribe".into(),
                args: follow_args(&chat_id, None),
            })
        };
        // each call waits for the chat sessions
        let held = setup.test_host.chat_sessions.lock().unwrap();
        for id in 1..=3 {
            protocol::write_frame(&mut writer, &call(id)).await.unwrap();
        }
        match next_reply_frame(&mut reader, Duration::from_secs(5)).await {
            Some(ControlFrame::Reply(r)) => {
                assert_eq!(r.id, 3);
                assert_eq!(r.outcome.unwrap_err().code, ControlErrorCode::Unavailable);
            }
            other => panic!("expected the third call's refusal, got {other:?}"),
        }
        drop(held);
        let mut done = Vec::new();
        for _ in 0..2 {
            if let Some(ControlFrame::Reply(r)) =
                next_reply_frame(&mut reader, Duration::from_secs(5)).await
            {
                assert!(r.outcome.is_ok(), "{r:?}");
                done.push(r.id);
            }
        }
        done.sort_unstable();
        assert_eq!(done, [1, 2]);
        protocol::write_frame(&mut writer, &call(4)).await.unwrap();
        assert!(matches!(
            next_reply_frame(&mut reader, Duration::from_secs(5)).await,
            Some(ControlFrame::Reply(r)) if r.id == 4 && r.outcome.is_ok()
        ));
        setup.shutdown().await;
    });
}

// ----- P8R-N9: a follower hears of a new stream -----

fn followed_session(
    setup: &Setup,
    sessions: &Arc<crate::agent::session::AgentSessions>,
    chat_id: &str,
) -> Arc<crate::agent::runner::Session> {
    let hub = sessions.follow_hub();
    crate::agent::transport_tests::open_test_session(
        sessions,
        crate::serve::SERVE_LABEL,
        chat_id,
        &setup._vault,
        Arc::new(move |env| hub.publish(&env)),
    )
}

async fn push_notices(session: &crate::agent::runner::Session, count: u64) {
    let goal = session.log.head() + count;
    for i in 0..count {
        session.log.push(notice(&format!("notice {i}")));
    }
    while session.log.head() < goal {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[test]
fn a_follower_is_resynced_when_its_chat_gets_a_new_session() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = empty_sessions(&setup);
        let token = paired_token(&setup, "desk-1");
        let first = followed_session(&setup, &sessions, &chat_id);
        push_notices(&first, 5).await;
        let mut client = welcomed(&setup, Hello::with_token("desk-1", "Desk", &token)).await;
        client
            .subscribe("follow", follow_args(&chat_id, Some(5)))
            .await
            .unwrap();
        let mut reader = client.into_io().reader;
        let _ = sessions.close(crate::serve::SERVE_LABEL, &chat_id);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let second = followed_session(&setup, &sessions, &chat_id);
        push_notices(&second, 3).await;
        let mut resyncs = Vec::new();
        while let Ok(Ok(Some(frame))) = tokio::time::timeout(
            Duration::from_secs(1),
            protocol::read_frame(&mut reader, MAX_CONTROL_FRAME_BYTES),
        )
        .await
        {
            if let ControlFrame::Subscribed(s) = frame {
                resyncs.push(to_json(s.snapshot));
            }
        }
        assert_eq!(resyncs.len(), 1, "told once: {resyncs:?}");
        assert_eq!(resyncs[0]["resync"], true);
        assert_eq!(resyncs[0]["stream"], second.log.stream());
        // the pane then follows from now on (`startFollow` in remote-chat.ts) and is not told again
        let from_now = wire(&super::protocol::FollowSubscribeArgs {
            chat_id: chat_id.clone(),
            after_seq: None,
            stream: None,
        });
        // or goes on from the snapshot: it gets what came since, and no second resync
        let from_there = wire(&super::protocol::FollowSubscribeArgs {
            chat_id: chat_id.clone(),
            after_seq: resyncs[0]["afterSeq"].as_u64(),
            stream: resyncs[0]["stream"].as_str().map(str::to_string),
        });
        let on = call_cmd(&setup, "follow.subscribe", "desk-1", from_there).await;
        let on = to_json(on.unwrap());
        assert_eq!(on["resync"], false, "{on}");
        let since = resyncs[0]["afterSeq"].as_u64().unwrap() + 1..=3;
        let got: Vec<u64> = on["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["seq"].as_u64().unwrap())
            .collect();
        assert_eq!(got, since.collect::<Vec<_>>());
        let again = call_cmd(&setup, "follow.subscribe", "desk-1", from_now).await;
        let again = to_json(again.unwrap());
        assert_eq!(again["resync"], false);
        assert_eq!(again["afterSeq"], 3);
        setup.shutdown().await;
    });
}

/// A desktop that is told `unauthorized` stops connecting and asks to be paired again: that is not
/// the answer to a device store that cannot be read for a moment.
#[test]
fn an_unreadable_device_store_is_no_refusal_of_the_device() {
    rt().block_on(async {
        let setup = setup().await;
        let token = paired_token(&setup, "desk-1");
        let hello = || Hello::with_token("desk-1", "Desk", &token);
        let path = devices::devices_path(&setup.data_dir);
        let good = std::fs::read(&path).unwrap();
        std::fs::write(&path, "{").unwrap();
        let error = connect_hello(&setup, hello()).await.unwrap_err();
        assert_eq!(
            error.code,
            protocol::ControlErrorCode::Unavailable,
            "{error:?}"
        );
        std::fs::write(&path, good).unwrap();
        welcomed(&setup, hello()).await;
        setup.shutdown().await;
    });
}

#[test]
fn a_seq_of_another_stream_asks_for_a_resync_however_long_the_new_one_is() {
    rt().block_on(async {
        let setup = setup().await;
        let host_device = crate::device::existing_id(&setup.data_dir).unwrap();
        let chat_id = host_owned_note(&setup, &host_device);
        let sessions = empty_sessions(&setup);
        let session = followed_session(&setup, &sessions, &chat_id);
        push_notices(&session, 8).await;
        let ask = |stream: Option<String>| {
            call_cmd(
                &setup,
                "follow.subscribe",
                "desk-1",
                wire(&super::protocol::FollowSubscribeArgs {
                    chat_id: chat_id.clone(),
                    after_seq: Some(5),
                    stream,
                }),
            )
        };
        // the host restarted: the desktop was at 5 of the stream before
        let other = to_json(ask(Some("before-the-restart".into())).await.unwrap());
        assert_eq!(other["resync"], true);
        assert_eq!(other["events"], serde_json::json!([]));
        assert_eq!(other["afterSeq"], 8);
        let same = to_json(ask(Some(session.log.stream().into())).await.unwrap());
        assert_eq!(same["resync"], false);
        assert_eq!(same["events"].as_array().unwrap().len(), 3);
        setup.shutdown().await;
    });
}
