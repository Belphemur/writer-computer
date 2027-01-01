//! `secrets.import` over a paired desktop's connection, and past the wire where a test sets up what a
//! desktop cannot. The desktop's side of it: `features/server/rust/secret_send_tests.rs`.

use super::*;
use crate::control::secrets_import::{SecretsImportArgs, SecretsImportReply, TIMEOUT};
use crate::plugin_secrets::SecretValues;
use crate::secret_export::{seal_cheaply, sealed_by_hand, Password};
use std::collections::BTreeMap;

const SENTINEL: &str = "sentinel-Kx71-import-value";
const PASSWORD: &str = "password-Kx71 of an import";
const CMD: &str = "secrets.import";

fn file_of(pairs: &[(&str, &str)]) -> String {
    let pairs = pairs.iter().map(|(n, v)| (n.to_string(), v.to_string()));
    seal_cheaply(&SecretValues(pairs.collect()), &Password::typed(PASSWORD))
}

fn args(file: &str, agreed: Option<&SecretsImportReply>) -> rmpv::Value {
    args_with(file, PASSWORD, agreed)
}

fn args_with(file: &str, password: &str, agreed: Option<&SecretsImportReply>) -> rmpv::Value {
    let args = serde_json::json!({
        "file": file,
        "password": password,
        "apply": agreed.is_some(),
        "agreed": agreed.map(|plan| plan.readers.clone()).unwrap_or_default(),
    });
    wire(&args)
}

fn reply(value: rmpv::Value) -> SecretsImportReply {
    crate::ipc::protocol::from_wire(value).unwrap()
}

async fn paired(setup: &Setup, device: &str) -> ControlClient {
    let token = devices::new_token();
    devices::add(&setup.data_dir, device, "Desk", &token, 1).unwrap();
    let hello = Hello::with_token(device, "Desk", &token);
    let (pin, id) = (&setup.identity.pin, &setup.identity.host_id);
    match ControlClient::connect(setup.addr, pin, id, hello, TIMEOUT).await {
        Ok(Connected::Welcome { client, .. }) => client,
        other => panic!("expected Welcome: {other:?}"),
    }
}

impl Setup {
    fn store(&self) -> &PluginSecrets {
        self.test_host.secrets.as_ref().unwrap()
    }

    /// What is on this server's disk.
    fn on_disk(&self) -> String {
        let path = self.data_dir.join(crate::serve::secrets::SECRETS_FILE);
        std::fs::read_to_string(path).unwrap_or_default()
    }
}

#[test]
fn a_paired_desktop_sees_the_plan_then_imports_what_it_agreed_to() {
    rt().block_on(async {
        let setup = setup().await;
        setup
            .store()
            .host_agent_set("OLD", "old-value-1", None)
            .unwrap();
        let before = setup.on_disk();
        let mut desk = paired(&setup, "desk-1").await;
        let file = file_of(&[
            ("NEW", SENTINEL),
            ("OLD", "new-value-1"),
            ("lower-case", "a-value-1"),
            ("TINY", "x"),
        ]);
        let plan = reply(desk.call(CMD, args(&file, None)).await.unwrap());
        assert_eq!(plan.added, ["NEW"]);
        assert_eq!(plan.replaced, ["OLD"]);
        // what its agent could not use, by its name or its value
        assert_eq!(plan.skipped, ["TINY", "lower-case"]);
        assert!(!plan.applied);
        assert_eq!(setup.on_disk(), before, "a preview writes nothing");
        let done = reply(desk.call(CMD, args(&file, Some(&plan))).await.unwrap());
        let applied = true;
        assert_eq!(done, SecretsImportReply { applied, ..plan });
        assert_eq!(setup.store().list_ids().unwrap(), ["NEW", "OLD"]);
        let granted = setup.store().load_granted("agent").unwrap();
        assert_eq!(
            (&*granted["NEW"], &*granted["OLD"]),
            (SENTINEL, "new-value-1")
        );
        for entry in setup.store().list_entries().unwrap() {
            assert_eq!(entry.agent_projects, None, "every project");
        }
        setup.shutdown().await;
    });
}

/// Made, or deleted and made again for other readers, between the look and the yes: refused whole,
/// with the plan as it is now, which the desktop can agree to.
#[test]
fn what_the_person_was_not_shown_is_refused_with_the_new_plan() {
    rt().block_on(async {
        for (why, made_before) in [("made", false), ("made again", true)] {
            let setup = setup().await;
            let store = setup.store();
            if made_before {
                store.host_agent_set("B", "first-value", None).unwrap();
            }
            let mut desk = paired(&setup, "desk-1").await;
            let file = file_of(&[("A", SENTINEL), ("B", "b-value-1")]);
            let shown = reply(desk.call(CMD, args(&file, None)).await.unwrap());
            if made_before {
                store.user_delete("B").unwrap();
            }
            store
                .host_agent_set("B", "theirs-now", Some("/vault/W"))
                .unwrap();
            let before = setup.on_disk();
            let now = reply(desk.call(CMD, args(&file, Some(&shown))).await.unwrap());
            assert!(!now.applied, "{why}");
            assert_eq!(
                (&*now.added, &*now.replaced),
                (&["A".into()][..], &["B".into()][..])
            );
            assert_ne!(now.readers, shown.readers, "{why}");
            assert_eq!(setup.on_disk(), before, "{why}");
            assert_eq!(store.load_granted("agent").unwrap()["B"], "theirs-now");
            let done = reply(desk.call(CMD, args(&file, Some(&now))).await.unwrap());
            assert!(done.applied, "{why}");
            setup.shutdown().await;
        }
    });
}

/// Two desktops say yes to a plan that adds the same name: one of them adds it, and the other is
/// shown that it would replace it.
#[test]
fn of_two_imports_at_once_the_second_is_shown_the_firsts() {
    rt().block_on(async {
        let setup = setup().await;
        let mut one = paired(&setup, "desk-1").await;
        let mut two = paired(&setup, "desk-2").await;
        let (first, second) = (
            file_of(&[("A", "from-one-1")]),
            file_of(&[("A", "from-two-2")]),
        );
        let plan = reply(one.call(CMD, args(&first, None)).await.unwrap());
        let (a, b) = tokio::join!(
            one.call(CMD, args(&first, Some(&plan))),
            two.call(CMD, args(&second, Some(&plan)))
        );
        let (a, b) = (reply(a.unwrap()), reply(b.unwrap()));
        assert_ne!(a.applied, b.applied);
        let (won, lost) = if a.applied {
            ("from-one-1", b)
        } else {
            ("from-two-2", a)
        };
        assert_eq!(lost.replaced, ["A"]);
        assert_eq!(setup.store().load_granted("agent").unwrap()["A"], won);
        setup.shutdown().await;
    });
}

/// A file that does not open says one thing, whatever is wrong with it, a feature's own name in it
/// included; and nothing it holds, nor the password, is in an answer, a log or a `Debug`.
#[test]
fn a_file_that_does_not_open_says_one_thing_and_nothing_leaks() {
    crate::logging::test_logger();
    rt().block_on(async {
        let setup = setup().await;
        setup.store().user_set("KEPT", "kept-value-1").unwrap();
        let before = setup.on_disk();
        let mut desk = paired(&setup, "desk-1").await;
        let good = file_of(&[("A", SENTINEL)]);
        let own = |name: &str| {
            let text = serde_json::json!({ "secrets": { name: SENTINEL, "A": "a-value-1" } });
            sealed_by_hand(&text.to_string(), &Password::typed(PASSWORD))
        };
        let mut damaged = good.trim_end().to_string();
        let last = damaged.len() - 8;
        let other = if damaged.as_bytes()[last] == b'A' {
            "B"
        } else {
            "A"
        };
        damaged.replace_range(last..=last, other);
        let cases = [
            (good.clone(), "another password"),
            (damaged, PASSWORD),
            (own("features.server.host-tokens"), PASSWORD),
            (own("features.git.token"), PASSWORD),
        ];
        let agreed = reply(desk.call(CMD, args(&good, None)).await.unwrap());
        let mut said = vec![format!("{agreed:?}")];
        for (file, password) in &cases {
            for agreed in [None, Some(&agreed)] {
                let args = args_with(file, password, agreed);
                let error = desk.call(CMD, args).await.unwrap_err();
                assert_eq!(error.code, ControlErrorCode::InvalidArgs);
                assert_eq!(error.message, "Wrong password or damaged file");
                said.push(format!("{error:?}"));
            }
        }
        assert_eq!(setup.on_disk(), before);
        desk.call(CMD, args(&good, Some(&agreed))).await.unwrap();
        let read: SecretsImportArgs =
            crate::ipc::protocol::from_wire(args(&good, Some(&agreed))).unwrap();
        said.push(format!("{read:?}"));
        said.extend(crate::logging::test_records());
        let body = good.lines().nth(1).unwrap();
        for (nth, never) in [SENTINEL, PASSWORD, "another password", body]
            .iter()
            .enumerate()
        {
            // by its place: the failure would print it
            assert!(!said.iter().any(|text| text.contains(never)), "{nth}");
        }
        assert!(said
            .iter()
            .any(|text| text == "secrets imported (added=1, replaced=0, skipped=0)"));
        setup.shutdown().await;
    });
}

/// A frame has room for more than an export can be: the limit of the file holds here too.
#[test]
fn a_file_longer_than_an_export_can_be_is_refused() {
    rt().block_on(async {
        let setup = setup().await;
        let mut desk = paired(&setup, "desk-1").await;
        let good = file_of(&[("A", SENTINEL)]);
        let plan = reply(desk.call(CMD, args(&good, None)).await.unwrap());
        let long = format!("{good}{}", "A".repeat(crate::secret_export::MAX_FILE_BYTES));
        for agreed in [None, Some(&plan)] {
            let error = desk.call(CMD, args(&long, agreed)).await.unwrap_err();
            assert_eq!(error.code, ControlErrorCode::InvalidArgs);
            assert_eq!(error.message, "This is not a Writer export");
        }
        assert!(setup.store().list_ids().unwrap().is_empty());
        setup.shutdown().await;
    });
}

#[test]
fn an_unpaired_or_revoked_desktop_imports_nothing() {
    rt().block_on(async {
        let setup = setup().await;
        let hello = Hello::with_token("desk-9", "Nobody", devices::new_token());
        let (pin, id) = (&setup.identity.pin, &setup.identity.host_id);
        let refused = ControlClient::connect(setup.addr, pin, id, hello, TIMEOUT).await;
        assert!(refused.is_err());
        let mut desk = paired(&setup, "desk-1").await;
        let file = file_of(&[("A", SENTINEL)]);
        let plan = reply(desk.call(CMD, args(&file, None)).await.unwrap());
        devices::revoke(&setup.data_dir, "desk-1").unwrap();
        let error = desk.call(CMD, args(&file, Some(&plan))).await.unwrap_err();
        assert_eq!(error.code, ControlErrorCode::Unauthorized);
        assert!(setup.store().list_ids().unwrap().is_empty());
        setup.shutdown().await;
    });
}

/// An imported secret answers the chats that wait for it, as one typed for them does: a new one works
/// in every project, one with a list of projects gains theirs. A skipped one answers nobody.
#[test]
fn an_import_answers_the_chats_that_wait_for_its_secrets() {
    rt().block_on(async {
        let setup = setup().await;
        let host = &setup.test_host;
        host.set_pending_secret_target("LISTED", "chat-a", "req-a", "/vault/A");
        host.set_pending_secret_target("LISTED", "chat-b", "req-b", "/vault/B");
        host.set_pending_secret_target("NEW", "chat-a", "req-c", "/vault/A");
        host.set_pending_secret_target("TINY", "chat-a", "req-d", "/vault/A");
        host.set_pending_secret_target("ELSE", "chat-a", "req-e", "/vault/A");
        setup
            .store()
            .host_agent_set("LISTED", "old-value-1", Some("/vault/W"))
            .unwrap();
        let file = file_of(&[("LISTED", SENTINEL), ("NEW", "new-value-1"), ("TINY", "x")]);
        let plan = reply(
            call_cmd(&setup, CMD, "desk-1", args(&file, None))
                .await
                .unwrap(),
        );
        assert!(host.answered_secrets().is_empty());
        let done = call_cmd(&setup, CMD, "desk-1", args(&file, Some(&plan))).await;
        assert!(reply(done.unwrap()).applied);
        let mut answered = host.answered_secrets();
        answered.sort();
        assert_eq!(answered, ["LISTED", "NEW"]);
        let projects: BTreeMap<_, _> = setup
            .store()
            .list_entries()
            .unwrap()
            .into_iter()
            .map(|entry| (entry.id, entry.agent_projects))
            .collect();
        let listed = ["/vault/A", "/vault/B", "/vault/W"].map(String::from);
        assert_eq!(projects["LISTED"], Some(listed.to_vec()));
        assert_eq!(projects["NEW"], None);
        setup.shutdown().await;
    });
}

#[test]
fn the_vectors_are_a_look_and_an_agreed_import() {
    let raw = include_str!("../../../shared/control-vectors.json");
    let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
    let frame = |name: &str| -> ControlFrame {
        let frames = doc["frames"].as_array().unwrap();
        let case = frames.iter().find(|case| case["name"] == name).unwrap();
        serde_json::from_value(case["frame"].clone()).unwrap()
    };
    let call = |name: &str| -> SecretsImportArgs {
        let ControlFrame::Call(call) = frame(name) else {
            panic!("{name}: expected a Call");
        };
        assert_eq!(call.cmd, CMD);
        crate::ipc::protocol::from_wire(call.args).unwrap()
    };
    let look = call("call secrets.import: the plan");
    assert!(!look.apply && look.agreed.is_empty());
    let ControlFrame::Reply(Reply {
        outcome: Ok(plan), ..
    }) = frame("reply to secrets.import")
    else {
        panic!("expected a Reply");
    };
    let write = call("call secrets.import: agreed to");
    assert!(write.apply);
    let plan = reply(plan);
    assert_eq!(write.agreed, plan.readers);
    assert!(plan.replaced.iter().eq(plan.readers.keys()));
}
