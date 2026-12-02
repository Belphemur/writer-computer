//! The native confirmation behind every change that gives something access to a secret (ADR
//! 2026-12-02, second addendum). Plugins run in the same webview as Writer's own UI and can `invoke`
//! any command, so the commands that grant a consumer, replace a value from a card or remember an
//! "Always allow" cannot trust their caller: each asks the person through a native dialog first
//! (`tauri-plugin-dialog`), which a plugin can neither see through nor press. A declined dialog
//! changes nothing. "Allow once" stays in the card (a one-shot ticket reveals nothing by itself),
//! and the spec's residual-risk section says a trusted plugin can still press it.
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
        ask(
            confirm,
            format!("Let {} use the secret \"{id}\"?", consumer.label),
        )?;
    }
    store.set_access(id, consumer, on)
}

/// The "Save" or "Replace" of a request card: the value goes to the store, granted to `consumer`
/// only. `true` when a stored value was replaced.
pub fn save_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    value: &str,
    consumer: &Consumer,
) -> Result<bool, String> {
    let existed = store.list_ids()?.iter().any(|i| i == id);
    ask(
        confirm,
        if existed {
            format!(
                "Replace the stored value of \"{id}\" and let {} use it? Other readers of it lose access.",
                consumer.label
            )
        } else {
            format!("Save \"{id}\" and let {} use it?", consumer.label)
        },
    )?;
    store.user_save_granted(id, value, consumer)?;
    Ok(existed)
}

/// The "Grant" of a request card for a secret that already exists.
pub fn grant_from_card(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    id: &str,
    consumer: &Consumer,
) -> Result<(), String> {
    set_access(store, confirm, id, consumer, true)
}

/// "Always allow" of online runs for `project` (a folder), for each of `names` (none: the project's
/// runs that use no secret).
pub fn approve_always(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    project: &str,
    names: &[String],
) -> Result<(), String> {
    let folder = std::path::Path::new(project)
        .file_name()
        .map_or_else(|| project.to_string(), |n| n.to_string_lossy().into_owned());
    ask(
        confirm,
        if names.is_empty() {
            format!("Always allow online Python runs without secrets in \"{folder}\"?")
        } else {
            format!(
                "Always allow online Python runs that use {} in \"{folder}\"? A script can send them to any host.",
                names.join(", ")
            )
        },
    )?;
    store.approve(project, names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::SecretBackend;
    use parking_lot::Mutex;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    #[derive(Default, Clone)]
    struct Keychain(Arc<Mutex<BTreeMap<String, String>>>);

    impl SecretBackend for Keychain {
        fn get(&self, a: &str) -> Result<Option<String>, String> {
            Ok(self.0.lock().get(a).cloned())
        }
        fn set(&self, a: &str, v: &str) -> Result<(), String> {
            self.0.lock().insert(a.into(), v.into());
            Ok(())
        }
    }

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

    fn store() -> (PluginSecrets, Keychain) {
        let kc = Keychain::default();
        let s = PluginSecrets::new(Box::new(kc.clone()));
        s.user_set("JIRA_TOKEN", "first-value-1234").unwrap();
        (s, kc)
    }

    /// The whole document in the keychain, to prove a declined dialog wrote nothing.
    fn doc(kc: &Keychain) -> String {
        kc.0.lock().values().cloned().collect()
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
            grant_from_card(&s, &no, "JIRA_TOKEN", agent()).unwrap_err(),
            DECLINED
        );
        // a replace (and a new save) from a card
        assert_eq!(
            save_from_card(&s, &no, "JIRA_TOKEN", VALUE, agent()).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            save_from_card(&s, &no, "NEW_TOKEN", VALUE, agent()).unwrap_err(),
            DECLINED
        );
        // an Always allow
        assert_eq!(
            approve_always(&s, &no, "/vault/P", &["JIRA_TOKEN".into()]).unwrap_err(),
            DECLINED
        );
        assert_eq!(
            approve_always(&s, &no, "/vault/P", &[]).unwrap_err(),
            DECLINED
        );
        assert_eq!(doc(&kc), before, "nothing was written");
        assert!(!s.approved("/vault/P", &["JIRA_TOKEN".into()]).unwrap());
        assert!(s.names_granted("agent").unwrap().is_empty());
        assert_eq!(no.asked.lock().len(), 6, "each one asked");
    }

    #[test]
    fn a_confirmed_dialog_does_the_change_and_names_the_secret_and_the_consumer() {
        let (s, _) = store();
        let yes = fake(true);
        set_access(&s, &yes, "JIRA_TOKEN", agent(), true).unwrap();
        assert_eq!(s.names_granted("agent").unwrap(), ["JIRA_TOKEN"]);
        assert!(save_from_card(&s, &yes, "JIRA_TOKEN", VALUE, agent()).unwrap());
        assert!(!save_from_card(&s, &yes, "NEW_TOKEN", VALUE, agent()).unwrap());
        approve_always(&s, &yes, "/vault/P", &["JIRA_TOKEN".into()]).unwrap();
        assert!(s.approved("/vault/P", &["JIRA_TOKEN".into()]).unwrap());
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
            },
            true,
        )
        .unwrap();
        assert!(s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        save_from_card(&s, &fake(true), "JIRA_TOKEN", VALUE, agent()).unwrap();
        assert!(!s
            .load_granted("plugins")
            .unwrap()
            .contains_key("JIRA_TOKEN"));
        assert_eq!(s.load_granted("agent").unwrap()["JIRA_TOKEN"], VALUE);
    }
}
