//! The requests and answers of `fixtures/k-k11-mcp-sign-in.json`, and a program that answers them. The
//! whole of it on a host, with a chat beside it: `serve/mcp_auth_tests.rs`.

use super::super::mcp_servers::{McpServerDef, McpTransport};
use super::super::ports::NotGiven;
use super::*;
use crate::features::scope::Spawner;
use crate::spawn_identity::SpawnIdentity;
use crate::test_script::{write_program, HANG, PATIENCE};
use serde_json::json;
use std::path::Path;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/k-k11-mcp-sign-in.json")).unwrap()
}

/// Every request is the one Claude was asked when it was recorded, and its answer reads as what it was.
#[test]
fn the_requests_are_the_recorded_ones_and_their_answers_are_read() {
    let doc = fixture();
    let refused = doc["no client id, no registration"].as_array().unwrap();
    let all = doc["exchanges"].as_array().unwrap().iter().chain(refused);
    let mut read = Vec::new();
    for exchange in all {
        let ask = &exchange["ask"];
        let (id, request) = (ask["request_id"].as_str().unwrap(), &ask["request"]);
        let text = |key: &str| request[key].as_str().unwrap_or_default();
        let (server, subtype) = (text("serverName"), text("subtype"));
        let asked = match subtype {
            "initialize" => encode_initialize(id, &[], &[]),
            "mcp_status" => encode_mcp_request(id, &McpRequest::Status),
            "mcp_authenticate" if request.get("redirectUri").is_some() => {
                let redirect = text("redirectUri");
                encode_mcp_request(id, &McpRequest::Authenticate { server, redirect })
            }
            "mcp_oauth_callback_url" => {
                let url = text("callbackUrl");
                encode_mcp_request(id, &McpRequest::Callback { server, url })
            }
            "mcp_reconnect" => encode_mcp_request(id, &McpRequest::Reconnect { server }),
            // asked to see what it says
            _ => ask.to_string(),
        };
        assert_eq!(&serde_json::from_str::<Value>(&asked).unwrap(), ask);
        let answer = parse_control_answer(&exchange["answer"].to_string()).unwrap();
        assert_eq!(answer.request_id, id);
        let result = answer.result.map(|v| match subtype {
            "mcp_status" => format!("{:?}", parse_mcp_status(&v)[0].status),
            "mcp_authenticate" => v["authUrl"].as_str().unwrap()[..22].to_string(),
            _ => String::new(),
        });
        read.push(result.map_err(super::refused));
    }
    let ok = |text: &str| Ok(text.to_string());
    assert_eq!(
        read,
        [
            ok(""),
            ok("Pending"),
            ok("NeedsAuth"),
            ok("http://127.0.0.1:42000"),
            Err(Failure::NotTaken),
            ok(""),
            ok(""),
            ok("Connected"),
            Err(Failure::NotTaken),
            Err(Failure::NotTaken),
            Err(Failure::NotTaken),
            Err(Failure::Unsupported),
            Err(Failure::NeedsClient),
        ]
    );
    for line in ["", "{", r#"{"type":"system"}"#] {
        assert!(parse_control_answer(line).is_none());
    }
}

/// A program that answers each line it reads with the next of `answers`, and then hangs.
fn program(dir: &Path, answers: &[Value]) -> std::path::PathBuf {
    let lines: String = answers.iter().map(|a| format!("{a}\n")).collect();
    std::fs::write(dir.join("answers"), lines).unwrap();
    let path = dir.join("claude");
    write_program(
        &path,
        &format!(
            "#!/bin/sh\nd=\"${{0%/*}}\"\necho $$ > \"$d/pid\"\nenv > \"$d/env\"\nexec 3< \"$d/answers\"\n\
             while read -r line; do\nprintf '%s\\n' \"$line\" >> \"$d/asked\"\n\
             IFS= read -r answer <&3 || {{ : > \"$d/silent\"; {HANG}; }}\nprintf '%s\\n' \"$answer\"\ndone\n"
        ),
    );
    path
}

fn said(n: usize, response: Value) -> Value {
    json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": format!("mcp-{n}"), "response": response}})
}

fn no(n: usize, code: &str) -> Value {
    json!({"type": "control_response", "response": {"subtype": "error",
        "request_id": format!("mcp-{n}"), "error": "sentinel-Ck11", "error_code": code}})
}

fn state(n: usize, state: &str) -> Value {
    said(
        n,
        json!({"mcpServers": [{"name": "notes", "status": state}]}),
    )
}

fn notes() -> McpServerDef {
    let mut def = McpServerDef::named("notes", McpTransport::Http);
    def.address = Some("https://mcp.example.test".into());
    def
}

fn with<T>(answers: &[Value], work: impl FnOnce(&HelperCtx<'_>, GivenNow<'_>, &Path) -> T) -> T {
    with_spawner(&Spawner::detached(), answers, work)
}

fn with_spawner<T>(
    spawner: &Spawner,
    answers: &[Value],
    work: impl FnOnce(&HelperCtx<'_>, GivenNow<'_>, &Path) -> T,
) -> T {
    let dir = tempfile::tempdir().unwrap();
    let program = program(dir.path(), answers);
    let ctx = HelperCtx {
        spawner,
        program: &program,
        cwd: dir.path(),
        label: "w",
        root: dir.path(),
        injected_env: &[],
    };
    let given = || {
        let args = vec!["--mcp-config".into(), "x".into()];
        Ok(Some((Launch::Argv(args), Vec::new())))
    };
    work(&ctx, &given, dir.path())
}

/// It is a child of the server's agents: their home and folders, the values it was given, and nothing of
/// the environment it was started from that a chat's Claude would not get.
#[test]
fn it_runs_as_the_servers_agents_do() {
    let data = tempfile::tempdir().unwrap();
    let identity = SpawnIdentity::for_host_data_dir(&data.path().join("writer"));
    crate::spawn_identity::tests_support::host_identity_dirs(&identity).unwrap();
    let of_the_host = identity.env.clone();
    let spawner = Spawner::for_host(std::sync::Arc::new(identity));
    let answers = [said(1, json!({})), state(2, "connected")];
    let given = [("NOTES_KEY".to_string(), "sentinel-value".to_string())];
    let (got, chats) = with_spawner(&spawner, &answers, |ctx, _, dir| {
        let servers = || Ok(Some((Launch::Argv(Vec::new()), given.to_vec())));
        check(ctx, &servers).unwrap();
        let got = std::fs::read_to_string(dir.join("env")).unwrap();
        (got, env::for_chat(ctx.spawner, &given, None, ctx.root))
    });
    let got: std::collections::HashMap<_, _> =
        got.lines().filter_map(|l| l.split_once('=')).collect();
    assert!(of_the_host.iter().any(|(name, _)| name == "HOME"));
    for (name, value) in of_the_host.iter().chain(&given) {
        assert_eq!(got.get(name.as_str()), Some(&value.as_str()), "{name}");
    }
    // a shell sets these by itself
    let of_a_shell = ["PWD", "OLDPWD", "SHLVL", "_", "__CF_USER_TEXT_ENCODING"];
    let named = |name: &str| chats.iter().any(|(n, _)| n == name);
    let more: Vec<_> = got
        .keys()
        .filter(|n| n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        .filter(|n| !named(n) && !of_a_shell.contains(n))
        .collect();
    assert!(more.is_empty(), "{more:?}");
}

/// What the program was asked.
fn asked(dir: &Path) -> Vec<Value> {
    let asked = std::fs::read_to_string(dir.join("asked")).unwrap();
    let asked = asked.lines().map(|l| serde_json::from_str(l).unwrap());
    asked.collect()
}

fn start_with(answers: &[Value], again: bool) -> Result<(Begun, Vec<Value>), NotBegun> {
    with(answers, |ctx, given, dir| {
        let ask = SignInAsk {
            def: &notes(),
            port: Some(41999),
            again,
            given,
            cancel: &CancelToken::default(),
        };
        let begun = start(ctx, &ask)?;
        Ok((begun, asked(dir)))
    })
}

fn page() -> Value {
    json!({"authUrl": "https://login.example.test/", "state": "s"})
}

fn why(none: NotBegun) -> Failure {
    none.why
}

#[test]
fn a_start_waits_for_the_server_and_asks_for_the_desktops_port() {
    let answers = [
        said(1, json!({})),
        state(2, "pending"),
        state(3, "needs-auth"),
        said(4, page()),
    ];
    let (begun, asked) = start_with(&answers, false).ok().unwrap();
    assert_eq!(begun.url, "https://login.example.test/");
    assert!(!begun.lost, "it had none");
    assert_eq!(
        asked[3]["request"]["redirectUri"],
        "http://localhost:41999/callback"
    );
}

/// Claude drops the sign-in a server has as soon as it is asked for another.
#[test]
fn a_server_that_works_is_left_alone_unless_the_person_agreed() {
    let first = [said(1, json!({})), state(2, "connected")];
    let and = |last: Value| [first[0].clone(), first[1].clone(), last];
    let refused = start_with(&and(said(3, page())), false).err();
    assert_eq!(refused, Some(Failure::Connected.into()));
    let (begun, _) = start_with(&and(said(3, page())), true).ok().unwrap();
    assert!(begun.lost);
    // it can be gone though none began
    let none = start_with(&and(no(3, "something new")), true).err();
    let (why, lost) = (Failure::NotStarted, true);
    assert_eq!(none, Some(NotBegun { why, lost }));
}

/// Only a server that says it needs a sign-in, or works, is asked for one: any other may have one that
/// is good, and would lose it to a start that cannot end well. Not even a yes of the person changes that:
/// they agreed about a server that works.
#[test]
fn a_server_that_is_not_known_to_need_one_keeps_what_it_has() {
    let missing = said(
        2,
        json!({"mcpServers": [{"name": "other", "status": "needs-auth"}]}),
    );
    let states = ["failed", "disconnected", "disabled", "a new word"].map(|s| state(2, s));
    for seen in states.into_iter().chain([missing]) {
        for again in [false, true] {
            with(
                &[said(1, json!({})), seen.clone(), said(3, page())],
                |ctx, given, dir| {
                    let def = notes();
                    let ask = SignInAsk {
                        def: &def,
                        port: Some(41999),
                        again,
                        given,
                        cancel: &CancelToken::default(),
                    };
                    let refused = start(ctx, &ask).err();
                    assert_eq!(refused, Some(Failure::Unreachable.into()), "{seen}");
                    never_started(dir);
                },
            );
        }
    }
}

fn never_started(dir: &Path) {
    let asked = asked(dir);
    let kinds: Vec<_> = asked.iter().map(|a| &a["request"]["subtype"]).collect();
    assert!(kinds.len() >= 2, "{kinds:?}");
    assert!(!kinds.contains(&&json!("mcp_authenticate")), "{kinds:?}");
}

#[test]
fn a_server_that_never_says_how_it_does_keeps_what_it_has() {
    let pending = (2..2000).map(|n| state(n, "pending"));
    let answers: Vec<Value> = [said(1, json!({}))].into_iter().chain(pending).collect();
    with(&answers, |ctx, given, dir| {
        let def = notes();
        let ask = SignInAsk {
            def: &def,
            port: Some(41999),
            again: false,
            given,
            cancel: &CancelToken::default(),
        };
        let known_by = Instant::now() + Duration::from_secs(5);
        let refused = start_by(ctx, &ask, known_by).err();
        assert_eq!(refused, Some(Failure::Unreachable.into()));
        never_started(dir);
        // and nothing is asked of it once the time is over
        let late = start_by(ctx, &ask, Instant::now()).err();
        assert_eq!(late, Some(Failure::NoAnswer.into()));
    });
}

#[test]
fn what_keeps_a_start_from_the_program_is_said() {
    with(&[], |ctx, given, _| {
        let (def, cancel) = (notes(), CancelToken::default());
        let ask = |port, given| SignInAsk {
            def: &def,
            port,
            again: false,
            given,
            cancel: &cancel,
        };
        let none = start(ctx, &ask(None, given)).err();
        assert_eq!(none, Some(Failure::NoPort.into()));
        let none = start(ctx, &ask(Some(1), &|| Err(NotGiven))).err();
        assert_eq!(none, Some(Failure::NotGiven.into()));
        // no list of nothing: there are servers, and nobody looked at them
        let unread = check(ctx, &|| Err(NotGiven));
        assert_eq!(unread, Err(Failure::NotGiven.text().into()));
    });
}

#[test]
fn what_claude_cannot_do_is_said_in_writers_words() {
    let start = |code: &str| {
        let answers = [said(1, json!({})), state(2, "needs-auth"), no(3, code)];
        start_with(&answers, false).err().map(why)
    };
    assert_eq!(start("unsupported_request"), Some(Failure::Unsupported));
    assert_eq!(
        start("mcp_client_registration_unavailable"),
        Some(Failure::NeedsClient)
    );
    assert_eq!(start("something new"), Some(Failure::NotStarted));
    let old = [said(1, json!({})), no(2, "unsupported_request")];
    let old = with(&old, |ctx, given, _| check(ctx, given)).unwrap_err();
    assert_eq!(old, "this version of Claude does not say it");
}

#[test]
fn a_check_is_over_when_no_server_connects_any_more() {
    let answers = [
        said(1, json!({})),
        state(2, "pending"),
        state(3, "needs-auth"),
    ];
    let servers = with(&answers, |ctx, given, _| check(ctx, given)).unwrap();
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].status, McpState::NeedsAuth);
    let none = with(&[], |ctx, _, _| check(ctx, &|| Ok(None)));
    assert_eq!(none, Ok(Vec::new()), "no program for a list of nothing");
}

/// A sign-in that is over ends its program, whatever that does.
#[test]
fn a_cancel_ends_a_program_that_does_not_answer() {
    with(&[said(1, json!({}))], |ctx, given, dir| {
        let cancel = CancelToken::default();
        let silent = dir.join("silent");
        let later = cancel.clone();
        let waiter = std::thread::spawn(move || {
            let until = Instant::now() + PATIENCE;
            while !silent.exists() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
            later.cancel();
        });
        let ask = SignInAsk {
            def: &notes(),
            port: Some(41999),
            again: false,
            given,
            cancel: &cancel,
        };
        assert_eq!(start(ctx, &ask).err(), Some(Failure::Over.into()));
        waiter.join().unwrap();
        let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        // SAFETY: signal 0 only asks whether the process is there.
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "it is gone");
    });
}
