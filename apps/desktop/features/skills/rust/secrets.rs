//! The one narrow seam to the secrets store (ADR 2026-12-02 "Give each secret its own consumers"):
//! "which secret names are stored and granted to Agent". The skills feature needs nothing more of
//! the Keychain document, and it never reads a value back and never writes one: a secret's value is
//! typed in the secret-entry window (`secret_entry`), from a review card (`skills_open_secret_entry`)
//! or from the New skill form, and goes from there to the one keyring write path.

use super::run_allow::Allowances;
use crate::plugin_secrets::PluginSecrets;
use crate::pysandbox::secrets::CONSUMER;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

pub trait AgentSecrets: Send + Sync {
    /// The names of the secrets that are stored and granted to Agent, in any project (what
    /// Settings and the New skill form show).
    fn names(&self) -> Result<Vec<String>, String>;

    /// The names Agent may use in a run in `project`: one a card granted for other projects only is
    /// not in it, because a run here would refuse it.
    fn names_in(&self, project: &std::path::Path) -> Result<Vec<String>, String>;
}

impl AgentSecrets for PluginSecrets {
    fn names(&self) -> Result<Vec<String>, String> {
        self.names_granted(CONSUMER.id)
    }

    fn names_in(&self, project: &std::path::Path) -> Result<Vec<String>, String> {
        self.names_granted_in(&CONSUMER, Some(&project.to_string_lossy()))
    }
}

/// The app's store, looked up when used.
struct AppSecrets<R: Runtime>(AppHandle<R>);

impl<R: Runtime> AgentSecrets for AppSecrets<R> {
    fn names(&self) -> Result<Vec<String>, String> {
        self.0.state::<PluginSecrets>().names()
    }

    fn names_in(&self, project: &std::path::Path) -> Result<Vec<String>, String> {
        self.0.state::<PluginSecrets>().names_in(project)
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

    fn set_data_writes(
        &self,
        key: &str,
        approving: &crate::plugin_secrets::SkillRun,
    ) -> Result<bool, String> {
        self.store()?.set_data_writes(key, approving)
    }

    fn list(&self, root: &std::path::Path) -> Result<Vec<super::run_allow::Allowance>, String> {
        self.store()?.list(root)
    }

    fn runs(
        &self,
    ) -> Result<std::collections::BTreeMap<String, crate::plugin_secrets::SkillRun>, String> {
        self.store()?.runs()
    }

    fn revoke_folder(&self, folder: &str) -> Result<(), String> {
        self.store()?.revoke_folder(folder)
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

    fn trust_seeded(&self) -> bool {
        self.store().is_ok_and(|s| s.trust_seeded())
    }

    fn mark_trust_seeded(&self) -> Result<(), String> {
        self.store()?.mark_trust_seeded()
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.store()
            .map(|s| Allowances::folder_choices(&*s))
            .unwrap_or_default()
    }
}

/// The allowances as a [`crate::vault_events::Follower`]: a failure is a warning without a path. A
/// skill that moves or is deleted also loses the chats' allowances for it (`drop_chat`: the chat
/// holds the record by the skill's old key, so it could only go stale).
/// Drops the chats' allowances for the skill folder `rel` of the vault at `root`.
pub type DropChat = dyn Fn(&std::path::Path, &str) + Send + Sync;

pub struct AllowFollower {
    pub allow: Arc<dyn Allowances>,
    pub drop_chat: Arc<DropChat>,
}

impl crate::vault_events::Follower for AllowFollower {
    fn moved(&self, root: &std::path::Path, from: &str, to: &str) {
        (self.drop_chat)(root, from);
        if self.allow.follow_move(root, from, to).is_err() {
            log::debug!("skills: the allowances were not re-keyed after a move");
        }
    }

    fn deleted(&self, root: &std::path::Path, rel: &str) {
        (self.drop_chat)(root, rel);
        if self.allow.follow_delete(root, rel).is_err() {
            log::debug!("skills: the allowances were not dropped after a delete");
        }
    }
}

/// Every chat drops its "Allow for this chat" of the skills `gone` names (a switch off, a delete, a
/// move: ADR 2026-12-09), beside the keychain entry's revoke. With the agent feature off there are
/// no chats.
pub fn drop_chat_allowances<R: Runtime>(
    app: &AppHandle<R>,
    gone: &dyn Fn(&crate::plugin_secrets::SkillRun) -> bool,
) {
    if let Some(sessions) =
        crate::features::state_of::<R, crate::agent::session::AgentSessions>(app, "agent")
    {
        sessions.revoke_skill_allowances(gone);
    }
}

/// `gone` for the skill folder `rel` of the vault at `root` and what is under it.
pub fn under(
    root: &std::path::Path,
    rel: &str,
) -> impl Fn(&crate::plugin_secrets::SkillRun) -> bool {
    let (vault, rel) = (super::run_allow::vault_id(root), rel.to_string());
    move |r| r.vault == vault && crate::vault_events::moved_key(&r.folder, &rel, &rel).is_some()
}

pub fn allowances_of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn Allowances> {
    // the manifests beside the keychain entries (`manifests.rs`)
    Arc::new(super::manifests::WithManifests::new(
        AppAllow(app.clone()),
        app.path().app_data_dir().ok(),
    ))
}

/// The store the commands use.
pub fn of<R: Runtime>(app: &AppHandle<R>) -> Arc<dyn AgentSecrets> {
    Arc::new(AppSecrets(app.clone()))
}

/// A store in memory that lists the names it is given: for the tests of what a path reaches.
#[cfg(test)]
pub(crate) mod fake {
    use super::AgentSecrets;
    use std::sync::Mutex;

    #[derive(Default)]
    pub struct Recording {
        pub stored: Mutex<Vec<String>>,
    }

    impl AgentSecrets for Recording {
        fn names(&self) -> Result<Vec<String>, String> {
            Ok(self.stored.lock().unwrap().clone())
        }

        fn names_in(&self, _: &std::path::Path) -> Result<Vec<String>, String> {
            self.names()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pysandbox::testkit::Keychain;

    /// L1: a secret granted for project P only is stored for a card in P and not for one in Q (the
    /// card's "Already stored" and its prompt count both ask `names_in`), while the New skill form,
    /// which has no project, still lists it.
    #[test]
    fn a_secret_granted_for_one_project_is_not_stored_in_another() {
        let s = PluginSecrets::new(Box::new(Keychain::default()));
        s.user_save_granted(
            "JIRA_TOKEN",
            "sentinel-Zq93-VALUE",
            &CONSUMER,
            Some("/vault/P"),
        )
        .unwrap();
        assert_eq!(
            s.names_in(std::path::Path::new("/vault/P")).unwrap(),
            ["JIRA_TOKEN"]
        );
        assert!(s
            .names_in(std::path::Path::new("/vault/Q"))
            .unwrap()
            .is_empty());
        assert_eq!(AgentSecrets::names(&s).unwrap(), ["JIRA_TOKEN"]);
    }

    #[test]
    fn only_the_names_granted_to_agent_are_listed() {
        let s = PluginSecrets::new(Box::new(Keychain::default()));
        s.user_set("OTHER_KEY", "another-87654321").unwrap();
        s.user_save_granted("JIRA_TOKEN", "sentinel-Zq93-VALUE", &CONSUMER, None)
            .unwrap();
        assert_eq!(s.names_granted(CONSUMER.id).unwrap(), ["JIRA_TOKEN"]);
    }
}
