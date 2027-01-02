//! The agent core's ports over [`Host`]: the same on the desktop and on a headless host. What only a
//! webview has (the native confirmation of an "Always allow", the socket dispatcher of a window) is
//! the desktop's own and installed by `mod.rs` after these.

use crate::agent::backend::Backend;
use crate::agent::gate_source::DiskGateSource;
use crate::agent::mcp_servers;
use crate::agent::mcp_wiring::Launch;
use crate::agent::ports::{
    ApprovalsPort, CredentialsPort, GivenServers, GuidancePort, McpServersPort, NotGiven,
    SettingsPort,
};
use crate::agent::shell_gate::{GateData, GateSource};
use crate::features::{self, Host, HostKind};
use crate::plugin_secrets::PluginSecrets;
use crate::secret_confirm::{self, AnsweredByUser, Confirm};
use crate::secret_consumers::Consumer;
use crate::spawn_identity::ChildFiles;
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

/// [`McpServersPort`] of a headless host: the list and the values a paired desktop sent
/// (`agent::mcp_servers`), for a backend that takes them at the start of each process.
pub(super) struct McpServers(pub Arc<dyn Host>);

impl McpServersPort for McpServers {
    fn launch(
        &self,
        backend: &Backend,
        on: &dyn Fn(&str) -> bool,
    ) -> Result<Option<GivenServers>, NotGiven> {
        let Some(store) = mcp_servers::Store::of(&*self.0) else {
            return Ok(None);
        };
        // asked first with none: nothing is read for a backend that has them in its own config
        let takes = backend.mcp().launch_servers(&[], Path::new(""));
        if takes.is_none() {
            return Ok(None);
        }
        let failed = || {
            log::warn!(target: "agent", "agent: a process starts without its MCP servers: their file could not be written");
            NotGiven
        };
        let files = ChildFiles::new(store.identity.as_ref(), &store.data_dir);
        let files = files.map_err(|_| failed())?;
        let name = format!("agent-mcp-{}.json", backend.id);
        // what is in the environment of this chat's own process for it alone, the agent's login and the
        // key of Writer's tools: no program of a server is started with them
        let login = crate::serve::agents::injected_env_for(self.0.secrets(), backend.id);
        let login = login.into_iter().map(|(name, _)| name);
        let of_chat = [crate::cli::CHAT_ENV, crate::cli::CHAT_KEY_ENV].map(String::from);
        let keys: Vec<String> = login.chain(of_chat).collect();
        let given = store.given(backend.id, on, &keys);
        if given.servers.is_empty() {
            return Ok(None);
        }
        let file = files.dir().join(&name);
        let Some(launch) = backend.mcp().launch_servers(&given.servers, &file) else {
            return Ok(None);
        };
        crate::plugins::write_atomic_private(files.dir(), &name, launch.text.as_bytes(), 0o600)
            .map_err(|_| failed())?;
        Ok(Some((Launch::Argv(launch.args), given.env)))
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

    pub(super) fn tool_rules(&self, project: &Path) -> Vec<String> {
        self.0
            .and_then(|s| s.tool_rules(&project_key(project)).ok())
            .unwrap_or_default()
    }

    pub(super) fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.0
            .and_then(|s| s.folder_choices().ok())
            .unwrap_or_default()
    }
}

/// The one grant of a stored secret from a card: `name` for the agent in `project`, once `confirm`
/// says yes.
pub(super) fn grant_stored(
    store: &PluginSecrets,
    confirm: &dyn Confirm,
    consumer: &Consumer,
    project: &Path,
    name: &str,
) -> Result<(), String> {
    if !store.list_ids()?.iter().any(|id| id == name) {
        return Err("no such secret".into());
    }
    secret_confirm::grant_from_card(store, confirm, name, consumer, Some(&project_key(project)))
}

/// [`ApprovalsPort`] of a headless host, over the server's own secret store and with the desktop's
/// functions. A lasting answer comes from the chat's room or from a paired desktop, and that is its
/// confirmation ([`AnsweredByUser`]).
pub(super) struct Approvals(pub Arc<dyn Host>);

impl Approvals {
    fn store(&self) -> Result<&PluginSecrets, String> {
        self.0
            .secrets()
            .ok_or_else(|| secret_confirm::UNAVAILABLE.to_string())
    }
}

impl ApprovalsPort for Approvals {
    fn approved(&self, project: &Path, names: &[String]) -> bool {
        Allowed(self.0.secrets()).approved(project, names)
    }

    fn approve(&self, project: &Path, names: &[String]) -> Result<(), String> {
        secret_confirm::approve_always(self.store()?, &AnsweredByUser, &project_key(project), names)
    }

    fn grant_secret(&self, project: &Path, name: &str) -> Result<(), String> {
        grant_stored(
            self.store()?,
            &AnsweredByUser,
            &crate::pysandbox::secrets::CONSUMER,
            project,
            name,
        )
    }

    fn shell_rules(&self, project: &Path) -> Vec<String> {
        Allowed(self.0.secrets()).shell_rules(project)
    }

    fn confirm_shell_chat(&self, rules: &[String]) -> Result<(), String> {
        secret_confirm::approve_shell_for_chat(&AnsweredByUser, rules)
    }

    fn allow_shell(&self, project: &Path, rules: &[String]) -> Result<(), String> {
        secret_confirm::approve_shell_always(
            self.store()?,
            &AnsweredByUser,
            &project_key(project),
            rules,
        )
    }

    fn tool_rules(&self, project: &Path) -> Option<Vec<String>> {
        Some(Allowed(self.0.secrets()).tool_rules(project))
    }

    fn allow_tools(&self, project: &Path, rules: &[String]) -> Result<(), String> {
        secret_confirm::approve_tools_always(
            self.store()?,
            &AnsweredByUser,
            &project_key(project),
            rules,
        )
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        Allowed(self.0.secrets()).folder_choices()
    }

    fn approve_for_chat(
        &self,
        names: &[String],
        folders: &[crate::pysandbox::grants::Folder],
        online: bool,
    ) -> Result<(), String> {
        secret_confirm::approve_for_chat(&AnsweredByUser, names, folders, online)
    }
}
