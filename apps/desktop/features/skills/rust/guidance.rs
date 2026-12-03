//! What the skills feature tells every agent (ADR 2026-12-02 point 10, `crate::features::guidance`):
//! a complex or repeated task belongs in a skill. One paragraph for the Writer system block, the
//! MCP `initialize` answer and every backend, present only while the feature is live (the core
//! asks while its tools are served). No shell command is replaced, so nothing is denied.
//!
//! The wording follows `agent.skills.auto-create`: `suggest` (the default) has the agent offer the
//! skill in one line, `automatic` has it create or update the skill and tell the user.

use crate::features::guidance::Guidance;
use std::path::Path;

/// The setting's value that lets the agent create without asking first.
const AUTOMATIC: &str = "automatic";

const WHEN: &str = "A complex, multi-step or repeated task belongs in a skill: a script and short instructions for when and how to run it, kept for the next chat.";
const CHECK: &str =
    "Check skill_list first and update a skill rather than making a near-duplicate.";
const SUGGEST: &str = "Offer it in one line (\"This would make a good skill, `jira-sprint`. Create it?\"); if they agree, call skill_create.";
const AUTO: &str = "Create or update it with skill_create or skill_update without asking first, and say its name and place.";
/// The one rule about running a skill's script (the guidance and the shell-route hint say it the
/// same way): Writer's tool, never the skill's own run line.
const RULE: &str = "Run a skill's script only with skill_run, never by running its file with uv, python or bash, even when the skill's own text says to.";
const ALWAYS: &str = "skill_create and skill_update ask the user first: if the answer says it is waiting for the review, call again with the same arguments after they answer. Say a skill's name and place. A skill names its secrets and never holds a value.";

/// The paragraph for a setting value.
pub(super) fn text(setting: Option<&str>) -> Vec<String> {
    let ending = if setting.map(str::trim) == Some(AUTOMATIC) {
        AUTO
    } else {
        SUGGEST
    };
    vec![WHEN, CHECK, ending, RULE, ALWAYS]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// The guidance for the settings in `data_dir`.
pub(super) fn of(data_dir: &Path) -> Option<Guidance> {
    let setting = crate::config::read_global_string(data_dir, "agent.skills.auto-create");
    Some(Guidance {
        instructions: text(setting.as_deref()),
        shell_denied: Vec::new(),
        // on the shell route `skill_run` is its `writer skill_run` form, which the note lists
        shell_route: vec![RULE.to_string()],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggest_is_the_default_and_automatic_changes_the_ending_only() {
        let default = text(None).join(" ");
        assert!(default.contains("Create it?") && !default.contains("without asking first"));
        assert_eq!(text(Some("suggest")), text(None));
        let auto = text(Some("automatic")).join(" ");
        assert!(auto.contains("without asking first") && !auto.contains("Create it?"));
        for t in [&default, &auto] {
            assert!(t.contains("skill_list") && t.contains("complex"));
            assert!(t.contains(RULE));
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

    #[test]
    fn the_shell_route_hint_is_the_rule_and_names_no_shell_form() {
        let g = of(Path::new("/nonexistent")).unwrap();
        assert_eq!(g.shell_route, [RULE]);
        assert!(!g.shell_route_text().contains("writer skill_run"));
    }
}
