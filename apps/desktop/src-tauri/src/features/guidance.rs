//! Agent guidance: what a feature tells every agent about its own tool (ADR 2026-12-01 "Give
//! agents Writer's own instructions and deny the shell commands a Writer tool replaces").
//!
//! A feature whose tool replaces something an agent would do in its shell (the Python sandbox
//! instead of `python3`) answers [`crate::features::Feature::agent_guidance`] with a short
//! instruction and the shell commands the tool replaces. The answers are pure data, like a
//! feature's CLI commands and skills, so the `writer` process that serves the MCP tools reads
//! them exactly as the app does; [`collect`] joins them once. Three consumers, no feature named in
//! any of them: the Writer system block (`agent::writer_prompt`, through the agent's
//! `GuidancePort`), the MCP `initialize` `instructions` (`cli::mcp`), and each backend's shell
//! deny (`agent::mcp_wiring::McpWiring::shell_denied`, wrapped in its own rule format).

use super::{cli_enabled, Feature};
use std::path::{Path, PathBuf};

/// How a program is found on this machine: the app's is `plugin_env::which` (the login shell's
/// PATH, cached), the `writer mcp` process's is a lookup over its own PATH, so answering
/// `initialize` never starts the user's login shell.
pub type Finder<'a> = dyn Fn(&str) -> Option<PathBuf> + 'a;

/// One feature's guidance, or the join of every feature's.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Guidance {
    /// Short sentences telling the agent to use a Writer tool.
    pub instructions: Vec<String>,
    /// The same instructions as they read when the shell is the route (`writer <tool>` where the
    /// instruction says `<tool>`): a feature writes each sentence once and says it both ways, so no
    /// text tells an agent to call a tool that is not offered. [`Guidance::text_for`] picks.
    pub shell_instructions: Vec<String>,
    /// Shell commands the tools replace, as the program and any leading subcommand words
    /// (`python`, `uv run`). Empty when the person lets the shell keep them.
    pub shell_denied: Vec<String>,
    /// What the agent must know when Writer's tools reach it through the shell instead of MCP
    /// (`agent::tool_route::note`): one short sentence a feature adds about its own tool. Joined
    /// and gated like the instructions, so it is there only while the feature's tools are.
    pub shell_route: Vec<String>,
}

impl Guidance {
    pub fn is_empty(&self) -> bool {
        self.instructions.is_empty()
            && self.shell_instructions.is_empty()
            && self.shell_denied.is_empty()
            && self.shell_route.is_empty()
    }

    /// What an agent whose chat-bound tools are out of reach (`cli::mcp::cut_off`) is told: nothing,
    /// as all of this is about them.
    pub fn for_agent(self, cut_off: bool) -> Self {
        if cut_off {
            Self::default()
        } else {
            self
        }
    }

    /// The shell-route sentences as one text, empty without any.
    pub fn shell_route_text(&self) -> String {
        self.shell_route.join(" ")
    }

    /// The instructions as one text, `None` without any.
    pub fn text(&self) -> Option<String> {
        (!self.instructions.is_empty()).then(|| self.instructions.join(" "))
    }

    /// The instructions for a route of Writer's tools: the tools' own on MCP, the `writer`
    /// command's on the shell route. `None` without any.
    pub fn text_for(&self, route: crate::agent::tool_route::Route) -> Option<String> {
        let lines = if route.is_shell() {
            &self.shell_instructions
        } else {
            &self.instructions
        };
        (!lines.is_empty()).then(|| lines.join(" "))
    }

    /// The shell rules as backend-neutral glob patterns: the command alone and the command with
    /// any arguments (`python`, `python *`). Each backend wraps them in its own rule syntax.
    pub fn shell_patterns(&self) -> Vec<String> {
        self.shell_denied
            .iter()
            .flat_map(|c| [c.clone(), format!("{c} *")])
            .collect()
    }
}

/// The guidance of every feature that is switched on, in feature order, joined: instructions in
/// order, denied commands without repeats. The switch is the one the CLI gate uses
/// ([`cli_enabled`]), so a feature's guidance is served exactly while its tools are.
pub fn collect(features: &[&'static dyn Feature], data_dir: &Path, find: &Finder<'_>) -> Guidance {
    let mut all = Guidance::default();
    for feature in features {
        let on = feature
            .manifest()
            .is_ok_and(|m| cli_enabled(data_dir, &m.id));
        let Some(g) = on.then(|| feature.agent_guidance(data_dir, find)).flatten() else {
            continue;
        };
        all.instructions.extend(g.instructions);
        all.shell_instructions.extend(g.shell_instructions);
        all.shell_route.extend(g.shell_route);
        for c in g.shell_denied {
            if !all.shell_denied.contains(&c) {
                all.shell_denied.push(c);
            }
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A feature with guidance; its manifest id decides which switch gates it (`python` is a real
    /// one, so its switch is read from the settings; an id nobody registered counts as on).
    struct Voice {
        manifest: &'static str,
        says: Guidance,
    }

    impl Feature for Voice {
        fn manifest_source(&self) -> &'static str {
            self.manifest
        }
        fn agent_guidance(&self, _: &Path, _: &Finder<'_>) -> Option<Guidance> {
            Some(self.says.clone())
        }
    }

    fn none(_: &str) -> Option<PathBuf> {
        None
    }

    fn leak(v: Voice) -> &'static Voice {
        Box::leak(Box::new(v))
    }

    macro_rules! manifest {
        ($id:literal) => {
            concat!(
                r#"{"id":""#,
                $id,
                r#"","name":"x","version":"1.0.0","description":"x","enabledByDefault":true,"#,
                r#""memory":{"level":"low","note":"x"},"activation":["onStartup"]}"#
            )
        };
    }

    fn g(text: &str, denied: &[&str]) -> Guidance {
        Guidance {
            instructions: vec![text.into()],
            shell_denied: denied.iter().map(|s| s.to_string()).collect(),
            ..Guidance::default()
        }
    }

    #[test]
    fn the_text_joins_the_instructions_and_is_none_without_any() {
        assert_eq!(Guidance::default().text(), None);
        let mut a = g("One.", &[]);
        a.instructions.push("Two.".into());
        assert_eq!(a.text().as_deref(), Some("One. Two."));
        assert!(Guidance::default().is_empty() && !a.is_empty());
    }

    #[test]
    fn a_command_is_denied_alone_and_with_arguments() {
        assert_eq!(
            g("x", &["python", "uv run"]).shell_patterns(),
            ["python", "python *", "uv run", "uv run *"]
        );
    }

    #[test]
    fn the_contributions_are_joined_once_in_feature_order_without_repeated_commands() {
        let dir = tempfile::tempdir().unwrap();
        let a: &'static Voice = leak(Voice {
            manifest: manifest!("guide-a"),
            says: g("First.", &["python", "pip"]),
        });
        let b: &'static Voice = leak(Voice {
            manifest: manifest!("guide-b"),
            says: g("Second.", &["pip", "curl"]),
        });
        let all = collect(&[a, b], dir.path(), &none);
        assert_eq!(all.instructions, ["First.", "Second."]);
        assert_eq!(all.shell_denied, ["python", "pip", "curl"]);
        assert_eq!(all.text().as_deref(), Some("First. Second."));
    }

    #[test]
    fn a_feature_that_is_off_says_nothing_and_a_feature_without_guidance_adds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let on: &'static Voice = leak(Voice {
            manifest: manifest!("guide-a"),
            says: g("On.", &["x"]),
        });
        // `python` is a real feature: its switch is read from the global settings
        let off: &'static Voice = leak(Voice {
            manifest: manifest!("python"),
            says: g("Off.", &["y"]),
        });
        std::fs::write(
            dir.path().join("config"),
            "features.python.enabled = false\n",
        )
        .unwrap();
        let all = collect(&[on, off], dir.path(), &none);
        assert_eq!(all.instructions, ["On."]);
        assert_eq!(all.shell_denied, ["x"]);
        // no feature on at all: empty, so no line, no deny, no `instructions`
        assert!(collect(&[off], dir.path(), &none).is_empty());
        assert!(collect(&[], dir.path(), &none).is_empty());
    }

    #[test]
    fn a_nested_feature_says_nothing_while_its_parent_is_off() {
        let dir = tempfile::tempdir().unwrap();
        // `python` is nested under `agent` (its manifest says so, the registry is read by id)
        let python: &'static Voice = leak(Voice {
            manifest: manifest!("python"),
            says: g("Use run_python.", &["python"]),
        });
        let said = |config: &str| {
            std::fs::write(dir.path().join("config"), config).unwrap();
            collect(&[python], dir.path(), &none).instructions
        };
        assert_eq!(said(""), ["Use run_python."]);
        assert!(said("features.agent.enabled = false\n").is_empty());
    }
}
