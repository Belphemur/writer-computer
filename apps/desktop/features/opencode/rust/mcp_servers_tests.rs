//! OpenCode's own answer read into definitions, and the entry of a server a desktop gave this one.

use super::*;
use crate::agent::mcp_servers::{replace, SentValue, Store};
use crate::plugin_secrets::{MemoryBackend, PluginSecrets};

const SENTINEL: &str = "sentinel-Wq18-opencode";

fn own() -> &'static Path {
    Path::new("/app/opencode/vault.json")
}

/// A reply as the contract has it: the user's two documents, then Writer's.
fn reply() -> Value {
    json!([
        {"path": "/home/u/.config/opencode/opencode.json", "info": {"mcp": {"servers": {
            "gh": {
                "type": "remote", "url": format!("https://mcp.example.test/v1?key={SENTINEL}"),
                "headers": {"Authorization": format!("Bearer {SENTINEL}"), "X-Team": "{env:TEAM}"},
                "oauth": {"client_id": "writer", "client_secret": SENTINEL, "scope": "read", "callback_port": 3118},
            },
            "files": {
                "type": "local", "command": ["npx", "-y", "files-mcp", "--token", SENTINEL], "cwd": "/home/u/x",
                "environment": {"API_TOKEN": SENTINEL},
            },
            "plain": {"type": "remote", "url": "https://plain.example.test", "oauth": false},
            "home": {"type": "remote", "url": "{env:HOST}/mcp"},
            "in-url": {"type": "remote", "url": format!("https://u:{SENTINEL}@mcp.example.test/")},
        }}}},
        {"path": "/home/u/.config/opencode/local.json", "info": {"mcp": {"servers": {
            "files": {"disabled": true},
        }}}},
        {"path": "/app/opencode/vault.json", "info": {"mcp": {"servers": {
            "writer": {"type": "local", "command": ["writer", "mcp"]},
            "placed": {"type": "local", "command": ["true"], "disabled": true},
        }}}},
    ])
}

fn named<'a>(all: &'a [ReadServer], name: &str) -> &'a ReadServer {
    all.iter().find(|s| s.def.name == name).unwrap()
}

#[test]
fn the_users_servers_are_read_whole_and_writers_document_is_not() {
    let all = definitions(&reply(), own());
    let names: Vec<&str> = all.iter().map(|s| s.def.name.as_str()).collect();
    assert_eq!(
        names,
        ["gh", "files", "plain", "home", "in-url"],
        "in the order of the document"
    );
    let gh = named(&all, "gh");
    assert_eq!(gh.def.address.as_deref(), Some("https://mcp.example.test"));
    assert_eq!(
        gh.hidden(),
        [SecretRef::header("X-Team").unwrap()],
        "a reference to this machine is not a value"
    );
    let oauth = gh.def.oauth.as_ref().unwrap();
    assert_eq!(oauth.client_id.as_deref(), Some("writer"));
    assert_eq!(oauth.callback_port, Some(3118));
    let files = named(&all, "files");
    assert!(
        !files.def.enabled,
        "the later document switched it off and kept the rest"
    );
    assert_eq!(files.def.command.as_deref(), Some("npx"));
    assert_eq!(
        files.values.0["args"],
        json!(["-y", "files-mcp", "--token", SENTINEL]).to_string()
    );
    assert!(named(&all, "plain").def.oauth.as_ref().unwrap().off);
    let why = |name| named(&all, name).not_sent.clone().unwrap();
    assert_eq!(why("home"), "its address is not a web address");
    assert_eq!(why("in-url"), "its address has a password in it");
}

/// Both places that hold OpenCode's answer have no word that logs or prints.
#[test]
fn the_reader_of_the_definitions_cannot_log() {
    let live = crate::path_inventory_tests::live_code();
    crate::agent::mcp_servers::tests::assert_silent(&live["features/opencode/rust/mcp_servers.rs"]);
    let server = &live["features/opencode/rust/server.rs"];
    let from = server.find("pub fn mcp_definitions").unwrap();
    let body = &server[from..from + server[from..].find("\n    }\n").unwrap()];
    assert!(body.contains("api::CONFIG"));
    crate::agent::mcp_servers::tests::assert_silent(body);
}

/// The values OpenCode answers in clear are in `values`, and in no definition or `Debug`.
#[test]
fn no_definition_has_a_value() {
    for server in definitions(&reply(), own()) {
        let wire = serde_json::to_string(&server.def).unwrap();
        for text in [wire, format!("{server:?}")] {
            assert!(!text.contains(SENTINEL), "{}", server.def.name);
        }
    }
}

#[test]
fn an_entry_names_variables_and_never_a_value() {
    let dir = tempfile::tempdir().unwrap();
    let bin = dir.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    crate::test_script::write_program(&bin.join("files-mcp"), "#!/bin/sh\n");
    let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
    let mut files = ReadServer::new(McpServerDef::named("files", McpTransport::Stdio));
    files.def.command = bin.join("files-mcp").to_str().map(String::from);
    files.add_args(&["--root".into(), "a b".into()]).unwrap();
    files.add(SecretRef::env("API_TOKEN").unwrap(), Some(SENTINEL));
    let gh = definitions(
        &json!([{"path": "/x", "info": {"mcp": {"servers": {"gh": {
            "type": "remote", "url": format!("https://mcp.example.test/v1?key={SENTINEL}"),
            "headers": {"Authorization": format!("Bearer {SENTINEL}")},
            "oauth": {"client_id": "writer", "client_secret": SENTINEL},
        }}}}}]),
        own(),
    );
    let all: Vec<&ReadServer> = [&files].into_iter().chain(&gh).collect();
    let of = |s: &'_ &'_ ReadServer| -> Vec<(String, SecretRef, String)> {
        let values = s
            .values()
            .map(|(n, v)| (s.def.name.clone(), n.clone(), v.into()));
        values.collect()
    };
    let refs: Vec<(String, SecretRef, String)> = all.iter().flat_map(of).collect();
    let sent: Vec<SentValue<'_>> = refs
        .iter()
        .map(|(server, name, value)| SentValue {
            server,
            name,
            value,
        })
        .collect();
    let defs: Vec<McpServerDef> = all.iter().map(|s| s.def.clone()).collect();
    replace(
        dir.path(),
        &secrets,
        "opencode",
        &defs,
        &sent,
        &takes_value,
        &|| true,
    )
    .unwrap();
    let store = Store {
        data_dir: dir.path().into(),
        secrets: &secrets,
        identity: None,
    };
    let given = store.given("opencode", &|_| true);
    let entries: Vec<Value> = given.servers.iter().map(entry).collect();
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains(SENTINEL));
    // filled in as OpenCode documents it, each is what the desktop has
    let filled = given.env.iter().fold(text, |text, (var, value)| {
        text.replace(&format!("{{env:{var}}}"), value)
    });
    let filled: Vec<Value> = serde_json::from_str(&filled).unwrap();
    assert_eq!(
        filled[0]["command"].as_array().unwrap()[1..],
        [json!("--root"), json!("a b")]
    );
    assert_eq!(filled[0]["environment"]["API_TOKEN"], SENTINEL);
    assert_eq!(
        filled[1]["url"],
        format!("https://mcp.example.test/v1?key={SENTINEL}")
    );
    assert_eq!(
        filled[1]["headers"]["Authorization"],
        format!("Bearer {SENTINEL}")
    );
    assert_eq!(
        filled[1]["oauth"],
        json!({"client_id": "writer", "client_secret": SENTINEL})
    );
    // a program is started with the environment of OpenCode: the other servers' values are emptied
    let env = filled[0]["environment"].as_object().unwrap();
    for (var, _) in &given.env {
        assert_eq!(env[var], "");
    }
}

#[test]
fn a_value_that_means_something_in_json_is_refused() {
    for bad in ["a\"b", "a\\b", "a\nb"] {
        assert!(!takes_value(bad));
    }
    assert!(takes_value("Bearer a/b+c=="));
}
