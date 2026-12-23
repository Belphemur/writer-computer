//! The headless host port: `ServeHost` implements `features::host::Host` (the composition root's
//! port) and the existing `ipc::Host` (`ServeIpcHost`: the window methods answer `unavailable`,
//! secrets/points/chat are host-backed) so the same `Rpc`/`Adapted<T>` serves the host's
//! commands. Built from the host's `--data-dir`, its vault and host-kind `Settings`.

use crate::config::{ConfigValue, Settings};
use crate::error::AppError;
use crate::features::host::Host;
use crate::features::runtime::Features;
use crate::ipc::host::{BoxFuture, Host as IpcHost};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::ChatHandle;
use crate::plugin_secrets::PluginSecrets;
use crate::state::{AppState, IndexRegistry, WorkspaceState};
use parking_lot::RwLock;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The headless host of one vault. Cloneable (shared inner state).
#[derive(Clone)]
pub struct ServeHost {
    inner: Arc<ServeHostInner>,
}

/// The IPC-facing name of the headless host's `ipc::Host` implementation.
pub type ServeIpcHost = ServeHost;

struct ServeHostInner {
    data_dir: PathBuf,
    vault: PathBuf,
    /// The host-owned per-label workspace state (the desktop's `AppState` equivalent).
    state: AppState,
    /// The host-owned per-label vault index registry (the desktop's managed `IndexRegistry`).
    indices: IndexRegistry,
    /// The composition root's runtime, set once the features are composed (§2.2).
    features: RwLock<Option<Arc<Features>>>,
    /// The host secret store (a file-backed backend lands with the control channel); `None` in
    /// this phase.
    secrets: Option<PluginSecrets>,
}

impl std::fmt::Debug for ServeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeHost")
            .field("data_dir", &self.inner.data_dir)
            .field("vault", &self.inner.vault)
            .finish_non_exhaustive()
    }
}

impl ServeHost {
    /// Build the host from its data dir, its canonical vault and its host-kind settings. The
    /// settings layer is installed on the implicit [`crate::serve::SERVE_LABEL`] workspace state;
    /// the vault is opened later by [`crate::workspace::open_host`].
    pub fn new(data_dir: PathBuf, vault: PathBuf, settings: Settings) -> Result<Self, AppError> {
        Self::build(data_dir, vault, settings, None)
    }

    /// [`ServeHost::new`] with a secret store (tests and the future host secret backend).
    pub fn with_secrets(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: PluginSecrets,
    ) -> Result<Self, AppError> {
        Self::build(data_dir, vault, settings, Some(secrets))
    }

    fn build(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: Option<PluginSecrets>,
    ) -> Result<Self, AppError> {
        // The host identity is pinned: one process, one data dir, never copied between
        // machines; a container recreate or image upgrade must not rotate `<data-dir>/device-id`
        // (SPECs/server-mode-spec.md 2.1). A host that cannot persist it refuses to start rather
        // than rotate its id across restarts.
        crate::device::identity_pinned(&data_dir).map_err(|e| {
            AppError::Io(format!(
                "the host identity could not be stored ({})",
                e.kind()
            ))
        })?;
        let state = AppState::new();
        let window = state.get_or_create(crate::serve::SERVE_LABEL);
        *window.settings.write() = Some(settings);
        Ok(Self {
            inner: Arc::new(ServeHostInner {
                data_dir,
                vault,
                state,
                indices: IndexRegistry::default(),
                features: RwLock::new(None),
                secrets,
            }),
        })
    }

    /// The composition root's runtime, once composed.
    pub fn set_features(&self, features: Arc<Features>) {
        *self.inner.features.write() = Some(features);
    }

    pub fn data_dir_path(&self) -> &Path {
        &self.inner.data_dir
    }

    pub fn vault_root(&self) -> &Path {
        &self.inner.vault
    }

    /// Read the host's settings layer (host-kind schema, global + current workspace layer).
    pub fn with_settings<R>(&self, f: impl FnOnce(&Settings) -> R) -> Option<R> {
        let state = self.inner.state.get(crate::serve::SERVE_LABEL)?;
        let guard = state.settings.read();
        guard.as_ref().map(f)
    }

    fn features_arc(&self) -> Option<Arc<Features>> {
        self.inner.features.read().clone()
    }
}

impl Host for ServeHost {
    fn app_data_dir(&self) -> Option<PathBuf> {
        Some(self.inner.data_dir.clone())
    }

    fn app_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    fn setting(&self, label: &str, key: &str) -> Option<ConfigValue> {
        let window = self.inner.state.get(label)?;
        let settings = window.settings.read();
        settings.as_ref()?.get(key).cloned()
    }

    fn global_setting(&self, key: &str) -> Option<ConfigValue> {
        let window = self.inner.state.get(crate::serve::SERVE_LABEL)?;
        let settings = window.settings.read();
        settings.as_ref()?.get_global_or_default(key).cloned()
    }

    fn workspace_root(&self, label: &str) -> Option<PathBuf> {
        let window = self.inner.state.get(label)?;
        let root = window.workspace_root.read().clone();
        root
    }

    fn open_windows(&self) -> Vec<(String, PathBuf)> {
        let mut labels = self.inner.state.labels();
        labels.sort();
        labels
            .into_iter()
            .filter_map(|label| {
                let window = self.inner.state.get(&label)?;
                let root = window.workspace_root.read().clone()?;
                Some((label, root))
            })
            .collect()
    }

    fn emit_to(&self, label: &str, event: &str, _payload: Value) {
        log::debug!(target: "serve", "host event {} for {}", event, label);
    }

    fn emit(&self, event: &str, _payload: Value) {
        log::debug!(target: "serve", "host event {}", event);
    }

    fn features(&self) -> Option<Arc<Features>> {
        self.features_arc()
    }

    fn secrets(&self) -> Option<&PluginSecrets> {
        self.inner.secrets.as_ref()
    }

    fn skills_bundle_home(&self) -> Option<PathBuf> {
        // None in phase 2: nothing is written until the container layout pins the agent-readable
        // `/data/agents/skills` home outside the 0700 data dir (SPECs/server-mode-spec.md 2.3);
        // `install_roots` skips the bundle thread while this is None.
        None
    }

    fn clone_host(&self) -> Arc<dyn Host> {
        Arc::new(self.clone())
    }

    fn workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        self.inner.state.get(label)
    }

    fn ensure_workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        Some(self.inner.state.get_or_create(label))
    }

    fn index_registry(&self) -> Option<IndexRegistry> {
        Some(self.inner.indices.clone())
    }
}

impl ServeHost {
    /// The host's live chat of `chat_id` (host-backed, through the `agent` feature's state).
    fn host_chat(&self, chat_id: &str) -> Option<Arc<dyn ChatHandle>> {
        let sessions =
            crate::features::state_of_host::<crate::agent::session::AgentSessions>(self, "agent")?;
        let session = sessions.by_chat(chat_id).filter(|s| s.is_live())?;
        Some(Arc::new(crate::ipc::chat::SessionChat(session)))
    }

    /// The host's live chat whose backend session is `session`.
    fn host_chat_for_session(&self, session: &str) -> Option<Arc<dyn ChatHandle>> {
        let sessions =
            crate::features::state_of_host::<crate::agent::session::AgentSessions>(self, "agent")?;
        let session = sessions
            .by_backend_session(session)
            .filter(|s| s.is_live())?;
        Some(Arc::new(crate::ipc::chat::SessionChat(session)))
    }
}

impl IpcHost for ServeHost {
    fn app_version(&self) -> String {
        env!("CARGO_PKG_VERSION").to_string()
    }

    fn open_vaults(&self) -> Vec<PathBuf> {
        self.inner.state.open_roots()
    }

    fn feature_live(&self, id: &str) -> bool {
        crate::features::is_live_host(self, id)
    }

    fn command_panicked(&self, feature: Option<&'static str>) {
        if let Some(id) = feature {
            crate::features::fail_ipc_command_host(self, id);
        }
    }

    fn open_vault_window<'a>(
        &'a self,
        _root: &'a Path,
        _focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async {
            Err(IpcError::new(
                ErrorCode::Unavailable,
                "the headless host has no windows",
            ))
        })
    }

    fn ask_window<'a>(
        &'a self,
        _root: &'a Path,
        _topic: &'a str,
        _payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>> {
        Box::pin(async {
            Err(IpcError::new(
                ErrorCode::Unavailable,
                "the headless host has no windows",
            ))
        })
    }

    fn secrets(&self) -> Option<&PluginSecrets> {
        self.inner.secrets.as_ref()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.inner.data_dir.clone())
    }

    fn points(&self) -> Option<crate::features::points::Points> {
        self.features_arc().map(|f| f.points.clone())
    }

    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        crate::features::scope_of_host(self, "python").map(|scope| scope.spawner())
    }

    fn chat(&self, chat_id: &str) -> Option<Arc<dyn ChatHandle>> {
        self.host_chat(chat_id)
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn ChatHandle>> {
        self.host_chat_for_session(session)
    }
}
