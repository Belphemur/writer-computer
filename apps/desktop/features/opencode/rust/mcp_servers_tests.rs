//! OpenCode's own answer read into definitions, and the entry of a server a desktop gave this one.

use super::super::adapter::OpencodeAdapter;
use super::super::server::SERVER_VARS;
use super::*;
use crate::agent::mcp_servers::{replace, SentValue, Store, VAR_PREFIX};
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
                "protocol": "legacy",
            },
            "files": {
                "type": "local", "command": ["npx", "-y", "files-mcp", "--token", SENTINEL], "cwd": "/home/u/x",
                "environment": {"API_TOKEN": SENTINEL},
            },
            "plain": {"type": "remote", "url": "https://plain.example.test", "oauth": false},
            "home": {"type": "remote", "url": "{env:HOST}/mcp"},
            "in-path": {"type": "remote", "url": "https://mcp.example.test/{file:/etc/x}"},
            "dollar": {"type": "remote", "url": "https://mcp.example.test/", "headers": {"X-Key": "a${b}"}},
            "later": {"type": "remote", "url": "https://mcp.example.test/", "protocol": "of a later version"},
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
        ["gh", "files", "plain", "home", "in-path", "dollar", "later", "in-url"],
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
    // `${NAME}` is a variable to another program, and text here
    assert_eq!(named(&all, "dollar").values.0["header.X-Key"], "a${b}");
    for name in ["home", "in-path"] {
        assert_eq!(why(name), "its address uses a variable");
    }
    assert_eq!(why("later"), "its protocol is not known");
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
    let mut files = ReadServer::new(McpServerDef::named("files", McpTransport::Stdio), MARKS);
    files.def.command = bin.join("files-mcp").to_str().map(String::from);
    files
        .add_args(&["--root".into(), "a b".into()], true)
        .unwrap();
    files.add(SecretRef::env("API_TOKEN").unwrap(), Some(SENTINEL));
    let gh = definitions(
        &json!([{"path": "/x", "info": {"mcp": {"servers": {"gh": {
            "type": "remote", "url": format!("https://mcp.example.test/v1?key={SENTINEL}"),
            "headers": {"Authorization": format!("Bearer {SENTINEL}")},
            "oauth": {"client_id": "writer", "client_secret": SENTINEL}, "protocol": "legacy",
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
        ("opencode", &OpencodeAdapter),
        &defs,
        &sent,
        &|| true,
        &|| true,
    )
    .unwrap();
    let store = Store {
        data_dir: dir.path().into(),
        secrets: &secrets,
        identity: None,
    };
    let private = SERVER_VARS.map(String::from);
    let given = store.given("opencode", &|_| true, &private);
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
    assert_eq!(filled[1]["protocol"], "legacy");
    // a program is started with the environment of OpenCode: the other servers' values are emptied, and
    // what Writer sets for OpenCode alone (its password)
    let env = filled[0]["environment"].as_object().unwrap();
    let vars = given.env.iter().map(|(var, _)| var.as_str());
    for var in vars.chain(SERVER_VARS) {
        assert_eq!(env[var], "", "{var}");
    }
}

/// The recording of a real run (2.7.0): a reference is filled in wherever an entry has one, with the
/// value as it is; a program of a server inherits OpenCode's own variables, and starts with them empty.
#[test]
fn the_recording_has_every_reference_of_an_entry_filled_in() {
    let raw = include_str!("../fixtures/global-c16-mcp-references.json");
    let c16: Value = serde_json::from_str(raw).unwrap();
    for (run, key, arg) in [
        ("plain", "value-zero", "value two"),
        ("quotes", "quo\"te\\back", "quo\"te\\back two"),
    ] {
        let seen = &c16[run];
        for server in ["remote", "local", "emptied"] {
            assert_eq!(seen["status"][server], "connected", "{run} {server}");
        }
        assert_eq!(seen["http"][0]["path"], "/mcp?key=value-one");
        assert_eq!(seen["http"][0]["x_key"], key);
        assert_eq!(seen["local"]["arg"], arg);
        assert_eq!(seen["signed_oauth"][0]["client_secret"], "value-four");
        assert!(takes_value(key) && takes_value(arg));
        for var in SERVER_VARS {
            assert_eq!(seen["local"]["inherited"][var], "set", "{var}");
            assert_eq!(seen["emptied"]["inherited"][var], "empty", "{var}");
        }
    }
}

#[test]
fn the_protocols_are_those_of_the_contract() {
    let contract: Value = serde_json::from_str(include_str!("../contract/openapi.json")).unwrap();
    let of_contract = &contract["components"]["schemas"]["Mcp.Protocol"]["enum"];
    assert_eq!(*of_contract, json!(PROTOCOLS));
}

/// The wrapper of the agent's shell drops every value of a server, and nothing else of Writer's.
#[test]
fn no_other_variable_of_writers_has_the_prefix_of_a_value() {
    use crate::cli::mcp::NATIVE_ENV;
    assert!(!NATIVE_ENV.starts_with(VAR_PREFIX), "{NATIVE_ENV}");
}

#[test]
fn a_value_with_a_control_character_is_refused() {
    for bad in ["a\nb", "a\tb"] {
        assert!(!takes_value(bad));
    }
    assert!(takes_value("Bearer a/b+c=="));
}
