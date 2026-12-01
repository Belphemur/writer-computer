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
    // plain strings (the MCP schema has no arrays); only the script is taken as written
    let verbatim: Vec<_> = spec
        .params
        .iter()
        .filter(|p| p.verbatim)
        .map(|p| p.name)
        .collect();
    assert_eq!(verbatim, ["code"]);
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

mod guidance_tests {
    use super::super::guidance::{
        facts as settings_facts, guidance, Facts, ONLINE, RUN, SHELL_ONLINE, SHELL_PYTHON,
    };

    fn facts(available: bool, online: bool, shell_allowed: bool) -> Facts {
        Facts {
            available,
            online,
            shell_allowed,
        }
    }

    #[test]
    fn nothing_is_promised_while_the_tool_cannot_run() {
        for online in [false, true] {
            for allowed in [false, true] {
                assert_eq!(guidance(&facts(false, online, allowed)), None);
            }
        }
    }

    #[test]
    fn the_tool_is_named_and_the_python_commands_denied_by_default() {
        let g = guidance(&facts(true, false, false)).unwrap();
        assert_eq!(g.instructions, [RUN]);
        assert_eq!(g.shell_denied, SHELL_PYTHON);
        // curl and wget are not denied, nor named, while the online tool is not served
        assert!(!g.shell_denied.iter().any(|c| c == "curl" || c == "wget"));
        assert!(!g.text().unwrap().contains("run_python_online"));
    }

    #[test]
    fn curl_and_wget_join_only_while_the_online_tool_is_served() {
        let g = guidance(&facts(true, true, false)).unwrap();
        assert_eq!(g.instructions, [RUN, ONLINE]);
        let all: Vec<&str> = SHELL_PYTHON.iter().chain(SHELL_ONLINE).copied().collect();
        assert_eq!(g.shell_denied, all);
    }

    #[test]
    fn allowed_keeps_the_instruction_and_drops_the_deny() {
        for online in [false, true] {
            let g = guidance(&facts(true, online, true)).unwrap();
            assert!(g.shell_denied.is_empty() && g.shell_patterns().is_empty());
            assert!(g.text().unwrap().contains("`run_python`"));
        }
    }

    /// The CLI route (`writer run_python ...`) is what the agent falls back to when Writer's MCP
    /// server is blocked (ADR 2026-12-01, addendum). Every denied command is one of the feature's
    /// own shell commands and none starts with the launcher's name, so no rule can match it.
    #[test]
    fn no_denied_command_is_the_writer_cli_route() {
        let launcher = crate::agent::cli_launcher::LAUNCHER_NAME;
        for online in [false, true] {
            let g = guidance(&facts(true, online, false)).unwrap();
            for c in &g.shell_denied {
                assert!(
                    SHELL_PYTHON.contains(&c.as_str()) || SHELL_ONLINE.contains(&c.as_str()),
                    "{c}"
                );
                assert_ne!(c.split_whitespace().next(), Some(launcher), "{c}");
            }
        }
    }

    /// The text names the commands it forbids: each denied program is in it (a command with a
    /// subcommand by its program), so the two lists cannot drift.
    #[test]
    fn the_text_names_every_denied_program() {
        let g = guidance(&facts(true, true, false)).unwrap();
        let text = g.text().unwrap();
        for c in &g.shell_denied {
            let program = c.split_whitespace().next().unwrap().trim_end_matches('3');
            assert!(text.contains(program), "{c}");
        }
    }

    /// The block reserves [`GUIDANCE_MAX_CHARS`] for every feature's guidance together: this is the
    /// feature's worst case (the tool and its online twin both served), the only longer text.
    #[test]
    fn the_text_fits_the_blocks_guidance_reserve() {
        let n = guidance(&facts(true, true, false))
            .unwrap()
            .text()
            .unwrap()
            .chars()
            .count();
        assert!(n <= crate::agent::writer_prompt::GUIDANCE_MAX_CHARS, "{n}");
    }

    #[test]
    fn the_shell_setting_is_blocked_unless_it_says_allowed() {
        let schema = crate::config::settings_schema();
        let d = schema
            .iter()
            .find(|d| d.key == "agent.python.shell")
            .unwrap();
        assert_eq!(
            d.default,
            crate::config::ConfigValue::String("blocked".into())
        );
    }

    /// The settings decide the rest of the facts: online follows `agent.python.network` (and the
    /// OS), the shell follows `agent.python.shell`; the same file read twice gives the same facts.
    #[test]
    fn the_facts_follow_the_settings() {
        use crate::platform::Os;
        let dir = tempfile::tempdir().unwrap();
        let blocked = settings_facts(dir.path(), Os::MacOs, true);
        assert!(blocked.available && !blocked.online && !blocked.shell_allowed);
        std::fs::write(
            dir.path().join("config"),
            "agent.python.shell = allowed\nagent.python.network = true\n",
        )
        .unwrap();
        let on = settings_facts(dir.path(), Os::MacOs, true);
        assert!(on.online && on.shell_allowed);
        // online is never served on Linux, whatever the setting says
        assert!(!settings_facts(dir.path(), Os::Linux, true).online);
        assert!(!settings_facts(dir.path(), Os::MacOs, false).available);
        // allowed drops the deny and keeps the text
        let g = guidance(&on).unwrap();
        assert!(g.shell_denied.is_empty() && g.text().is_some());
    }
}
