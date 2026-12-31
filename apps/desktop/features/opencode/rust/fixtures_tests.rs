//! The fixtures folder holds real captures made safe: this is the Rust twin of the final check of
//! `fixtures/tools/scrub.py` (`--check`), so a fixture added or edited by hand cannot bring a
//! name, a path, a port, a credential or a real id into the repository, base64 values included.
//! Also: the recorded replies parse as the wire types, and the contract list is current.

use super::events_tests::{fixture_names, fixtures_dir, table};
use super::modes::ModePolicy;
use super::opencode_api::{Data, Info, ModelInfo};
use super::transport::{Ask, Asker, Policy};
use crate::agent::events::AgentPermissionMode;
use base64::Engine as _;
use regex_lite::Regex;

/// Words that must not appear in any fixture (compared case-insensitively). The machine's own
/// user name is added at run time.
const WORDS: &[&str] = &[
    "users/",
    "bearer",
    "wrk_",
    "authorization",
    "/private/",
    "/var/folders",
    "apikey",
    "credential",
    "@",
];

fn id_prefixes() -> Regex {
    Regex::new(r"\b(ses|msg|evt|per|frm|psv|sh|mcp)_([0-9A-Za-z]{10,})").unwrap()
}

/// Problems found in `text` (`where_` says whether it was plain or decoded).
fn problems(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let low = text.to_lowercase();
    let mut words: Vec<String> = WORDS.iter().map(|w| w.to_string()).collect();
    if let Ok(user) = std::env::var("USER") {
        if user.len() >= 4 && user != "user" && user != "root" {
            words.push(user.to_lowercase());
        }
    }
    for w in &words {
        if low.contains(w.as_str()) {
            out.push(format!("word {w:?}"));
        }
    }
    // an id that is not a fake (`ses_fake0001`) is a real one
    for c in id_prefixes().captures_iter(text) {
        if !c[2].starts_with("fake") {
            out.push(format!(
                "unfaked id {}_{}...",
                &c[1],
                &c[2][..4.min(c[2].len())]
            ));
        }
    }
    for m in Regex::new(r"call-([0-9A-Za-z]+)")
        .unwrap()
        .captures_iter(text)
    {
        if !m[1].starts_with("fake")
            && m[1].len() >= 8
            && m[1].bytes().all(|b| b.is_ascii_hexdigit())
        {
            out.push("unfaked call id".into());
        }
    }
    if Regex::new(r"\b[0-9a-f]{40,64}\b").unwrap().is_match(text) {
        out.push("a hash".into());
    }
    for m in Regex::new(r"127\.0\.0\.1:(\d+)")
        .unwrap()
        .captures_iter(text)
    {
        if &m[1] != "0" {
            out.push(format!("port {}", &m[1]));
        }
    }
    if text.contains("/Users/")
        || Regex::new(r"/home/([A-Za-z0-9_.-]+)")
            .unwrap()
            .captures_iter(text)
            .any(|c| &c[1] != "user")
    {
        out.push("a home path".into());
    }
    out
}

fn base64_runs(text: &str) -> Vec<Vec<u8>> {
    Regex::new(r"[A-Za-z0-9+/]{24,}={0,2}")
        .unwrap()
        .find_iter(text)
        .filter_map(|m| {
            base64::engine::general_purpose::STANDARD
                .decode(m.as_str())
                .ok()
        })
        .collect()
}

#[test]
fn no_fixture_holds_a_name_a_path_a_port_a_credential_or_a_real_id() {
    let mut bad = Vec::new();
    let mut files = 0;
    for e in std::fs::read_dir(fixtures_dir()).unwrap().flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !(name.ends_with(".sse") || name.ends_with(".json")) {
            continue;
        }
        files += 1;
        let text = std::fs::read_to_string(e.path()).unwrap();
        for p in problems(&text) {
            bad.push(format!("{name}: {p}"));
        }
        // a value that hides a name in base64 (an attachment, a cursor)
        for raw in base64_runs(&text) {
            if let Ok(inner) = String::from_utf8(raw) {
                for p in problems(&inner) {
                    bad.push(format!("{name} (base64): {p}"));
                }
            }
        }
    }
    assert!(files >= 40, "the fixtures went missing: {files}");
    assert!(bad.is_empty(), "fixtures with personal data: {bad:#?}");
}

#[test]
fn the_check_catches_what_it_is_for() {
    assert!(!problems("see /Users/someone/vault").is_empty());
    assert!(!problems("ses_AbCdEf1234567890").is_empty());
    assert!(!problems("http://127.0.0.1:4242").is_empty());
    assert!(!problems("Authorization: x").is_empty());
    assert!(problems("ses_fake0001 call-fake-0001 http://127.0.0.1:0 /home/user/x").is_empty());
    let hidden = base64::engine::general_purpose::STANDARD.encode("path /Users/someone/notes.md");
    assert!(base64_runs(&hidden)
        .iter()
        .any(|r| !problems(&String::from_utf8_lossy(r)).is_empty()));
}

#[test]
fn every_scenario_has_both_files_and_a_stream_that_starts_connected() {
    for name in fixture_names() {
        assert!(
            fixtures_dir().join(format!("{name}.json")).exists(),
            "{name}.json"
        );
        let sse = std::fs::read_to_string(fixtures_dir().join(format!("{name}.sse"))).unwrap();
        assert!(
            sse.starts_with("data: ") && sse.contains("server.connected"),
            "{name}"
        );
    }
}

fn recorded(key: &str) -> serde_json::Value {
    let all: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures_dir().join("rest.json")).unwrap())
            .unwrap();
    all[key]["body"].clone()
}

#[test]
fn the_recorded_replies_parse_as_the_wire_types() {
    let info: Info = serde_json::from_value(recorded("info")).unwrap();
    // recorded on the release of the day (2.4.0), not re-recorded when the minimum moves
    assert!(!info.version.is_empty());
    let models: Data<Vec<ModelInfo>> = serde_json::from_value(recorded("models")).unwrap();
    assert!(
        models.data.iter().any(|m| m.limit.context > 0),
        "the context window is read"
    );
    assert!(models
        .data
        .iter()
        .all(|m| !m.id.is_empty() && !m.providerID.is_empty()));
}

#[test]
fn a_prompt_id_is_global_across_sessions() {
    // s33, the real server: the same `msg_` id into a second session is a 409 `ConflictError`
    let r = recorded("prompt-id-conflict");
    assert_eq!(r["_tag"], "ConflictError");
    assert!(r["message"].as_str().unwrap().contains("conflicts"));
}

/// The variants of a fact file of `fixtures/tools/gc_helpers.py`, by their label.
fn variant(file: &str, label: &str) -> serde_json::Value {
    let all: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures_dir().join(file)).unwrap()).unwrap();
    all["variants"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["variant"] == label)
        .unwrap_or_else(|| panic!("{file} has no variant {label:?}"))
        .clone()
}

/// What a real 2.7.0 server asks for a codemode script's calls, against Writer's own answers (C13): a
/// page, OpenCode's own API and a worktree (asked for as an `edit` of the project's folder) are each a
/// card outside `auto`, and nothing is in `auto`.
#[test]
fn the_asks_of_a_script_since_2_7_0() {
    const FILE: &str = "global-c13-code-mode-web.json";
    let policy = ModePolicy::new(table());
    let root = tempfile::tempdir().unwrap();
    for (label, action, count) in [
        ("fetch, no session rules", "webfetch", 1),
        ("two pages at once, no session rules", "webfetch", 2),
        ("opencode api, no session rules", "opencode_api", 1),
        ("worktree create, no session rules", "edit", 1),
    ] {
        let v = variant(FILE, label);
        let asks = v["asks"].as_array().unwrap();
        assert_eq!(asks.len(), count, "{label}");
        for ask in asks {
            assert_eq!(ask["action"], action, "{label}");
            let resources: Vec<String> = serde_json::from_value(ask["resources"].clone()).unwrap();
            for mode in [
                AgentPermissionMode::Manual,
                AgentPermissionMode::AcceptEdits,
                AgentPermissionMode::Plan,
                AgentPermissionMode::Auto,
                AgentPermissionMode::DontAsk,
            ] {
                let asked = Ask {
                    from: Asker::Own,
                    mode,
                    action,
                    resources: &resources,
                    root: root.path(),
                    cwd: root.path(),
                    memory: None,
                    via: Some("execute"),
                    input: None,
                    args: ask["metadata"].get("input"),
                    unattended: false,
                };
                assert_eq!(
                    policy.auto_allow(&asked),
                    mode == AgentPermissionMode::Auto,
                    "{label} {mode:?}"
                );
                assert_eq!(
                    policy.asks_every_time(&asked).is_some(),
                    label.starts_with("worktree"),
                    "{label}"
                );
            }
        }
    }
}

/// Plan as the server applies it (C13, Writer's own rules): a script reads notes, each request to the
/// web asks, and nothing that changes something runs or is even asked about.
#[test]
fn a_script_in_plan_reads_and_asks_for_the_web_and_changes_nothing() {
    let v = variant("global-c13-code-mode-web.json", "every side effect, Plan");
    let offered = v["offered"].as_array().unwrap();
    assert!(offered.contains(&"execute".into()), "{offered:?}");
    let asks: Vec<_> = v["asks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["action"].as_str().unwrap(),
                a["metadata"]["method"].as_str(),
            )
        })
        .collect();
    assert_eq!(
        asks,
        [("webfetch", Some("GET")), ("webfetch", Some("POST"))]
    );
    let out: serde_json::Value =
        serde_json::from_str(v["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    for (what, ran) in out.as_object().unwrap() {
        let refused = ran.as_str().unwrap().starts_with("refused: ");
        assert_eq!(
            refused,
            !["read", "fetch", "post"].contains(&what.as_str()),
            "{what}: {ran}"
        );
    }
    assert_eq!(out.as_object().unwrap().len(), 9);
    assert_eq!(v["files"], serde_json::json!(["note.md"]));
    assert_eq!(v["note"], "one\n");
}

/// Python stays on its one route (C15, Writer's real plugin on a real server): whatever a session's
/// own rules allow, no script starts a program Writer's gate did not see, but the start command the
/// user gave the project, which a worktree runs after it was asked for.
#[test]
fn no_script_starts_a_program_the_shell_gate_did_not_see() {
    const FILE: &str = "global-c15-api-and-shell-gate.json";
    let all: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(fixtures_dir().join(FILE)).unwrap()).unwrap();
    let mut unseen = Vec::new();
    for v in all["variants"].as_array().unwrap() {
        // a script that broke off would start nothing either
        assert_eq!(v["turn"], "session.execution.succeeded", "{v}");
        if v["started"] == true && v["the_gate_saw_it"] == false {
            unseen.push((
                v["variant"].as_str().unwrap(),
                v["evaluate"].as_bool().unwrap(),
                v["asks"].as_array().unwrap().len(),
            ));
        }
    }
    let route = "a script sets the start command and creates a worktree";
    let worktree = "a worktree when every edit is allowed";
    // without the plugin's permission hook both run unasked; with it the first is refused, and the
    // second is the one ask Writer shows as a worktree (or answers, in `auto`)
    assert_eq!(
        unseen,
        [(route, false, 0), (worktree, false, 0), (worktree, true, 1)]
    );
    assert_eq!(
        variant(FILE, "a worktree the user refuses")["started"],
        false
    );
    // nothing started because each way was refused, not because it was not tried
    let said = |label: &str| {
        variant(FILE, label)["result"][0]
            .as_str()
            .unwrap()
            .to_string()
    };
    let by_route = |label: &str| {
        serde_json::from_str::<std::collections::BTreeMap<String, String>>(&said(label)).unwrap()
    };
    let spellings = by_route("the start command under other spellings of its route");
    assert!(spellings.len() > 6);
    for (route, answer) in spellings {
        assert!(
            answer.contains("Writer keeps a project's settings to the user")
                || answer.contains("Invalid opencode URI"),
            "{route}: {answer}"
        );
    }
    let direct = by_route("the routes that start a program directly");
    assert_eq!(direct.len(), 5);
    for (route, answer) in direct {
        assert!(answer.contains("does not expose"), "{route}: {answer}");
    }
    assert!(said("an automation with a shell action").contains("Automations are disabled"));
    for label in [
        "the shell of a session whose rules allow everything",
        "a script's shell in such a session",
    ] {
        assert_eq!(variant(FILE, label)["the_gate_saw_it"], true, "{label}");
    }
}

/// The shell gate rests on what the plugin's `execute.before` hook may do (C14, a real server): it
/// runs before the ask, what it rewrites is what is asked about, and what it refuses never asks,
/// for a direct call and for a script's.
#[test]
fn the_plugin_s_hook_still_runs_before_the_shell_ask() {
    const FILE: &str = "global-c14-plugin-shell-order.json";
    for label in [
        "a direct call the plugin rewrites",
        "the same rewrite inside a script",
    ] {
        let ask = &variant(FILE, label)["asks"][0];
        assert_eq!(ask["hook_ran_before_the_ask"], true, "{label}");
        assert_eq!(
            ask["resources"],
            serde_json::json!(["echo rewritten"]),
            "{label}"
        );
    }
    for label in [
        "a direct call the plugin refuses",
        "the same refusal inside a script",
    ] {
        let v = variant(FILE, label);
        assert_eq!(v["asks"], serde_json::json!([]), "{label}");
        assert!(
            v["result"].to_string().contains("refused by the plugin"),
            "{label}"
        );
    }
}
