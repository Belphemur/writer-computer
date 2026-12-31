//! The agent core's ports over [`Host`]: the same on the desktop and on a headless host. What only a
//! webview has (the native confirmation of an "Always allow", the socket dispatcher of a window) is
//! the desktop's own and installed by `mod.rs` after these.

use crate::agent::gate_source::DiskGateSource;
use crate::agent::ports::{
    ApprovalsPort, CardAsk, CardKind, CardsPort, CredentialsPort, GuidancePort, SettingsPort,
};
use crate::agent::session::SessionOrigin;
use crate::agent::shell_gate::{GateData, GateSource};
use crate::features::{self, Host, HostKind};
use crate::plugin_secrets::PluginSecrets;
use std::path::Path;
use std::sync::Arc;

/// [`SettingsPort`] over the settings of the session's window.
pub(super) struct Settings(pub Arc<dyn Host>);

impl SettingsPort for Settings {
    fn list(&self, label: &str, key: &str) -> Vec<String> {
        features::host_list(&*self.0, label, key)
    }

    fn number(&self, label: &str, key: &str) -> Option<f64> {
        features::host_number(&*self.0, label, key)
    }

    fn known_models(&self, backend: &str) -> Vec<crate::agent::backend::AgentModel> {
        let dir = self.0.app_data_dir();
        dir.and_then(|dir| crate::agent::model_cache::read(&dir, backend))
            .unwrap_or_default()
    }
}

/// [`GuidancePort`] over the features that are on where this runs, read from the global settings in
/// the app data folder, the way the `writer` MCP process reads them.
pub(super) struct Guidance {
    pub host: Arc<dyn Host>,
    pub kind: HostKind,
}

impl GuidancePort for Guidance {
    fn guidance(&self) -> features::guidance::Guidance {
        self.host
            .app_data_dir()
            .map(|dir| {
                // the app's lookup: the login shell's PATH, cached after the first call
                let find = |n: &str| crate::plugin_env::which(n).ok().flatten();
                features::agent_guidance(&dir, &find, self.kind)
            })
            .unwrap_or_default()
    }
}

/// What the shell gate reads at each call (`agent::gate_source`). A headless host's data folder is
/// off limits to the shell, with or without an agent user of its own.
pub(super) struct Gate {
    pub host: Arc<dyn Host>,
    pub kind: HostKind,
}

impl GateSource for Gate {
    fn data(&self, root: &Path) -> GateData {
        let source = match (self.kind, self.host.app_data_dir()) {
            (HostKind::Host, Some(dir)) => {
                DiskGateSource::of_the_host(self.host.spawn_identity(), dir)
            }
            (_, data_dir) => DiskGateSource {
                data_dir,
                ..Default::default()
            },
        };
        source.data(root)
    }
}

/// [`CredentialsPort`] of a headless host: the login a paired desktop stored in the host's own secret
/// store, read at each spawn and never put in the process environment.
pub(super) struct Credentials(pub Arc<dyn Host>);

impl CredentialsPort for Credentials {
    fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
        crate::serve::agents::injected_env_for(self.0.secrets(), backend)
    }
}

/// What the user has allowed for good, per project, from the secrets store and nowhere else. A store
/// that cannot be read allows nothing (the call asks).
pub(super) struct Allowed<'a>(pub Option<&'a PluginSecrets>);

/// The project as the store names it.
pub(super) fn project_key(project: &Path) -> String {
    project.to_string_lossy().into_owned()
}

impl Allowed<'_> {
    pub(super) fn approved(&self, project: &Path, names: &[String]) -> bool {
        self.0
            .is_some_and(|s| s.approved(&project_key(project), names).unwrap_or(false))
    }

    pub(super) fn shell_rules(&self, project: &Path) -> Vec<String> {
        self.0
            .and_then(|s| s.shell_rules(&project_key(project)).ok())
            .unwrap_or_default()
    }

    pub(super) fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.0
            .and_then(|s| s.folder_choices().ok())
            .unwrap_or_default()
    }
}

/// [`ApprovalsPort`] of a headless host: it reads what is allowed and can allow nothing for good,
/// since that is confirmed in a native dialog.
pub(super) struct Approvals(pub Arc<dyn Host>);

const NO_DIALOG: &str = "Always allow is only available on the desktop";

impl ApprovalsPort for Approvals {
    fn approved(&self, project: &Path, names: &[String]) -> bool {
        Allowed(self.0.secrets()).approved(project, names)
    }

    fn approve(&self, _: &Path, _: &[String]) -> Result<(), String> {
        Err(NO_DIALOG.into())
    }

    fn shell_rules(&self, project: &Path) -> Vec<String> {
        Allowed(self.0.secrets()).shell_rules(project)
    }

    fn confirm_shell_chat(&self, _: &[String]) -> Result<(), String> {
        Err(NO_DIALOG.into())
    }

    fn allow_shell(&self, _: &Path, _: &[String]) -> Result<(), String> {
        Err(NO_DIALOG.into())
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        Allowed(self.0.secrets()).folder_choices()
    }

    fn approve_for_chat(
        &self,
        _: &[String],
        _: &[crate::pysandbox::grants::Folder],
        _: bool,
    ) -> Result<(), String> {
        Err(NO_DIALOG.into())
    }
}

/// [`CardsPort`] of a headless host: it has no pane, and no room shows a card yet. The one place
/// that says so. A gateway chat's request for a secret is the exception: a paired desktop stores the
/// value for it (`secrets.put`).
pub(super) struct Cards;

impl CardsPort for Cards {
    fn open(&self, card: &CardAsk<'_>) -> Result<(), &'static str> {
        match (card.kind, card.origin) {
            (CardKind::Secret, SessionOrigin::HostGateway) => Ok(()),
            _ => Err(crate::ipc::NO_CARDS_TEXT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No card of a host chat can be answered yet, whoever drives it, but the one a paired desktop
    /// answers for the gateway.
    #[test]
    fn a_host_shows_no_card_but_a_gateway_chats_request_for_a_secret() {
        for origin in [SessionOrigin::HostGateway, SessionOrigin::HostControl] {
            for kind in [CardKind::Run, CardKind::Secret, CardKind::Review] {
                let shown = Cards
                    .open(&CardAsk {
                        chat_id: "c",
                        origin,
                        kind,
                    })
                    .is_ok();
                let asks_desktop = kind == CardKind::Secret && origin == SessionOrigin::HostGateway;
                assert_eq!(shown, asks_desktop, "{origin:?} {kind:?}");
            }
        }
    }
}
