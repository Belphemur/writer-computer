//! Does a rule Writer keeps answer a tool's request, with no card? Writer keeps the lasting answers of
//! every tool on a server (`ApprovalsPort::tool_rules`, ADR 2027-01-01 "Keep a server's lasting tool
//! approvals in Writer's store"); the shell's rules are the shell gate's (`ShellGate::answer_ask`). The
//! one decision, for a request that reached the chat (`runner.rs`), for the hook Claude asks before its
//! permission mode decides (`stdio_transport.rs`), and for what a card offers to keep (`cards.rs`).
//! Tauri-free.

use super::events::{AgentPermissionMode, PermissionPersist};
use super::permission_update::{self, allowed, rule_text, updated_permissions, Offered};
use super::ports::ApprovalsPort;
use super::tool_table::ToolTable;
use super::vault_config::touches_vault_config;
use serde_json::Value;
use std::path::Path;

/// A call the user would be asked about: the tool, its input, and what the backend says would allow it.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub tool: &'a str,
    pub input: &'a Value,
    pub suggestions: &'a [Value],
}

/// The rules kept for a chat's project, and what is needed to read a request of it.
pub struct KeptRules<'a> {
    rules: Vec<String>,
    tools: &'a ToolTable,
    root: &'a Path,
    cwd: &'a Path,
    mode: AgentPermissionMode,
}

impl<'a> KeptRules<'a> {
    /// `None` where the backend keeps them: the desktop. Reads the store: not under a chat's lock.
    pub fn of(
        approvals: &dyn ApprovalsPort,
        tools: &'a ToolTable,
        root: &'a Path,
        cwd: &'a Path,
        mode: AgentPermissionMode,
    ) -> Option<Self> {
        approvals.tool_rules(cwd).map(|rules| Self {
            rules,
            tools,
            root,
            cwd,
            mode,
        })
    }

    /// Is `ask` answered yes? In Plan nothing is: the user said then that nothing is to be changed, and
    /// a rule was given for a chat that acts. Every other mode hears it.
    pub fn answers(&self, ask: &Request<'_>) -> bool {
        self.mode != AgentPermissionMode::Plan && self.covered_by(&self.rules, ask)
    }

    /// The lasting answers of the card of `ask`. "Always" only where the rule can be kept and would
    /// answer this same request the next time.
    pub fn offered(&self, ask: &Request<'_>) -> Offered {
        let mut offered = permission_update::offered(ask.suggestions, &|t| self.tools.is_shell(t));
        if !self.tools.is_shell(ask.tool) {
            let max = crate::secret_consumers::rules().shell_rule_max_chars;
            offered.project = offered.project.filter(|choice| {
                choice.shown.iter().all(|r| r.chars().count() <= max)
                    && self.covered_by(&choice.shown, ask)
            });
        }
        offered
    }

    /// Two things come before a rule: a call that names the vault's configuration stays a request, for
    /// the gateway to refuse, and a file reached through a link is not the one a folder's rule is about.
    fn covered_by(&self, rules: &[String], ask: &Request<'_>) -> bool {
        !rules.is_empty()
            && !self.tools.is_shell(ask.tool)
            && covered(ask.suggestions, rules, self.linked(ask), &|tool| {
                self.tools.file_actions().iter().any(|a| a == tool)
            })
            && !touches_vault_config(ask.input, Some((self.root, self.cwd)))
    }

    /// Does the request name a file behind a link? Whichever text of the input is the path: one that is
    /// none leads through no link, and one longer than a path can be is none.
    fn linked(&self, ask: &Request<'_>) -> bool {
        fn any(v: &Value, is: &dyn Fn(&str) -> bool) -> bool {
            match v {
                Value::String(s) => s.len() <= 4096 && is(s),
                Value::Array(items) => items.iter().any(|i| any(i, is)),
                Value::Object(map) => map.values().any(|i| any(i, is)),
                _ => false,
            }
        }
        self.tools.opens_files(ask.tool)
            && any(ask.input, &|p| {
                crate::fs_entry::symlink_in_path(Path::new(""), &self.cwd.join(p)).is_some()
            })
    }
}

/// Do the `kept` rules cover a request with these suggestions? A suggestion is what the backend says
/// would allow the request, so the request is covered when every rule of one of them is. `linked`:
/// the file it is about is reached through a link, so it may be outside the folder of a rule.
/// `all_below`: is one `*` of this tool's rules every folder below?
fn covered(
    suggestions: &[Value],
    kept: &[String],
    linked: bool,
    all_below: &dyn Fn(&str) -> bool,
) -> bool {
    updated_permissions(suggestions, Some(PermissionPersist::Project), None)
        .iter()
        .any(|s| {
            let wanted: Option<Vec<String>> =
                allowed(std::slice::from_ref(s)).map(rule_text).collect();
            wanted.is_some_and(|wanted| {
                let by_one = |w: &String| kept.iter().any(|k| covers(k, w, linked, all_below));
                !wanted.is_empty() && wanted.iter().all(by_one)
            })
        })
}

/// Does the rule `kept` allow all that `wanted` would, by their words alone: the whole tool, the same
/// rule, or the tool's folder (`Read(//a/**)`) with `wanted` below it? One `*` is what is in the folder
/// itself, and all below it for the actions a backend asks about folders with (`all_below`, OpenCode's
/// `external_directory(/a/*)`). Anything else does not, also where a backend would say it does: then
/// the user is asked.
fn covers(kept: &str, wanted: &str, linked: bool, all_below: &dyn Fn(&str) -> bool) -> bool {
    fn parts(rule: &str) -> (&str, Option<&str>) {
        match rule.split_once('(') {
            Some((tool, of)) => (tool, Some(of.strip_suffix(')').unwrap_or(of))),
            None => (rule, None),
        }
    }
    let ((tool, kept), (asked, wanted)) = (parts(kept), parts(wanted));
    if tool != asked {
        return false;
    }
    let (kept, wanted) = match (kept, wanted) {
        (None, _) | (Some("*"), Some("*")) => return true,
        (Some(kept), Some(wanted)) => (kept, wanted),
        (Some(_), None) => return false,
    };
    // what is below a folder starts from it, not from the root or a home folder
    let below = |folder: &str, deep: bool| {
        (folder.is_empty() || folder.ends_with('/'))
            && wanted.strip_prefix(folder).is_some_and(|rest| {
                !rest.starts_with(['/', '~'])
                    && !rest.split('/').any(|part| part == "..")
                    && (deep || !(rest.contains('/') || rest.ends_with("**")))
            })
    };
    let in_folder = match (kept.strip_suffix("**"), kept.strip_suffix('*')) {
        (Some(folder), _) => below(folder, true),
        (None, Some(folder)) => below(folder, all_below(tool)),
        (None, None) => false,
    };
    !linked && (kept == wanted || in_folder)
}

#[cfg(test)]
mod tests {
    use super::super::permission_update::tool_rules;
    use super::*;
    use serde_json::json;

    /// OpenCode's action for a folder outside the vault, as its tool table names it.
    fn all_below(tool: &str) -> bool {
        tool == "external_directory"
    }

    /// What a kept rule answers is what its card said, by its words: never more.
    #[test]
    fn a_kept_rule_covers_what_its_card_said_and_no_more() {
        for (kept, wanted, covered) in [
            ("WebFetch(domain:a.test)", "WebFetch(domain:a.test)", true),
            ("WebFetch(domain:a.test)", "WebFetch(domain:b.test)", false),
            (
                "WebFetch(domain:a.test)",
                "WebFetch(domain:a.test.evil)",
                false,
            ),
            ("WebFetch(domain:a.test)", "WebFetch", false),
            ("WebFetch", "WebFetch(domain:b.test)", true),
            ("WebFetch", "WebFetchAll", false),
            ("mcp__notes__find", "mcp__notes__find", true),
            ("mcp__notes__find", "mcp__notes__find_all", false),
            ("mcp__notes", "mcp__notes__find", false),
            ("Read(docs/**)", "Read(docs/**)", true),
            ("Read(docs/**)", "Read(docs/sub/**)", true),
            ("Read(docs/sub/**)", "Read(docs/**)", false),
            ("Read(docs/**)", "Read(docs2/**)", false),
            ("Read(docs/**)", "Edit(docs/**)", false),
            ("Read(docs/**)", "Read(docs/../private/**)", false),
            ("Read(/**)", "Read(//etc/**)", false),
            ("Read(**)", "Read(//etc/**)", false),
            ("Read(**)", "Read(~/.ssh/**)", false),
            ("Read(//a/**)", "Read(//a/b/**)", true),
            (
                "external_directory(/a/*)",
                "external_directory(/a/b/*)",
                true,
            ),
            (
                "external_directory(/a*)",
                "external_directory(/ab/*)",
                false,
            ),
            // one star is one level in Claude's rules, and every folder is written so in OpenCode's
            ("Edit(docs/*)", "Edit(docs/*)", true),
            ("Edit(docs/*)", "Edit(docs/a.md)", true),
            ("Edit(docs/*)", "Edit(docs/**)", false),
            ("Edit(docs/*)", "Edit(docs/sub/**)", false),
            ("Edit(docs/*)", "Edit(docs/sub/a.md)", false),
            ("Edit(docs/*)", "Edit(docs/sub/*)", false),
            ("edit(*)", "edit(*)", true),
            ("Skill(tidy)", "Skill(tidy:*)", false),
            ("Skill(tidy:*)", "Skill(tidy:all)", false),
        ] {
            let got = covers(kept, wanted, false, &all_below);
            assert_eq!(got, covered, "{kept} {wanted}");
        }
        // behind a link only the whole tool is sure
        let linked = |kept, wanted| covers(kept, wanted, true, &all_below);
        assert!(!linked("Read(docs/**)", "Read(docs/**)"));
        assert!(linked("Read", "Read(docs/**)") && linked("edit(*)", "edit(*)"));
    }

    #[test]
    fn every_rule_of_one_suggestion_covers_a_request() {
        let add = |behavior: &str, tools: &[&str]| {
            let rules: Vec<Value> = tools.iter().map(|t| json!({"toolName": t})).collect();
            json!({"type": "addRules", "behavior": behavior, "rules": rules})
        };
        let kept = ["WebSearch".to_string()];
        let covered = |s: &[Value]| covered(s, &kept, false, &all_below);
        assert!(covered(&[add("allow", &["WebSearch"])]));
        // two suggestions are two ways to allow it, two rules of one are both needed
        assert!(covered(&[
            add("allow", &["WebFetch"]),
            add("allow", &["WebSearch"])
        ]));
        assert!(!covered(&[add("allow", &["WebSearch", "WebFetch"])]));
        assert!(!covered(&[add("deny", &["WebSearch"])]));
        assert!(!covered(&[
            json!({"type": "setMode", "mode": "acceptEdits"})
        ]));
        assert!(!covered(&[add("allow", &[])]));
        assert!(!covered(&[]));
        // what is kept is what is shown, a whole tool included, and nothing of the shell
        let chosen = [add("allow", &["WebSearch", "Bash"]), add("deny", &["Read"])];
        assert_eq!(tool_rules(&chosen, &|t| t == "Bash"), ["WebSearch"]);
    }
}
