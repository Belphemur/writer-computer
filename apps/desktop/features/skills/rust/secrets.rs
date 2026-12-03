//! The one narrow seam to the secrets store (ADR 2026-12-02 "Give each secret its own consumers"):
//! "store a secret value for Agent, and say which names exist". The skills feature needs nothing
//! more of the Keychain document, and it never reads a value back: the form and the card type a
//! value, [`AgentSecrets::store`] takes it, and every answer after that names the secret only.
//!
//! The real implementation is the secrets lane's write path (`plugin_secrets.rs`, the Agent
//! consumer and its grant, `secret_confirm.rs` the native confirmation; names follow
//! `shared/secret-rules.json`).

use super::run_allow::Allowances;
use crate::commands::confirm::ConfirmPort;
use crate::plugin_secrets::PluginSecrets;
use crate::pysandbox::secrets::CONSUMER;
use crate::secret_confirm::Confirm;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

pub trait AgentSecrets: Send + Sync {
    /// The names of the secrets that are stored and granted to Agent.
    fn names(&self) -> Result<Vec<String>, String>;

    /// Stores `value` under `name` through the one Keychain write path, granted to Agent only,
    /// after the native confirmation. The error never carries the value.
    fn store(&self, name: &str, value: &str) -> Result<(), String>;
}

/// The landed write path (`secret_confirm::save_from_card`) over a store and a confirmation: the
/// value goes to the Keychain document granted to exactly `[agent]`, and the person confirms in a
/// native dialog a plugin cannot press. Blocking (the dialog waits): callers run it off the main
/// thread.
struct Writes<'a> {
    store: &'a PluginSecrets,
    confirm: &'a dyn Confirm,
}

impl AgentSecrets for Writes<'_> {
    fn names(&self) -> Result<Vec<String>, String> {
        self.store.names_granted(CONSUMER.id)
    }

    fn store(&self, name: &str, value: &str) -> Result<(), String> {
        // the agent's rule (a name like JIRA_TOKEN, a value of enough bytes) is checked before the
        // dialog, so the person is never asked about a save that would be refused
        (CONSUMER.check)(name, value)?;
        crate::secret_confirm::save_from_card(self.store, self.confirm, name, value, &CONSUMER)
            .map(|_| ())
    }
}

/// The app's store and dialog, looked up when used.
struct AppSecrets<R: Runtime>(AppHandle<R>);

impl<R: Runtime> AppSecrets<R> {
    fn with<T>(&self, f: impl FnOnce(&Writes<'_>) -> T) -> T {
        let store = self.0.state::<PluginSecrets>();
        let confirm = self.0.state::<ConfirmPort>();
        f(&Writes {
            store: &store,
            confirm: &*confirm.0,
        })
    }
}

impl<R: Runtime> AgentSecrets for AppSecrets<R> {
    fn names(&self) -> Result<Vec<String>, String> {
        self.with(|w| w.names())
    }

    fn store(&self, name: &str, value: &str) -> Result<(), String> {
        self.with(|w| w.store(name, value))
    }
}

/// "Always allow" in the app's keychain document (`run_allow`), looked up when used.
struct AppAllow<R: Runtime>(AppHandle<R>);

impl<R: Runtime> AppAllow<R> {
    /// The keychain document, when the app has one (a bare test app does not).
    fn store(&self) -> Result<tauri::State<'_, PluginSecrets>, String> {
        self.0
            .try_state::<PluginSecrets>()
            .ok_or_else(|| "the secret store is not available".to_string())
    }
}

impl<R: Runtime> Allowances for AppAllow<R> {
    fn allowed(&self, key: &str, hash: &str) -> bool {
        self.store().is_ok_and(|s| s.allowed(key, hash))
    }

    fn allow(&self, grant: &super::run_allow::Grant) -> Result<(), String> {
        self.store()?.allow(grant)
    }

    fn list(&self, root: &std::path::Path) -> Result<Vec<super::run_allow::Allowance>, String> {
        self.store()?.list(root)
    }

    fn revoke_allowance(&self, key: &str) -> Result<(), String> {
        self.store()?.revoke_allowance(key)
    }

    fn follow_move(&self, root: &std::path::Path, from: &str, to: &str) -> Result<(), String> {
        self.store()?.follow_move(root, from, to)
    }

    fn follow_delete(&self, root: &std::path::Path, rel: &str) -> Result<(), String> {
        self.store()?.follow_delete(root, rel)
    }
}

/// The allowances as a [`crate::vault_events::Follower`]: a failure is a warning without a path.
pub struct AllowFollower(pub Arc<dyn Allowances>);

impl crate::vault_events::Follower for AllowFollower {
    fn moved(&self, root: &std::path::Path, from: &str, to: &str) {
        if self.0.follow_move(root, from, to).is_err() {
            log::debug!("skills: the allowances were not re-keyed after a move");
        }
    }

    fn deleted(&self, root: &std::path::Path, rel: &str) {
        if self.0.follow_delete(root, rel).is_err() {
            log::debug!("skills: the allowances were not dropped after a delete");
        }
    }
}

pub fn allowances_of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn Allowances> {
    Arc::new(AppAllow(app.clone()))
}

/// The store the commands use.
pub fn of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn AgentSecrets> {
    Arc::new(AppSecrets(app.clone()))
}

/// A store that refuses everything: for a test of a path that must not reach one.
#[cfg(test)]
pub struct Unwired;

#[cfg(test)]
impl AgentSecrets for Unwired {
    fn names(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn store(&self, name: &str, _value: &str) -> Result<(), String> {
        Err(format!("{name} was not stored"))
    }
}

#[cfg(test)]
pub(crate) mod fake {
    use super::AgentSecrets;
    use std::sync::Mutex;

    /// A store in memory that remembers every call, for the tests of what reaches it and what
    /// never does.
    #[derive(Default)]
    pub struct Recording {
        pub stored: Mutex<Vec<(String, String)>>,
        pub fail: bool,
    }

    impl AgentSecrets for Recording {
        fn names(&self) -> Result<Vec<String>, String> {
            Ok(self
                .stored
                .lock()
                .unwrap()
                .iter()
                .map(|(n, _)| n.clone())
                .collect())
        }

        fn store(&self, name: &str, value: &str) -> Result<(), String> {
            if self.fail {
                return Err(format!("{name} was not stored"));
            }
            self.stored
                .lock()
                .unwrap()
                .push((name.to_string(), value.to_string()));
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pysandbox::testkit::Keychain;
    use std::sync::Mutex;

    const SENTINEL: &str = "sentinel-Zq93-VALUE";

    struct Dialog {
        yes: bool,
        asked: Mutex<Vec<String>>,
    }

    impl Confirm for Dialog {
        fn confirm(&self, _: &str, message: &str) -> bool {
            self.asked.lock().unwrap().push(message.to_string());
            self.yes
        }
    }

    fn dialog(yes: bool) -> Dialog {
        Dialog {
            yes,
            asked: Mutex::default(),
        }
    }

    fn store() -> PluginSecrets {
        PluginSecrets::new(Box::new(Keychain::default()))
    }

    #[test]
    fn a_confirmed_save_is_granted_to_agent_only_and_the_dialog_never_shows_the_value() {
        let (s, d) = (store(), dialog(true));
        let w = Writes {
            store: &s,
            confirm: &d,
        };
        w.store("JIRA_TOKEN", SENTINEL).unwrap();
        assert_eq!(w.names().unwrap(), ["JIRA_TOKEN"]);
        // exactly [agent]: the list says who may read it
        let entry = s.list_entries().unwrap();
        assert_eq!(entry[0].consumers, ["agent"]);
        assert!(d.asked.lock().unwrap()[0].contains("JIRA_TOKEN"));
        assert!(!d.asked.lock().unwrap()[0].contains(SENTINEL));
    }

    #[test]
    fn a_declined_dialog_or_a_value_the_agent_may_not_use_stores_nothing() {
        let s = store();
        let no = dialog(false);
        let w = Writes {
            store: &s,
            confirm: &no,
        };
        let e = w.store("JIRA_TOKEN", SENTINEL).unwrap_err();
        assert!(!e.contains(SENTINEL));
        assert!(w.names().unwrap().is_empty());
        assert!(s.list_ids().unwrap().is_empty());
        // too short, a name the sandbox sets, a name that is not env-shaped: refused before any dialog
        let yes = dialog(true);
        let w = Writes {
            store: &s,
            confirm: &yes,
        };
        for (name, value) in [
            ("JIRA_TOKEN", "short"),
            ("HOME", SENTINEL),
            ("jira", SENTINEL),
        ] {
            let e = w.store(name, value).unwrap_err();
            assert!(!e.contains(SENTINEL), "{name}: {e}");
        }
        assert!(yes.asked.lock().unwrap().is_empty());
        assert!(s.list_ids().unwrap().is_empty());
    }

    #[test]
    fn only_the_names_granted_to_agent_are_listed() {
        let s = store();
        s.user_set("OTHER_KEY", "another-87654321").unwrap();
        let yes = dialog(true);
        let w = Writes {
            store: &s,
            confirm: &yes,
        };
        w.store("JIRA_TOKEN", SENTINEL).unwrap();
        assert_eq!(w.names().unwrap(), ["JIRA_TOKEN"]);
    }
}
