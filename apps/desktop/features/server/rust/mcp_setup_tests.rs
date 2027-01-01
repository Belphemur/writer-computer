//! "MCP servers" from this computer's own agent program to a real host over its pinned TLS: the
//! desktop's agent with a program that stands for `claude`, paired with a host composed as
//! `writer serve` composes it.

use super::super::secret_send_tests::listen;
use super::super::tests::{app_lock, ask_in, call, put_host, server_app_with};
use super::*;
use crate::config::ConfigValue;
use crate::control::commands::ControlHost;
use crate::control::devices;
use crate::serve::feature_tests::Served;
use serde_json::{json, Value};
use tauri::test::MockRuntime;

const SENTINEL: &str = "sentinel-Ds35-typed";
const SEEN: &str = "sentinel-Ds35-seen";

/// What the program answers: `mcp get` in the form of the recording `k-k07-mcp-get.json`.
fn program() -> String {
    format!(
        r#"#!/bin/sh
case "$*" in
  "mcp list")
    echo "notes: https://mcp.example.test/mcp (HTTP) - ✗ Failed to connect"
    echo "off one: https://off.example.test (HTTP) - ✗ Failed to connect"
    echo "claude.ai Mail: https://mail.example.test (HTTP) - ✓ Connected"
    echo "long: https://long.example.test (HTTP) - ✗ Failed to connect"
    echo "files: files-mcp --root /a b - ✓ Connected" ;;
  "mcp get notes")
    printf 'notes:\n  Type: http\n  URL: https://mcp.example.test/mcp?key={SEEN}\n  Headers:\n    Authorization: [REDACTED]\n' ;;
  "mcp get long")
    printf 'long:\n  Type: http\n  URL: https://long.example.test\n  Headers:\n    X-Long: %02050d\n' 0 ;;
  "mcp get files")
    printf 'files:\n  Type: stdio\n  Command: files-mcp\n  Args: --root /a b\n' ;;
  "mcp get off one")
    printf 'off one:\n  Type: http\n  URL: https://off.example.test\n' ;;
esac
"#
    )
}

pub(in crate::features::server) struct Rig {
    pub(in crate::features::server) app: tauri::App<MockRuntime>,
    pub(in crate::features::server) host: Served,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    _dir: tempfile::TempDir,
    _one: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Rig {
    fn drop(&mut self) {
        drop(self.stop.take());
        let _ = self.thread.take().unwrap().join();
        crate::features::exit(self.app.handle());
    }
}

fn rig() -> Rig {
    rig_on(|| Some(Served::new())).unwrap()
}

/// `host` is made under the lock: a host holds locks of its own, and two tests that took them the other
/// way round would wait for each other.
pub(in crate::features::server) fn rig_on(host: impl FnOnce() -> Option<Served>) -> Option<Rig> {
    let one = app_lock();
    let host = host()?;
    let app = server_app_with(&[&crate::features::agent::Agent]);
    let dir = tempfile::tempdir().unwrap();
    let claude = dir.path().join("claude");
    crate::test_script::write_program(&claude, &program());
    let binary = ConfigValue::String(claude.to_str().unwrap().into());
    let off = ConfigValue::List(vec!["off_one".into()]);
    let mut settings = crate::features::tests::settings_with(dir.path(), &[]);
    for (key, value) in [
        ("agent.binary-path", binary),
        ("agent.claude.disabled-mcp-servers", off),
    ] {
        settings.set_global(key, value).unwrap();
    }
    let vault = dir.path().join("vault");
    std::fs::create_dir(&vault).unwrap();
    let window = app.state::<crate::state::AppState>().get_or_create("main");
    *window.workspace_root.write() = Some(vault.canonicalize().unwrap());
    *window.settings.write() = Some(settings);

    let token = devices::new_token();
    let desktop = crate::device::desktop_id(&app.path().app_data_dir().unwrap()).unwrap();
    devices::add(&host.data, &desktop, "Desk", &token, 1).unwrap();
    let identity = crate::control::identity::load_or_create(&host.data).unwrap();
    let control = ControlHost::over(
        Arc::new(host.host.clone()),
        host.data.clone(),
        host.root.clone(),
    );
    let (address, stop, thread) = listen(control, &identity);
    put_host(&app, &address, &identity.host_id, &token, &identity.pin).unwrap();
    Some(Rig {
        app,
        host,
        stop: Some(stop),
        thread: Some(thread),
        _dir: dir,
        _one: one,
    })
}

fn args(more: Value) -> Value {
    let mut args = json!({"id": "host-1", "backend": "claude"});
    let more = more.as_object().unwrap().clone();
    args.as_object_mut().unwrap().extend(more);
    args
}

impl Rig {
    pub(in crate::features::server) fn read(&self) -> Value {
        call(&self.app, "server_mcp_read", args(json!({}))).unwrap()["servers"].clone()
    }

    pub(in crate::features::server) fn send(&self, servers: &[&str]) -> Result<Value, String> {
        let args = args(json!({"servers": servers}));
        call(&self.app, "server_mcp_send", args)
    }

    pub(in crate::features::server) fn close(&self) {
        call(&self.app, "server_mcp_close", json!({"id": "host-1"})).unwrap();
    }

    fn window(&self, server: &str, name: &str) -> Result<Asked, String> {
        let key = Key {
            window: "main".into(),
            host: "host-1".into(),
            backend: "claude".into(),
        };
        value_for(self.app.handle(), key, server.into(), name.into()).map_err(|e| e.to_string())
    }

    /// Types `value` in the window of the header.
    fn type_in(&self, value: &str) -> Result<(), String> {
        let (title, purpose, prefill) = self.window("notes", "header.Authorization")?;
        assert_eq!(title, "notes: Authorization");
        assert!(prefill.is_none());
        let Purpose::Held { put, note, .. } = purpose else {
            panic!("another purpose");
        };
        assert_eq!(note, None);
        put(&title, value)
    }

    /// What the host has in its store for the header.
    fn stored(&self) -> Option<String> {
        let secrets = crate::ipc::host::Host::secrets(&self.host.host).unwrap();
        let of_list = crate::agent::mcp_servers::list(&self.host.data, "claude");
        let of_list = of_list.unwrap()?;
        let def = of_list.iter().find(|d| d.name == "notes")?;
        crate::agent::mcp_servers::tests::kept_in(secrets, "claude", def, "header.Authorization")
    }
}

/// The whole way: what the program says, the hidden value typed once, the question, and the host's list.
/// No value is in an answer or a log.
#[test]
fn the_desktops_servers_go_to_the_host_with_the_values_it_was_given() {
    let r = rig();
    crate::logging::test_logger();
    let servers = r.read();
    let asks = |known: bool| json!([{"name": "header.Authorization", "label": "Authorization", "known": known, "check": false}]);
    let row = |name: &str, target: &str, enabled: bool, reason: Value, asks: Value| json!({"name": name, "target": target, "here": true, "enabled": enabled, "reason": reason, "asks": asks, "there": null, "signIn": null, "signInError": null});
    let notes = row("notes", "mcp.example.test", true, Value::Null, asks(false));
    let off = row("off one", "off.example.test", false, Value::Null, json!([]));
    let mail = row(
        "claude.ai Mail",
        "",
        true,
        json!("Only on claude.ai"),
        json!([]),
    );
    // a value the server could not take is told here, and holds no other server back
    let long = json!("X-Long is too long");
    let long = row("long", "long.example.test", true, long, json!([]));
    let args = json!([{"name": "args", "label": "the arguments", "known": false, "check": true}]);
    let files = row("files", "files-mcp", true, Value::Null, args);
    assert_eq!(servers, json!([notes, off, mail, long, files]));

    // nothing goes while a value is missing, and a value that cannot be used is not kept
    let asked = ask_in(&r.app, true, || {});
    assert!(r
        .send(&["notes"])
        .unwrap_err()
        .contains("notes: enter Authorization"));
    assert!(r
        .send(&["claude.ai Mail"])
        .unwrap_err()
        .contains("Only on claude.ai"));
    assert!(r
        .type_in("${HOME}")
        .unwrap_err()
        .contains("uses a variable"));
    assert!(asked.messages.lock().unwrap().is_empty());
    r.type_in(SENTINEL).unwrap();
    let sent = r.send(&["notes", "off one"]).unwrap();
    assert_eq!(sent["servers"][0]["asks"], asks(true));
    assert_eq!(sent["servers"][0]["there"]["state"], "unknown");
    assert_eq!(sent["servers"][1]["there"]["state"], "off");
    assert_eq!(r.stored().as_deref(), Some(SENTINEL));
    let question = asked.messages.lock().unwrap().concat();
    let (start, end) = (
        "Send 2 MCP servers of Claude Code with 2 values to \"Studio\" at 127.0.0.1:",
        "? The agent there can read the values. Servers: \"notes\", \"off one\"",
    );
    assert!(
        question.starts_with(start) && question.ends_with(end),
        "{question}"
    );

    // nothing typed is kept here any more: what there is to send again is what the program says
    drafts_of(r.app.handle())
        .unwrap()
        .with(
            &Key {
                window: "main".into(),
                host: "host-1".into(),
                backend: "claude".into(),
            },
            None,
            |d| assert_eq!(d.here[0].0.hidden(), d.here[0].1),
        )
        .unwrap();

    // opened again: the host has the hidden value, so nobody types it twice, and one that is left out
    // is taken off the host
    r.close();
    let servers = r.read();
    assert_eq!(servers[0]["asks"], asks(true));
    let sent = r.send(&["notes"]).unwrap();
    assert_eq!(sent["servers"][1]["there"], Value::Null);
    assert_eq!(r.stored().as_deref(), Some(SENTINEL));
    let said = [
        crate::logging::test_records().concat(),
        sent.to_string(),
        servers.to_string(),
    ];
    for never in [SENTINEL, SEEN] {
        assert!(!said.iter().any(|text| text.contains(never)));
    }
    r.close();
}

/// The server says which of its servers has a sign-in: none is offered again for one that works with a key
/// or without a login.
#[test]
fn a_sign_in_is_offered_where_the_server_says_there_is_one() {
    use McpServerState::{Connected, Failed, NeedsAuth, Unknown};
    use McpTransport::{Http, Sse, Stdio};
    let of = |transport, state, sign_in| {
        sign_in_of(&McpListedServer {
            name: "notes".into(),
            transport,
            target: "mcp.example.test".into(),
            state,
            reason: None,
            stored: Vec::new(),
            sign_in,
        })
    };
    for (transport, state, sign_in, offered) in [
        (Http, NeedsAuth, false, Some(McpSignIn::Offer)),
        (Sse, NeedsAuth, true, Some(McpSignIn::Offer)),
        (Http, Connected, true, Some(McpSignIn::Again)),
        (Http, Connected, false, None),
        (Http, Failed, true, None),
        (Http, Unknown, true, None),
        (Stdio, NeedsAuth, true, None),
        (Stdio, Connected, true, None),
    ] {
        let said = of(transport, state, sign_in);
        assert_eq!(said, offered, "{transport:?} {state:?} {sign_in}");
    }
    // an older server says nothing of it
    let old = json!({"name": "n", "transport": "http", "target": "t", "state": "connected"});
    let old: McpListedServer = serde_json::from_value(old).unwrap();
    assert!(!old.sign_in);
}

#[test]
fn a_header_that_is_sent_again_can_end_the_sign_in_of_a_server_that_works() {
    let header = |name: &str| SecretRef::header(name).unwrap();
    let asks = |state, stored: &[&str], sent: &[&str]| {
        let listed = McpListedServer {
            name: "notes".into(),
            transport: McpTransport::Http,
            target: "mcp.example.test".into(),
            state,
            reason: None,
            stored: stored.iter().map(|n| header(n)).collect(),
            sign_in: false,
        };
        let draft = Draft {
            serial: 1,
            target: None,
            here: Vec::new(),
            unread: None,
            there: McpListReply {
                servers: vec![listed],
                ..Default::default()
            },
            sending: false,
        };
        let values = sent.iter().map(|n| McpValue {
            server: "notes".into(),
            name: header(n),
            value: SecretWire::new("v"),
        });
        let args = McpSetArgs {
            backend: "claude".into(),
            servers: Vec::new(),
            values: values.collect(),
        };
        !draft.may_lose_sign_in(&args).is_empty()
    };
    use McpServerState::{Connected, NeedsAuth};
    assert!(asks(Connected, &["X-Team"], &["X-Team"]));
    assert!(!asks(NeedsAuth, &["X-Team"], &["X-Team"]), "it has none");
    assert!(!asks(Connected, &["X-Team"], &[]), "it is kept");
    let own = ["authorization"];
    assert!(!asks(Connected, &own, &own), "its key is its way in");
}

/// Arguments the program prints in one line are looked at before they go: what was read can be taken as
/// it is, or typed as a list. The page is told how it was read, and never what.
#[test]
fn arguments_that_can_be_read_wrong_are_looked_at_first() {
    let r = rig();
    r.read();
    let asked = ask_in(&r.app, true, || {});
    assert!(r
        .send(&["files"])
        .unwrap_err()
        .contains("files: enter the arguments"));
    assert!(asked.messages.lock().unwrap().is_empty());
    let (title, purpose, prefill) = r.window("files", "args").unwrap();
    assert!(prefill.is_some());
    let Purpose::Held { put, note, .. } = purpose else {
        panic!("another purpose");
    };
    let note = note.unwrap();
    assert!(
        note.starts_with("Read as 3 arguments") && !note.contains("/a"),
        "{note}"
    );
    assert!(put(&title, "--root '/a b'")
        .unwrap_err()
        .contains("must be a list"));
    put(&title, r#"["--root","/a b"]"#).unwrap();
    let (_, _, prefill) = r.window("files", "args").unwrap();
    assert!(prefill.is_none(), "the guess is over once it was answered");
    let sent = r.send(&["files"]).unwrap();
    let there = &sent["servers"][4];
    assert_eq!(there["asks"][0]["known"], true);
    assert_eq!(there["there"]["reason"], "Not on this server");
    r.close();
}

/// This computer's agent cannot say what it has: what the server has is still there to see, and to take
/// away. A list the server cannot read is said, and can be taken away too.
#[test]
fn the_list_of_the_server_stands_without_the_one_of_this_computer() {
    let r = rig();
    r.read();
    ask_in(&r.app, true, || {});
    r.send(&["off one"]).unwrap();
    r.close();
    let window = r
        .app
        .state::<crate::state::AppState>()
        .get_or_create("main");
    let gone = ConfigValue::String("/nowhere/claude".into());
    let mut settings = window.settings.write();
    settings
        .as_mut()
        .unwrap()
        .set_global("agent.binary-path", gone)
        .unwrap();
    drop(settings);
    let read = call(&r.app, "server_mcp_read", args(json!({}))).unwrap();
    assert!(read["unread"].is_string(), "{read}");
    assert_eq!(read["servers"][0]["name"], "off one");
    assert_eq!(read["servers"][0]["here"], false);

    std::fs::write(r.host.data.join(crate::agent::mcp_servers::FILE), "{").unwrap();
    let read = call(&r.app, "server_mcp_read", args(json!({}))).unwrap();
    assert_eq!(
        (&read["damaged"], &read["servers"]),
        (&json!(true), &json!([]))
    );
    let sent = r.send(&[]).unwrap();
    assert_eq!(sent["damaged"], false);
    r.close();
}

/// What was typed goes with the feature, as with the window.
#[test]
fn nothing_typed_outlives_the_feature() {
    let r = rig();
    r.read();
    r.type_in(SENTINEL).unwrap();
    let drafts = drafts_of(r.app.handle()).unwrap();
    crate::features::exit(r.app.handle());
    assert!(drafts.open.lock().is_empty());
}

/// A no, a step that was closed while the person was asked, and a server that is another one by then:
/// nothing is sent, and nothing typed is kept.
#[test]
fn nothing_goes_without_a_yes_for_the_list_and_the_server_that_were_shown() {
    let r = rig();
    r.read();
    r.type_in(SENTINEL).unwrap();
    let no = ask_in(&r.app, false, || {});
    assert_eq!(r.send(&["notes"]).unwrap(), Value::Null);
    assert_eq!(no.messages.lock().unwrap().len(), 1);

    // one send at a time, also from the page's own second click
    let drafts = drafts_of(r.app.handle()).unwrap();
    let while_asked = r.app.handle().clone();
    ask_in(&r.app, true, move || {
        let key = Key {
            window: "main".into(),
            host: "host-1".into(),
            backend: "claude".into(),
        };
        let again = send(&while_asked, &drafts, &key, &["notes".into()]);
        assert!(again
            .unwrap_err()
            .to_string()
            .contains("being sent already"));
        drafts.close("main", Some("host-1"));
    });
    assert!(r.send(&["notes"]).unwrap_err().contains("Nothing was sent"));
    assert_eq!(r.stored(), None);
    assert!(r.type_in(SENTINEL).unwrap_err().contains("was closed"));

    r.read();
    r.type_in(SENTINEL).unwrap();
    ask_in(&r.app, true, || {});
    let elsewhere = json!({"id": "host-1", "patch": {"address": crate::test_port::CLOSED[0]}});
    call(&r.app, "server_host_update", elsewhere).unwrap();
    assert!(r
        .send(&["notes"])
        .unwrap_err()
        .contains("changed meanwhile"));
    assert_eq!(r.stored(), None);
    // the window closes with the step open
    crate::features::workspace_close(r.app.handle(), "main");
    assert!(r.type_in(SENTINEL).is_err());
}
