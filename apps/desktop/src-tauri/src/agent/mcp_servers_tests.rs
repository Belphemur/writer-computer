//! The list a desktop gives a server, its values, and what a start is given of it.

use super::*;
use crate::agent::backend;
use crate::agent::claude_mcp::{definitions, parse_mcp_get};
use crate::agent::config_sync::parse_mcp_list;
use crate::agent::config_sync::{McpProbe, ProbeTarget};
use crate::agent::events::{McpServerStatus, McpState};
use crate::features::scope::Spawner;
use crate::plugin_secrets::MemoryBackend;
use parking_lot::Mutex;
use serde_json::json;
use std::time::Duration;

const SENTINEL: &str = "sentinel-Wq18-value";
const ID: &str = "claude";

fn claude() -> &'static dyn ToolsAdapter {
    backend::claude_shared().mcp()
}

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

    fn set(&self, defs: &[McpServerDef], sent: &[(&str, SecretRef, &str)]) -> Result<(), Refused> {
        self.set_for(ID, defs, sent, &|| true)
    }

    fn set_for(
        &self,
        backend: &str,
        defs: &[McpServerDef],
        sent: &[(&str, SecretRef, &str)],
        wanted: &dyn Fn() -> bool,
    ) -> Result<(), Refused> {
        let sent: Vec<SentValue<'_>> = sent
            .iter()
            .map(|(server, name, value)| SentValue {
                server,
                name,
                value,
            })
            .collect();
        let (dir, to) = (self.dir.path(), (backend, claude()));
        replace(dir, &self.secrets, to, defs, &sent, &|| true, wanted)
    }

    /// What the store has for the value `name` of `def`.
    fn kept(&self, backend: &str, def: &McpServerDef, name: &SecretRef) -> Option<String> {
        kept_in(&self.secrets, backend, def, name.as_str())
    }

    fn given(&self) -> Given {
        self.store().given(ID, &|_| true, &[])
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

/// What `secrets` has for the value called `name` of `def`.
pub(crate) fn kept_in(
    secrets: &PluginSecrets,
    backend: &str,
    def: &McpServerDef,
    name: &str,
) -> Option<String> {
    let key = store_key(backend, def, &SecretRef(name.into()));
    secrets.feature_get(&key).unwrap()
}

fn sentence(refused: Result<(), Refused>) -> String {
    match refused.unwrap_err() {
        Refused::Sent(why) => why,
        other => panic!("{other:?}"),
    }
}

// ------------------------------------------------------------------------ what Claude says

const K7: &str = include_str!("fixtures/k-k07-mcp-get.json");
const K9: &str = include_str!("fixtures/k-k09-mcp-project-scope.json");

fn said(recording: &str, at: &str) -> String {
    let doc: serde_json::Value = serde_json::from_str(recording).unwrap();
    doc.pointer(at).unwrap().as_str().unwrap().into()
}

fn recorded(name: &str) -> String {
    said(K7, &format!("/servers/{name}/stdout"))
}

fn parsed(name: &str, text: &str) -> ReadServer {
    parse_mcp_get(claude().reference_marks(), name, text)
}

#[test]
fn the_recorded_answers_are_read_whole() {
    let read = |name: &str| parsed(name, &recorded(name));
    let remote = read("remote");
    assert_eq!(remote.def.transport, McpTransport::Http);
    assert_eq!(remote.def.address.as_deref(), Some("http://127.0.0.1:0"));
    assert_eq!(remote.values.0["path"], "/mcp");
    assert_eq!(remote.values.0["header.X-Region"], "eu-west");
    // what it hides, and what is a variable of this machine (`Auth`: the recorder's own scrub made that
    // of `Authorization`, Claude did not)
    assert_eq!(remote.hidden(), [header("Auth"), header("X-Api-Key")]);
    assert_eq!(read("events").def.transport, McpTransport::Sse);
    let query = read("query");
    assert_eq!(query.values.0["path"], "/mcp?api_key=sentinel-query&team=a");
    assert!(!serde_json::to_string(&query.def)
        .unwrap()
        .contains("sentinel"));
    // it says that there is a client id, and not which
    let signed = read("signed");
    assert_eq!(signed.hidden(), [SecretRef::client_id()]);
    let oauth = signed.def.oauth.unwrap();
    assert_eq!((oauth.callback_port, oauth.client_id), (Some(3118), None));
    let local = read("local");
    assert_eq!(local.def.command.as_deref(), Some("/usr/bin/node"));
    // it was started with "--flag=a b" and "two words": the line does not say so, and is a guess
    let args: Vec<String> = serde_json::from_str(&local.guesses.0["args"]).unwrap();
    assert_eq!(
        args,
        [
            "-e",
            "process.exit(1)",
            "--flag=a",
            "b",
            "two",
            "words",
            "--api-key",
            "sentinel-arg"
        ]
    );
    assert_eq!(local.values.0["env.LOG_LEVEL"], "info");
    let env = |n| SecretRef::env(n).unwrap();
    assert_eq!(
        local.hidden(),
        [SecretRef::args(), env("API_TOKEN"), env("FROM_ENV")]
    );
    assert!(read("bare").def.values.is_empty());
    for (name, text) in [("x", ""), ("x", "x:\n  Type: carrier-pigeon\n")] {
        assert!(parsed(name, text).not_sent.is_some());
    }
}

/// One argument is one argument; anything else the line can hold is not certain.
#[test]
fn only_one_argument_is_read_for_certain() {
    for (line, certain) in [("--stdio", true), ("-y notes", false), ("--stdio ", false)] {
        let text = format!("x:\n  Type: stdio\n  Command: node\n  Args: {line}\n");
        let read = parsed("x", &text);
        assert_eq!(read.values.0.contains_key("args"), certain, "{line:?}");
        assert_eq!(read.guesses.0.contains_key("args"), !certain, "{line:?}");
    }
}

/// A folder's own file can name a program nobody agreed to run: its server goes once Claude was told to
/// trust it, and no text of it reads as that.
#[test]
fn a_server_of_a_folder_goes_only_when_it_was_approved_in_claude() {
    let listed = parse_mcp_list(&said(K9, "/list/stdout"));
    let states: Vec<_> = listed.iter().map(|s| (s.name.as_str(), s.status)).collect();
    assert_eq!(
        states,
        [
            ("waits", McpState::Pending),
            ("approved", McpState::Connected)
        ]
    );
    let of = |name: &str| said(K9, &format!("/servers/{name}/stdout"));
    let why = |text: &str| parsed("x", text).not_sent;
    let no = Some("Not approved in Claude".to_string());
    assert_eq!(why(&of("approved")), None);
    for name in ["waits", "rejected"] {
        assert_eq!(why(&of(name)), no, "{name}");
    }
    let forged = of("waits").replace(
        "\n\n",
        "\n  Environment:\n    A=b\n  Status: \u{2714} Connected\n  Scope: User config\n\n",
    );
    assert_eq!(why(&forged), no);
}

/// A value of several lines cannot be told from the fields after it: none of it goes.
#[test]
fn a_value_of_several_lines_is_not_sent_cut_short() {
    let end = "\n\nTo remove this server, run: claude mcp remove x -s user\n";
    let text = |env: &str| {
        format!("x:\n  Type: stdio\n  Command: node\n  Environment:\n    KEY={env}{end}")
    };
    assert_eq!(parsed("x", &text("one")).values.0["env.KEY"], "one");
    for lines in [
        "one\ntwo",
        "one\n  Command: other",
        "one\n    two",
        "one\n    KEY=two",
        "one\n\ntwo",
        "one\n  two: three",
    ] {
        let read = parsed("x", &text(lines));
        assert_eq!(
            read.not_sent.as_deref(),
            Some("A value has several lines"),
            "{lines:?}"
        );
        assert!(read.values.0.is_empty());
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
            "waits",
            "remote",
            "claude.ai Notes",
            "plugin:a:b",
            "gone",
            "local",
            "writer",
        ];
        let of = |name: &&str| McpServerStatus {
            name: (*name).into(),
            status: if *name == "waits" {
                McpState::Pending
            } else {
                McpState::Failed
            },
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
    let marks = claude().reference_marks();
    let read = definitions(marks, &target, &Spawner::detached(), &probe).unwrap();
    let rows: Vec<(&str, Option<&str>)> = read
        .iter()
        .map(|s| (s.def.name.as_str(), s.not_sent.as_deref()))
        .collect();
    assert_eq!(
        rows,
        [
            ("waits", Some("Not approved in Claude")),
            ("remote", None),
            ("claude.ai Notes", Some("Only on claude.ai")),
            ("plugin:a:b", Some("Part of a Claude plugin")),
            ("gone", Some("Claude did not answer")),
            ("local", None),
        ]
    );
    let mut asked = probe.0.into_inner();
    asked.sort();
    assert_eq!(
        asked,
        ["gone", "local", "remote"],
        "the one that waits is not started to ask about it"
    );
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
    assert_eq!(
        rig.kept(ID, &def, &header("X-Key")).as_deref(),
        Some(SENTINEL)
    );
    let key = store_key(ID, &def, &header("X-Key"));
    assert!(key.starts_with("features.mcp.claude.my_srv.") && key.ends_with(".header.X-Key"));
    assert!(!rig.text().contains("sentinel"), "the list has names only");
    assert!(!format!("{def:?}").contains("sentinel"));
    assert_eq!(
        list(rig.dir.path(), ID).unwrap().unwrap(),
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
    rig.set(&first[1..], &[]).unwrap();
    assert_eq!(rig.kept(ID, &first[0], &key), None);
    assert_eq!(
        rig.kept(ID, &first[1], &key).as_deref(),
        Some("value-b"),
        "not sent again: kept"
    );
    assert_eq!(
        rig.kept("other", &other[0], &key).as_deref(),
        Some("other-a"),
        "the other agent's list is its own"
    );
    rig.set(&[], &[]).unwrap();
    assert_eq!(list(rig.dir.path(), ID).unwrap(), Some(Vec::new()));
    assert_eq!(list(rig.dir.path(), "other").unwrap().unwrap().len(), 1);
}

/// The store was written and the file was not: the old list is the one there is. It starts with its own
/// values or not at all, and never with the value of the new one.
#[test]
fn a_new_value_never_goes_to_the_old_address_when_the_list_was_not_written() {
    let (key, args) = (header("X-Key"), SecretRef::args());
    let rig = Rig::new();
    // right before the store is written a folder takes the place of the file: no file can
    let (file, aside) = (rig.dir.path().join(FILE), rig.dir.path().join("aside"));
    let block = || {
        std::fs::rename(&file, &aside).unwrap();
        std::fs::create_dir(&file).unwrap();
        true
    };
    let node = rig.program("node");
    let token = SecretRef::env("TOKEN").unwrap();
    let old = [
        remote("web", "https://a.example.test", std::slice::from_ref(&key)),
        program("run", &node, &[args.clone(), token.clone()]),
    ];
    let sent = [
        ("web", key.clone(), "old-web"),
        ("run", args.clone(), r#"["one"]"#),
        ("run", token.clone(), "old-run"),
    ];
    rig.set(&old, &sent).unwrap();
    let new = [
        remote("web", "https://b.example.test", std::slice::from_ref(&key)),
        program("run", &node, std::slice::from_ref(&args)),
    ];
    let sent = [("web", key.clone(), "new-web"), ("run", args, r#"["two"]"#)];
    let refused = rig.set_for(ID, &new, &sent, &block);
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&aside, &file).unwrap();
    assert!(matches!(refused, Err(Refused::Store(_))));
    assert_eq!(rig.kept(ID, &new[0], &key).as_deref(), Some("new-web"));
    let given = rig.given();
    let names: Vec<&str> = given.servers.iter().map(|s| s.def.name.as_str()).collect();
    // `run` is the same program: what it would be started with is the new list's, less the token that
    // one does not have
    assert_eq!(names, ["web"]);
    let values: Vec<&str> = given.env.iter().map(|(_, v)| v.as_str()).collect();
    assert_eq!(
        values,
        ["old-web"],
        "with its own value, at its own address"
    );
    // the next send leaves nothing of either behind
    rig.set(&new, &sent).unwrap();
    assert_eq!(rig.kept(ID, &old[0], &key), None);
    assert_eq!(rig.given().env.len(), 2);
}

/// The longest names there can be still make a name the store takes.
#[test]
fn a_store_name_of_the_longest_parts_is_within_the_stores_limit() {
    let long = "n".repeat(MAX_NAME);
    let key = header(&"h".repeat(MAX_NAME));
    let def = remote(&long, "https://a.example.test", std::slice::from_ref(&key));
    let max = crate::secret_consumers::rules().id_max_length;
    // as long as the id of any backend
    assert!(store_key(&"b".repeat(8), &def, &key).len() <= max);
}

/// A client's secret is for one client: with another id the kept one is not handed on.
#[test]
fn a_client_secret_is_of_one_client() {
    let rig = Rig::new();
    let secret = SecretRef::client_secret();
    let of = |client: &str| {
        let mut def = remote(
            "web",
            "https://a.example.test",
            std::slice::from_ref(&secret),
        );
        def.oauth = Some(McpOauth {
            client_id: Some(client.into()),
            ..McpOauth::default()
        });
        [def]
    };
    rig.set(&of("one"), &[("web", secret.clone(), SENTINEL)])
        .unwrap();
    rig.set(&of("one"), &[]).unwrap();
    assert_eq!(
        sentence(rig.set(&of("two"), &[])),
        "web: enter the client secret"
    );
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
            with(program("a", "node", &[SecretRef::args()])),
            vec![("a", SecretRef::args(), "-y two")],
            r#"a: the arguments must be a list: ["-y", "two words"]"#,
        ),
        (
            with(remote("a", at, &[SecretRef::path()])),
            vec![("a", SecretRef::path(), ".evil.test/")],
            "a: the address must start with / or ?",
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
    assert_eq!(list(rig.dir.path(), ID).unwrap(), None);
    assert!(rig.given().servers.is_empty());
    rig.set(&[remote("a", "https://a.example.test", &[])], &[])
        .unwrap();
    assert_eq!(list(rig.dir.path(), ID).unwrap().unwrap().len(), 1);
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
        .feature_delete(&store_key(ID, &defs[4], &key))
        .unwrap();
    let store = rig.store();
    let given = store.given(ID, &|name| name != "off", &[]);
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
        callback_port: Some(3118),
        ..McpOauth::default()
    });
    // what Claude does not say of it was typed
    web.values.push(SecretRef::client_id());
    let empty = SecretRef::env("EMPTY").unwrap();
    let run = program("run", &node, &[args.clone(), token.clone(), empty.clone()]);
    let sent = [
        ("run", empty, ""),
        ("web", SecretRef::client_id(), "writer"),
        ("web", path, "/mcp?k=sentinel-1"),
        ("web", key, "Bearer sentinel-2"),
        ("run", args, r#"["--key","sentinel 3"]"#),
        ("run", token, "sentinel-4"),
    ];
    rig.set(&[web, run], &sent).unwrap();
    let private = ["ANTHROPIC_API_KEY".to_string()];
    let given = rig.store().given(ID, &|_| true, &private);
    let file = Path::new("/agents/agent-mcp-claude.json");
    let launch = claude().launch_servers(&given.servers, file).unwrap();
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
    // and the chat's own key; an empty variable of its own is empty, and no reference
    assert!(given.env.iter().all(|(var, _)| env[var] == ""));
    assert_eq!(
        (&env["ANTHROPIC_API_KEY"], &env["EMPTY"]),
        (&json!(""), &json!(""))
    );
}

/// A server that is itself given the name of a key of the chat has its own value there.
#[test]
fn a_programs_own_variable_wins_over_an_emptied_one() {
    let rig = Rig::new();
    let node = rig.program("node");
    let name = SecretRef::env("ANTHROPIC_API_KEY").unwrap();
    let def = program("run", &node, std::slice::from_ref(&name));
    rig.set(&[def], &[("run", name, SENTINEL)]).unwrap();
    let private = ["ANTHROPIC_API_KEY".to_string()];
    let given = rig.store().given(ID, &|_| true, &private);
    let env = given.servers[0].env(|var| format!("${{{var}}}"));
    assert_eq!(env["ANTHROPIC_API_KEY"], format!("${{{}}}", given.env[0].0));
}

/// What `ANTHROPIC_API_KEY` is to a server's program, with the name emptied in its environment and
/// without (`fixtures/k-k10-mcp-private-env.json`): Claude starts it either way.
#[test]
fn the_recording_has_an_emptied_key_as_empty_and_the_server_up() {
    let k10: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/k-k10-mcp-private-env.json")).unwrap();
    for server in ["plain", "emptied"] {
        let servers = k10["init_servers"].as_array().unwrap();
        let up = json!({"name": server, "status": "connected", "source": "dynamic"});
        assert!(servers.contains(&up), "{server}");
    }
    let key = |server: &str| k10["seen"][server]["ANTHROPIC_API_KEY"].clone();
    assert_eq!(key("plain"), "has the value");
    assert_eq!(key("emptied"), "empty");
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
        "https://{env:H}/mcp",
        "https://u@a.test/",
    ] {
        assert_eq!(split(bad), None, "{bad}");
    }
}
