//! The list a desktop gives a server, its values, and what a start is given of it.

use super::*;
use crate::agent::backend;
use crate::agent::claude_mcp::{definitions, parse_mcp_get};
use crate::agent::config_sync::{McpProbe, ProbeTarget};
use crate::agent::events::{McpServerStatus, McpState};
use crate::features::scope::Spawner;
use crate::plugin_secrets::MemoryBackend;
use std::time::Duration;

const SENTINEL: &str = "sentinel-Wq18-value";
const ID: &str = "claude";

struct Rig {
    dir: tempfile::TempDir,
    secrets: PluginSecrets,
}

fn header(name: &str) -> SecretRef {
    SecretRef::header(name).unwrap()
}

fn remote(name: &str, address: &str, values: &[SecretRef]) -> McpServerDef {
    McpServerDef {
        address: Some(address.into()),
        values: values.to_vec(),
        ..McpServerDef::named(name, McpTransport::Http)
    }
}

fn program(name: &str, command: &str, values: &[SecretRef]) -> McpServerDef {
    McpServerDef {
        command: Some(command.into()),
        values: values.to_vec(),
        ..McpServerDef::named(name, McpTransport::Stdio)
    }
}

impl Rig {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            secrets: PluginSecrets::new(Box::new(MemoryBackend::default())),
        }
    }

    fn set(
        &self,
        defs: &[McpServerDef],
        sent: &[(&str, SecretRef, &str)],
    ) -> Result<Vec<String>, Refused> {
        self.set_for(ID, defs, sent, &|| true)
    }

    fn set_for(
        &self,
        backend: &str,
        defs: &[McpServerDef],
        sent: &[(&str, SecretRef, &str)],
        wanted: &dyn Fn() -> bool,
    ) -> Result<Vec<String>, Refused> {
        let sent: Vec<SentValue<'_>> = sent
            .iter()
            .map(|(server, name, value)| SentValue {
                server,
                name,
                value,
            })
            .collect();
        let (dir, all) = (self.dir.path(), &|_: &str| true);
        replace(dir, &self.secrets, backend, defs, &sent, all, wanted)
    }

    fn store(&self) -> Store<'_> {
        Store {
            data_dir: self.dir.path().into(),
            secrets: &self.secrets,
            identity: None,
        }
    }

    fn text(&self) -> String {
        std::fs::read_to_string(self.dir.path().join(FILE)).unwrap_or_default()
    }

    /// A program a server of the list can be.
    fn program(&self, name: &str) -> String {
        let path = self.dir.path().join(name);
        crate::test_script::write_program(&path, "#!/bin/sh\n");
        path.to_str().unwrap().into()
    }
}

fn sentence(refused: Result<Vec<String>, Refused>) -> String {
    match refused.unwrap_err() {
        Refused::Sent(why) => why,
        other => panic!("{other:?}"),
    }
}

// ------------------------------------------------------------------------ what Claude says

fn recorded(name: &str) -> String {
    let probe: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/k-k07-mcp-get.json")).unwrap();
    probe["servers"][name]["stdout"].as_str().unwrap().into()
}

#[test]
fn the_recorded_answers_are_read_whole() {
    let read = |name: &str| parse_mcp_get(name, &recorded(name));
    let remote = read("remote");
    assert_eq!(remote.def.transport, McpTransport::Http);
    assert_eq!(remote.def.address.as_deref(), Some("http://127.0.0.1:0"));
    assert_eq!(remote.values.0["path"], "/mcp");
    assert_eq!(remote.values.0["header.X-Region"], "eu-west");
    // what it hides, and what is a variable of this machine
    assert_eq!(remote.hidden(), [header("Auth"), header("X-Api-Key")]);
    assert_eq!(read("events").def.transport, McpTransport::Sse);
    let query = read("query");
    assert_eq!(query.values.0["path"], "/mcp?api_key=sentinel-query&team=a");
    assert!(!serde_json::to_string(&query.def)
        .unwrap()
        .contains("sentinel"));
    let oauth = read("signed").def.oauth.unwrap();
    assert_eq!((oauth.callback_port, oauth.client_id), (Some(3118), None));
    let local = read("local");
    assert_eq!(local.def.command.as_deref(), Some("/usr/bin/node"));
    let args: Vec<String> = serde_json::from_str(&local.values.0["args"]).unwrap();
    assert_eq!(args.last().unwrap(), "sentinel-arg");
    assert_eq!(local.values.0["env.LOG_LEVEL"], "info");
    let env = |n| SecretRef::env(n).unwrap();
    assert_eq!(local.hidden(), [env("API_TOKEN"), env("FROM_ENV")]);
    assert!(read("bare").def.values.is_empty());
    for (name, text) in [("x", ""), ("x", "x:\n  Type: carrier-pigeon\n")] {
        assert!(parse_mcp_get(name, text).not_sent.is_some());
    }
}

/// Answers from the recording; counts what is asked.
struct Recorded(Mutex<Vec<String>>);

impl McpProbe for Recorded {
    fn probe(
        &self,
        _: &ProbeTarget,
        _: Duration,
        _: &Spawner,
    ) -> Result<Vec<McpServerStatus>, String> {
        let names = [
            "remote",
            "claude.ai Notes",
            "plugin:a:b",
            "gone",
            "local",
            "writer",
        ];
        let of = |name: &&str| McpServerStatus {
            name: (*name).into(),
            status: McpState::Failed,
            in_process: false,
        };
        Ok(names.iter().map(of).collect())
    }

    fn definition(
        &self,
        _: &ProbeTarget,
        name: &str,
        _: Duration,
        _: &Spawner,
    ) -> Result<String, String> {
        self.0.lock().push(name.into());
        if name == "gone" {
            return Err("no".into());
        }
        Ok(recorded(name))
    }
}

#[test]
fn each_server_is_asked_about_and_one_that_cannot_be_given_says_why() {
    let target = ProbeTarget {
        program: "claude".into(),
        cwd: "/".into(),
        env: Vec::new(),
    };
    let probe = Recorded(Mutex::default());
    let read = definitions(&target, &Spawner::detached(), &probe).unwrap();
    let rows: Vec<(&str, Option<&str>)> = read
        .iter()
        .map(|s| (s.def.name.as_str(), s.not_sent.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("remote", None),
            ("claude.ai Notes", Some("Only on claude.ai")),
            ("plugin:a:b", Some("Part of a Claude plugin")),
            ("gone", Some("Claude did not answer")),
            ("local", None),
        ]
    );
    let mut asked = probe.0.into_inner();
    asked.sort();
    assert_eq!(asked, ["gone", "local", "remote"]);
}

/// Code that holds what an agent's program says in clear has no word that logs or prints.
pub(crate) fn assert_silent(code: &str) {
    for word in ["log::", "tracing::", "println!", "dbg!", "eprint", "panic!"] {
        assert!(!code.contains(word), "{word}");
    }
}

#[test]
fn the_reader_of_the_definitions_cannot_log() {
    let live = crate::path_inventory_tests::live_code();
    assert_silent(&live["agent/claude_mcp.rs"]);
}

// ------------------------------------------------------------------------------ the list

#[test]
fn a_value_is_in_the_store_under_a_name_made_here_and_in_no_file() {
    let rig = Rig::new();
    let def = remote(
        "my.srv",
        "https://mcp.example.test",
        &[SecretRef::path(), header("X-Key")],
    );
    let sent = [
        ("my.srv", header("X-Key"), SENTINEL),
        ("my.srv", SecretRef::path(), "/mcp?team=sentinel-path"),
    ];
    rig.set(std::slice::from_ref(&def), &sent).unwrap();
    let key = "features.mcp.claude.my_srv.header.X-Key";
    assert_eq!(
        rig.secrets.feature_get(key).unwrap().as_deref(),
        Some(SENTINEL)
    );
    assert!(!rig.text().contains("sentinel"), "the list has names only");
    assert!(!format!("{def:?}").contains("sentinel"));
    assert_eq!(
        list(rig.dir.path(), ID).unwrap(),
        std::slice::from_ref(&def)
    );
    assert_eq!(stored(&rig.secrets, ID, &def).unwrap(), def.values);
    // nobody lists or exports it
    assert!(rig.secrets.list_ids().unwrap().is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(rig.dir.path().join(FILE)).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    }
}

#[test]
fn sending_again_replaces_the_list_and_drops_what_it_no_longer_has() {
    let rig = Rig::new();
    let (a, b) = ("https://a.example.test", "https://b.example.test");
    let key = header("X-Key");
    let first = [
        remote("a", a, std::slice::from_ref(&key)),
        remote("b", b, std::slice::from_ref(&key)),
    ];
    let sent = [("a", key.clone(), "value-a"), ("b", key.clone(), "value-b")];
    rig.set(&first, &sent).unwrap();
    let other = [remote("a", a, std::slice::from_ref(&key))];
    let of_other = [("a", key.clone(), "other-a")];
    rig.set_for("other", &other, &of_other, &|| true).unwrap();
    let had = rig
        .set(&[remote("b", b, std::slice::from_ref(&key))], &[])
        .unwrap();
    assert_eq!(had, ["a", "b"]);
    let get = |k: &str| rig.secrets.feature_get(k).unwrap();
    assert_eq!(get("features.mcp.claude.a.header.X-Key"), None);
    assert_eq!(
        get("features.mcp.claude.b.header.X-Key").as_deref(),
        Some("value-b"),
        "not sent again: kept"
    );
    assert_eq!(
        get("features.mcp.other.a.header.X-Key").as_deref(),
        Some("other-a"),
        "the other agent's list is its own"
    );
    rig.set(&[], &[]).unwrap();
    assert!(list(rig.dir.path(), ID).unwrap().is_empty());
    assert_eq!(list(rig.dir.path(), "other").unwrap().len(), 1);
}

/// A key the server keeps is never pointed at another address, path, program or package.
#[test]
fn a_kept_value_goes_only_where_it_was_given_for() {
    let rig = Rig::new();
    let key = header("X-Key");
    let (path, args) = (SecretRef::path(), SecretRef::args());
    let token = SecretRef::env("TOKEN").unwrap();
    let web = |address: &str| remote("web", address, &[path.clone(), key.clone()]);
    let run = |command: &str| program("run", command, &[args.clone(), token.clone()]);
    let first = [web("https://a.example.test"), run("npx")];
    let places = [
        ("web", path.clone(), "/mcp"),
        ("run", args.clone(), r#"["one"]"#),
    ];
    let mut all = places.to_vec();
    all.extend([
        ("web", key.clone(), SENTINEL),
        ("run", token.clone(), SENTINEL),
    ]);
    rig.set(&first, &all).unwrap();
    rig.set(&first, &places).unwrap();
    rig.set(&first, &[]).unwrap();
    let before = rig.text();
    let moved = [
        (
            vec![web("https://b.example.test")],
            vec![places[0].clone()],
            "web: enter X-Key",
        ),
        (
            vec![web("https://a.example.test")],
            vec![("web", path.clone(), "/other")],
            "web: enter X-Key",
        ),
        (
            vec![remote(
                "web",
                "https://a.example.test",
                std::slice::from_ref(&key),
            )],
            vec![],
            "web: enter X-Key",
        ),
        (
            vec![run("uvx")],
            vec![places[1].clone()],
            "run: enter TOKEN",
        ),
        (
            vec![run("npx")],
            vec![("run", args.clone(), r#"["two"]"#)],
            "run: enter TOKEN",
        ),
    ];
    for (defs, sent, why) in moved {
        assert_eq!(sentence(rig.set(&defs, &sent)), why);
    }
    assert_eq!(rig.text(), before, "nothing was written");
}

#[test]
fn what_cannot_be_used_is_refused_and_says_which_server() {
    let rig = Rig::new();
    let at = "https://a.example.test";
    let key = header("X-Key");
    let with = |def: McpServerDef| vec![def];
    type Case<'a> = (
        Vec<McpServerDef>,
        Vec<(&'a str, SecretRef, &'a str)>,
        &'a str,
    );
    let cases: Vec<Case> = vec![
        (
            with(remote("writer", at, &[])),
            vec![],
            "writer: the name is Writer's own",
        ),
        (
            with(remote("writer_x", at, &[])),
            vec![],
            "writer_x: the name is Writer's own",
        ),
        (
            with(remote("a", "https://a.example.test/mcp?k=1", &[])),
            vec![],
            "a: the address cannot be used",
        ),
        (
            with(remote("a", "https://u:p@a.example.test", &[])),
            vec![],
            "a: the address cannot be used",
        ),
        (
            with(remote("a", "file:///etc", &[])),
            vec![],
            "a: the address cannot be used",
        ),
        (
            with(program("a", "${WRITER_MCP_X}", &[])),
            vec![],
            "a: it uses a variable",
        ),
        (
            with(program("{file:/etc/x}", "node", &[])),
            vec![],
            "{file:/etc/x}: it uses a variable",
        ),
        (
            with(program("a", "node", std::slice::from_ref(&key))),
            vec![],
            "a: X-Key is there twice or out of place",
        ),
        (
            with(remote("a", at, &[header("x-key"), key.clone()])),
            vec![],
            "a: X-Key is there twice or out of place",
        ),
        (
            with(McpServerDef::named("a", McpTransport::Http)),
            vec![],
            "a: it has no address or command",
        ),
        (
            vec![remote("a b", at, &[]), remote("a.b", at, &[])],
            vec![],
            "a.b: another server has this name",
        ),
        (
            with(remote("a", at, std::slice::from_ref(&key))),
            vec![],
            "a: enter X-Key",
        ),
        (
            with(remote("a", at, &[])),
            vec![("a", key.clone(), "v")],
            "a value is for a server that is not in the list",
        ),
        (
            with(remote("a", at, &[])),
            vec![("b", key.clone(), "v")],
            "a value is for a server that is not in the list",
        ),
        (
            with(remote("a", at, std::slice::from_ref(&key))),
            vec![("a", key.clone(), "${HOME}")],
            "a: X-Key uses a variable",
        ),
        (
            with(remote("a", at, std::slice::from_ref(&key))),
            vec![("a", key.clone(), "a\nX-Other: b")],
            "a: X-Key has a character this agent cannot take",
        ),
        (
            with(remote("a", at, std::slice::from_ref(&key))),
            vec![("a", key.clone(), "")],
            "a: X-Key is empty",
        ),
        (
            with(remote("a", at, &[SecretRef::path()])),
            vec![("a", SecretRef::path(), ".evil.test/")],
            "a: the address starts with / or ?",
        ),
    ];
    for (defs, sent, why) in cases {
        assert_eq!(sentence(rig.set(&defs, &sent)), why);
    }
    let long = "x".repeat(MAX_SECRET_BYTES + 1);
    let def = [remote("a", at, std::slice::from_ref(&key))];
    assert_eq!(
        sentence(rig.set(&def, &[("a", key, &long)])),
        "a: X-Key is too long"
    );
    assert!(!rig.dir.path().join(FILE).exists());
    for bad in [
        "header.",
        "header.a b",
        "header.a:b",
        "env.1A",
        "env.A-B",
        "env.WRITER_MCP_X",
        "other",
        "",
    ] {
        assert!(SecretRef::try_from(bad.to_string()).is_err(), "{bad}");
    }
}

#[test]
fn a_change_that_is_given_up_writes_nothing() {
    let rig = Rig::new();
    let key = header("X-Key");
    let def = [remote(
        "a",
        "https://a.example.test",
        std::slice::from_ref(&key),
    )];
    let refused = rig.set_for(ID, &def, &[("a", key, SENTINEL)], &|| false);
    assert_eq!(refused, Err(Refused::GivenUp));
    assert!(!rig.dir.path().join(FILE).exists());
    assert_eq!(stored(&rig.secrets, ID, &def[0]).unwrap(), []);
}

#[test]
fn a_damaged_list_starts_no_server_and_is_replaced() {
    let rig = Rig::new();
    std::fs::write(rig.dir.path().join(FILE), "{").unwrap();
    assert!(list(rig.dir.path(), ID).is_err());
    assert!(rig.store().given(ID, &|_| true).servers.is_empty());
    rig.set(&[remote("a", "https://a.example.test", &[])], &[])
        .unwrap();
    assert_eq!(list(rig.dir.path(), ID).unwrap().len(), 1);
}

// ------------------------------------------------------------------------------ at a start

#[test]
fn a_start_gets_the_servers_that_are_on_and_can_run_here() {
    let rig = Rig::new();
    let key = header("X-Key");
    let node = rig.program("node");
    let defs = [
        remote("on", "https://a.example.test", std::slice::from_ref(&key)),
        remote("off", "https://b.example.test", std::slice::from_ref(&key)),
        program("here", &node, &[]),
        program("missing", "no-such-program-Wq18", &[]),
        remote(
            "unset",
            "https://c.example.test",
            std::slice::from_ref(&key),
        ),
    ];
    let sent = ["on", "off", "unset"].map(|s| (s, key.clone(), SENTINEL));
    rig.set(&defs, &sent).unwrap();
    rig.secrets
        .feature_delete("features.mcp.claude.unset.header.X-Key")
        .unwrap();
    let store = rig.store();
    let given = store.given(ID, &|name| name != "off");
    let names: Vec<&str> = given.servers.iter().map(|s| s.def.name.as_str()).collect();
    assert_eq!(names, ["on", "here"]);
    assert_eq!(
        given.env.len(),
        1,
        "no value of a server that does not start"
    );
    let why = |n: usize| store.unavailable(ID, &defs[n]);
    assert_eq!(why(0), None);
    assert_eq!(why(3).as_deref(), Some("Not on this server"));
    assert_eq!(why(4).as_deref(), Some("Missing X-Key"));
}

/// The recording of a real run has the file's shape: every reference of it is filled in where
/// `fixtures/k-k08-mcp-config-env.json` says Claude fills one in.
#[test]
fn claudes_file_has_references_only() {
    let rig = Rig::new();
    let node = rig.program("node");
    let (path, args) = (SecretRef::path(), SecretRef::args());
    let (key, token) = (header("Authorization"), SecretRef::env("TOKEN").unwrap());
    let mut web = remote(
        "web",
        "https://a.example.test",
        &[path.clone(), key.clone()],
    );
    web.oauth = Some(McpOauth {
        client_id: Some("writer".into()),
        callback_port: Some(3118),
        ..McpOauth::default()
    });
    let run = program("run", &node, &[args.clone(), token.clone()]);
    let sent = [
        ("web", path, "/mcp?k=sentinel-1"),
        ("web", key, "Bearer sentinel-2"),
        ("run", args, r#"["--key","sentinel 3"]"#),
        ("run", token, "sentinel-4"),
    ];
    rig.set(&[web, run], &sent).unwrap();
    let given = rig.store().given(ID, &|_| true);
    let claude = backend::claude_shared();
    let file = Path::new("/agents/agent-mcp-claude.json");
    let launch = claude.mcp().launch_servers(&given.servers, file).unwrap();
    assert_eq!(
        launch.args,
        ["--mcp-config", "/agents/agent-mcp-claude.json"]
    );
    assert!(!launch.text.contains("sentinel"));
    assert!(given.env.iter().all(|(var, _)| var.starts_with(VAR_PREFIX)));
    let filled = given.env.iter().fold(launch.text, |text, (var, value)| {
        text.replace(&format!("${{{var}}}"), value)
    });
    let doc: serde_json::Value = serde_json::from_str(&filled).unwrap();
    let servers = &doc["mcpServers"];
    assert_eq!(servers["web"]["type"], "http");
    assert_eq!(
        servers["web"]["url"],
        "https://a.example.test/mcp?k=sentinel-1"
    );
    assert_eq!(
        servers["web"]["headers"]["Authorization"],
        "Bearer sentinel-2"
    );
    assert_eq!(
        servers["web"]["oauth"],
        serde_json::json!({"clientId": "writer", "callbackPort": 3118})
    );
    assert_eq!(
        servers["run"]["args"],
        serde_json::json!(["--key", "sentinel 3"])
    );
    let env = servers["run"]["env"].as_object().unwrap();
    assert_eq!(env["TOKEN"], "sentinel-4");
    // it inherits the chat's environment (the recording's `inherited`), less the other servers' values
    assert!(given.env.iter().all(|(var, _)| env[var] == ""));
}

/// A file of one list read with the values of another pairs no value with another address.
#[test]
fn a_variable_is_of_one_value_of_one_address() {
    let key = header("X-Key");
    let a = remote("a", "https://a.example.test", std::slice::from_ref(&key));
    let moved = remote("a", "https://b.example.test", std::slice::from_ref(&key));
    let other = remote("b", "https://a.example.test", std::slice::from_ref(&key));
    let vars = [var_of(&a, &key), var_of(&moved, &key), var_of(&other, &key)];
    assert!(vars[0] != vars[1] && vars[0] != vars[2]);
    assert_eq!(var_of(&a, &key), vars[0], "the same at every start");
}

#[test]
fn an_address_is_split_where_its_host_ends() {
    let split = |url: &str| split_url(url).ok();
    let of = |a: &str, p: Option<&str>| Some((a.to_string(), p.map(String::from)));
    assert_eq!(
        split("https://a.test/mcp#x"),
        of("https://a.test", Some("/mcp"))
    );
    assert_eq!(
        split("https://A.test:8443?k=1"),
        of("https://a.test:8443", Some("?k=1"))
    );
    assert_eq!(split("http://a.test/"), of("http://a.test", None));
    for bad in [
        "a.test/mcp",
        "ftp://a.test",
        "https:///x",
        "https://${H}/mcp",
        "https://u@a.test/",
    ] {
        assert_eq!(split(bad), None, "{bad}");
    }
}
