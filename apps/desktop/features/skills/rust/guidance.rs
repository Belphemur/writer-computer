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

const WHEN: &str = "When a task is complex, has several steps, or the user has asked for it before, it belongs in a skill: a script for the work and short instructions for when and how to run it. A skill also keeps what was learned (the commands, the edge cases, the user's choices), so the next chat starts from it.";
const CHECK: &str = "Before you end such a task, check skill_list and prefer updating a skill to making a near-duplicate.";
const SUGGEST: &str = "Then offer the skill in one line (\"This would make a good skill, `jira-sprint`. Create it?\") and, if the user agrees, call skill_create.";
const AUTO: &str = "Then create or update the skill with skill_create or skill_update without asking first, and tell the user its name and where it lives.";
const ALWAYS: &str = "Run a skill's script with skill_run, never from the shell. skill_create and skill_update first ask the user: when the answer says it is waiting for the review, call again with the same arguments after they answer. Always tell the user a skill's name and where it lives. A skill that needs a secret names it and never holds its value: the user types values in Writer.";

/// The paragraph for a setting value.
pub(super) fn text(setting: Option<&str>) -> Vec<String> {
    let ending = if setting.map(str::trim) == Some(AUTOMATIC) {
        AUTO
    } else {
        SUGGEST
    };
    vec![WHEN, CHECK, ending, ALWAYS]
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
        }
    }
}
