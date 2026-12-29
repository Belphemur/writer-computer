//! Core names no feature: outside `features/`, no code asks whether one feature in particular is
//! on (`is_live(app, "agent")`, `cli_enabled(dir, "agent")`). Core asks the feature (a trait
//! method such as [`crate::features::Feature::agent_guidance`], a point, a registry) and the
//! feature's own off state does the rest, so core keeps working with any feature removed.
//! A call that takes a variable (a loop over the registry, the CLI's `spec.feature`) is fine;
//! a string literal is the smell.

use regex_lite::Regex;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        if p.is_dir() {
            // the features machinery and its tests are the one place that names ids
            if p.file_name()
                .is_some_and(|n| n != "features" && n != "fixtures")
            {
                rust_files(&p, out);
            }
        } else if p.extension().is_some_and(|x| x == "rs") {
            out.push(p);
        }
    }
}

/// The production part of a file: everything before its `#[cfg(test)] mod`.
fn production(text: &str) -> &str {
    ["\n#[cfg(test)]\nmod ", "\n#[cfg(test)]\npub(crate) mod "]
        .iter()
        .filter_map(|m| text.find(m))
        .min()
        .map_or(text, |i| &text[..i])
}

/// Calls that name a feature by a string literal (outside `features/`). The one pattern for the
/// core-names test and the `serve/` boundary test.
pub(crate) fn literal_feature_calls(text: &str) -> Vec<String> {
    let call = Regex::new(
        r#"\b(is_live|cli_enabled|cli_off|is_enabled|off_reason|is_live_host|state_of|scope_of)\s*(?:::\s*<[^;{}]*>)?\s*\([^;{}]*"[a-z][a-z0-9-]*""#,
    )
    .unwrap();
    call.find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect()
}

#[test]
fn core_asks_no_feature_by_a_literal_id() {
    let mut files = Vec::new();
    rust_files(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut files,
    );
    let mut found = Vec::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for call in literal_feature_calls(production(&text)) {
            found.push(format!("{}: {call}", file.display()));
        }
    }
    assert!(
        found.is_empty(),
        "core must not name a feature (ask the feature through a trait method or a point): {found:#?}"
    );
}

/// The scan is not vacuous: every real call shape it guards (turbofish, plain, host variants,
/// `state_of`/`scope_of` with their real qualified names) is caught with a literal id and passes
/// with a variable.
#[test]
fn the_literal_scan_catches_a_feature_id_in_every_call_shape() {
    for sample in [
        r#"is_live(app, "agent")"#,
        r#"lifecycle::state_of::<crate::agent::session::AgentSessions>(features, "agent")"#,
        r#"scope_of(features, "python")"#,
        r#"is_live_host(&host, "python")"#,
        r#"state_of::<crate::agent::session::AgentSessions>(features, "agent")"#,
    ] {
        assert_eq!(literal_feature_calls(sample).len(), 1, "{sample}");
    }
    assert!(literal_feature_calls(r#"state_of::<T>(features, id)"#).is_empty());
    assert!(literal_feature_calls(r#"scope_of(features, id)"#).is_empty());
    assert!(literal_feature_calls("is_live_host(&host, id)").is_empty());
}

/// The CLI's core commands reach a feature only through a core hook (`cli::versions` is the one
/// the Git feature answers), never by importing it: the `writer` process keeps working with any
/// feature removed.
fn feature_imports_in(dir: &str) -> Vec<String> {
    let import = Regex::new(
        r"crate::features::(git|agent|bases|lint|graph|icons|code_files|pdf|opencode)\b",
    )
    .unwrap();
    let mut files = Vec::new();
    rust_files(&Path::new(env!("CARGO_MANIFEST_DIR")).join(dir), &mut files);
    let mut found = Vec::new();
    for file in files {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        if name == "tests.rs" || name.ends_with("_tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&file).unwrap();
        for m in import.find_iter(production(&text)) {
            found.push(format!("{}: {}", file.display(), m.as_str()));
        }
    }
    found
}

#[test]
fn the_cli_imports_no_feature() {
    let found = feature_imports_in("src/cli");
    assert!(
        found.is_empty(),
        "cli/ must not import a feature: {found:#?}"
    );
}

/// The headless `serve/` core never imports a feature's internals (spec §2.2): a backend's own
/// version policy is asked through `agent.backends`, never by importing `opencode` (or any
/// other feature module).
#[test]
fn serve_imports_no_feature() {
    let found = feature_imports_in("src/serve");
    assert!(
        found.is_empty(),
        "serve/ must not import a feature: {found:#?}"
    );
}

/// The headless boundary (SPECs/server-mode-spec.md 2.2): the object-safe `Feature` trait, the
/// host port and the Tauri-free lifecycle/points/runtime never name a Tauri type, and the CLI/MCP
/// process and index kinds do not either.
#[test]
fn the_feature_trait_the_host_port_and_the_lifecycle_are_tauri_free() {
    fn code(text: &str) -> String {
        text.lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    for file in [
        "src/features/lifecycle.rs",
        "src/features/points.rs",
        "src/features/runtime.rs",
        "src/cli/mcp.rs",
        "src/index/kinds.rs",
    ] {
        let raw = std::fs::read_to_string(root.join(file)).unwrap();
        let text = code(&raw);
        for bad in ["tauri::", "AppHandle", "Runtime", "Invoke<", "Wry"] {
            assert!(!text.contains(bad), "{file} names {bad}");
        }
    }
    let mod_rs = std::fs::read_to_string(root.join("src/features/mod.rs")).unwrap();
    let start = mod_rs.find("pub trait Feature:").unwrap();
    let end = mod_rs[start..]
        .find("pub trait TauriFeature<R: Runtime>")
        .unwrap()
        + start;
    let text = code(&mod_rs[start..end]);
    for bad in ["tauri::", "AppHandle", "Runtime", "Invoke<", "Wry"] {
        assert!(!text.contains(bad), "Feature trait names {bad}");
    }
    let host_rs = std::fs::read_to_string(root.join("src/features/host.rs")).unwrap();
    let start = host_rs.find("pub trait Host:").unwrap();
    let end = host_rs[start..].find("pub fn tauri_app").unwrap() + start;
    let text = code(&host_rs[start..end]);
    for bad in ["tauri::", "AppHandle", "Runtime", "Invoke<", "Wry"] {
        assert!(!text.contains(bad), "Host trait names {bad}");
    }
}
