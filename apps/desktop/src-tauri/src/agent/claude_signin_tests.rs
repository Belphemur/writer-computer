//! The requests and answers of `fixtures/k-k11-mcp-sign-in.json`, and a program that answers them. The
//! whole of it on a host, with a chat beside it: `serve/mcp_auth_tests.rs`.

use super::super::mcp_servers::{McpServerDef, McpTransport};
use super::*;
use crate::features::scope::Spawner;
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
            "#!/bin/sh\nd=\"${{0%/*}}\"\necho $$ > \"$d/pid\"\nexec 3< \"$d/answers\"\n\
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
    let dir = tempfile::tempdir().unwrap();
    let program = program(dir.path(), answers);
    let spawner = Spawner::detached();
    let ctx = HelperCtx {
        spawner: &spawner,
        program: &program,
        cwd: dir.path(),
        label: "w",
        root: dir.path(),
        injected_env: &[],
    };
    let given = || {
        Some((
            Launch::Argv(vec!["--mcp-config".into(), "x".into()]),
            Vec::new(),
        ))
    };
    work(&ctx, &given, dir.path())
}

fn start_with(answers: &[Value], again: bool) -> Result<(String, Vec<Value>), Failure> {
    with(answers, |ctx, given, dir| {
        let ask = SignInAsk {
            def: &notes(),
            port: Some(41999),
            again,
            given,
            cancel: &CancelToken::default(),
        };
        let begun = start(ctx, &ask)?;
        let asked = std::fs::read_to_string(dir.join("asked")).unwrap();
        let asked = asked.lines().map(|l| serde_json::from_str(l).unwrap());
        Ok((begun.url, asked.collect()))
    })
}

#[test]
fn a_start_waits_for_the_server_and_asks_for_the_desktops_port() {
    let url = json!({"authUrl": "https://login.example.test/", "state": "s"});
    let answers = [
        said(1, json!({})),
        state(2, "pending"),
        state(3, "needs-auth"),
        said(4, url),
    ];
    let (url, asked) = start_with(&answers, false).unwrap();
    assert_eq!(url, "https://login.example.test/");
    assert_eq!(
        asked[3]["request"]["redirectUri"],
        "http://localhost:41999/callback"
    );
}

/// Claude drops the sign-in a server has as soon as it is asked for another.
#[test]
fn a_server_that_works_is_left_alone_unless_the_person_agreed() {
    let url = json!({"authUrl": "https://login.example.test/", "state": "s"});
    let answers = [said(1, json!({})), state(2, "connected"), said(3, url)];
    assert_eq!(start_with(&answers, false).err(), Some(Failure::Connected));
    assert!(start_with(&answers, true).is_ok());
}

#[test]
fn what_claude_cannot_do_is_said_in_writers_words() {
    let start = |code: &str| {
        let answers = [said(1, json!({})), state(2, "needs-auth"), no(3, code)];
        start_with(&answers, false).err()
    };
    assert_eq!(start("unsupported_request"), Some(Failure::Unsupported));
    assert_eq!(
        start("mcp_client_registration_unavailable"),
        Some(Failure::NeedsClient)
    );
    assert_eq!(start("something new"), Some(Failure::NotStarted));
    let old = [said(1, json!({})), no(2, "unsupported_request")];
    let why = with(&old, |ctx, given, _| check(ctx, given)).unwrap_err();
    assert_eq!(why, "this version of Claude does not say it");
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
    let none = with(&[], |ctx, _, _| check(ctx, &|| None));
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
        assert_eq!(start(ctx, &ask).err(), Some(Failure::Over));
        waiter.join().unwrap();
        let pid = std::fs::read_to_string(dir.join("pid")).unwrap();
        let pid: i32 = pid.trim().parse().unwrap();
        // SAFETY: signal 0 only asks whether the process is there.
        assert_ne!(unsafe { libc::kill(pid, 0) }, 0, "it is gone");
    });
}
