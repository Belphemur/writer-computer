//! `mcp.list` and `mcp.set` on the real host (`control/mcp.rs`), and a chat of the host that starts with
//! what they gave it. OpenCode's half of the start: `features/opencode/rust/host_tests.rs`.

use super::agent_host_tests::{agent_host, AgentHost};
use crate::agent::events::{McpServerStatus, McpState};
use crate::agent::mcp_servers::{FILE, VAR_PREFIX};
use crate::control::mcp::{self, McpListReply, McpSetArgs};
use crate::features::{host_list, Host};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::serve::SERVE_LABEL;
use serde_json::{json, Value};
use std::path::Path;

const SENTINEL: &str = "sentinel-Lp64-header";
const PATH_SENTINEL: &str = "/mcp?key=sentinel-Lp64-path";

/// Servers of every kind, with the values they need: one in reach, one that is off, one whose program
/// this host does not have, and one whose program it has.
fn given(program: &str) -> Value {
    json!({
        "backend": "claude",
        "servers": [
            {"name": "notes", "transport": "http", "address": "https://mcp.example.test",
             "values": ["header.Authorization", "path"], "enabled": true},
            {"name": "off one", "transport": "sse", "address": "https://off.example.test", "enabled": false},
            {"name": "missing", "transport": "stdio", "command": "no-such-program-here", "enabled": true},
            {"name": "files", "transport": "stdio", "command": program,
             "values": ["args", "env.FILES_TOKEN"], "enabled": true},
        ],
        "values": [
            {"server": "notes", "name": "header.Authorization", "value": SENTINEL},
            {"server": "notes", "name": "path", "value": PATH_SENTINEL},
            {"server": "files", "name": "args", "value": "[\"--root\",\"a b\"]"},
            {"server": "files", "name": "env.FILES_TOKEN", "value": "sentinel-Lp64-env"},
        ],
    })
}

/// The host, paired with `desk-1`, and a program a server of the list can be.
fn host() -> Option<(AgentHost, String)> {
    let h = agent_host()?;
    crate::control::devices::add(&h.served.data, "desk-1", "Desk", "a-token", 1).unwrap();
    let program = h.served.data.with_file_name("files-mcp");
    crate::test_script::write_program(&program, "#!/bin/sh\n");
    let program = program.to_str().unwrap().to_string();
    Some((h, program))
}

fn set(h: &AgentHost, args: Value) -> Result<Value, IpcError> {
    h.served.control("mcp.set", args)
}

fn list(h: &AgentHost) -> Value {
    let args = json!({"backend": "claude"});
    h.served.control("mcp.list", args).unwrap()["servers"].clone()
}

/// Every file below `dir` that has `text` in it.
fn files_with(dir: &Path, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if entry.file_type().unwrap().is_dir() {
            found.extend(files_with(&path, text));
        } else if std::fs::read(&path).is_ok_and(|b| String::from_utf8_lossy(&b).contains(text)) {
            found.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    found
}

#[test]
fn a_chat_of_the_host_starts_with_the_servers_it_was_given() {
    let Some((h, program)) = host() else { return };
    crate::logging::test_logger();
    let reply = set(&h, given(&program)).unwrap();
    assert_eq!(reply["servers"], list(&h));
    let rows: Vec<(&str, &str, &str)> = reply["servers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            let text = |key: &str| s[key].as_str().unwrap_or_default();
            (text("name"), text("state"), text("reason"))
        })
        .collect();
    assert_eq!(
        rows,
        [
            ("notes", "unknown", ""),
            ("off one", "off", ""),
            ("missing", "unavailable", "Not on this server"),
            ("files", "unknown", ""),
        ]
    );
    assert_eq!(
        reply["servers"][0]["stored"],
        json!(["header.Authorization", "path"])
    );
    assert_eq!(reply["servers"][0]["target"], "mcp.example.test");
    assert!(!reply.to_string().contains("sentinel"));
    let off = "agent.claude.disabled-mcp-servers";
    assert_eq!(host_list(&h.served.host, SERVE_LABEL, off), ["off_one"]);

    let chat = h.chat();
    h.send(&chat, "hello");
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello");
    let (argv, env) = h.launch();
    let at = argv.iter().position(|a| a == "--mcp-config").unwrap();
    let file = std::fs::read_to_string(&argv[at + 1]).unwrap();
    let servers = serde_json::from_str::<Value>(&file).unwrap()["mcpServers"].clone();
    let names: Vec<&String> = servers.as_object().unwrap().keys().collect();
    assert_eq!(
        names,
        ["notes", "files"],
        "what is off or cannot run is not there"
    );
    assert!(!file.contains("sentinel") && !argv.join(" ").contains("sentinel"));
    // each reference of the file is a variable of the process, and the value is there only
    let value_of = |reference: &str| {
        let var = reference.trim_start_matches("${").trim_end_matches('}');
        assert!(var.starts_with(VAR_PREFIX), "{reference}");
        let line = env.lines().find_map(|l| l.strip_prefix(&format!("{var}=")));
        line.unwrap().to_string()
    };
    let notes = &servers["notes"];
    assert_eq!(
        value_of(notes["headers"]["Authorization"].as_str().unwrap()),
        SENTINEL
    );
    let url = notes["url"].as_str().unwrap();
    let path = url.strip_prefix("https://mcp.example.test").unwrap();
    assert_eq!(value_of(path), PATH_SENTINEL);
    let args = servers["files"]["args"].as_array().unwrap();
    assert_eq!(value_of(args[1].as_str().unwrap()), "a b");

    // the chat's own key to Writer's tools is not for the program of a server
    assert_eq!(servers["files"]["env"]["WRITER_CHAT_KEY"], "");

    // what a title, model or version call is started with has none of them
    let other = crate::serve::agents::injected_env_for(h.served.host.secrets(), "claude");
    assert!(!other.iter().any(|(var, _)| var.starts_with(VAR_PREFIX)));

    // no file but the store has a value (the fake writes down its environment, beside this folder)
    let store = crate::serve::secrets::SECRETS_FILE;
    assert_eq!(files_with(&h.served.data, "sentinel-Lp64"), [store]);
    assert!(h.served.data.join(FILE).is_file());
    let said = crate::logging::test_records();
    assert!(!said.iter().any(|line| line.contains("sentinel-Lp64")));
    assert!(said
        .iter()
        .any(|l| l == "mcp servers replaced (servers=4, values=4)"));

    // and a list of nothing takes it all back
    set(&h, json!({"backend": "claude", "servers": []})).unwrap();
    assert!(files_with(&h.served.data, "sentinel-Lp64").is_empty());
    assert!(host_list(&h.served.host, SERVE_LABEL, off).is_empty());
}

/// Nothing but the paired desktop's own call changes the list, and only between turns.
#[test]
fn a_list_is_refused_in_a_turn_without_a_pairing_or_too_late() {
    let Some((h, program)) = host() else { return };
    let code = |answer: Result<Value, IpcError>| answer.unwrap_err().code;
    let chat = h.chat();
    h.send(&chat, "[fake:slow] half an answer");
    assert!(h.chats().turn(&chat.chat_id).running);
    let refused = set(&h, given(&program)).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    h.chats().sessions().kill_all();
    super::feature_tests::wait_for("the chat is over", || {
        h.chats().sessions().working_on("claude") == 0
    });

    let late = |args: Value| {
        let args: McpSetArgs = serde_json::from_value(args).unwrap();
        let over = || Some(IpcError::new(ErrorCode::Timeout, "late"));
        mcp::set(&h.served.host, &args, &over).map(|_: McpListReply| ())
    };
    assert_eq!(late(given(&program)).unwrap_err().code, ErrorCode::Timeout);
    crate::control::devices::revoke(&h.served.data, "desk-1").unwrap();
    assert_eq!(code(set(&h, given(&program))), ErrorCode::Unauthorized);
    assert_eq!(list(&h), json!([]));
    assert!(files_with(&h.served.data, "sentinel-Lp64").is_empty());

    // the agent itself has no way to it
    for name in ["mcp.set", "mcp_set"] {
        let refused = h.served.call(name, given(&program)).unwrap_err();
        assert_eq!(refused, format!("unknown tool: {name}"));
    }
    let refused = h.served.shell(&["mcp.set", "backend=claude"]).stderr;
    assert!(refused.contains("unknown command"), "{refused}");
}

/// What is off is off before a value of the new list is stored, and a turn that begins while the change
/// is being looked at stops it: its process goes on with what it was started with.
#[test]
fn what_is_off_is_switched_off_first_and_a_turn_that_just_began_stops_the_change() {
    let Some((h, program)) = host() else { return };
    let off = "agent.claude.disabled-mcp-servers";
    let args: McpSetArgs = serde_json::from_value(given(&program)).unwrap();
    let asked = std::cell::Cell::new(0);
    let over = || {
        asked.set(asked.get() + 1);
        let now = host_list(&h.served.host, SERVE_LABEL, off);
        let want: &[&str] = if asked.get() == 1 { &[] } else { &["off_one"] };
        assert_eq!(now, want, "asked {} times", asked.get());
        None
    };
    mcp::set(&h.served.host, &args, &over).unwrap();
    assert_eq!(
        asked.get(),
        2,
        "before anything is written, and at the store"
    );

    let had = list(&h);
    let chat = h.chat();
    let begin = || {
        if !h.chats().turn(&chat.chat_id).running {
            h.send(&chat, "[fake:slow] half an answer");
        }
        None
    };
    let nothing: McpSetArgs =
        serde_json::from_value(json!({"backend": "claude", "servers": []})).unwrap();
    let refused = mcp::set(&h.served.host, &nothing, &begin).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Conflict);
    assert!(h.chats().turn(&chat.chat_id).running, "its process lives");
    assert_eq!(list(&h), had);
    assert_eq!(host_list(&h.served.host, SERVE_LABEL, off), ["off_one"]);
    h.chats().sessions().kill_all();
}

/// A list that cannot be read says so, and is replaced by the next one; what a server did before its
/// address changed is not said of the new one; and a switch that would take another server with it is
/// refused before anything changes.
#[test]
fn a_list_is_what_it_says_it_is() {
    let Some((h, program)) = host() else { return };
    let ask = |h: &AgentHost| {
        h.served
            .control("mcp.list", json!({"backend": "claude"}))
            .unwrap()
    };
    std::fs::write(h.served.data.join(FILE), "{").unwrap();
    assert_eq!(
        ask(&h),
        json!({"servers": [], "can_check": true, "damaged": true})
    );
    set(&h, given(&program)).unwrap();
    assert_eq!(ask(&h).get("damaged"), None);

    let seen = [McpServerStatus {
        name: "notes".into(),
        status: McpState::Connected,
        in_process: false,
    }];
    let root = h.served.host.workspace_root(SERVE_LABEL).unwrap();
    h.chats().sessions().mcp().observe("claude", &root, &seen);
    assert_eq!(list(&h)[0]["state"], "connected");
    let mut moved = given(&program);
    moved["servers"][0]["address"] = json!("https://elsewhere.example.test");
    set(&h, moved).unwrap();
    assert_eq!(list(&h)[0]["state"], "unknown");

    let before = list(&h);
    let two = |first: bool| {
        json!({"backend": "claude", "servers": [
            {"name": "tools", "transport": "http", "address": "https://a.example.test", "enabled": first},
            {"name": "tools__files", "transport": "http", "address": "https://b.example.test", "enabled": true},
        ]})
    };
    let refused = set(&h, two(false)).unwrap_err();
    assert_eq!(refused.code, ErrorCode::InvalidArgs);
    assert!(
        refused.message.starts_with("tools__files: "),
        "{}",
        refused.message
    );
    assert_eq!(list(&h), before);
    set(&h, two(true)).unwrap();
}

/// The frames both sides are pinned to. What a later version adds to a server of the list, or a state
/// this one does not know, is read.
#[test]
fn the_vectors_are_a_list_sent_and_a_list_answered() {
    let raw = include_str!("../../../shared/control-vectors.json");
    let doc: Value = serde_json::from_str(raw).unwrap();
    let frame = |name: &str| -> Value {
        let frames = doc["frames"].as_array().unwrap();
        let case = frames.iter().find(|case| case["name"] == name);
        case.unwrap()["frame"].clone()
    };
    let sent: McpSetArgs = serde_json::from_value(frame("call mcp.set")["args"].clone()).unwrap();
    for server in &sent.servers {
        server.check(&["${"]).unwrap();
    }
    assert_eq!(sent.values.len(), 4);
    let printed = format!("{sent:?}");
    for value in &sent.values {
        // by its name: the failure would print it
        let said = printed.contains(&format!("{:?}", value.value.expose()));
        assert!(!said, "{}", value.name.as_str());
    }
    let asked = frame("call mcp.list")["args"].clone();
    assert!(
        serde_json::from_value::<mcp::McpListArgs>(asked)
            .unwrap()
            .refresh
    );
    let mut answer = frame("reply to mcp.list")["outcome"]["Ok"].clone();
    let read: McpListReply = serde_json::from_value(answer.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), answer);
    answer["servers"][0]["state"] = json!("a state of later");
    answer["servers"][0]["signIn"] = json!({"since": 1});
    let read: McpListReply = serde_json::from_value(answer).unwrap();
    assert_eq!(read.servers[0].state, mcp::McpServerState::Unknown);
}

/// What the host says to a list it does not take, and that it kept the one it had.
#[test]
fn a_list_that_cannot_be_used_is_refused_whole() {
    let Some((h, program)) = host() else { return };
    set(&h, given(&program)).unwrap();
    let had = list(&h);
    let with = |change: &dyn Fn(&mut Value)| {
        let mut args = given(&program);
        change(&mut args);
        set(&h, args).unwrap_err()
    };
    type Change = fn(&mut Value);
    let cases: [(Change, &str); 3] = [
        (
            |a| a["values"][0]["server"] = json!("another"),
            "a value is for a server that is not in the list",
        ),
        (
            |a| a["values"][0]["value"] = json!("${HOME}"),
            "notes: Authorization uses a variable",
        ),
        (
            |a| a["servers"][0]["name"] = json!("writer"),
            "writer: the name is Writer's own",
        ),
    ];
    for (change, why) in cases {
        let refused = with(&change);
        assert_eq!(
            (refused.code, refused.message.as_str()),
            (ErrorCode::InvalidArgs, why)
        );
    }
    // a value that is not sent is not given to another address
    let refused = with(&|a| {
        a["servers"][0]["address"] = json!("https://elsewhere.example.test");
        a["values"].as_array_mut().unwrap().remove(0);
    });
    assert_eq!(refused.message, "notes: enter Authorization");
    assert_eq!(list(&h), had);
}
