//! `mcp.auth.*` on the real host with a fake `claude`: a sign-in to a server of the list from a paired
//! desktop, and a chat beside it. OpenCode's half: `features/opencode/rust/host_tests.rs`.

use super::agent_host_tests::{agent_host, AgentHost};
use super::feature_tests::wait_for;
use crate::agent::mcp_servers::VAR_PREFIX;
use crate::control::mcp::{self, McpAuthFinishArgs, McpAuthStartArgs};
use crate::ipc::protocol::{ErrorCode, IpcError};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use url::Url;

const SENTINEL: &str = "sentinel-Ma18-header";
const CODE: &str = "sentinel-Ma18-code";

/// The host with a list for its `claude`: a server with a value of its own, one that takes no sign-in
/// and one that is off.
fn host() -> Option<AgentHost> {
    let h = agent_host()?;
    crate::logging::test_logger();
    crate::control::devices::add(&h.served.data, "desk-1", "Desk", "a-token", 1).unwrap();
    give(&h);
    Some(h)
}

fn give(h: &AgentHost) {
    let server = |name: &str, more: Value| {
        let mut server = json!({"name": name, "transport": "http",
            "address": "https://mcp.example.test", "enabled": true});
        let more = more.as_object().unwrap().clone();
        server.as_object_mut().unwrap().extend(more);
        server
    };
    let args = json!({
        "backend": "claude",
        "servers": [
            server("my notes", json!({"values": ["header.X-Team"]})),
            server("open", json!({"oauth": {"off": true}})),
            server("off", json!({"enabled": false})),
            server("no-client", json!({})),
        ],
        "values": [{"server": "my notes", "name": "header.X-Team", "value": SENTINEL}],
    });
    h.served.control("mcp.set", args).unwrap();
}

fn start(h: &AgentHost, server: &str, again: bool) -> Result<Value, IpcError> {
    let args = json!({"backend": "claude", "server": server, "port": 41999, "again": again});
    h.served.control("mcp.auth.start", args)
}

fn finish(h: &AgentHost, started: &Value, callback: &str) -> Result<Value, IpcError> {
    let args = json!({"attempt": started["attempt"], "callback": callback});
    h.served.control("mcp.auth.finish", args)
}

/// Where the browser ends, signed in, on the page of `started`.
fn callback(started: &Value, query: &str) -> String {
    let url = Url::parse(started["url"].as_str().unwrap()).unwrap();
    let of = |name: &str| url.query_pairs().find(|(k, _)| k == name).unwrap().1;
    format!("{}?{query}&state={}", of("redirect_uri"), of("state"))
}

fn state(h: &AgentHost, refresh: bool) -> Value {
    let args = json!({"backend": "claude", "refresh": refresh});
    let reply = h.served.control("mcp.list", args).unwrap();
    assert_eq!(reply["can_check"], true);
    assert_eq!(reply.get("error"), None, "{reply}");
    reply["servers"][0]["state"].clone()
}

/// What a process was given of the servers, and whose it is.
fn twin((argv, env): (Vec<String>, String)) -> (Value, BTreeMap<String, String>) {
    let at = argv.iter().position(|a| a == "--mcp-config").unwrap();
    let file = std::fs::read_to_string(&argv[at + 1]).unwrap();
    let of_it = |name: &str| {
        let names = ["HOME", "WRITER_HOST", "WRITER_VAULT", "XDG_CONFIG_HOME"];
        name.starts_with(VAR_PREFIX) || name.starts_with("CLAUDE") || names.contains(&name)
    };
    let env = env.lines().filter_map(|l| l.split_once('='));
    let env = env.filter(|(name, _)| of_it(name));
    (
        serde_json::from_str(&file).unwrap(),
        env.map(|(k, v)| (k.to_string(), v.to_string())).collect(),
    )
}

/// How often the fake was asked `subtype` of a server.
fn asked(h: &AgentHost, subtype: &str) -> usize {
    let log = std::fs::read_to_string(&h.log).unwrap();
    let lines = log
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    lines.filter(|l| l["subtype"] == subtype).count()
}

/// The whole way: the server needs a sign-in, the desktop makes it, and a chat that started before it
/// connects, with no word of it in the log and no token anywhere in an answer.
#[test]
fn a_desktop_signs_in_to_a_server_and_the_chats_that_run_connect_to_it() {
    let Some(h) = host() else { return };
    assert_eq!(state(&h, true), "needs-auth");
    let chat = h.chat();
    h.send(&chat, "hello");
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello");
    let of_chat = twin(h.launch());
    assert!(of_chat.1.values().any(|v| v == SENTINEL));

    let started = start(&h, "my notes", false).unwrap();
    // Claude keeps a sign-in by the server's whole definition: a process with another one would sign
    // in for nobody
    assert_eq!(twin(h.launch()), of_chat);
    assert_eq!(
        started["redirect"],
        json!({"host": "localhost", "port": 41999, "path": "/callback"})
    );
    assert_eq!(started["expires"], 300);

    let wrong = finish(
        &h,
        &started,
        "http://localhost:41999/callback?code=c&state=x",
    );
    assert_eq!(wrong.unwrap_err().code, ErrorCode::InvalidArgs);
    assert_eq!(asked(&h, "mcp_oauth_callback_url"), 0, "it is not asked");
    let before = asked(&h, "mcp_reconnect");
    let end = callback(&started, &format!("code={CODE}"));
    assert_eq!(
        finish(&h, &started, &end).unwrap(),
        json!({"state": "connected"})
    );
    assert_eq!(state(&h, false), "connected", "without asking again");
    assert_eq!(state(&h, true), "connected", "and when asked");
    wait_for("the chat connects too", || {
        asked(&h, "mcp_reconnect") == before + 2
    });
    let over = finish(&h, &started, &end).unwrap_err();
    assert_eq!(over.code, ErrorCode::NotFound);

    let text = started["url"].as_str().unwrap();
    let said = crate::logging::test_records();
    for hidden in [SENTINEL, CODE, text, "&state="] {
        assert!(!said.iter().any(|l| l.contains(hidden)), "in the log");
    }
    assert!(said.iter().any(|l| l == "mcp server signed in"));
    h.chats().sessions().kill_all();
}

/// Claude gives up the sign-in a server has before it asks for another.
#[test]
fn a_server_that_works_is_signed_in_again_only_when_the_call_says_so() {
    let Some(h) = host() else { return };
    let started = start(&h, "my notes", false).unwrap();
    finish(&h, &started, &callback(&started, "code=c")).unwrap();
    let refused = start(&h, "my notes", false).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert_eq!(state(&h, true), "connected", "nothing was lost");
    let again = start(&h, "my notes", true).unwrap();
    let args = json!({"attempt": again["attempt"]});
    h.served.control("mcp.auth.cancel", args.clone()).unwrap();
    h.served.control("mcp.auth.cancel", args).unwrap();
    let over = finish(&h, &again, &callback(&again, "code=c")).unwrap_err();
    assert_eq!(over.code, ErrorCode::NotFound);
    assert_eq!(state(&h, false), "needs-auth", "every desktop is told");
    assert_eq!(state(&h, true), "needs-auth", "what the person agreed to");
}

/// A provider that takes the renewal back, as Claude finds it: signing in works again, with no question.
#[test]
fn a_sign_in_that_is_no_longer_good_is_made_again() {
    let Some(h) = host() else { return };
    let started = start(&h, "my notes", false).unwrap();
    finish(&h, &started, &callback(&started, "code=c")).unwrap();
    let home = h.log.with_file_name("home");
    let signed_in = std::fs::read_dir(&home).unwrap().filter_map(|entry| {
        let path = entry.unwrap().path();
        let name = path.file_name()?.to_str()?;
        name.starts_with("mcp-").then_some(path)
    });
    let signed_in: Vec<_> = signed_in.collect();
    assert_eq!(signed_in.len(), 1);
    std::fs::remove_file(&signed_in[0]).unwrap();
    assert_eq!(state(&h, true), "needs-auth");
    let again = start(&h, "my notes", false).unwrap();
    let done = finish(&h, &again, &callback(&again, "code=c")).unwrap();
    assert_eq!(done, json!({"state": "connected"}));
}

/// Which servers are signed in to is said by the host, which has the whole definition and the values.
#[test]
fn a_server_with_a_key_of_its_own_is_not_said_to_have_a_sign_in() {
    let Some(h) = host() else { return };
    let list = |servers: Value, values: Value| {
        let args = json!({"backend": "claude", "servers": servers, "values": values});
        let reply = h.served.control("mcp.set", args).unwrap();
        reply["servers"][0]["sign_in"] == true
    };
    let one = |more: Value| {
        let mut one = json!({"name": "notes", "transport": "http", "address": "https://mcp.example.test", "enabled": true});
        let more = more.as_object().unwrap().clone();
        one.as_object_mut().unwrap().extend(more);
        json!([one])
    };
    let value =
        |name: &str, value: &str| json!([{"server": "notes", "name": name, "value": value}]);
    let (path, key) = (json!({"values": ["path"]}), "k".repeat(20));
    assert!(list(one(json!({})), json!([])));
    assert!(list(one(path.clone()), value("path", "/mcp")));
    assert!(!list(one(path.clone()), value("path", "/mcp?key=1")));
    let long = format!("/{key}/mcp");
    assert!(!list(one(path), value("path", &long)));
    for header in ["header.Authorization", "header.X-Api-Key"] {
        assert!(!list(one(json!({"values": [header]})), value(header, "v")));
    }
    let client = json!({"values": ["header.X-Team"], "oauth": {"client_id": "an-id"}});
    assert!(list(one(client), value("header.X-Team", "v")));
    assert!(!list(one(json!({"oauth": {"off": true}})), json!([])));
    let program =
        json!([{"name": "notes", "transport": "stdio", "command": "sh", "enabled": true}]);
    assert!(!list(program, json!([])));
}

#[test]
fn what_cannot_be_signed_in_to_says_why() {
    let Some(h) = host() else { return };
    let why = |server: &str| {
        let refused = start(&h, server, false).unwrap_err();
        (refused.code, refused.message)
    };
    let gone = "this server is not there, or cannot run on the server";
    assert_eq!(why("another"), (ErrorCode::NotFound, gone.into()));
    assert_eq!(why("off"), (ErrorCode::NotFound, gone.into()));
    let none = "this server takes no sign-in";
    assert_eq!(why("open"), (ErrorCode::Unavailable, none.into()));
    let id = "this server needs a client id";
    assert_eq!(why("no-client"), (ErrorCode::Unavailable, id.into()));

    let started = start(&h, "my notes", false).unwrap();
    // a start that cannot be leaves the one that waits alone
    let switch = |off: &[&str]| {
        let off = off.iter().map(|k| k.to_string()).collect();
        let key = "agent.claude.disabled-mcp-servers";
        let host: &dyn crate::features::Host = &h.served.host;
        host.write_global_setting(key, crate::config::ConfigValue::List(off))
            .unwrap();
    };
    switch(&["my_notes", "off"]);
    assert_eq!(why("my notes"), (ErrorCode::NotFound, gone.into()));
    switch(&["off"]);
    let no = callback(&started, "error=access_denied");
    let refused = finish(&h, &started, &no).unwrap_err();
    assert_eq!(refused.message, "the sign-in was refused");
}

/// A new list has other servers; a desktop that is no longer paired has no say.
#[test]
fn a_new_list_ends_it_and_so_does_a_revoked_desktop() {
    let Some(h) = host() else { return };
    let started = start(&h, "my notes", false).unwrap();
    give(&h);
    let end = callback(&started, "code=c");
    let over = finish(&h, &started, &end).unwrap_err();
    assert_eq!(over.code, ErrorCode::NotFound);

    let chats = h.chats();
    let sessions = chats.sessions();
    let over = || Some(IpcError::new(ErrorCode::Timeout, "late"));
    let args: McpAuthStartArgs =
        serde_json::from_value(json!({"backend": "claude", "server": "my notes", "port": 1}))
            .unwrap();
    let late = mcp::auth_start(&h.served.host, &args, &over).unwrap_err();
    assert_eq!(late.code, ErrorCode::Timeout);

    let started = start(&h, "my notes", false).unwrap();
    crate::control::devices::revoke(&h.served.data, "desk-1").unwrap();
    let end = callback(&started, "code=c");
    let refused = finish(&h, &started, &end).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Unauthorized);
    assert_eq!(asked(&h, "mcp_oauth_callback_url"), 0);
    sessions.stop();
    let attempt = started["attempt"].as_str().unwrap();
    assert!(sessions.mcp_auth().finish(attempt, &end).is_err());

    // the agent itself has no way to it
    for name in ["mcp.auth.start", "mcp_auth_start"] {
        let refused = h.served.call(name, json!({})).unwrap_err();
        assert_eq!(refused, format!("unknown tool: {name}"));
    }
}

/// The frames both sides are pinned to: no field is for a token or a value, and what has a code or a
/// state in it does not print.
#[test]
fn the_vectors_have_no_field_for_a_token_and_no_address_prints() {
    let raw = include_str!("../../../shared/control-vectors.json");
    let doc: Value = serde_json::from_str(raw).unwrap();
    let frame = |name: &str| -> Value {
        let frames = doc["frames"].as_array().unwrap();
        let case = frames.iter().find(|case| case["name"] == name);
        case.unwrap_or_else(|| panic!("no vector {name}"))["frame"].clone()
    };
    let keys = |v: &Value| -> Vec<String> { v.as_object().unwrap().keys().cloned().collect() };
    let args = |name: &str| frame(name)["args"].clone();
    let answer = |name: &str| frame(name)["outcome"]["Ok"].clone();

    let sent = args("call mcp.auth.start");
    let read: McpAuthStartArgs = serde_json::from_value(sent.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), sent);
    let sent = answer("reply to mcp.auth.start");
    assert_eq!(keys(&sent), ["attempt", "url", "redirect", "expires"]);
    let read: mcp::McpAuthStartReply = serde_json::from_value(sent.clone()).unwrap();
    assert!(!format!("{read:?}").contains(sent["url"].as_str().unwrap()));
    assert_eq!(serde_json::to_value(&read).unwrap(), sent);

    let sent = args("call mcp.auth.finish");
    assert_eq!(keys(&sent), ["attempt", "callback"]);
    let read: McpAuthFinishArgs = serde_json::from_value(sent.clone()).unwrap();
    assert!(!format!("{read:?}").contains("code="));
    assert_eq!(serde_json::to_value(&read).unwrap(), sent);
    let sent = answer("reply to mcp.auth.finish");
    assert_eq!(keys(&sent), ["state"]);
    serde_json::from_value::<mcp::McpAuthFinishReply>(sent).unwrap();
    let sent = args("call mcp.auth.cancel");
    assert_eq!(keys(&sent), ["attempt"]);
    serde_json::from_value::<mcp::McpAuthCancelArgs>(sent).unwrap();
}
