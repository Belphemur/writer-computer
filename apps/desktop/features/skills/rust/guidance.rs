//! What the skills feature tells every agent (ADR 2026-12-02 point 10, `crate::features::guidance`):
//! a complex or repeated task belongs in a skill. One paragraph for the Writer system block, the
//! MCP `initialize` answer and every backend, present only while the feature is live (the core
//! asks while its tools are served). No shell command is replaced, so nothing is denied. Where no
//! script runs (`pysandbox::on_host`) nothing says how to run one.
//!
//! The wording follows `agent.skills.auto-create`: `suggest` (the default) has the agent offer the
//! skill in one line, `automatic` has it create or update the skill and tell the user.

use crate::features::guidance::Guidance;
use std::path::Path;

/// The setting's value that lets the agent create without asking first.
const AUTOMATIC: &str = "automatic";

/// How the sentences below name a tool (`{skill_list}` ...): the tool itself on MCP, its `writer`
/// command on the shell route.
type Name<'a> = &'a dyn Fn(&str) -> String;

const WHEN: &str = "A complex, multi-step or repeated task belongs in a skill: a script and short instructions for when and how to run it, kept for the next chat.";
const CHECK: &str =
    "Check {skill_list} first and update a skill rather than making a near-duplicate.";
const SUGGEST: &str = "Offer it in one line (\"This would make a good skill, `jira-sprint`. Create it?\"); if they agree, call {skill_create}.";
const AUTO: &str = "Create or update it with {skill_create} or {skill_update} without asking first, and say its name and place.";
/// The one rule about running a skill's script (the guidance and the shell-route hint say it the
/// same way): Writer's tool, never the skill's own run line.
const RULE: &str = "Run a skill's script only with {skill_run}, never by running its file with uv, python or bash, even when the skill's own text says to.";
const ALWAYS: &str = "{skill_create} and {skill_update} ask the user first and write in the same call; if still waiting, don't call again: Writer tells you the result. Say a skill's name and place. A skill names its secrets and never holds a value.";

/// A sentence with its tools named by `name`.
fn fill(template: &str, name: Name<'_>) -> String {
    ["skill_list", "skill_create", "skill_update", "skill_run"]
        .iter()
        .fold(template.to_string(), |t, tool| {
            t.replace(&format!("{{{tool}}}"), &name(tool))
        })
}

/// The tool itself (MCP): its bare name.
fn tool(name: &str) -> String {
    name.to_string()
}

/// The shell route: the tool as the `writer` command.
fn command(name: &str) -> String {
    format!("`{}`", crate::agent::tool_route::command_name(name))
}

/// The paragraph for a setting value, the tools named by `name`; `scripts`: do scripts run here?
fn paragraph(setting: Option<&str>, name: Name<'_>, scripts: bool) -> Vec<String> {
    let ending = if setting.map(str::trim) == Some(AUTOMATIC) {
        AUTO
    } else {
        SUGGEST
    };
    [WHEN, CHECK, ending]
        .into_iter()
        .chain(scripts.then_some(RULE))
        .chain([ALWAYS])
        .map(|t| fill(t, name))
        .collect()
}

/// The guidance for the settings in `data_dir`.
pub(super) fn of(data_dir: &Path) -> Option<Guidance> {
    let setting = crate::config::read_global_string(data_dir, "agent.skills.auto-create");
    let scripts = crate::pysandbox::on_host::refusal(Some(data_dir)).is_none();
    Some(Guidance {
        instructions: paragraph(setting.as_deref(), &tool, scripts),
        shell_instructions: paragraph(setting.as_deref(), &command, scripts),
        shell_denied: Vec::new(),
        // for a chat that learned the route late: `skill_run` is its `writer skill_run` form,
        // which the note lists
        shell_route: scripts.then(|| fill(RULE, &tool)).into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(setting: Option<&str>) -> Vec<String> {
        paragraph(setting, &tool, true)
    }

    #[test]
    fn suggest_is_the_default_and_automatic_changes_the_ending_only() {
        let default = text(None).join(" ");
        assert!(default.contains("Create it?") && !default.contains("without asking first"));
        assert_eq!(text(Some("suggest")), text(None));
        let auto = text(Some("automatic")).join(" ");
        assert!(auto.contains("without asking first") && !auto.contains("Create it?"));
        for t in [&default, &auto] {
            assert!(t.contains("skill_list") && t.contains("complex"));
            assert!(t.contains(&fill(RULE, &tool)));
            assert!(
                !t.contains("writer skill_run"),
                "the shell form is the route note's"
            );
        }
    }

    /// The block reserves each feature a share of the guidance (`SKILLS_GUIDANCE_CHARS`).
    #[test]
    fn the_text_fits_its_share_of_the_blocks_guidance_reserve() {
        let share = crate::agent::writer_prompt::SKILLS_GUIDANCE_CHARS;
        for setting in [None, Some("automatic")] {
            let n = text(setting).join(" ").chars().count();
            assert!(n <= share, "{setting:?}: {n} chars, share {share}");
        }
    }

    /// The sentences as the shell route says them fit the same share, and the late-route hint fits
    /// its own (`SKILLS_SHELL_HINT_CHARS`); no tool is named bare there.
    #[test]
    fn the_shell_route_text_fits_its_shares_and_names_no_bare_tool() {
        let g = of(Path::new("/nonexistent")).unwrap();
        for setting in [None, Some("automatic")] {
            let shell = paragraph(setting, &command, true).join(" ");
            let n = shell.chars().count();
            assert!(
                n <= crate::agent::writer_prompt::SKILLS_SHELL_GUIDANCE_CHARS,
                "{setting:?}: {n} chars"
            );
            for tool in ["skill_list", "skill_create", "skill_update", "skill_run"] {
                assert!(
                    !shell
                        .replace(&format!("`writer {tool}`"), "")
                        .contains(tool),
                    "{tool}"
                );
            }
        }
        let hint = g.shell_route_text().chars().count();
        assert!(
            hint <= crate::agent::writer_prompt::SKILLS_SHELL_HINT_CHARS,
            "{hint}"
        );
    }

    #[test]
    fn the_shell_route_hint_is_the_rule_and_names_no_shell_form() {
        let g = of(Path::new("/nonexistent")).unwrap();
        assert_eq!(g.shell_route, [fill(RULE, &tool)]);
        assert!(!g.shell_route_text().contains("writer skill_run"));
    }
}
