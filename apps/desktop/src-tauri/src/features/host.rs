//! The host port a built-in feature's hooks receive (SPECs/server-mode-spec.md 2.2, ADR
//! 2026-12-22 "run Writer headless as a self-hosted server...").
//!
//! One Tauri-free port keeps the feature registry, lifecycle and hook signatures independent of
//! Tauri: `TauriHost<R>` (desktop) wraps an `AppHandle<R>`, and the headless host (`ServeHost`,
//! later phase) implements the same methods from its data dir and settings. The named methods
//! below are the facts feature hooks actually read; the temporary bridge for feature glue whose
//! runtime assembly has not yet been extracted is [`tauri_app`], which downcasts only to
//! `TauriHost<R>` (a non-Tauri host cannot expose a Tauri handle) and fails closed in
//! `with_tauri_app!`.

use super::points::Points;
use super::runtime::Features;
use super::Manifest;
use crate::config::ConfigValue;
use crate::plugin_secrets::PluginSecrets;
use crate::state::{AppState, IndexRegistry, WorkspaceState};
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Which host is composing the features (spec 2.2): the desktop app or the headless host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKind {
    Desktop,
    Host,
}

/// Set (to `1`) in the environment of every child a headless host starts for a chat
/// (`agent::env::with_vault`), so a `writer` command or `writer mcp` run there follows the host's
/// rules too. It can only make a process stricter, and a child has none of the host's rights to
/// lose: the host process itself never relies on it.
pub const HOST_ENV: &str = "WRITER_HOST";

#[cfg(test)]
thread_local! {
    static RUNNING: std::cell::Cell<HostKind> = const { std::cell::Cell::new(HostKind::Desktop) };
}

/// Makes this test's thread (and no other) a headless host's until it is dropped.
#[cfg(test)]
pub(crate) struct HostGuard(HostKind);

#[cfg(test)]
impl HostGuard {
    pub(crate) fn host() -> Self {
        Self(RUNNING.replace(HostKind::Host))
    }

    /// `f` for another thread, run there as the kind this thread has now.
    pub(crate) fn carried<T>(f: impl FnOnce() -> T) -> impl FnOnce() -> T {
        let kind = RUNNING.get();
        move || {
            let _kind = Self(RUNNING.replace(kind));
            f()
        }
    }
}

#[cfg(test)]
impl Drop for HostGuard {
    fn drop(&mut self) {
        RUNNING.set(self.0);
    }
}

impl HostKind {
    /// The kind of this process: the headless host (`writer serve`, marked once at startup by
    /// `device::set_host_mode`) or a child it started for a chat ([`HOST_ENV`]); the desktop
    /// otherwise. What code with no host in hand asks before it trusts what a vault says (spec 5.4).
    #[cfg(not(test))]
    pub fn running() -> HostKind {
        static CHILD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if crate::device::host_mode()
            || *CHILD.get_or_init(|| Self::is_child(std::env::var_os(HOST_ENV).as_deref()))
        {
            HostKind::Host
        } else {
            HostKind::Desktop
        }
    }

    /// In tests: this thread's kind ([`HostGuard`]), never the process-wide mark other tests set.
    #[cfg(test)]
    pub fn running() -> HostKind {
        RUNNING.get()
    }

    /// Does this value of [`HOST_ENV`] mark a child of a headless host?
    pub(crate) fn is_child(value: Option<&std::ffi::OsStr>) -> bool {
        value.is_some_and(|v| v == "1")
    }

    /// What a refusal says about turning `what` ("it", a parent's name) on, a switch of the Settings
    /// page `page`: a server has no page to point at, only the config file of its owner. The one
    /// wording.
    pub fn turn_on(self, what: &str, page: &str) -> String {
        match self {
            HostKind::Desktop => format!("turn {what} on in Writer's Settings > {page}"),
            HostKind::Host => {
                format!("only the server's owner can turn {what} on, in its config file")
            }
        }
    }

    /// May `manifest` run on this host (SPECs/server-mode-spec.md 2.2)? The desktop skips a
    /// `hostOnly` feature even when its switch is on; the host runs only `host: true` features.
    /// A nested feature runs only where its parent runs (ADR 2026-12-02: a child is live only
    /// while its parent is), so on the host a `host: true` child of a parent without `host: true`
    /// is not run, and on the desktop a child of a `hostOnly` parent is not. The one rule, read by
    /// both `plan` and the live `reconcile_locked`.
    pub fn runs_feature(self, manifest: &Manifest, all: &[Manifest]) -> bool {
        let fits = |m: &Manifest| match self {
            HostKind::Desktop => !m.host_only,
            HostKind::Host => m.host,
        };
        if !fits(manifest) {
            return false;
        }
        manifest
            .parent
            .as_deref()
            .and_then(|parent| all.iter().find(|m| m.id == parent))
            .is_none_or(fits)
    }

    /// One info line when a switched-on feature is skipped on the host (spec 2.2): the feature id
    /// and, when the reason is its parent, the parent id only (never a path or a payload). The
    /// desktop logs nothing for a skipped `hostOnly` feature.
    pub fn log_skipped(self, manifest: &Manifest, all: &[Manifest]) {
        if self != HostKind::Host {
            return;
        }
        if !manifest.host {
            log::info!(
                "feature {} skipped on the host: it is not a host feature",
                manifest.id
            );
        } else if let Some(parent) = manifest
            .parent
            .as_deref()
            .and_then(|id| all.iter().find(|m| m.id == id))
            .filter(|p| !p.host)
        {
            log::info!(
                "feature {} skipped on the host: its parent {} is not a host feature",
                manifest.id,
                parent.id
            );
        }
    }
}

/// What `writer serve` starts with its default settings, in registry order: the one list every test
/// of the host's plan reads. Written by hand, never made from the manifests, so a feature that
/// joins or leaves the plan by accident fails them. (`gateway` is off by default.)
#[cfg(test)]
pub(crate) const SHIPPED_HOST_PLAN: &[&str] = &[
    "agent",
    "bases",
    "charts",
    "code-files",
    "dataview",
    "excalidraw",
    "git",
    "icons",
    "lint",
    "opencode",
    "python",
    "skills",
    "spellcheck",
    "tasks",
];

/// What feature hooks may ask of the host that runs them. All methods are Tauri-free; a
/// Tauri-free core receives this as `&dyn Host`, never an `AppHandle`. `Any` lets [`tauri_app`]
/// downcast to `TauriHost<R>`; it is not a way for a host to hand out a Tauri handle.
pub trait Host: Send + Sync + Any {
    /// The app data folder (where the bundle, settings and caches live).
    fn app_data_dir(&self) -> Option<PathBuf>;
    /// The host's reported app version.
    #[allow(dead_code)] // read by feature hooks ported to Host in the headless host phase
    fn app_version(&self) -> String;
    /// One setting of the window `label`, read through the settings layer: `None` when the window
    /// is not open, has no settings layer, or the key is unknown; a known key's default is
    /// returned when unset. Feature switches are global: read them with [`Host::global_setting`].
    #[allow(dead_code)] // read by feature hooks ported to Host in the headless host phase
    fn setting(&self, label: &str, key: &str) -> Option<ConfigValue>;
    /// One globally-scoped setting (`scope: global`, the feature kill switches), the schema
    /// default when unset; `None` when the settings are not loaded or the key has no default.
    /// On the desktop it reads the `main` window's settings layer (it needs that window's state;
    /// every global write reloads every open window's layer, so it stays current while `main` is
    /// open; without `main` it returns `None` and callers use the manifest default); a headless
    /// host reads its own settings layer.
    fn global_setting(&self, key: &str) -> Option<ConfigValue>;
    /// The workspace root of `label`, when it has one.
    #[allow(dead_code)] // read by feature hooks ported to Host in the headless host phase
    fn workspace_root(&self, label: &str) -> Option<PathBuf>;
    /// Every open window that has a workspace root, sorted by label.
    fn open_windows(&self) -> Vec<(String, PathBuf)>;
    /// Emits an event to the window `label` (desktop) or to the host's subscribers.
    fn emit_to(&self, label: &str, event: &str, payload: serde_json::Value);
    /// Emits an event to every window (desktop) or to the host's subscribers.
    fn emit(&self, event: &str, payload: serde_json::Value);
    /// The feature points registry (None before the features are composed).
    fn points(&self) -> Option<Points> {
        self.features().map(|f| f.points.clone())
    }
    /// The composition root's feature runtime (None before the features are composed). Must be
    /// the same runtime the lifecycle was given: a failure's scope is released on the runtime
    /// that recorded it.
    fn features(&self) -> Option<Arc<Features>>;
    /// The host's secret store (the desktop Keychain document); None on a test host without one.
    #[allow(dead_code)] // read by feature hooks ported to Host in the headless host phase
    fn secrets(&self) -> Option<&PluginSecrets> {
        None
    }
    /// The secret store of a server that keeps its own secrets encrypted too (`host_secret`); `None`
    /// where they are private files.
    fn encrypted_secrets(&self) -> Option<Arc<PluginSecrets>> {
        None
    }
    /// Where the host keeps Writer's skill bundle (`managed_skills::ensure_bundle`); None when
    /// the host has no such folder (a bare test app).
    fn skills_bundle_home(&self) -> Option<PathBuf> {
        None
    }
    /// The host's spawn identity for agent children (SPECs/server-mode-spec.md §5.3–5.4):
    /// `None` on the desktop (children run as the user starts them); `Some` on a server that has
    /// folders for its agents: those, their environment and what keeps them from its secrets.
    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        None
    }
    /// The copy of this host's settings its agent children read (`settings_snapshot`); `None` on the
    /// desktop, whose children read its config file.
    fn settings_snapshot(&self) -> Option<PathBuf> {
        None
    }
    /// A shared clone of this host (for threads and point handlers).
    fn clone_host(&self) -> Arc<dyn Host>;
    /// The per-label workspace state (`WorkspaceState`) this host owns. The desktop reads the
    /// existing `AppState` managed state; a headless host owns its own map.
    fn workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        let _ = label;
        None
    }
    /// [`Host::workspace_state`], creating an empty state for `label` when the host has one.
    fn ensure_workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        self.workspace_state(label)
    }
    /// The host's per-label vault index registry. The desktop reads the managed `IndexRegistry`;
    /// a headless host owns its own.
    fn index_registry(&self) -> Option<IndexRegistry> {
        None
    }
    /// Write one global setting through the host's normal settings path (headless host only:
    /// update the settings layer, apply it to features and reconcile switches). The desktop writes
    /// settings through its own window command; a host without writable settings refuses.
    fn write_global_setting(&self, _key: &str, _value: ConfigValue) -> Result<(), String> {
        Err("settings are read-only on this host".into())
    }
    /// Write several global settings in one host mutation, applying them once. The default
    /// writes them one by one (a host with a settings layer overrides this atomically).
    fn write_global_settings(&self, entries: &[(String, ConfigValue)]) -> Result<(), String> {
        for (key, value) in entries {
            self.write_global_setting(key, value.clone())?;
        }
        Ok(())
    }
    /// Change one global setting from what it is at that moment: `change` gets the value under the
    /// lock every settings write takes, and nothing is written when it answers `None`.
    fn update_global_setting(
        &self,
        _key: &str,
        _change: &mut dyn FnMut(Option<&ConfigValue>) -> Option<ConfigValue>,
    ) -> Result<(), String> {
        Err("settings are read-only on this host".into())
    }
    /// Ask a paired desktop device over the control channel (`ownership.request` for Matrix
    /// `/take`, SPECs/server-mode-spec.md §4.5). Errors are classified as `offline`,
    /// `timeout`, `refused:<reason>` or `failed:<reason>`. Hosts without a control listener
    /// answer `offline`.
    fn ask_device(
        &self,
        _device_id: &str,
        _cmd: &str,
        _args: serde_json::Value,
        _timeout: std::time::Duration,
        _cancel: &crate::features::scope::CancelToken,
    ) -> Result<serde_json::Value, String> {
        Err("offline".into())
    }

    /// The app-link port an agent session uses for Writer's in-process tools: the headless host
    /// serves them through its own `ipc::Host`/`Dispatcher` (`ServeHost`); `None` where the host
    /// has no such dispatcher (the desktop installs its own `AppDispatch`).
    fn app_link_port(&self) -> Option<Arc<dyn crate::agent::ports::AppLinkPort>> {
        None
    }
}

/// The text setting `key` of the window `label`, trimmed; `None` when it is unset, blank or not a
/// string. With [`host_list`] and [`host_number`] the one reader of a typed setting, on the desktop
/// and on a headless host: they read at each call, so a change in Settings needs no restart, and a
/// closed window is never brought back for a read.
pub fn host_text(host: &dyn Host, label: &str, key: &str) -> Option<String> {
    host.setting(label, key)?.text()
}

/// The list setting `key` of the window `label`; empty when it is unset or not a list.
pub fn host_list(host: &dyn Host, label: &str, key: &str) -> Vec<String> {
    host.setting(label, key)
        .map(|v| v.list())
        .unwrap_or_default()
}

/// The number setting `key` of the window `label`; `None` when it is unset or not a number. The
/// caller clamps it.
pub fn host_number(host: &dyn Host, label: &str, key: &str) -> Option<f64> {
    host.setting(label, key)?.as_f64()
}

/// The `AppHandle<R>` behind a Tauri host, or `None` on a headless/test host. Only the feature
/// impls' Tauri-side bridge uses this; the trait and lifecycle never name a Tauri type. The
/// downcast reaches only `TauriHost<R>`, so no non-Tauri host can expose a Tauri handle.
pub fn tauri_app<R: Runtime>(host: &dyn Host) -> Option<&AppHandle<R>> {
    let host: &dyn Any = host;
    host.downcast_ref::<TauriHost<R>>().map(|h| &h.app)
}

/// The desktop host: wraps the app handle and the composition root's [`Features`].
pub struct TauriHost<R: Runtime> {
    app: AppHandle<R>,
    features: Option<Arc<Features>>,
}

impl<R: Runtime> Clone for TauriHost<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            features: self.features.clone(),
        }
    }
}

impl<R: Runtime> TauriHost<R> {
    pub fn new(app: AppHandle<R>, features: Arc<Features>) -> Self {
        Self {
            app,
            features: Some(features),
        }
    }

    /// The Tauri host of an app whose features are installed.
    pub fn from_app(app: &AppHandle<R>) -> Option<Self> {
        let features = app.try_state::<Arc<Features>>();
        Some(Self::new(app.clone(), features?.inner().clone()))
    }

    /// The host seam for the workspace services, available before (or without) the feature
    /// composition root: `features()` is a snapshot taken here, so it answers `None` when no
    /// runtime is installed yet and stays `None` if one is installed later.
    pub fn for_workspace(app: &AppHandle<R>) -> Self {
        Self {
            app: app.clone(),
            features: app.try_state::<Arc<Features>>().map(|f| f.inner().clone()),
        }
    }
}

impl<R: Runtime> Host for TauriHost<R> {
    fn app_data_dir(&self) -> Option<PathBuf> {
        self.app.path().app_data_dir().ok()
    }

    fn app_version(&self) -> String {
        crate::version::build_version().to_string()
    }

    fn setting(&self, label: &str, key: &str) -> Option<ConfigValue> {
        let state = self.app.try_state::<AppState>()?;
        let window = state.get(label)?;
        let settings = window.settings.read();
        settings.as_ref()?.get(key).cloned()
    }

    fn global_setting(&self, key: &str) -> Option<ConfigValue> {
        let state = self.app.try_state::<AppState>()?;
        let window = state.get(crate::MAIN_WINDOW_LABEL)?;
        let settings = window.settings.read();
        settings.as_ref()?.get_global_or_default(key).cloned()
    }

    fn workspace_root(&self, label: &str) -> Option<PathBuf> {
        let state = self.app.try_state::<AppState>()?;
        let window = state.get(label)?;
        let root = window.workspace_root.read().clone();
        root
    }

    fn open_windows(&self) -> Vec<(String, PathBuf)> {
        let Some(state) = self.app.try_state::<AppState>() else {
            return Vec::new();
        };
        let mut labels = state.labels();
        labels.sort();
        labels
            .into_iter()
            .filter_map(|label| {
                let window = state.get(&label)?;
                let root = window.workspace_root.read().clone()?;
                Some((label, root))
            })
            .collect()
    }

    fn emit_to(&self, label: &str, event: &str, payload: serde_json::Value) {
        if let Err(e) = self.app.emit_to(label, event, payload) {
            log::warn!("could not emit {event}: {e}");
        }
    }

    fn emit(&self, event: &str, payload: serde_json::Value) {
        if let Err(e) = self.app.emit(event, payload) {
            log::warn!("could not emit {event}: {e}");
        }
    }

    fn features(&self) -> Option<Arc<Features>> {
        self.features.clone()
    }

    fn secrets(&self) -> Option<&PluginSecrets> {
        self.app.try_state::<PluginSecrets>().map(|s| s.inner())
    }

    fn skills_bundle_home(&self) -> Option<PathBuf> {
        self.app
            .try_state::<super::SkillsBundleHome>()
            .map(|h| h.0.clone())
    }

    fn clone_host(&self) -> Arc<dyn Host> {
        Arc::new(self.clone())
    }

    fn workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        self.app.try_state::<AppState>()?.get(label)
    }

    fn ensure_workspace_state(&self, label: &str) -> Option<Arc<WorkspaceState>> {
        Some(self.app.try_state::<AppState>()?.get_or_create(label))
    }

    fn index_registry(&self) -> Option<IndexRegistry> {
        self.app.try_state::<IndexRegistry>().map(|r| (*r).clone())
    }
}

#[cfg(test)]
pub(crate) mod fake_host {
    use super::*;
    use crate::config::Settings;
    use parking_lot::Mutex;
    use std::collections::{BTreeMap, HashMap};

    struct Inner {
        features: Arc<Features>,
        /// What [`Host::features`] reports instead of `features` when set (a non-conforming
        /// host: a missing runtime, or a different one).
        reported_features: Mutex<Option<Option<Arc<Features>>>>,
        data_dir: Mutex<Option<PathBuf>>,
        version: String,
        /// The global layer (schema defaults + globals), like `TauriHost`'s settings layer.
        settings: Mutex<Settings>,
        _settings_dir: tempfile::TempDir,
        /// Per-window values (`setting`), like a window's workspace overrides.
        window_settings: Mutex<HashMap<(String, String), ConfigValue>>,
        windows: Mutex<BTreeMap<String, PathBuf>>,
        events: Mutex<Vec<(Option<String>, String, serde_json::Value)>>,
        /// The per-label workspace state and index registry (the host-owned equivalent of the
        /// desktop's managed `AppState`/`IndexRegistry`).
        state: AppState,
        indices: IndexRegistry,
        /// The host spawn identity the test attaches (`None` unless a test sets one).
        spawn_identity: Mutex<Option<crate::spawn_identity::SpawnIdentity>>,
    }

    /// A Tauri-free host for lifecycle and containment tests: no app handle, no processes.
    #[derive(Clone)]
    pub struct TestHost {
        inner: Arc<Inner>,
    }

    #[allow(dead_code)]
    impl TestHost {
        pub fn new(features: Arc<Features>) -> Self {
            let dir = tempfile::tempdir().expect("test settings dir");
            let settings = Settings::new(dir.path().to_path_buf()).expect("test settings");
            Self {
                inner: Arc::new(Inner {
                    features,
                    reported_features: Mutex::new(None),
                    data_dir: Mutex::new(None),
                    version: "0.0.0-test".into(),
                    settings: Mutex::new(settings),
                    _settings_dir: dir,
                    window_settings: Mutex::new(HashMap::new()),
                    windows: Mutex::new(BTreeMap::new()),
                    events: Mutex::new(Vec::new()),
                    state: AppState::new(),
                    indices: IndexRegistry::default(),
                    spawn_identity: Mutex::new(None),
                }),
            }
        }

        pub fn with_spawn_identity(self, identity: crate::spawn_identity::SpawnIdentity) -> Self {
            *self.inner.spawn_identity.lock() = Some(identity);
            self
        }

        pub fn with_data_dir(self, dir: PathBuf) -> Self {
            *self.inner.data_dir.lock() = Some(dir);
            self
        }

        /// Makes [`Host::features`] report `reported` instead of this host's runtime.
        pub fn reporting_features(&self, reported: Option<Arc<Features>>) {
            *self.inner.reported_features.lock() = Some(reported);
        }

        pub fn set_setting(&self, label: &str, key: &str, value: ConfigValue) {
            self.inner
                .window_settings
                .lock()
                .insert((label.to_string(), key.to_string()), value);
        }

        pub fn set_global(&self, key: &str, value: ConfigValue) {
            self.inner
                .settings
                .lock()
                .set_global(key, value)
                .expect("test global setting");
        }

        pub fn set_window(&self, label: &str, root: PathBuf) {
            self.inner.windows.lock().insert(label.to_string(), root);
        }

        pub fn remove_window(&self, label: &str) {
            self.inner.windows.lock().remove(label);
        }

        pub fn emitted(&self) -> Vec<(Option<String>, String, serde_json::Value)> {
            self.inner.events.lock().clone()
        }
    }

    impl Host for TestHost {
        fn app_data_dir(&self) -> Option<PathBuf> {
            self.inner.data_dir.lock().clone()
        }

        fn app_version(&self) -> String {
            self.inner.version.clone()
        }

        fn setting(&self, label: &str, key: &str) -> Option<ConfigValue> {
            if !self.inner.windows.lock().contains_key(label) {
                return None;
            }
            if let Some(value) = self
                .inner
                .window_settings
                .lock()
                .get(&(label.to_string(), key.to_string()))
            {
                return Some(value.clone());
            }
            self.inner.settings.lock().get(key).cloned()
        }

        fn global_setting(&self, key: &str) -> Option<ConfigValue> {
            self.inner
                .settings
                .lock()
                .get_global_or_default(key)
                .cloned()
        }

        fn workspace_root(&self, label: &str) -> Option<PathBuf> {
            self.inner.windows.lock().get(label).cloned()
        }

        fn open_windows(&self) -> Vec<(String, PathBuf)> {
            self.inner
                .windows
                .lock()
                .iter()
                .map(|(l, r)| (l.clone(), r.clone()))
                .collect()
        }

        fn emit_to(&self, label: &str, event: &str, payload: serde_json::Value) {
            self.inner
                .events
                .lock()
                .push((Some(label.to_string()), event.to_string(), payload));
        }

        fn emit(&self, event: &str, payload: serde_json::Value) {
            self.inner
                .events
                .lock()
                .push((None, event.to_string(), payload));
        }

        fn features(&self) -> Option<Arc<Features>> {
            match self.inner.reported_features.lock().clone() {
                Some(reported) => reported,
                None => Some(Arc::clone(&self.inner.features)),
            }
        }

        fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
            self.inner.spawn_identity.lock().clone()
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
}
