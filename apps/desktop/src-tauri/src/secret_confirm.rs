//! The native confirmation behind every change that gives something access to a secret (ADR
//! 2026-12-02, second addendum). Plugins run in the same webview as Writer's own UI and can `invoke`
//! any command, so the commands that grant a consumer, replace a value from a card or remember an
//! "Always allow" cannot trust their caller: each asks the person through a native dialog first
//! (`tauri-plugin-dialog`), which a plugin can neither see through nor press. A declined dialog
//! changes nothing. "Allow for this chat" (the exact secrets, any code, until the chat ends) asks
//! like "Always allow" does ([`approve_for_chat`]). "Allow once" stays in the card (a one-shot
//! ticket for exactly the call shown reveals nothing by itself), and the spec's residual-risk
//! section says a trusted plugin can still press it.
//!
//! Tauri-free: the dialog is the [`Confirm`] seam, a fake in the tests; the Tauri half is
//! `commands::confirm`. The messages name the secret and the consumer, never a value.

use crate::plugin_secrets::PluginSecrets;
use crate::secret_consumers::Consumer;

/// Asks the person; `true` only when they pressed the confirming button.
pub trait Confirm: Send + Sync {
    fn confirm(&self, title: &str, message: &str) -> bool;
}

/// What a declined dialog answers: nothing was written.
pub const DECLINED: &str = "EPERM: not confirmed in the dialog; nothing was changed";

const TITLE: &str = "Writer secrets";

fn ask(confirm: &dyn Confirm, message: String) -> Result<(), String> {
    if confirm.confirm(TITLE, &message) {
        Ok(())
    } else {
        Err(DECLINED.into())
    }
}

/// Settings > Secrets toggle. Turning a consumer ON asks; turning it off never does.
pub fn set_access(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    consumer: &Consumer,
    on: bool,
) -> Result<(), String> {
    if on {
        // the toggle grants every project of a consumer that is scoped by project, and says so
        // (and an all-projects grant that is already on has nothing left to ask)
        let entry = store.list_entries()?.into_iter().find(|e| e.id == id);
        let already = entry
            .as_ref()
            .is_some_and(|e| e.consumers.iter().any(|c| c == consumer.id));
        let scoped = entry.is_some_and(|e| e.agent_projects.is_some());
        if already && !scoped {
            return Ok(());
        }
        let every = if consumer.scoped_by_project {
            " in every project"
        } else {
            ""
        };
        ask(
            confirm,
            format!("Let {} use the secret \"{id}\"{every}?", consumer.label),
        )?;
    }
    store.set_access(id, consumer, on)
}

/// The folder name of a project path: what a dialog and the entry window say, never the whole
/// path.
pub(crate) fn folder_of(project: &str) -> String {
    std::path::Path::new(project)
        .file_name()
        .map_or_else(|| project.to_string(), |n| n.to_string_lossy().into_owned())
}

/// " in \"<folder>\"" for a grant limited to a project, else nothing: every project.
fn in_project(project: Option<&str>) -> String {
    project.map_or_else(String::new, |p| format!(" in \"{}\"", folder_of(p)))
}

/// The "Save" or "Replace" of a request card or the entry window: the value goes to the store,
/// granted to `consumer` only, for `project` when it is a chat's. `true` when a stored value was
/// replaced.
pub fn save_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    value: &str,
    consumer: &Consumer,
    project: Option<&str>,
) -> Result<bool, String> {
    let existed = store.list_ids()?.iter().any(|i| i == id);
    let scope = in_project(project);
    ask(
        confirm,
        if existed {
            format!(
                "Replace the stored value of \"{id}\" and let {} use it{scope}? Other readers of it lose access.",
                consumer.label
            )
        } else {
            format!("Save \"{id}\" and let {} use it{scope}?", consumer.label)
        },
    )?;
    store.user_save_granted(id, value, consumer, project)?;
    Ok(existed)
}

/// The "Grant" of a request card for a secret that already exists, for the chat's `project`.
pub fn grant_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    consumer: &Consumer,
    project: Option<&str>,
) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Let {} use the secret \"{id}\"{}?",
            consumer.label,
            in_project(project)
        ),
    )?;
    store.grant_existing(id, consumer, project)
}

/// Settings' "all projects": widens Agent's use of `id` from some projects to every one.
pub fn widen_agent(store: &PluginSecrets, confirm: &dyn Confirm, id: &str) -> Result<(), String> {
    ask(
        confirm,
        format!("Let the agent use the secret \"{id}\" in every project?"),
    )?;
    store.widen_agent(id)
}

/// "Always allow" of online runs that use no secret in `project` (a folder). A run that uses a
/// secret has no such choice (`NEEDS_SKILL`): refused before any dialog.
pub fn approve_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    names: &[String],
) -> Result<(), String> {
    if !names.is_empty() {
        return Err(crate::plugin_secrets::NEEDS_SKILL.into());
    }
    ask(
        confirm,
        format!(
            "Always allow online Python runs without secrets in \"{}\"?",
            folder_of(project)
        ),
    )?;
    store.approve(project, names)
}

/// "Allow for this chat" of a run's secrets (ADR 2026-12-02, addendum D7): later runs that name
/// exactly these secrets go ahead with no card, whatever code they hold, until the chat ends. It
/// widens what one press allows beyond the call the card showed, so it is confirmed natively,
/// naming the secrets and the chat. Nothing is stored: the allowance lives in the session.
pub fn approve_for_chat(confirm: &dyn Confirm, names: &[String]) -> Result<(), String> {
    let list = names
        .iter()
        .map(|n| format!("\"{n}\""))
        .collect::<Vec<_>>()
        .join(", ");
    ask(
        confirm,
        format!("Let the agent use {list} in every Python run of this chat, with any code, until the chat ends?"),
    )
}

/// The rules a shell card's "Always allow" or "For this chat" saves, as a dialog lists them (the
/// rule text is what is being allowed; it is never logged).
fn rule_list(rules: &[String]) -> String {
    rules
        .iter()
        .map(|r| format!("  {r}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// "Always allow" of shell rules in `project` (a folder): later commands they cover run with no
/// card, in every chat of the project, until the rule is removed in Settings. Confirmed natively
/// (a plugin can reach the command that saves it), naming the rules, then written to the store.
pub fn approve_shell_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    rules: &[String],
) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Always allow the agent to run commands that match these in \"{}\"?\n{}",
            folder_of(project),
            rule_list(rules)
        ),
    )?;
    store.shell_rules_allow(project, rules)
}

/// "For this chat" of shell rules: commands they cover run with no card until the chat ends.
/// Nothing is stored: the chat keeps them.
pub fn approve_shell_for_chat(confirm: &dyn Confirm, rules: &[String]) -> Result<(), String> {
    ask(
        confirm,
        format!(
            "Let the agent run commands that match these in this chat, until the chat ends?\n{}",
            rule_list(rules)
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;
    use parking_lot::Mutex;

    /// Answers every dialog the same way and remembers what it was asked.
    struct Fake {
        yes: bool,
        asked: Mutex<Vec<String>>,
    }

    impl Confirm for Fake {
        fn confirm(&self, _: &str, message: &str) -> bool {
            self.asked.lock().push(message.to_string());
            self.yes
        }
    }

    fn fake(yes: bool) -> Fake {
        Fake {
            yes,
            asked: Mutex::default(),
        }
    }

    const VALUE: &str = "typed-12345678";

    fn agent() -> &'static Consumer {
        &crate::pysandbox::secrets::CONSUMER
    }

    fn store() -> (PluginSecrets, MemoryBackend) {
        let kc = MemoryBackend::default();
        let s = PluginSecrets::new(Box::new(kc.clone()));
        s.user_set("JIRA_TOKEN", "first-value-1234").unwrap();
        (s, kc)
    }

    /// The whole document in the keychain, to prove a declined dialog wrote nothing.
    fn doc(kc: &MemoryBackend) -> String {
        kc.documents().concat()
    }

    #[test]
    fn a_declined_dialog_changes_nothing_for_every_command() {
        let (s, kc) = store();
        let before = doc(&kc);
        let no = fake(false);
        // a grant (the Settings toggle, and the card's Grant)
        assert_eq!(
            set_access(&s, &no, "JIRA_TOKEN", agent(), true).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            grant_from_card(&s, &no, "JIRA_TOKEN", agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        // a replace (and a new save) from a card
        assert_eq!(
            save_from_card(&s, &no, "JIRA_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            save_from_card(&s, &no, "NEW_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap_err(),
            DECLINED
        );
        // an Always allow
        assert_eq!(
            approve_always(&s, &no, "/vault/P", &[]).unwrap_err(),
            DECLINED
        );
        assert_eq!(widen_agent(&s, &no, "JIRA_TOKEN").unwrap_err(), DECLINED);
        // an Allow for this chat
        assert_eq!(
            approve_for_chat(&no, &["JIRA_TOKEN".into()]).unwrap_err(),
            DECLINED
        );
        assert_eq!(doc(&kc), before, "nothing was written");
        assert!(!s.approved("/vault/P", &[]).unwrap());
        assert!(s.names_granted("agent").unwrap().is_empty());
        assert_eq!(no.asked.lock().len(), 7, "each one asked");
    }

    #[test]
    fn allow_for_this_chat_names_every_secret_and_the_chat() {
        let yes = fake(true);
        approve_for_chat(&yes, &["A_TOKEN".into(), "B_TOKEN".into()]).unwrap();
        let asked = yes.asked.lock();
        assert!(
            asked[0].contains("\"A_TOKEN\", \"B_TOKEN\""),
            "{}",
            asked[0]
        );
        assert!(asked[0].contains("this chat"), "{}", asked[0]);
    }

    #[test]
    fn a_confirmed_dialog_does_the_change_and_names_the_secret_and_the_consumer() {
        let (s, _) = store();
        let yes = fake(true);
        set_access(&s, &yes, "JIRA_TOKEN", agent(), true).unwrap();
        assert_eq!(s.names_granted("agent").unwrap(), ["JIRA_TOKEN"]);
        assert!(save_from_card(&s, &yes, "JIRA_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap());
        assert!(!save_from_card(&s, &yes, "NEW_TOKEN", VALUE, agent(), Some("/vault/P")).unwrap());
        approve_always(&s, &yes, "/vault/P", &[]).unwrap();
        assert!(s.approved("/vault/P", &[]).unwrap());
        let asked = yes.asked.lock().join("\n");
        assert!(asked.contains("Agent") && asked.contains("JIRA_TOKEN") && asked.contains("\"P\""));
        assert!(
            !asked.contains(VALUE) && !asked.contains("first-value"),
            "no value in a dialog"
        );
        // turning a consumer off never asks
        let no = fake(false);
        set_access(&s, &no, "JIRA_TOKEN", agent(), false).unwrap();
        assert!(no.asked.lock().is_empty());
    }

    /// A card's Replace leaves the value to the agent alone: a plugin that created the name first
    /// (it cannot, but a plugin-granted lower-case-free name can exist from an older Writer) or a
    /// consumer the user had switched on cannot read what was just typed.
    #[test]
    fn a_value_typed_into_a_card_is_not_readable_by_plugins() {
        let (s, _) = store();
        s.set_access(
            "JIRA_TOKEN",
            &crate::secret_consumers::Consumer {
                id: crate::secret_consumers::PLUGINS,
                label: "Plugins",
                check: crate::secret_consumers::any_secret,
                scoped_by_project: false,
            },
            true,
        )
        .unwrap();
        assert!(s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        save_from_card(&s, &fake(true), "JIRA_TOKEN", VALUE, agent(), None).unwrap();
        assert!(!s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        assert_eq!(s.load_granted("agent").unwrap()["JIRA_TOKEN"], VALUE);
    }

    /// ADR 2026-12-02, addendum 3, point 2: a run that uses a secret has no "Always allow": no
    /// dialog is shown and nothing is written.
    #[test]
    fn always_allow_for_a_secret_is_refused_before_any_dialog() {
        let (s, kc) = store();
        let before = doc(&kc);
        let yes = fake(true);
        assert_eq!(
            approve_always(&s, &yes, "/vault/P", &["JIRA_TOKEN".into()]).unwrap_err(),
            crate::plugin_secrets::NEEDS_SKILL
        );
        assert!(yes.asked.lock().is_empty());
        assert_eq!(doc(&kc), before);
    }

    /// Point 7: the dialogs of a card say the project, and what they write is for it only.
    #[test]
    fn a_card_dialog_names_the_project_and_the_grant_is_for_it_only() {
        let (s, _) = store();
        let yes = fake(true);
        grant_from_card(&s, &yes, "JIRA_TOKEN", agent(), Some("/vault/Work")).unwrap();
        assert!(yes.asked.lock()[0].contains("\"Work\""));
        let names = ["JIRA_TOKEN".to_string()];
        assert!(s
            .values_for(agent(), Some("/vault/Work"), &names)
            .unwrap()
            .refused
            .is_empty());
        assert_eq!(
            s.values_for(agent(), Some("/vault/Home"), &names)
                .unwrap()
                .refused,
            ["JIRA_TOKEN"]
        );
        // widening asks, and then covers every project
        widen_agent(&s, &yes, "JIRA_TOKEN").unwrap();
        assert!(yes.asked.lock()[1].contains("every project"));
        assert!(s
            .values_for(agent(), Some("/vault/Home"), &names)
            .unwrap()
            .refused
            .is_empty());
    }

    /// Settings' toggle on a grant limited to a project widens it to every project, so the dialog
    /// says so; an all-projects grant that is already on is a no-op without a dialog.
    #[test]
    fn the_toggle_on_a_scoped_grant_says_every_project_and_an_unscoped_one_is_a_no_op() {
        let (s, _) = store();
        s.grant_existing("JIRA_TOKEN", agent(), Some("/vault/Work"))
            .unwrap();
        let d = fake(true);
        set_access(&s, &d, "JIRA_TOKEN", agent(), true).unwrap();
        assert_eq!(
            *d.asked.lock(),
            ["Let Agent use the secret \"JIRA_TOKEN\" in every project?"]
        );
        assert_eq!(s.list_entries().unwrap()[0].agent_projects, None);
        // on again for every project: nothing to ask, nothing changes
        let d = fake(false);
        set_access(&s, &d, "JIRA_TOKEN", agent(), true).unwrap();
        assert!(d.asked.lock().is_empty());
        // declined, the scope stays
        let (s, _) = store();
        s.grant_existing("JIRA_TOKEN", agent(), Some("/vault/Work"))
            .unwrap();
        assert!(set_access(&s, &fake(false), "JIRA_TOKEN", agent(), true).is_err());
        assert_eq!(
            s.list_entries().unwrap()[0].agent_projects,
            Some(vec!["/vault/Work".to_string()])
        );
    }

    /// The shell rules are confirmed natively, with the rule text; a declined dialog stores nothing.
    #[test]
    fn shell_rules_are_confirmed_with_their_text_and_a_decline_stores_nothing() {
        let (s, kc) = store();
        let rules = vec!["git push:*".to_string()];
        let before = doc(&kc);
        let no = fake(false);
        assert_eq!(
            approve_shell_always(&s, &no, "/v/P", &rules).unwrap_err(),
            DECLINED
        );
        assert_eq!(approve_shell_for_chat(&no, &rules).unwrap_err(), DECLINED);
        assert_eq!(doc(&kc), before);
        assert!(s.shell_rules("/v/P").unwrap().is_empty());
        let yes = fake(true);
        approve_shell_always(&s, &yes, "/v/P", &rules).unwrap();
        assert_eq!(s.shell_rules("/v/P").unwrap(), rules);
        let asked = yes.asked.lock();
        assert!(asked[0].contains("git push:*") && asked[0].contains("\"P\""));
        assert!(!asked[0].contains("/v/"), "the folder's name, not its path");
    }
}
