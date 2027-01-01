//! The "Always allow" choice of a permission card, turned into what the backend persists. The
//! suggestions of a request keep one shape for every backend (`addRules` / `setMode`, the shape the
//! web reads): a backend's mapper builds them from its own protocol (spec
//! `SPECs/opencode-backend-spec.md` section 1, "Always allow"), the card's choice selects among
//! them, and this one function rebuilds what to persist, from the request's own suggestions, never
//! from UI input. Tauri-free, pure.

use super::events::PermissionPersist;
use serde_json::{json, Value};

/// What the backend is told to persist for an "Always allow" choice, rebuilt from the suggestions
/// of the request (the backend's, or Writer's proposal, `bash_rules`), never from UI input: `rules`, the
/// rules the user kept ticked (each by its `ruleContent`, or as [`rule_text`] shows it, which is how
/// a rule for a whole tool is named), only selects among the rules those suggestions already
/// carry (`None` keeps all). `project` writes `<cwd>/.claude/settings.local.json` (verified).
pub fn updated_permissions(
    suggestions: &[Value],
    persist: Option<PermissionPersist>,
    rules: Option<&[String]>,
) -> Vec<Value> {
    let Some(persist) = persist else {
        return Vec::new();
    };
    suggestions
        .iter()
        .filter_map(|s| {
            let kind = s.get("type").and_then(Value::as_str)?;
            match (persist, kind) {
                (PermissionPersist::Project, "addRules") => {
                    chosen_rules(s, rules).and_then(|s| with_destination(&s, "localSettings"))
                }
                (PermissionPersist::Session, "addRules") => {
                    chosen_rules(s, rules).and_then(|s| with_destination(&s, "session"))
                }
                (PermissionPersist::AcceptEdits, "setMode")
                    if s.get("mode").and_then(Value::as_str) == Some("acceptEdits") =>
                {
                    with_destination(s, "session")
                }
                _ => None,
            }
        })
        .collect()
}

/// A rule a lasting answer saves: its patterns, and how it reads, which is what `updated_permissions`
/// keeps by.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct RuleChoice {
    pub rules: Vec<String>,
    pub shown: Vec<String>,
}

/// The lasting answers a request offers: what `permissionChoices` says in
/// `features/agent/web/lib/tool-kinds.ts`, for a place with one button for each. Both are held to
/// `shared/permission-choices.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
pub struct Offered {
    pub chat: Option<RuleChoice>,
    pub project: Option<RuleChoice>,
}

/// A rule as a card shows it: `Edit(docs/**)`, or the tool alone for a rule of the whole tool.
fn rule_text(r: &Value) -> Option<String> {
    let text = |key: &str| r.get(key).and_then(Value::as_str);
    let tool = text("toolName")?;
    Some(match text("ruleContent").filter(|c| !c.is_empty()) {
        Some(content) => format!("{tool}({content})"),
        None => tool.to_string(),
    })
}

/// The rule of a suggestion.
fn rule_choice(s: &Value) -> RuleChoice {
    let rules = s
        .get("rules")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    RuleChoice {
        rules: rules
            .iter()
            .filter_map(|r| Some(r.get("ruleContent")?.as_str()?.to_string()))
            .collect(),
        shown: rules.iter().filter_map(rule_text).collect(),
    }
}

/// The lasting answers of a request. A shell rule the store cannot keep (`shell_rule_max_chars`) is
/// not offered for the project.
pub fn offered(suggestions: &[Value], is_shell: &dyn Fn(&str) -> bool) -> Offered {
    let text = |s: &Value, key: &str| s.get(key).and_then(Value::as_str).map(str::to_string);
    let rules = |exact: bool| {
        suggestions.iter().find(|s| {
            text(s, "type").as_deref() == Some("addRules")
                && text(s, "behavior").as_deref() != Some("deny")
                && (text(s, "proposal").as_deref() == Some("exact")) == exact
        })
    };
    let max = crate::secret_consumers::rules().shell_rule_max_chars;
    let saved = |s: &Value| {
        let choice = rule_choice(s);
        let shell = s
            .get("rules")
            .and_then(|r| r.get(0))
            .and_then(|r| text(r, "toolName"))
            .is_none_or(|t| is_shell(&t));
        (!shell || choice.rules.iter().all(|r| r.chars().count() <= max)).then_some(choice)
    };
    let (primary, exact) = (rules(false), rules(true));
    Offered {
        chat: primary.map(rule_choice),
        project: primary.and_then(saved).or_else(|| exact.and_then(saved)),
    }
}

/// One allow rule of a permission ruleset, as a backend that keeps rules by action and resource
/// reads it (`{action, resource, effect}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllowRule {
    pub action: String,
    pub resource: String,
}

/// One rule of a ruleset in the shape a backend that keeps rules by action and resource reads:
/// `{action, resource, effect}`. The one place that writes the shape.
pub fn rule_json(action: &str, resource: &str, effect: &str) -> Value {
    json!({"action": action, "resource": resource, "effect": effect})
}

impl AllowRule {
    pub fn to_json(&self) -> Value {
        rule_json(&self.action, &self.resource, "allow")
    }
}

/// The rules of [`updated_permissions`]' `addRules` entries as `(action, resource)` pairs: a
/// suggestion's `toolName` is the backend's action and its `ruleContent` the pattern. The one
/// reading of a chosen suggestion for a backend that keeps rules itself (OpenCode); a `setMode`
/// entry carries no rule. Pure, from the request's own suggestions, never from UI input.
pub fn allow_rules(updated: &[Value]) -> Vec<AllowRule> {
    allowed(updated)
        .filter_map(|r| {
            Some(AllowRule {
                action: r.get("toolName")?.as_str()?.to_string(),
                resource: r.get("ruleContent")?.as_str()?.to_string(),
            })
        })
        .collect()
}

/// The rules the `addRules` entries of `updated` allow.
fn allowed(updated: &[Value]) -> impl Iterator<Item = &Value> {
    updated
        .iter()
        .filter(|u| {
            u.get("type").and_then(Value::as_str) == Some("addRules")
                && u.get("behavior").and_then(Value::as_str) == Some("allow")
        })
        .flat_map(|u| {
            u.get("rules")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        })
}

/// The rules of [`updated_permissions`]' entries as the card shows them, a rule of a whole tool
/// included: what Writer keeps of an "Always allow" where it keeps one itself
/// (`ApprovalsPort::tool_rules`). None of the shell's, which has its own list and matcher.
pub fn tool_rules(updated: &[Value], is_shell: &dyn Fn(&str) -> bool) -> Vec<String> {
    allowed(updated)
        .filter(|r| !r["toolName"].as_str().is_some_and(is_shell))
        .filter_map(rule_text)
        .collect()
}

/// Do the `kept` rules cover a request with these suggestions? A suggestion is what the backend says
/// would allow the request, so the request is covered when every rule of one of them is. `linked`:
/// the file it is about is reached through a link, so it may be outside the folder of a rule.
pub fn covered_by_tools(suggestions: &[Value], kept: &[String], linked: bool) -> bool {
    updated_permissions(suggestions, Some(PermissionPersist::Project), None)
        .iter()
        .any(|s| {
            let wanted: Option<Vec<String>> =
                allowed(std::slice::from_ref(s)).map(rule_text).collect();
            wanted.is_some_and(|wanted| {
                let covered = |w: &String| kept.iter().any(|k| covers(k, w, linked));
                !wanted.is_empty() && wanted.iter().all(covered)
            })
        })
}

/// Does the rule `kept` allow all that `wanted` would, by their words alone: the whole tool, the same
/// rule, or the tool's folder (`Read(//a/**)`) with `wanted` below it? Anything else does not, also
/// where a backend would say it does: then the user is asked.
fn covers(kept: &str, wanted: &str, linked: bool) -> bool {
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
    let below = |folder: &str| {
        (folder.is_empty() || folder.ends_with('/'))
            && wanted.strip_prefix(folder).is_some_and(|rest| {
                !rest.starts_with(['/', '~']) && !rest.split('/').any(|part| part == "..")
            })
    };
    let folder = kept.strip_suffix("**").or_else(|| kept.strip_suffix('*'));
    !linked && (kept == wanted || folder.is_some_and(below))
}

/// The suggestion narrowed to the ticked rules (`None` when none of them is in it), without
/// Writer's own `proposal` marker, which the CLI does not know.
fn chosen_rules(s: &Value, rules: Option<&[String]>) -> Option<Value> {
    let mut v = s.clone();
    let obj = v.as_object_mut()?;
    obj.remove("proposal");
    if let Some(keep) = rules {
        let kept: Vec<Value> = obj
            .get("rules")
            .and_then(Value::as_array)?
            .iter()
            .filter(|r| {
                let content = r.get("ruleContent").and_then(Value::as_str);
                let shown = rule_text(r);
                keep.iter()
                    .any(|k| content == Some(k) || shown.as_ref() == Some(k))
            })
            .cloned()
            .collect();
        if kept.is_empty() {
            return None;
        }
        obj.insert("rules".into(), Value::Array(kept));
    }
    Some(v)
}

fn with_destination(s: &Value, dest: &str) -> Option<Value> {
    let mut v = s.clone();
    v.as_object_mut()?.insert("destination".into(), json!(dest));
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suggestions() -> Vec<Value> {
        vec![
            json!({"type": "addRules", "behavior": "allow", "destination": "localSettings",
                "rules": [{"toolName": "shell", "ruleContent": "echo *"},
                          {"toolName": "shell", "ruleContent": "ls *"}]}),
            json!({"type": "setMode", "mode": "acceptEdits", "destination": "session"}),
        ]
    }

    #[test]
    fn the_lasting_answers_are_those_of_the_panes_card() {
        #[derive(serde::Deserialize)]
        struct Vector {
            name: String,
            suggestions: Vec<Value>,
            offered: Offered,
        }
        let vectors: Vec<Vector> =
            serde_json::from_str(include_str!("../../../shared/permission-choices.json")).unwrap();
        assert!(vectors.len() > 6);
        for v in vectors {
            assert_eq!(
                offered(&v.suggestions, &|t| t == "Bash"),
                v.offered,
                "{}",
                v.name
            );
            // and what is saved is what was shown, not another suggestion of the request
            for (choice, persist) in [
                (v.offered.chat, PermissionPersist::Session),
                (v.offered.project, PermissionPersist::Project),
            ] {
                let Some(choice) = choice else { continue };
                let saved = updated_permissions(&v.suggestions, Some(persist), Some(&choice.shown));
                let shown: Vec<String> = saved.iter().flat_map(|s| rule_choice(s).shown).collect();
                assert_eq!(shown, choice.shown, "{}", v.name);
            }
        }
        let long = "x".repeat(crate::secret_consumers::rules().shell_rule_max_chars + 1);
        let rule = |proposal: &str, content: &str| {
            json!({"type": "addRules", "behavior": "allow", "proposal": proposal,
                "rules": [{"toolName": "Bash", "ruleContent": content}]})
        };
        let only_chat = offered(&[rule("prefix", &long)], &|t| t == "Bash");
        assert!(only_chat.chat.is_some() && only_chat.project.is_none());
        let exact = offered(&[rule("prefix", &long), rule("exact", "ls")], &|t| {
            t == "Bash"
        });
        assert_eq!(exact.project.unwrap().rules, ["ls"]);
        assert!(offered(&[rule("prefix", &long)], &|_| false)
            .project
            .is_some());
    }

    /// The rules a backend that keeps them itself reads are those of the chosen suggestion, as
    /// `{action, resource, effect}`, narrowed to the ticked ones, and nothing else.
    #[test]
    fn a_chosen_suggestion_becomes_allow_rules_by_action_and_resource() {
        let s = suggestions();
        let all = allow_rules(&updated_permissions(
            &s,
            Some(PermissionPersist::Session),
            None,
        ));
        assert_eq!(
            all.iter().map(AllowRule::to_json).collect::<Vec<_>>(),
            [
                json!({"action": "shell", "resource": "echo *", "effect": "allow"}),
                json!({"action": "shell", "resource": "ls *", "effect": "allow"}),
            ]
        );
        let ticked = ["ls *".to_string(), "rm -rf *".to_string()];
        let one = allow_rules(&updated_permissions(
            &s,
            Some(PermissionPersist::Session),
            Some(&ticked),
        ));
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].resource, "ls *");
        // a mode switch carries no rule, no choice carries none either
        assert!(allow_rules(&updated_permissions(
            &s,
            Some(PermissionPersist::AcceptEdits),
            None
        ))
        .is_empty());
        assert!(allow_rules(&updated_permissions(&s, None, None)).is_empty());
        // a deny is never read as an allow
        let deny = [json!({"type": "addRules", "behavior": "deny",
            "rules": [{"toolName": "shell", "ruleContent": "*"}]})];
        assert!(allow_rules(&deny).is_empty());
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
            ("edit(*)", "edit(*)", true),
            ("Skill(tidy)", "Skill(tidy:*)", false),
            ("Skill(tidy:*)", "Skill(tidy:all)", false),
        ] {
            assert_eq!(covers(kept, wanted, false), covered, "{kept} {wanted}");
        }
        // behind a link only the whole tool is sure
        assert!(!covers("Read(docs/**)", "Read(docs/**)", true));
        assert!(covers("Read", "Read(docs/**)", true) && covers("edit(*)", "edit(*)", true));
    }

    #[test]
    fn every_rule_of_one_suggestion_covers_a_request() {
        let add = |behavior: &str, tools: &[&str]| {
            let rules: Vec<Value> = tools.iter().map(|t| json!({"toolName": t})).collect();
            json!({"type": "addRules", "behavior": behavior, "rules": rules})
        };
        let kept = ["WebSearch".to_string()];
        let covered = |s: &[Value]| covered_by_tools(s, &kept, false);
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
