//! The headless host port: `ServeHost` implements `features::host::Host` (the composition root's
//! port) and the existing `ipc::Host` (`ServeIpcHost`: the window methods answer `unavailable`,
//! secrets/points/chat are host-backed) so the same `Rpc`/`Adapted<T>` serves the host's
//! commands. Built from the host's `--data-dir`, its vault and host-kind `Settings`.

use crate::config::{ConfigValue, Settings};
use crate::error::AppError;
use crate::features::host::Host;
use crate::features::runtime::{Boot, Features};
use crate::features::HostKind;
use crate::ipc::host::{BoxFuture, Host as IpcHost};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::ChatHandle;
use crate::plugin_secrets::PluginSecrets;
use crate::state::{AppState, IndexRegistry, WorkspaceState};
use parking_lot::RwLock;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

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
    /// The one resolved host spawn identity (`Some` in container mode, `None` on a bare machine).
    identity: Option<crate::spawn_identity::SpawnIdentity>,
    /// The host-owned per-label workspace state (the desktop's `AppState` equivalent).
    state: AppState,
    /// The host-owned per-label vault index registry (the desktop's managed `IndexRegistry`).
    indices: IndexRegistry,
    /// The composition root's runtime, set once the features are composed (§2.2).
    features: RwLock<Option<Arc<Features>>>,
    /// The host secret store: `run_host` passes the file-backed `FileBackend` through
    /// [`ServeHost::with_secrets`]; `None` on a host built without one (tests).
    secrets: Option<Arc<PluginSecrets>>,
    /// The host's in-process app link for agent tools (built lazily on first use).
    app_link: OnceLock<Arc<dyn crate::agent::ports::AppLinkPort>>,
    /// The host→desktop `Ask` hub shared with the control listener (`ownership.request`).
    ask_hub: Arc<crate::control::server::AskHub>,
}

impl std::fmt::Debug for ServeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServeHost")
            .field("label", &crate::serve::SERVE_LABEL)
            .field("data_dir", &"<data>")
            .field("vault", &"<vault>")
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

    /// [`ServeHost::new`] with a secret store: `run_host` passes the host's `FileBackend` here
    /// (tests use it too).
    pub fn with_secrets(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: PluginSecrets,
    ) -> Result<Self, AppError> {
        Self::build(data_dir, vault, settings, Some(Arc::new(secrets)))
    }

    fn build(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: Option<Arc<PluginSecrets>>,
    ) -> Result<Self, AppError> {
        let identity =
            crate::spawn_identity::resolve_host_identity(&data_dir).map_err(AppError::Refused)?;
        Self::build_with(data_dir, vault, settings, secrets, identity)
    }

    fn build_with(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: Option<Arc<PluginSecrets>>,
        identity: Option<crate::spawn_identity::SpawnIdentity>,
    ) -> Result<Self, AppError> {
        // The host identity is pinned: one process, one data dir, never copied between
        // machines; a container recreate or image upgrade must not rotate `<data-dir>/device-id`
        // (SPECs/server-mode-spec.md 2.1). A host that cannot persist it refuses to start rather
        // than rotate its id across restarts.
        crate::device::identity_pinned(&data_dir)
            .map_err(|e| AppError::Io(format!("the host identity could not be stored ({e})")))?;
        // before anything opens the vault: the repository Writer keeps of it is the host's own
        crate::git::location::serve(&vault, &data_dir);
        let state = AppState::new();
        let window = state.get_or_create(crate::serve::SERVE_LABEL);
        *window.settings.write() = Some(settings);
        Ok(Self {
            inner: Arc::new(ServeHostInner {
                data_dir,
                vault,
                identity,
                state,
                indices: IndexRegistry::default(),
                features: RwLock::new(None),
                secrets,
                app_link: OnceLock::new(),
                ask_hub: Arc::new(crate::control::server::AskHub::default()),
            }),
        })
    }

    /// A host with an explicitly chosen spawn identity, for tests of the container-mode host
    /// without the image's uid/capabilities.
    #[cfg(test)]
    pub(crate) fn with_spawn_identity_for_tests(
        data_dir: PathBuf,
        vault: PathBuf,
        settings: Settings,
        secrets: Option<PluginSecrets>,
        identity: Option<crate::spawn_identity::SpawnIdentity>,
    ) -> Result<Self, AppError> {
        Self::build_with(data_dir, vault, settings, secrets.map(Arc::new), identity)
    }

    /// The one composition of the host's features, for `writer serve` and its tests: what the
    /// settings say is applied (after `features::boot`, which may have switched a crashed feature
    /// off), then the features this host runs are started. A host with no settings, or that cannot
    /// give them to its agents, does not start: nothing would then say what is switched off.
    pub fn start_features(&self, boot: Boot) -> Result<Arc<Features>, String> {
        let features = Arc::new(Features::new(
            boot,
            crate::features::registry().to_vec(),
            HostKind::Host,
        ));
        if let Some(line) = features.containment.recovery().notice() {
            eprintln!("writer serve: {line}");
        }
        self.set_features(Arc::clone(&features));
        self.with_settings(|settings| {
            // before any feature starts a child
            self.publish_settings(settings)?;
            crate::features::apply_settings_host(settings);
            crate::features::install_roots(self, &features, settings);
            Ok(features)
        })
        .ok_or_else(|| "the host settings are not loaded".to_string())?
    }

    /// Writes the copy of the settings the agent children read (`settings_snapshot`).
    fn publish_settings(&self, settings: &Settings) -> Result<(), String> {
        let dir = crate::spawn_identity::child_readable_dir(
            self.inner.identity.as_ref(),
            &self.inner.data_dir,
        )?;
        let facts = crate::settings_snapshot::HostFacts {
            data_dir: self.inner.data_dir.clone(),
            own_user: self.inner.identity.is_some(),
            no_scripts: crate::pysandbox::on_host::note(
                &self.inner.data_dir,
                self.inner.identity.as_ref(),
            ),
        };
        crate::settings_snapshot::write(&dir, facts, settings)
    }

    /// The composition root's runtime, once composed.
    pub fn set_features(&self, features: Arc<Features>) {
        *self.inner.features.write() = Some(features);
    }

    /// The host's injected-credentials port: reads the stored Claude login from the secret store
    /// and never touches the process environment.
    pub fn credentials_port(&self) -> Arc<dyn crate::agent::ports::CredentialsPort> {
        Arc::new(crate::serve::agents::HostCredentials::new(
            self.inner.secrets.clone(),
        ))
    }

    /// The shell gate source of the host: both modes protect the data dir (`SPECs/server-mode-
    /// spec.md` §5.4); container mode also uses the child HOME `/data/agents/home` and the
    /// agent bin dir, while a bare-machine host keeps the desktop HOME and has no agent bin dir.
    pub fn gate_source(&self) -> Arc<dyn crate::agent::shell_gate::GateSource> {
        Arc::new(crate::agent::gate_source::DiskGateSource::of_the_host(
            self.inner.identity.clone(),
            self.inner.data_dir.clone(),
        ))
    }

    /// The host's secret store shared for a host port (the agent `CredentialsPort`).
    pub fn secrets_shared(&self) -> Option<Arc<PluginSecrets>> {
        self.inner.secrets.clone()
    }

    /// The host→desktop `Ask` hub shared with the control listener (`ownership.request`).
    pub fn ask_hub(&self) -> Arc<crate::control::server::AskHub> {
        Arc::clone(&self.inner.ask_hub)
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

    /// This host as its agents' tools see it.
    pub(super) fn ipc_host(&self) -> Arc<dyn IpcHost> {
        Arc::new(ServeLinkHost {
            inner: Arc::downgrade(&self.inner),
            secrets: self.inner.secrets.clone(),
        })
    }

    /// The app-link port for agent sessions: Writer's in-process tools dispatch through the same
    /// `ipc::Host`/`Dispatcher` (and the same registry) the socket uses, without Tauri.
    fn app_link(&self) -> Option<Arc<dyn crate::agent::ports::AppLinkPort>> {
        if let Some(port) = self.inner.app_link.get() {
            return Some(Arc::clone(port));
        }
        let link_host = self.ipc_host();
        let registry = crate::ipc::Registry::new(crate::features::ipc_commands());
        let dispatcher = Arc::new(crate::ipc::server::Dispatcher::new(registry, link_host));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("host-app-link")
            .build()
            .ok()?;
        let port: Arc<dyn crate::agent::ports::AppLinkPort> = Arc::new(HostAppLink {
            dispatcher,
            runtime,
        });
        let _ = self.inner.app_link.set(Arc::clone(&port));
        Some(self.inner.app_link.get().cloned().unwrap_or(port))
    }
}

/// The `ipc::Host` adapter for the host's in-process agent calls: holds only a weak reference to
/// the host so the dispatcher stored on the host never keeps it alive.
struct ServeLinkHost {
    inner: Weak<ServeHostInner>,
    secrets: Option<Arc<PluginSecrets>>,
}

impl ServeLinkHost {
    fn host(&self) -> Option<ServeHost> {
        self.inner.upgrade().map(|inner| ServeHost { inner })
    }
}

impl IpcHost for ServeLinkHost {
    fn app_version(&self) -> String {
        crate::version::build_version().to_string()
    }

    fn open_vaults(&self) -> Vec<PathBuf> {
        self.host()
            .map(|h| h.inner.state.open_roots())
            .unwrap_or_default()
    }

    fn feature_live(&self, id: &str) -> bool {
        self.host()
            .is_some_and(|h| crate::features::is_live_host(&h, id))
    }

    fn command_panicked(&self, feature: Option<&'static str>) {
        if let (Some(id), Some(host)) = (feature, self.host()) {
            crate::features::fail_ipc_command_host(&host, id);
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
        self.secrets.as_deref()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        self.inner.upgrade().map(|i| i.data_dir.clone())
    }

    fn feature_host(&self) -> Option<Arc<dyn crate::features::host::Host>> {
        self.host()?.feature_host()
    }

    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.inner.upgrade().and_then(|i| i.identity.clone())
    }

    fn points(&self) -> Option<crate::features::points::Points> {
        self.host()
            .and_then(|h| h.features_arc().map(|f| f.points.clone()))
    }

    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        self.host()
            .and_then(|h| crate::ipc::chat::python_spawner(h.features_arc().as_deref()))
    }

    fn chat(&self, chat_id: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        self.host()
            .and_then(|h| crate::ipc::chat::live_chat(h.features_arc().as_deref(), chat_id))
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        self.host().and_then(|h| {
            crate::ipc::chat::live_chat_for_session(h.features_arc().as_deref(), session)
        })
    }

    fn control_call(
        &self,
        command: &str,
        args: &crate::control::protocol::ControlArgs,
    ) -> Option<Result<Value, IpcError>> {
        self.host()
            .and_then(|h| crate::features::control_call(&h, command, args))
    }
}

/// The Tauri-free app link: each call blocks its own tool thread (never a runtime worker) on the
/// dispatcher's `call_in_app`, the same entry the desktop's `DirectLink` uses.
struct HostAppLink {
    dispatcher: Arc<crate::ipc::server::Dispatcher>,
    runtime: tokio::runtime::Runtime,
}

impl crate::agent::ports::AppLinkPort for HostAppLink {
    fn link(&self, call: crate::agent::ports::InAppCall) -> Arc<dyn crate::cli::AppLink> {
        Arc::new(crate::ipc::server::DirectLink {
            dispatcher: Arc::clone(&self.dispatcher),
            runtime: self.runtime.handle().clone(),
            caller: crate::ipc::InAppCaller {
                chat: call.chat,
                tool_call: call.tool_call,
            },
            alive: call.alive,
        })
    }
}

impl Host for ServeHost {
    fn app_data_dir(&self) -> Option<PathBuf> {
        Some(self.inner.data_dir.clone())
    }

    fn app_version(&self) -> String {
        crate::version::build_version().to_string()
    }

    fn setting(&self, label: &str, key: &str) -> Option<ConfigValue> {
        let window = self.inner.state.get(label)?;
        let settings = window.settings.read();
        // the settings of a feature this host does not run are not in its schema: whoever still
        // reads one gets the default the feature's own schema says
        settings
            .as_ref()?
            .get(key)
            .cloned()
            .or_else(|| crate::config::schema_default(key))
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
        self.inner.secrets.as_deref()
    }

    fn skills_bundle_home(&self) -> Option<PathBuf> {
        // Agent-readable artifacts live outside the 0700 data dir (SPECs/server-mode-spec.md §5.1):
        // the bundle under `<data>/../agents/skills` (`/data/agents/skills` in the image).
        // On a bare machine the agents run as the host's own user: the data dir, as on the desktop.
        Some(match &self.inner.identity {
            Some(identity) => identity.skills_dir.clone(),
            None => self.inner.data_dir.clone(),
        })
    }

    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.inner.identity.clone()
    }

    fn settings_snapshot(&self) -> Option<PathBuf> {
        let dir = crate::spawn_identity::child_readable_root(
            self.inner.identity.as_ref(),
            &self.inner.data_dir,
        );
        Some(dir.join(crate::settings_snapshot::SNAPSHOT_FILE))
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

    fn ask_device(
        &self,
        device_id: &str,
        cmd: &str,
        args: serde_json::Value,
        timeout: std::time::Duration,
        cancel: &crate::features::scope::CancelToken,
    ) -> Result<serde_json::Value, String> {
        // a note may still name the id the desktop had before its host name changed
        let device_id = match self.app_data_dir() {
            Some(dir) => crate::control::devices::current_id(&dir, device_id)
                .map_err(|_| "failed:the device store is unavailable".to_string())?,
            None => device_id.to_string(),
        };
        self.inner
            .ask_hub
            .ask_cancellable(&device_id, cmd, args, timeout, &|| cancel.is_cancelled())
            .map_err(|e| e.to_host_error())
    }

    fn app_link_port(&self) -> Option<Arc<dyn crate::agent::ports::AppLinkPort>> {
        self.app_link()
    }

    fn write_global_setting(&self, key: &str, value: ConfigValue) -> Result<(), String> {
        self.write_global_settings(&[(key.to_string(), value)])
    }

    fn write_global_settings(&self, entries: &[(String, ConfigValue)]) -> Result<(), String> {
        self.change_globals(|_| entries.to_vec())
    }

    fn update_global_setting(
        &self,
        key: &str,
        change: &mut dyn FnMut(Option<&ConfigValue>) -> Option<ConfigValue>,
    ) -> Result<(), String> {
        self.change_globals(|settings| {
            change(settings.get_global_or_default(key))
                .map(|value| (key.to_string(), value))
                .into_iter()
                .collect()
        })
    }
}

impl ServeHost {
    /// The one write of the host's settings: `entries` are decided and written under one lock, then
    /// applied once.
    fn change_globals(
        &self,
        entries: impl FnOnce(&Settings) -> Vec<(String, ConfigValue)>,
    ) -> Result<(), String> {
        let window = self
            .inner
            .state
            .get(crate::serve::SERVE_LABEL)
            .ok_or_else(|| "the host workspace is not open".to_string())?;
        let (entries, published) = {
            let mut guard = window.settings.write();
            let settings = guard
                .as_mut()
                .ok_or_else(|| "the host settings are not loaded".to_string())?;
            let entries = entries(settings);
            if entries.is_empty() {
                return Ok(());
            }
            settings
                .set_globals(&entries)
                .map_err(|e| format!("the setting could not be written ({})", e.kind()))?;
            // under the lock, so the copy is never older than the settings
            (entries, self.publish_settings(settings))
        };
        // apply and reconcile outside the settings lock
        if let Ok(fresh) = Settings::new_with_schema(self.inner.data_dir.clone(), HostKind::Host) {
            crate::features::apply_settings_host(&fresh);
        }
        if let Some(features) = self.features_arc() {
            for (key, _) in &entries {
                crate::features::lifecycle::settings_written(&features, self, key);
            }
        }
        // the change holds here; the agents' commands are refused until a copy is written again
        published
    }
}

impl IpcHost for ServeHost {
    fn app_version(&self) -> String {
        crate::version::build_version().to_string()
    }

    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.inner.identity.clone()
    }

    fn open_vaults(&self) -> Vec<PathBuf> {
        self.inner.state.open_roots()
    }

    fn feature_live(&self, id: &str) -> bool {
        crate::features::is_live_host(self, id)
    }

    fn feature_recovery(&self) -> crate::features::runtime::Recovery {
        self.features_arc()
            .map(|f| f.containment.recovery())
            .unwrap_or_default()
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
        self.inner.secrets.as_deref()
    }

    /// Asked at every call: a feature that was switched on after the start declares its own then.
    fn declared_host_secrets(&self) -> Vec<String> {
        crate::features::declared_host_keys(self)
    }

    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.inner.data_dir.clone())
    }

    fn points(&self) -> Option<crate::features::points::Points> {
        self.features_arc().map(|f| f.points.clone())
    }

    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        crate::ipc::chat::python_spawner(self.features_arc().as_deref())
    }

    fn chat(&self, chat_id: &str) -> Option<Arc<dyn ChatHandle>> {
        crate::ipc::chat::live_chat(self.features_arc().as_deref(), chat_id)
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn ChatHandle>> {
        crate::ipc::chat::live_chat_for_session(self.features_arc().as_deref(), session)
    }

    fn control_call(
        &self,
        command: &str,
        args: &crate::control::protocol::ControlArgs,
    ) -> Option<Result<Value, IpcError>> {
        crate::features::control_call(self, command, args)
    }

    fn pending_secret_names(&self) -> Vec<String> {
        crate::features::pending_secret_names(self)
    }

    fn pending_secret_targets(&self, name: &str) -> Vec<(String, String, Option<String>)> {
        crate::features::pending_secret_targets(self, name)
    }

    fn answer_agent_secret(&self, name: &str) -> bool {
        crate::features::answer_secret(self, name)
    }

    fn control_chat_sessions(&self) -> Option<Arc<crate::agent::session::AgentSessions>> {
        crate::features::control_chat_sessions(self)
    }

    fn existing_chat_sessions(&self) -> Option<Arc<crate::agent::session::AgentSessions>> {
        crate::ipc::chat::agent_sessions(self.features_arc().as_deref())
    }

    fn host_workspace_state(&self, label: &str) -> Option<Arc<crate::state::WorkspaceState>> {
        self.inner.state.get(label)
    }

    fn feature_host(&self) -> Option<Arc<dyn crate::features::host::Host>> {
        Some(Arc::new(self.clone()))
    }
}
