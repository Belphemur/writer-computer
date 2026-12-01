use super::*;
use crate::features::Manifest;
use std::collections::BTreeSet;

fn manifest() -> Manifest {
    serde_json::from_str(include_str!("../feature.json")).unwrap()
}

#[test]
fn the_manifest_names_exactly_what_the_feature_contributes() {
    let raw: serde_json::Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
    let names = |key: &str| -> BTreeSet<String> {
        raw["rust"][key]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s.as_str().unwrap().to_string())
            .collect()
    };
    let cli: BTreeSet<String> = cli::COMMANDS.iter().map(|c| c.name.to_string()).collect();
    assert_eq!(names("cliCommands"), cli);
    assert_eq!(
        names("skills"),
        SKILLS.iter().map(|s| s.name.to_string()).collect()
    );
    assert!(cli::COMMANDS
        .iter()
        .all(|c| c.feature == Some("python") && c.group == "Python"));
    assert_eq!(manifest().id, "python");
}

/// The tool is a read: the sandbox leaves nothing to ask about, so no backend prompts for it
/// (`ToolsAdapter::read_rules` lists every tool that does not write).
#[test]
fn the_tool_is_a_read_with_one_required_parameter() {
    let spec = cli::COMMANDS
        .iter()
        .find(|c| c.name == "run_python")
        .unwrap();
    assert!(!spec.writes);
    // the online twin asks on every call: same parameters, a write
    let online = cli::COMMANDS
        .iter()
        .find(|c| c.name == "run_python_online")
        .unwrap();
    assert!(online.writes);
    assert_eq!(online.params.len(), spec.params.len());
    let required: Vec<_> = spec
        .params
        .iter()
        .filter(|p| p.required)
        .map(|p| p.name)
        .collect();
    assert_eq!(required, ["code"]);
    let all: Vec<_> = spec.params.iter().map(|p| p.name).collect();
    assert_eq!(all, ["code", "dependencies", "files", "timeout"]);
    assert!(
        spec.params.iter().all(|p| !p.json),
        "plain strings: the MCP schema has no arrays"
    );
}

#[test]
fn the_settings_default_to_no_online_runs_and_an_automatic_tool() {
    let dir = tempfile::tempdir().unwrap();
    let s = cli::settings(dir.path());
    assert!(!s.network && s.binary.is_none());
    std::fs::write(
        dir.path().join("config"),
        "agent.python.network = true\nagent.python.binary = /opt/uv\n",
    )
    .unwrap();
    let s = cli::settings(dir.path());
    assert!(s.network);
    assert_eq!(s.binary.as_deref(), Some(std::path::Path::new("/opt/uv")));
}

#[test]
fn the_timeout_is_a_whole_number_of_seconds_in_range() {
    use std::time::Duration;
    let t = cli::timeout;
    assert_eq!(t(None).unwrap(), Duration::from_secs(30));
    assert_eq!(t(Some(" 5 ")).unwrap(), Duration::from_secs(5));
    assert_eq!(t(Some("300")).unwrap(), Duration::from_secs(300));
    for bad in ["0", "301", "-1", "1.5", "soon", ""] {
        assert!(t(Some(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn the_skill_teaches_the_tool_without_naming_a_backend() {
    let text = SKILLS[0].files[0].content;
    assert!(text.starts_with("---\nname: writer-python\n"));
    for backend in ["claude", "opencode", "mcp__"] {
        assert!(!text.to_lowercase().contains(backend), "{backend}");
    }
}

#[test]
fn the_online_tool_is_open_world_and_hidden_while_its_setting_is_off() {
    use crate::cli::{feature_off, Env};
    let online = cli::COMMANDS
        .iter()
        .find(|c| c.name == "run_python_online")
        .unwrap();
    assert!(online.open_world && online.gate.is_some());
    assert!(
        !cli::COMMANDS
            .iter()
            .find(|c| c.name == "run_python")
            .unwrap()
            .open_world
    );
    let dir = tempfile::tempdir().unwrap();
    let env = Env {
        app_data_dir: Some(dir.path().to_path_buf()),
        ..Env::system()
    };
    // off by default: reported, not served
    let why = feature_off(online, &env).unwrap();
    assert!(why.contains("run_python_online"), "{why}");
    std::fs::write(dir.path().join("config"), "agent.python.network = true\n").unwrap();
    // on: served on macOS; on Linux it stays unavailable whatever the setting says
    let on = feature_off(online, &env).is_none();
    assert_eq!(
        on,
        crate::platform::Os::current() == crate::platform::Os::MacOs
    );
    assert!(feature_off(
        cli::COMMANDS
            .iter()
            .find(|c| c.name == "run_python")
            .unwrap(),
        &env
    )
    .is_none());
}
