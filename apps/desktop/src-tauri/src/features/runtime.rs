//! The Tauri-free feature runtime owned by the composition root (SPECs/server-mode-spec.md 2.2,
//! ADR 2026-12-22 "run Writer headless as a self-hosted server..."): the containment state, the
//! started features and their owning scopes, the points registry and the boot report from the
//! previous launch. One [`Features`] value per process; the desktop manages it into Tauri
//! (`Arc<Features>`), the headless host owns it directly.

use super::lifecycle::Settle;
use super::points::Points;
use super::scope::FeatureScope;
use super::{recovery, Boundary, Failure, Feature, HostKind, Manifest, Status};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::AtomicU64;

/// What startup read from the last run and decided; handed to [`Features::new`].
pub struct Boot {
    pub(crate) files: Option<recovery::Files>,
    pub(crate) safe_mode: bool,
    pub(crate) crashed: Vec<recovery::Disable>,
}

impl Boot {
    /// No markers, no safe mode (tests, and the mock-runtime apps).
    pub fn none() -> Self {
        Self {
            files: None,
            safe_mode: false,
            crashed: Vec::new(),
        }
    }

    pub(crate) fn from_parts(
        files: Option<recovery::Files>,
        safe_mode: bool,
        crashed: Vec<recovery::Disable>,
    ) -> Self {
        Self {
            files,
            safe_mode,
            crashed,
        }
    }
}

/// The features this launch turned off by itself, because of how the last runs ended.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Recovery {
    pub safe_mode: bool,
    pub crash_disabled: Vec<String>,
}

impl Recovery {
    /// Why feature `id` is off although the user did not turn it off.
    pub fn reason(&self, id: &str) -> Option<&'static str> {
        if self.safe_mode {
            Some("safe mode: restart the server")
        } else if self.crash_disabled.iter().any(|c| c == id) {
            Some("off after a crash")
        } else {
            None
        }
    }

    /// The one line a host prints at start, when there is something to say.
    pub fn notice(&self) -> Option<String> {
        if self.safe_mode {
            return Some("safe mode, every feature is off: restart the server".into());
        }
        (!self.crash_disabled.is_empty())
            .then(|| format!("off after a crash: {}", self.crash_disabled.join(", ")))
    }
}

/// Per-app containment state (managed): failed features, the marker stacks and the recovery report.
pub struct Containment {
    files: Option<recovery::Files>,
    pid: u32,
    safe_mode: bool,
    crashed: Vec<recovery::Disable>,
    failures: Mutex<BTreeMap<String, Failure>>,
    /// Leaks per feature after a stop (`lifecycle::STRIKE_LIMIT` fail it for the session).
    pub(crate) strikes: Mutex<BTreeMap<String, u32>>,
    /// Close hooks per feature that have started and not finished (an overrun one included): the
    /// exit does not start the feature's own exit hook while one is still going.
    closing: Mutex<BTreeMap<String, u32>>,
    /// Open `inside` markers, innermost last; the file holds the innermost.
    inside: Mutex<Vec<(u64, recovery::Marker)>>,
    /// Set by [`Self::begin_shutdown`]: no marker is written from then on.
    stopping: std::sync::atomic::AtomicBool,
    active: Mutex<Vec<recovery::Active>>,
    next_token: AtomicU64,
    ready: std::sync::atomic::AtomicBool,
}

impl Containment {
    fn new(boot: Boot) -> Self {
        Self {
            files: boot.files,
            pid: std::process::id(),
            safe_mode: boot.safe_mode,
            crashed: boot.crashed,
            failures: Mutex::new(BTreeMap::new()),
            strikes: Mutex::new(BTreeMap::new()),
            closing: Mutex::new(BTreeMap::new()),
            inside: Mutex::new(Vec::new()),
            stopping: std::sync::atomic::AtomicBool::new(false),
            active: Mutex::new(Vec::new()),
            next_token: AtomicU64::new(0),
            ready: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn is_failed(&self, id: &str) -> bool {
        self.failures.lock().contains_key(id)
    }

    pub fn is_safe_mode(&self) -> bool {
        self.safe_mode
    }

    /// What startup turned off by itself, for a host with no window to show it in.
    pub fn recovery(&self) -> Recovery {
        Recovery {
            safe_mode: self.safe_mode,
            crash_disabled: self.crashed.iter().map(|d| d.id.clone()).collect(),
        }
    }

    /// The leak strikes counted against the feature (tests of a stop that must leave nothing).
    #[cfg(test)]
    pub(crate) fn strikes_of(&self, id: &str) -> u32 {
        self.strikes.lock().get(id).copied().unwrap_or(0)
    }

    /// Counts a leak against the feature; returns its strikes so far.
    pub(crate) fn strike(&self, id: &str) -> u32 {
        let mut strikes = self.strikes.lock();
        let n = strikes.entry(id.to_string()).or_insert(0);
        *n += 1;
        *n
    }

    /// The user turned the feature back on: its failure and its strikes are forgotten.
    pub(crate) fn forget(&self, id: &str) {
        self.failures.lock().remove(id);
        self.strikes.lock().remove(id);
    }

    /// A close hook of the feature started (counted until [`Self::close_hook_ended`]).
    pub(crate) fn close_hook_started(&self, id: &str) {
        *self.closing.lock().entry(id.to_string()).or_insert(0) += 1;
    }

    pub(crate) fn close_hook_ended(&self, id: &str) {
        let mut closing = self.closing.lock();
        if let Some(n) = closing.get_mut(id) {
            *n -= 1;
            if *n == 0 {
                closing.remove(id);
            }
        }
    }

    /// Is a close hook of the feature still going?
    pub(crate) fn is_closing(&self, id: &str) -> bool {
        self.closing.lock().contains_key(id)
    }

    pub(crate) fn record(&self, id: &str, boundary: &str) {
        self.failures.lock().insert(
            id.to_string(),
            Failure {
                id: id.to_string(),
                boundary: boundary.to_string(),
                at: recovery::now_ms(),
            },
        );
    }

    pub(crate) fn enter(&self, id: &str, boundary: &Boundary) -> u64 {
        let token = self
            .next_token
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let marker = recovery::Marker {
            id: id.to_string(),
            boundary: boundary.name(),
            pid: self.pid,
            at: recovery::now_ms(),
            setting: boundary.setting(),
            run: recovery::run_id().to_string(),
        };
        let mut stack = self.inside.lock();
        if let Some(files) = self.marker_files() {
            files.write_inside(&marker);
        }
        stack.push((token, marker));
        token
    }

    pub(crate) fn leave(&self, token: u64) {
        let mut stack = self.inside.lock();
        stack.retain(|(t, _)| *t != token);
        if let Some(files) = self.marker_files() {
            match stack.last() {
                Some((_, outer)) => files.write_inside(outer),
                None => files.clear_inside(),
            }
        }
    }

    pub(crate) fn set_active(&self, id: &str, setting: &str) {
        let mut list = self.active.lock();
        list.retain(|a| !(a.id == id && a.setting.as_deref() == Some(setting)));
        list.push(recovery::Active {
            id: id.to_string(),
            pid: self.pid,
            at: recovery::now_ms(),
            setting: Some(setting.to_string()),
            run: recovery::run_id().to_string(),
        });
        if let Some(files) = &self.files {
            files.write_active(&list);
        }
    }

    /// Where the `inside` marker goes; nowhere once the shutdown began.
    fn marker_files(&self) -> Option<&recovery::Files> {
        let stopping = self.stopping.load(std::sync::atomic::Ordering::SeqCst);
        self.files.as_ref().filter(|_| !stopping)
    }

    /// The user or the supervisor asked this process to stop. A kill from here on (a second
    /// Ctrl-C, the end of Docker's grace period) is not a crash of the feature whose exit hook was
    /// running, so the marker goes and none is written again. A panic in a hook is still caught.
    pub(crate) fn begin_shutdown(&self) {
        let _stack = self.inside.lock();
        self.stopping
            .store(true, std::sync::atomic::Ordering::SeqCst);
        self.clean_exit();
    }

    /// A clean exit: nothing is live any more.
    pub(crate) fn clean_exit(&self) {
        self.active.lock().clear();
        if let Some(files) = &self.files {
            files.write_active(&[]);
            files.clear_inside();
        }
    }

    pub fn status(&self) -> Status {
        Status {
            safe_mode: self.safe_mode,
            crash_disabled: self.crashed.clone(),
            failures: self.failures.lock().values().cloned().collect(),
            started: Vec::new(),
            busy: Vec::new(),
        }
    }

    /// This launch got far enough (`features::mark_ready_host`): the startup counter resets.
    pub(crate) fn mark_ready(&self) {
        if self.ready.swap(true, std::sync::atomic::Ordering::AcqRel) {
            return;
        }
        if let Some(files) = &self.files {
            files.write_failed_startups(0);
        }
    }

    pub(crate) fn forget_failed_startups(&self) {
        if let Some(files) = &self.files {
            files.write_failed_startups(0);
        }
    }
}

/// One started feature and its scope.
pub(crate) struct Live {
    pub(crate) feature: &'static dyn Feature,
    pub(crate) id: String,
    pub(crate) scope: FeatureScope,
}

/// Every registered feature and the ones that are started now, in start order.
pub struct Running {
    pub(crate) all: Vec<&'static dyn Feature>,
    /// The manifest of each of `all`, parsed once here: liveness is asked on every gated call.
    pub(crate) manifests: Vec<Option<Manifest>>,
    pub(crate) started: Mutex<Vec<Live>>,
    /// Serialises start and stop.
    pub(crate) toggle: Mutex<()>,
    pub(crate) settle: Mutex<Settle>,
}

impl Running {
    pub(crate) fn new(all: Vec<&'static dyn Feature>) -> Self {
        Self {
            manifests: all.iter().map(|f| manifest_of(*f)).collect(),
            all,
            started: Mutex::new(Vec::new()),
            toggle: Mutex::new(()),
            settle: Mutex::new(Settle::default()),
        }
    }

    pub(crate) fn is_started(&self, id: &str) -> bool {
        self.started.lock().iter().any(|l| l.id == id)
    }

    /// The cached manifest of feature `id`.
    pub(crate) fn manifest(&self, id: &str) -> Option<&Manifest> {
        self.manifests.iter().flatten().find(|m| m.id == id)
    }

    /// The started features, in start order.
    pub(crate) fn features(&self) -> Vec<&'static dyn Feature> {
        self.started.lock().iter().map(|l| l.feature).collect()
    }

    pub(crate) fn scope(&self, id: &str) -> Option<FeatureScope> {
        self.started
            .lock()
            .iter()
            .find(|l| l.id == id)
            .map(|l| l.scope.clone())
    }
}

pub(crate) fn manifest_of(f: &dyn Feature) -> Option<Manifest> {
    f.manifest().ok()
}

/// The Tauri-free runtime of the built-in features: containment, the started scopes, the points
/// registry and the startup boot report. Owned by the composition root.
pub struct Features {
    pub(crate) containment: Containment,
    pub(crate) running: Running,
    pub(crate) points: Points,
    /// The launch's boot report (safe mode, crash-disabled settings).
    #[allow(dead_code)]
    pub(crate) boot: Boot,
    /// Which host composed these features: the live lifecycle gates starts and stops on it
    /// (`HostKind::runs_feature`), the same rule `plan` uses at launch.
    pub(crate) host_kind: HostKind,
}

impl Features {
    pub fn new(boot: Boot, all: Vec<&'static dyn Feature>, host_kind: HostKind) -> Self {
        let containment = Containment::new(Boot {
            files: boot.files.clone(),
            safe_mode: boot.safe_mode,
            crashed: boot.crashed.clone(),
        });
        let running = Running::new(all);
        Self {
            containment,
            running,
            points: Points::default(),
            boot,
            host_kind,
        }
    }

    #[allow(dead_code)]
    pub fn safe_mode(&self) -> bool {
        self.containment.is_safe_mode()
    }

    #[allow(dead_code)]
    pub fn is_failed(&self, id: &str) -> bool {
        self.containment.is_failed(id)
    }

    pub fn all(&self) -> &[&'static dyn Feature] {
        &self.running.all
    }
}
