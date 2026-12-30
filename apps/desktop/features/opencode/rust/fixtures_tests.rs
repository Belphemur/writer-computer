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

/// What a real 2.7.0 server asks for a codemode script's calls, against Writer's own answers (C13):
/// a page is read under the `webfetch` permission (answered in `auto` alone); creating a worktree,
/// which runs the project's start command, asks for an `edit` of the project's folder and is a card
/// in **every** mode; OpenCode's own API is refused by the server, so nothing is asked.
#[test]
fn the_asks_of_a_script_since_2_7_0() {
    const FILE: &str = "global-c13-code-mode-web.json";
    let policy = ModePolicy::new(table());
    let answered = |label: &str, action: &str, mode: AgentPermissionMode| {
        let v = variant(FILE, label);
        let asks = v["asks"].as_array().unwrap();
        assert_eq!(asks.len(), 1, "{label}");
        assert_eq!(asks[0]["action"], action, "{label}");
        let resources: Vec<String> = serde_json::from_value(asks[0]["resources"].clone()).unwrap();
        let root = std::path::Path::new("/vault");
        policy.auto_allow(&Ask {
            from: Asker::Own,
            mode,
            action,
            resources: &resources,
            root,
            cwd: root,
            memory: None,
            via: Some("execute"),
            input: None,
            args: asks[0]["metadata"].get("input"),
        })
    };
    for mode in [
        AgentPermissionMode::Manual,
        AgentPermissionMode::AcceptEdits,
        AgentPermissionMode::Plan,
        AgentPermissionMode::Auto,
        AgentPermissionMode::DontAsk,
    ] {
        assert_eq!(
            answered("fetch, no session rules", "webfetch", mode),
            mode == AgentPermissionMode::Auto,
            "{mode:?}"
        );
        assert!(
            !answered("worktree create, no session rules", "edit", mode),
            "a worktree is a card in {mode:?}"
        );
    }
    let api = variant(FILE, "opencode api, no session rules");
    assert_eq!(api["asks"], serde_json::json!([]));
    assert_eq!(api["rows"][0]["status"], "error");
    let open = variant(FILE, "opencode api without Writer's deny");
    assert_eq!(open["asks"][0]["action"], "opencode_api");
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
