//! The running half of the feature: which windows have a vault, the cadence of each (the pure
//! state machine is `crate::git::scheduler`), the one ticker thread and the reactions to the
//! agent's points. The commits themselves are `crate::git`; nothing here names `gix`.
//!
//! Everything that writes to a repository runs outside the state's lock, on a thread that may
//! block: the ticker, a hook's caller (the agent's `turn-started` is emitted from a blocking
//! thread) or a command through `commands::blocking`.

use crate::agent::api::{
    Baseline, FileChange, FileChangeKind, TurnBaseline, TurnFinished, TurnStarted,
    BASELINE_MAX_BYTES,
};
use crate::control::protocol::HostGitStep;
use crate::features::{lifecycle, Host};
use crate::git::api::{SyncAttention, SyncState, SYNC_ATTENTION};
use crate::git::scheduler::{Action, AgentTurn, Cadence, SyncTimer};
use crate::git::transport::Exec;
use crate::git::{self, device, ignore, state as pause_state};
use crate::told_once::ToldOnce;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The feature id (the manifest's `id`, the key of its scope, state and points).
pub const ID: &str = "git";
pub const CHANGED_EVENT: &str = "git:changed";
pub const COMMIT_AFTER: &str = "git.commit-after";
pub const AGENT_COMMITS: &str = "git.agent-commits";
pub const COMMIT_MESSAGE: &str = "git.commit-message";
pub const SYNC_INTERVAL: &str = "git.sync-interval";
pub const LFS: &str = "git.lfs";
pub const LFS_THRESHOLD: &str = "git.lfs-threshold-mb";
/// How long a "is git-lfs installed" answer is trusted (it runs the user's login shell).
const LFS_PROBE_TTL: Duration = Duration::from_secs(60);
/// The web half hears which files a sync is about to write (vault-relative), before it writes,
/// and which it wrote once it is done ([`Applying`]).
pub const APPLYING_EVENT: &str = "git:applying";

/// The one payload of [`APPLYING_EVENT`] (twin: `ApplyingPayload` in `web/ipc.ts`): `done: false`
/// before the files are written (the editors hold their saves of them), `done: true` after, with
/// the files actually written (the others are released).
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Applying<'a> {
    pub paths: &'a [String],
    pub done: bool,
}

/// Tells `label`'s window which files are about to be written (`done: false`) or were (`true`).
pub fn emit_applying(host: &dyn Host, label: &str, paths: &[String], done: bool) {
    match serde_json::to_value(Applying { paths, done }) {
        Ok(payload) => host.emit_to(label, APPLYING_EVENT, payload),
        Err(e) => log::warn!(target: "git", "git: could not say which files a sync writes: {e}"),
    }
}

/// The settings the cadence reads, per window, every time they are needed (a change applies at once).
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// `None`: Manual.
    pub quiet: Option<Duration>,
    pub agent_commits: bool,
    pub template: String,
    /// `git.sync-interval`; `None`: Manual.
    pub sync_every: Option<Duration>,
    /// `git.lfs` and `git.lfs-threshold-mb`: what the user asked for (whether `git-lfs` is
    /// installed decides what applies, see [`lfs_of`]).
    pub lfs_on: bool,
    pub lfs_threshold_mb: f64,
}

impl Config {
    pub fn from_lookup(get: impl Fn(&str) -> Option<crate::config::ConfigValue>) -> Config {
        let quiet = match get(COMMIT_AFTER)
            .as_ref()
            .and_then(|v| v.as_str().map(str::to_owned))
        {
            Some(s) => match s.as_str() {
                "30s" => Some(Duration::from_secs(30)),
                "5min" => Some(Duration::from_secs(300)),
                "manual" => None,
                _ => Some(Duration::from_secs(60)),
            },
            None => Some(Duration::from_secs(60)),
        };
        let agent_commits = !matches!(
            get(AGENT_COMMITS),
            Some(crate::config::ConfigValue::Bool(false))
        );
        let template = get(COMMIT_MESSAGE)
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| git::message::DEFAULT_TEMPLATE.to_string());
        let sync_every = match get(SYNC_INTERVAL)
            .as_ref()
            .and_then(|v| v.as_str().map(str::to_owned))
            .as_deref()
        {
            Some("1min") => Some(Duration::from_secs(60)),
            Some("15min") => Some(Duration::from_secs(900)),
            Some("manual") => None,
            _ => Some(Duration::from_secs(300)),
        };
        let lfs_on = matches!(get(LFS), Some(crate::config::ConfigValue::Bool(true)));
        let lfs_threshold_mb = get(LFS_THRESHOLD)
            .and_then(|v| v.as_f64())
            .unwrap_or(git::lfs::DEFAULT_THRESHOLD_MB);
        Config {
            quiet,
            agent_commits,
            template,
            sync_every,
            lfs_on,
            lfs_threshold_mb,
        }
    }
}

/// Where the last sync of a vault stands, for the status.
#[derive(Debug, Clone, Default)]
pub struct SyncRecord {
    /// A sync is running.
    pub syncing: bool,
    /// Seconds since the epoch of the last successful sync.
    pub last_at: Option<i64>,
    pub pushed: usize,
    pub pulled: usize,
    /// The last failure, `None` when the last sync went through.
    pub failure: Option<SyncFailure>,
    /// What the user has to put right before the next sync can.
    pub needs: Needs,
    /// What a headless host does right now.
    pub step: Option<HostGitStep>,
}

/// What a sync found missing of the remote: true until one goes through.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    /// The remote refused the login there is, or there is none.
    pub login: bool,
    /// Its host showed another key than the accepted one.
    pub host_key: bool,
}

/// A failed sync: one line for the status and the sanitized git output for "Details".
#[derive(Debug, Clone)]
pub struct SyncFailure {
    pub line: String,
    pub details: String,
    /// The network is unreachable (the status reads Offline, not Error).
    pub offline: bool,
    /// What failed, as [`transport::Kind::name`] (`other` for what is not a transport failure).
    pub kind: &'static str,
}

struct Vault {
    root: PathBuf,
    cadence: Cadence,
    sync: SyncTimer,
    record: SyncRecord,
    /// The automatic setup of this open vault has been tried (once per open).
    auto_done: bool,
    /// Something may have changed the links other features keep out of sync (a path under a
    /// `.claude/skills` was written): the next pass asks `git.ignore-lines` again.
    ignore_dirty: bool,
    /// What the block was last written from: `None` before the first answer, `Some(None)` for "no
    /// contributor", `Some(Some(generation))` for a contributor's lines. A pass writes when the
    /// answer is not this, or `ignore_dirty`.
    ignore_seen: Option<Option<u64>>,
    /// The last failure (never a path or text of the vault).
    error: Option<VaultError>,
    /// On a headless host: how many files of the last agent turn the vault's own ignore rules keep
    /// out of versions.
    kept_out: usize,
    /// On a headless host: when a clone a stop cut short is tried again, and how often it was.
    clone_again: Option<Instant>,
    clone_tries: u32,
}

/// A failed commit: the line for the status and git's sanitized message for "Details".
#[derive(Debug, Clone)]
pub struct VaultError {
    pub line: String,
    pub details: String,
}

/// The one owner of the feature's runtime state, created in `start` and kept in the feature's
/// scope: the vaults and their cadence state and the flags the watcher observer and the point
/// handlers check. The ticker thread and the observer are the scope's; the points are retracted
/// when the scope stops. Everything answers nothing once this is [`shutdown`](Vaults::shutdown).
/// No statics hold feature state.
#[derive(Default)]
pub struct Vaults {
    inner: Mutex<HashMap<String, Vault>>,
    ticker: AtomicBool,
    stopped: AtomicBool,
    /// Whether git has an identity per vault (see `git::IdentityCache`).
    pub identity: git::IdentityCache,
    /// The file logs already built, per HEAD (`git::history::Cache`).
    pub history: git::history::Cache,
    /// Commits in progress.
    committing: AtomicUsize,
    /// Syncs in progress (a sync is a git child and a replay: turning git off asks).
    syncing: AtomicUsize,
    /// One write lock per repository: every path that moves the branch or writes the index (the
    /// cadence's commits, an agent turn's, restore, setup, the sync) holds it, so two of them never
    /// interleave.
    locks: Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>,
    /// Whether `git-lfs` was found, and when (the login-shell lookup is not free).
    lfs_probe: Mutex<Option<(Instant, bool)>>,
    /// The repository at the start of each chat's running or last turn, per vault and chat: what
    /// the agent's `turn-baseline` question is answered from (`git::baseline`). Memory only; a
    /// chat's next turn, its vault closing and `shutdown` drop it.
    pub(super) turn_starts: Mutex<HashMap<(PathBuf, String), StoredStart>>,
    /// What `git.sync-attention` was told ([`Attention`]).
    attention: Attention,
    /// Repositories `git lfs install --local` was run for (or found done) since the feature started.
    lfs_installed_in: Mutex<std::collections::HashSet<PathBuf>>,
}

/// What the vaults' syncs said through `git.sync-attention`: each state once, until it is over.
struct Attention {
    conflicts: ToldOnce,
    login: ToldOnce,
    host_key: ToldOnce,
    clear: ToldOnce,
}

impl Default for Attention {
    fn default() -> Self {
        Attention {
            conflicts: ToldOnce::new(),
            login: ToldOnce::new(),
            host_key: ToldOnce::new(),
            clear: ToldOnce::new(),
        }
    }
}

/// Tells who asked to know (`git.sync-attention`) what the vault at `root` needs of the user after a
/// sync: `needs` as the sync found it, the conflicts as they stand. Said once when it begins and once
/// when all of it is over.
pub(super) fn attend(host: &dyn Host, v: &Vaults, root: &Path, needs: Needs) {
    let count = git::conflicts::paths(root).map_or(0, |files| files.len());
    let mut states = Vec::new();
    for (holds, told, state) in [
        (
            count > 0,
            &v.attention.conflicts,
            SyncState::Conflicts { count },
        ),
        (needs.login, &v.attention.login, SyncState::NeedsLogin),
        (
            needs.host_key,
            &v.attention.host_key,
            SyncState::HostKeyChanged,
        ),
        (
            count == 0 && needs == Needs::default(),
            &v.attention.clear,
            SyncState::Clear,
        ),
    ] {
        if !holds {
            told.over(root);
        } else if told.first(root) {
            states.push(state);
        }
    }
    let points = host.points().unwrap_or_default();
    for state in states {
        let root = root.to_path_buf();
        points.emit(&SYNC_ATTENTION, &SyncAttention { root, state });
    }
}

/// A recorded turn start and the agent's turn sequence it belongs to.
type StoredStart = (u64, Arc<git::baseline::TurnStart>);

/// Counts a commit in progress for [`Vaults::busy`].
struct Busy<'a>(&'a AtomicUsize);

impl<'a> Busy<'a> {
    fn new(counter: &'a AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Busy(counter)
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One short, safe line for a failure: git's own message could carry the vault's path.
pub fn error_line(e: &git::Error) -> String {
    match e {
        git::Error::Signing { .. } => e.to_string(),
        git::Error::NoIdentity | git::Error::NoServerIdentity => e.to_string(),
        git::Error::Operation(_) => e.to_string(),
        git::Error::NotARepo => "Not a Git repository".into(),
        git::Error::Git(_) => "Git failed".into(),
        git::Error::OutOfTime => e.to_string(),
        git::Error::Io(e) => io_line(e),
    }
}

/// [`error_line`] of a file of the vault that could not be read or written.
pub(super) fn io_line(e: &std::io::Error) -> String {
    match e.kind() {
        _ if git::repo::rules_too_large(e) => git::repo::RULES_TOO_LARGE,
        std::io::ErrorKind::TimedOut => "The vault could not be read in time",
        _ => "Could not read or write the vault",
    }
    .into()
}

/// The log line of a failure: its line, then git's sanitized message when it has one (the vault's
/// path is already gone from it).
fn failure_log(e: &git::Error) -> String {
    match error_details(e) {
        d if d.is_empty() => error_line(e),
        d => format!("{}: {d}", error_line(e)),
    }
}

/// What failed, for a "Show logs" button to switch on: `signing` or `other`.
pub fn error_kind(e: &git::Error) -> &'static str {
    match e {
        git::Error::Signing { .. } => "signing",
        _ => "other",
    }
}

/// git's sanitized message of a failure that has one.
pub fn error_details(e: &git::Error) -> String {
    match e {
        git::Error::Signing { details } => details.clone(),
        _ => String::new(),
    }
}

/// The first wait of [`Vaults::clone_later`], and how many there are (the last is about an hour).
const CLONE_WAIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const CLONE_TRIES: u32 = 7;

impl Vaults {
    /// A commit or a sync is running.
    pub fn busy(&self) -> bool {
        self.committing.load(Ordering::SeqCst) > 0 || self.syncing.load(Ordering::SeqCst) > 0
    }

    /// Why git is busy, for the question "turn it off anyway?".
    pub fn busy_reason(&self) -> Option<&'static str> {
        if self.syncing.load(Ordering::SeqCst) > 0 {
            Some("a sync in progress")
        } else if self.committing.load(Ordering::SeqCst) > 0 {
            Some("a commit in progress")
        } else {
            None
        }
    }

    pub(super) fn syncing_counter(&self) -> &AtomicUsize {
        &self.syncing
    }

    pub(super) fn committing_now(&self) -> bool {
        self.committing.load(Ordering::SeqCst) > 0
    }

    /// Counts a write to the repository (a restore) as busy until dropped.
    pub fn busy_guard(&self) -> impl Drop + '_ {
        Busy::new(&self.committing)
    }

    /// The write lock of the repository at `root` (take it with `.lock()`).
    pub fn write_lock(&self, root: &Path) -> Arc<Mutex<()>> {
        self.locks
            .lock()
            .entry(root.to_path_buf())
            .or_default()
            .clone()
    }

    pub fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    /// Releases everything: the ticker ends at its next second, the observer and the points
    /// answer nothing, the extensions are retracted and the vaults are forgotten.
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        // the stampers go with the vaults: nothing is written and nothing is waited for
        let mut windows = self.inner.lock();
        for vault in windows.values() {
            crate::note_stamp::stamper::unregister(&vault.root);
        }
        windows.clear();
        drop(windows);
        self.turn_starts.lock().clear();
    }

    pub fn open(&self, label: &str, root: &Path) {
        let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
        // one stamper per vault root, never per window: where Writer's git is live, an edit by
        // another program is stamped (spec `SPECs/note-timestamps-spec.md` rule 6)
        // under the windows' lock, as the last window's `close` decides and unregisters under it:
        // an open that overlaps a close never ends with a window and no stamper
        let mut windows = self.inner.lock();
        crate::note_stamp::stamper::register(&root);
        git::location::opens(&root);
        windows.insert(
            label.to_string(),
            Vault {
                root,
                cadence: Cadence::new(),
                sync: {
                    let mut t = SyncTimer::new();
                    t.on_open();
                    t
                },
                record: SyncRecord::default(),
                auto_done: false,
                ignore_dirty: true,
                ignore_seen: None,
                error: None,
                kept_out: 0,
                clone_again: None,
                clone_tries: 0,
            },
        );
    }

    pub fn close(&self, label: &str) -> Option<PathBuf> {
        let (root, last) = {
            let mut g = self.inner.lock();
            let root = g.remove(label).map(|v| v.root)?;
            // another window may still have the vault open
            let last = !g.values().any(|v| v.root == root);
            if last {
                crate::note_stamp::stamper::unregister(&root);
            }
            (root, last)
        };
        if last {
            self.turn_starts.lock().retain(|(r, _), _| *r != root);
        }
        Some(root)
    }

    pub fn labels(&self) -> Vec<String> {
        self.inner.lock().keys().cloned().collect()
    }

    pub fn root_of(&self, label: &str) -> Option<PathBuf> {
        self.inner.lock().get(label).map(|v| v.root.clone())
    }

    #[cfg(test)]
    pub fn error_of(&self, label: &str) -> Option<String> {
        self.failure_of(label).map(|e| e.line)
    }

    pub fn failure_of(&self, label: &str) -> Option<VaultError> {
        self.inner.lock().get(label).and_then(|v| v.error.clone())
    }

    /// Records a failure (`None` clears it) as the line, the kind and the details of `e`.
    pub fn set_error(&self, label: &str, error: Option<&git::Error>) {
        if let Some(v) = self.inner.lock().get_mut(label) {
            v.error = error.map(|e| VaultError {
                line: error_line(e),
                details: error_details(e),
            });
        }
    }

    /// A clone that met no network is tried again: after a minute, then after twice as long each time,
    /// up to [`CLONE_TRIES`] times. After that the error stays, until `git.setup` or a new start.
    pub(super) fn clone_later(&self, label: &str) {
        self.with(label, |v| {
            v.clone_again = (v.clone_tries < CLONE_TRIES)
                .then(|| Instant::now() + CLONE_WAIT * 2u32.pow(v.clone_tries));
            v.clone_tries += 1;
        });
    }

    fn clone_is_due(&self, label: &str, now: Instant) -> bool {
        self.with(label, |v| {
            let due = v.clone_again.is_some_and(|at| now >= at);
            if due {
                v.clone_again = None;
            }
            due
        })
        .unwrap_or(false)
    }

    pub(super) fn kept_out(&self, label: &str) -> usize {
        self.with(label, |v| v.kept_out).unwrap_or(0)
    }

    pub fn record_of(&self, label: &str) -> SyncRecord {
        self.inner
            .lock()
            .get(label)
            .map(|v| v.record.clone())
            .unwrap_or_default()
    }

    /// A sync runs in any window of the vault at `root`.
    pub fn is_syncing_at(&self, root: &Path) -> bool {
        self.inner
            .lock()
            .values()
            .any(|v| v.root == root && v.record.syncing)
    }

    pub fn is_syncing(&self, label: &str) -> bool {
        self.inner
            .lock()
            .get(label)
            .is_some_and(|v| v.record.syncing)
    }

    /// Marks the start of a sync; `false` when one already runs for this window.
    pub(crate) fn begin_sync(&self, label: &str) -> bool {
        self.with(label, |v| !std::mem::replace(&mut v.record.syncing, true))
            .unwrap_or(false)
    }

    /// Forgets the last sync's failure, not that the remote asked for a login.
    pub(super) fn forget_failure(&self, label: &str) {
        self.with(label, |v| v.record.failure = None);
    }

    /// A new remote, other credentials or none: what the last sync found of them is over.
    pub(super) fn start_clean(&self, label: &str) {
        self.with(label, |v| {
            v.record.failure = None;
            v.record.needs = Needs::default();
        });
    }

    /// Says what a headless host does now, for the desktop that watches it.
    pub(super) fn step(&self, host: &dyn Host, label: &str, step: HostGitStep) {
        self.with(label, |v| v.record.step = Some(step));
        announce_changed(host, label);
    }

    pub(crate) fn end_sync(&self, label: &str, update: impl FnOnce(&mut SyncRecord)) {
        self.with(label, |v| {
            v.record.syncing = false;
            v.record.step = None;
            update(&mut v.record);
        });
    }

    /// "Sync now", or a trigger the cadence should honour at its next pass.
    pub fn request_sync(&self, label: &str) {
        self.with(label, |v| v.sync.request());
    }

    /// Commits are held back for now (a signature failed a moment ago, `Cadence::held`).
    pub fn held(&self, label: &str) -> bool {
        self.inner
            .lock()
            .get(label)
            .is_some_and(|v| v.cadence.held(Instant::now()))
    }

    /// An agent turn runs in any window of the vault at `root`: the stamper waits (a rewrite
    /// between the agent's read and its next edit would break the backend's own file tools).
    pub fn turn_running_at(&self, root: &Path) -> bool {
        self.inner
            .lock()
            .values()
            .any(|v| v.root == root && v.cadence.turn_running())
    }

    pub fn turn_running(&self, label: &str) -> bool {
        self.inner
            .lock()
            .get(label)
            .is_some_and(|v| v.cadence.turn_running())
    }

    /// The watcher saw these paths change in the window's vault.
    pub fn written(&self, label: &str, root: &Path, paths: &[PathBuf], now: Instant) {
        if self.stopped() {
            return;
        }
        let mut g = self.inner.lock();
        let Some(vault) = g.get_mut(label) else {
            return;
        };
        let counts = paths.iter().any(|p| {
            p.strip_prefix(root)
                .or_else(|_| p.strip_prefix(&vault.root))
                .ok()
                .and_then(|r| r.to_str())
                .is_some_and(|rel| {
                    let rel = rel.replace('\\', "/");
                    // device-local state, and the devices' open-tab lists (core's rule), never start
                    // a commit by themselves: they ride along in the next real one
                    !ignore::device_local(&rel) && !crate::device_tabs::is_session_path(&rel)
                })
        });
        if counts {
            vault.cadence.on_write(now);
        }
        if paths.iter().any(|p| {
            p.to_str()
                .is_some_and(|s| ignore::is_skill_link(&s.replace('\\', "/")))
        }) {
            vault.ignore_dirty = true;
        }
    }

    pub fn committed(&self, label: &str) {
        if let Some(v) = self.inner.lock().get_mut(label) {
            v.cadence.committed();
        }
    }

    /// The windows whose vault is `root`.
    fn labels_of(&self, root: &Path) -> Vec<String> {
        self.inner
            .lock()
            .iter()
            .filter(|(_, v)| v.root == root)
            .map(|(l, _)| l.clone())
            .collect()
    }

    fn with<T>(&self, label: &str, f: impl FnOnce(&mut Vault) -> T) -> Option<T> {
        self.inner.lock().get_mut(label).map(f)
    }
}

impl Vaults {
    /// Is `git-lfs` installed? Asked of the user's login shell like `git` is, remembered for a
    /// minute; `fresh` asks again (the settings page opens, a status refresh).
    pub fn lfs_available(&self, exec: &Exec, fresh: bool) -> bool {
        let mut probe = self.lfs_probe.lock();
        if let (false, Some((at, found))) = (fresh, *probe) {
            if at.elapsed() < LFS_PROBE_TTL {
                return found;
            }
        }
        let found = exec.lfs_installed();
        *probe = Some((Instant::now(), found));
        found
    }
}

/// The LFS settings that apply to `label`'s vault: on only when the setting is on and `git-lfs` is
/// installed; the feature being off gives LFS off (no probe, no work).
pub fn lfs_of(host: &dyn Host, label: &str, fresh: bool) -> git::Lfs {
    let cfg = config_of(host, label);
    let installed = cfg.lfs_on
        && match (vaults(host), super::sync::exec_of(host)) {
            (Some(v), Some(exec)) => v.lfs_available(&exec, fresh),
            _ => false,
        };
    git::Lfs::from_settings(cfg.lfs_on, cfg.lfs_threshold_mb, installed)
}

/// With LFS on, the repository gets `git lfs install --local` once (filters and hooks in its own
/// config, for the user's own git; Writer records pointers itself). A failure is logged and kept
/// off the commit: versions still work, the status line says what happened.
pub(super) fn ensure_lfs_installed(host: &dyn Host, v: &Vaults, root: &Path, lfs: git::Lfs) {
    if !lfs.enabled || v.lfs_installed_in.lock().contains(root) {
        return;
    }
    let Some(exec) = super::sync::exec_of(host) else {
        return;
    };
    if let Err(e) = git::ensure_lfs(&exec, root, lfs) {
        log::warn!(target: "git", "git: git lfs install failed: {}", e.line);
        return;
    }
    v.lfs_installed_in.lock().insert(root.to_path_buf());
}

pub fn config_of(host: &dyn Host, label: &str) -> Config {
    Config::from_lookup(|key| host.setting(label, key))
}

/// The runtime of the started feature (kept in its scope), `None` while it is off.
pub(crate) fn vaults(host: &dyn Host) -> Option<Arc<Vaults>> {
    let features = host.features()?;
    lifecycle::state_of(&features, ID)
}

/// The index of `label`'s vault reads again whether outside edits are stamped.
pub(super) fn stamp_switch_changed(host: &dyn Host, label: &str) {
    if let Some(indices) = host.index_registry() {
        crate::commands::index::stamp_switch_changed_in(&indices, label);
    }
}

fn announce(host: &dyn Host, label: &str) {
    announce_changed(host, label);
}

/// Tells the window its status changed (`git:changed`).
pub(super) fn announce_changed(host: &dyn Host, label: &str) {
    host.emit_to(label, CHANGED_EVENT, serde_json::Value::Null);
}

/// Commits the user's pending changes of `label`'s vault now. `Ok(true)` when a commit was made.
/// While a sync runs nothing is committed (the sync commits first and owns the repository until it
/// is done): the cadence tries again at its next pass.
pub fn commit_user_now(host: &dyn Host, label: &str) -> Result<bool, git::Error> {
    commit_user_with(host, label, git::ChatNotes::Commit, None)
}

/// How long the whole of `agent.turn-started` may take (the repository's lock, the save, the
/// signer): the turn must not stall on a key prompt or a busy repository (it starts without a
/// baseline instead). The agent's one budget for the hook.
const TURN_START_BUDGET: Duration = crate::agent::api::TURN_STARTED_BUDGET;

/// The runner a commit's git children (the signer) go through: the feature's scope, so turning the
/// feature off kills a signer that waits, cut to `budget` when one is given. `None` while the
/// feature is off.
fn commit_exec(host: &dyn Host, budget: Option<Duration>) -> Option<Exec> {
    let exec = super::sync::exec_of(host)?;
    Some(match budget {
        Some(b) => exec.with_deadline(Instant::now() + b),
        None => exec,
    })
}

/// [`commit_user_now`] under a chat-note policy (`Hold`: before a turn, whose commit takes its
/// chat's note) and an optional time budget for the signer.
pub(super) fn commit_user_with(
    host: &dyn Host,
    label: &str,
    chats: git::ChatNotes,
    budget: Option<Duration>,
) -> Result<bool, git::Error> {
    let Some(v) = vaults(host) else {
        return Ok(false);
    };
    // a sync holds the repository lock while it replays and writes (not while a large-file
    // transfer runs): the commit waits for the next pass instead of for the sync
    let held = v.is_syncing(label)
        && v.root_of(label)
            .is_some_and(|root| v.write_lock(&root).try_lock().is_none());
    if held {
        v.with(label, |vault| vault.cadence.on_write(Instant::now()));
        log::info!(target: "git", "git: a sync holds the repository, the commit waits");
        return Ok(false);
    }
    commit_user_checked(host, &v, label, chats, budget)
}

/// [`commit_user_now`] without the sync check: the sync's own first step.
pub(super) fn commit_user_unchecked(
    host: &dyn Host,
    v: &Vaults,
    label: &str,
    budget: Option<Duration>,
) -> Result<bool, git::Error> {
    commit_user_checked(host, v, label, git::ChatNotes::Commit, budget)
}

fn commit_user_checked(
    host: &dyn Host,
    v: &Vaults,
    label: &str,
    chats: git::ChatNotes,
    budget: Option<Duration>,
) -> Result<bool, git::Error> {
    let Some(root) = v.root_of(label) else {
        return Ok(false);
    };
    if commit_exec(host, None).is_none() {
        return Ok(false);
    }
    let _busy = Busy::new(&v.committing);
    let lock = v.write_lock(&root);
    let waited = Instant::now();
    // a commit with a time budget (the save before a turn) never waits longer than it for the
    // repository: another commit or a sync may hold it
    let busy = |why: &str| {
        log::warn!(target: "git", "git: no commit was tried: {why}");
        git::Error::OutOfTime
    };
    let _write = match budget {
        Some(b) => match lock.try_lock_for(b) {
            Some(guard) => guard,
            None => return Err(busy("the repository stayed busy for the whole budget")),
        },
        None => lock.lock(),
    };
    // what is left of the budget is the signer's (when one runs): too little of it would cut a
    // signer that was never given the time to answer, and record a failure that did not happen
    let left = budget.map(|b| b.saturating_sub(waited.elapsed()));
    let Some(mut exec) = commit_exec(host, left) else {
        return Ok(false);
    };
    if exec.too_short_to_sign() && git::signs_commits(&root) {
        return Err(busy("the budget was spent waiting for the repository"));
    }
    // the save before a turn: the turn's message goes out once this budget is spent
    // (`agent::api::TURN_STARTED_LIMIT`), so nothing read after it is committed as the user's
    if budget.is_some() && chats == git::ChatNotes::Hold {
        exec = exec.as_cutoff();
    }
    let cfg = config_of(host, label);
    let dev = device::name();
    recover_now(host, label, &root, &dev);
    let lfs = lfs_of(host, label, false);
    ensure_lfs_installed(host, v, &root, lfs);
    let result = git::commit_user_with(
        &root,
        &cfg.template,
        &git::template_ctx(&dev),
        &dev,
        lfs,
        chats,
        Some(&exec),
    );
    // a save that ran out of time committed nothing and failed nothing: the changes stay
    // pending, for the next pass
    if matches!(result, Err(git::Error::OutOfTime)) {
        log::warn!(target: "git", "git: no commit: the save ran out of time");
        return Err(git::Error::OutOfTime);
    }
    v.committed(label);
    match &result {
        Ok(Some(_)) => {
            v.set_error(label, None);
            v.with(label, |vault| vault.sync.on_commit(Instant::now()));
            log::info!(target: "git", "git: committed the user's changes");
            announce(host, label);
        }
        Ok(None) => v.set_error(label, None),
        Err(git::Error::Operation(_)) => announce(host, label),
        Err(e) => {
            log::warn!(target: "git", "git: commit failed: {}", failure_log(e));
            v.set_error(label, Some(e));
            if matches!(e, git::Error::Signing { .. }) {
                // the changes stay pending; the next try is a minute away, not the next second
                v.with(label, |vault| {
                    vault.cadence.signing_failed(Instant::now(), None)
                });
            }
            v.identity.forget(&root);
            announce(host, label);
        }
    }
    result.map(|c| c.is_some())
}

/// The versions of the turns that ended and wait for the ticker, made now: a user's version made before
/// them would take their files. `false` when one could not be made in `budget` (it stays first in
/// line), so no user's version may be made either.
fn commit_ended_turns(host: &dyn Host, v: &Vaults, label: &str, deadline: Instant) -> bool {
    let next = || v.with(label, |vault| vault.cadence.take_ended()).flatten();
    while let Some(turn) = next() {
        let left = deadline.saturating_duration_since(Instant::now());
        if !commit_agent(host, label, &turn, Some(left)) {
            return false;
        }
    }
    true
}

/// Makes the version of `turn`, in `budget` when one is given. `false`: it is still to be made, and
/// queued for that.
fn commit_agent(host: &dyn Host, label: &str, turn: &AgentTurn, budget: Option<Duration>) -> bool {
    let Some(v) = vaults(host) else { return true };
    let Some(root) = v.root_of(label) else {
        return true;
    };
    let wait = || {
        v.with(label, |vault| vault.cadence.requeue(turn.clone()));
        false
    };
    let _busy = Busy::new(&v.committing);
    let lock = v.write_lock(&root);
    let asked = Instant::now();
    let _write = match budget {
        Some(b) => match lock.try_lock_for(b) {
            Some(guard) => guard,
            None => return wait(),
        },
        None => lock.lock(),
    };
    let dev = device::name();
    recover_now(host, label, &root, &dev);
    let lfs = lfs_of(host, label, false);
    ensure_lfs_installed(host, &v, &root, lfs);
    let left = budget.map(|b| b.saturating_sub(asked.elapsed()));
    let Some(exec) = commit_exec(host, left) else {
        return true;
    };
    if exec.too_short_to_sign() && git::signs_commits(&root) {
        return wait();
    }
    let made = git::commit_agent_with(&root, turn, "Agent turn", &dev, lfs, Some(&exec));
    let kept_out = git::host::kept_out(&root, &turn.files);
    v.with(label, |vault| vault.kept_out = kept_out);
    if kept_out > 0 {
        log::warn!(target: "git", "git: {kept_out} file(s) of an agent turn are kept out of versions by the vault's ignore rules");
    }
    match made {
        Ok(Some(_)) => {
            v.set_error(label, None);
            v.with(label, |vault| vault.sync.on_commit(Instant::now()));
            log::info!(target: "git", "git: committed an agent turn");
            announce(host, label);
        }
        Ok(None) => {}
        Err(git::Error::OutOfTime) => return wait(),
        Err(git::Error::Operation(_)) => announce(host, label),
        Err(e) => {
            log::warn!(target: "git", "git: agent commit failed: {}", failure_log(&e));
            let waits = matches!(e, git::Error::Signing { .. });
            v.set_error(label, Some(&e));
            if matches!(e, git::Error::Signing { .. }) {
                // the turn's commit stays queued, first in line at the retry
                v.with(label, |vault| {
                    vault
                        .cadence
                        .signing_failed(Instant::now(), Some(turn.clone()))
                });
            }
            v.identity.forget(&root);
            announce(host, label);
            return !waits;
        }
    }
    true
}

/// Finishes a sync that was interrupted after it moved the branch, telling the window's editors
/// which files it writes. The caller holds the write lock; every commit runs it first (the
/// engine's commits run it too, without the editors, and refuse while its record exists).
pub(super) fn recover_now(host: &dyn Host, label: &str, root: &Path, device: &str) {
    let announce = |paths: &[String]| emit_applying(host, label, paths, false);
    match git::sync::recover(root, Some(&announce), device) {
        Ok(Some(report)) => {
            emit_applying(host, label, &report.written, true);
            log::info!(target: "git", "git: finished an interrupted sync");
            announce_changed(host, label);
        }
        Ok(None) => {}
        Err(e) => {
            log::warn!(target: "git", "git: could not finish an interrupted sync: {}", super::sync::failure_line(&e))
        }
    }
}

/// Whether the cadence may act in this window's vault: set up, not paused and no merge, rebase or
/// the like under way (it resumes by itself when the markers go).
fn active(root: &Path) -> bool {
    git::is_set_up(root) && !pause_state::paused(root) && git::operation(root).is_none()
}

/// Sets the vault of `label` up by default, once per open (spec "Setup": the user, 2026-11-20).
/// The first pass of the ticker after the vault opened does it, on the feature's own thread.
fn auto_setup_once(host: &dyn Host, v: &Vaults, label: &str) {
    let Some(root) = v
        .with(label, |vault| {
            (!std::mem::replace(&mut vault.auto_done, true)).then(|| vault.root.clone())
        })
        .flatten()
    else {
        return;
    };
    let busy = Busy::new(&v.committing);
    let lock = v.write_lock(&root);
    let write = lock.lock();
    // a sync interrupted by a crash or a quit is finished when the vault opens
    recover_now(host, label, &root, &device::name());
    match git::auto_setup(&root, &device::name()) {
        Ok(git::Auto::Done { committed }) => {
            log::info!(target: "git", "git: set up version history (first commit: {committed})");
            v.identity.forget(&root);
            announce(host, label);
        }
        Ok(_) => {}
        Err(e) => {
            log::warn!(target: "git", "git: automatic setup failed: {}", error_line(&e));
            v.set_error(label, Some(&e));
            announce(host, label);
        }
    }
    drop((write, busy));
    super::host::resume(host, v, label, &root);
}

/// The version `git.setup` ends with on a headless host (`git::host::first_version`), on a thread of
/// the feature. Whether it was made: only then the sync the setup began goes on (`sync::go_on`).
pub(super) fn first_version(host: &dyn Host, label: &str) -> bool {
    let Some(v) = vaults(host) else { return false };
    let Some(root) = v.root_of(label) else {
        return false;
    };
    let ok;
    {
        let _busy = Busy::new(&v.committing);
        let lock = v.write_lock(&root);
        let _write = lock.lock();
        let made = git::host::first_version(&root, &device::name());
        if let Err(e) = &made {
            log::warn!(target: "git", "git: the first version failed: {}", failure_log(e));
        }
        v.set_error(label, made.as_ref().err());
        v.identity.forget(&root);
        ok = made.is_ok();
    }
    announce(host, label);
    ok
}

/// Writes the lines other features ask to keep out of sync (`git.ignore-lines`) into the managed
/// block. Asked on every pass of a vault git has set up and the user has not stopped (`active`),
/// in memory and cheap; written under the repository's write lock when the answer is not the one
/// last written, or something under `.claude/skills` changed. A contributor that is not ready
/// (`NotYet`) leaves the block as it is and the next pass asks again; no contributor clears the
/// lines. The one write of those lines.
pub fn sync_ignore_lines(host: &dyn Host, v: &Vaults, label: &str) {
    let Some((root, dirty, seen)) = v
        .with(label, |vault| {
            active(&vault.root).then(|| (vault.root.clone(), vault.ignore_dirty, vault.ignore_seen))
        })
        .flatten()
    else {
        return;
    };
    let answer = host.points().unwrap_or_default().ask(
        &git::api::IGNORE_LINES,
        &git::api::IgnoreLines { root: root.clone() },
    );
    let (lines, now) = match answer {
        Some(git::api::IgnoreAnswer::NotYet) => return,
        Some(git::api::IgnoreAnswer::Lines { lines, generation }) => (lines, Some(generation)),
        None => (Vec::new(), None),
    };
    if !dirty && seen == Some(now) {
        return;
    }
    let lock = v.write_lock(&root);
    let _write = lock.lock();
    // one try per answer: a failure is logged once, not every second
    v.with(label, |vault| {
        vault.ignore_dirty = false;
        vault.ignore_seen = Some(now);
    });
    if let Err(e) = ignore::set_skill_links(&root, &lines) {
        log::warn!(target: "git", "git: could not update the ignored links: {}", e.kind());
    }
}

/// One pass of the stamper of the window's vault (`note_stamp::stamper`): it writes the outside
/// edits that have been quiet for 5 seconds, only where Writer's git is live (set up, not paused,
/// no merge or rebase) and the vault keeps the two keys, never while an agent turn or a sync of
/// any window of the vault runs or the repository's write lock is taken (it waits), and forgets
/// what it holds when the vault stops qualifying. A note that holds exactly what HEAD holds (a
/// checkout, a pull or a reset run outside Writer) is not an edit and is forgotten too. The pass
/// holds the write lock while it stamps, so a sync or a commit never meets a half-stamped
/// vault. It also tells the stamper whether outside edits are stamped now, which the index reads
/// (`note_stamp::index_kept`) and re-reads when it changes. Costs nothing while it holds nothing.
fn stamp_pass(host: &dyn Host, v: &Vaults, label: &str) {
    let Some(root) = v.root_of(label) else { return };
    let Some(stamper) = crate::note_stamp::stamper::of(&root) else {
        return;
    };
    let live = crate::note_stamp::keeps(&root) && active(&root);
    if stamper.set_live(live) {
        stamp_switch_changed(host, label);
    }
    if stamper.is_empty() {
        return;
    }
    let lock = v.write_lock(&root);
    let held = lock.try_lock();
    let gate = stamp_gate(v, &root, live, held.is_some());
    let zone = crate::local_time::Zone::system().ok();
    let polled = stamper.poll(&root, crate::index::now_ms(), zone, gate, &|c| {
        !git::baseline::matches_head(&root, &c.rel)
    });
    if polled.stamped > 0 {
        log::debug!(target: "git", "git: stamped {} note(s) edited by another program", polled.stamped);
    }
}

/// What the stamper may do now: nothing and forget (`live` is false: the vault does not keep the
/// keys or Writer's git is not live in it), wait (an agent turn or a sync runs in any window of
/// the vault, or the repository's write lock is taken: `lock_free` is false), or go.
fn stamp_gate(
    v: &Vaults,
    root: &Path,
    live: bool,
    lock_free: bool,
) -> crate::note_stamp::stamper::Gate {
    use crate::note_stamp::stamper::Gate;
    if !live {
        Gate::Off
    } else if !lock_free || v.turn_running_at(root) || v.is_syncing_at(root) {
        Gate::Wait
    } else {
        Gate::Go
    }
}

/// One pass of the ticker over every window.
pub fn tick(host: &dyn Host, now: Instant) {
    let Some(v) = vaults(host) else { return };
    for label in v.labels() {
        auto_setup_once(host, &v, &label);
        if v.clone_is_due(&label, now) {
            if let Some(root) = v.root_of(&label) {
                super::host::resume(host, &v, &label, &root);
            }
        }
        sync_ignore_lines(host, &v, &label);
        stamp_pass(host, &v, &label);
        let cfg = config_of(host, &label);
        let action = v.with(&label, |vault| {
            let paused = !active(&vault.root);
            vault.cadence.tick(now, cfg.quiet, paused)
        });
        match action {
            Some(Action::CommitUser) => {
                let _ = commit_user_now(host, &label);
            }
            Some(Action::CommitAgent(turn)) if v.is_syncing(&label) => {
                // the sync owns the repository: the turn's commit goes at the next pass
                v.with(&label, |vault| vault.cadence.requeue(turn));
            }
            Some(Action::CommitAgent(turn)) => {
                commit_agent(host, &label, &turn, None);
            }
            _ => {}
        }
        if let Some(n) = v
            .with(&label, |vault| vault.cadence.take_expired())
            .filter(|n| *n > 0)
        {
            log::warn!(target: "git", "git: {n} agent turn(s) never finished; saving versions again");
        }
        let due = v.with(&label, |vault| {
            let root = vault.root.clone();
            let blocked = vault.cadence.turn_running() || vault.record.syncing;
            vault.sync.tick(now, cfg.sync_every, || {
                !blocked && super::sync::ready(&root, false)
            })
        });
        if due == Some(true) {
            // on its own thread: the ticker never waits on the network
            let _ = super::sync::spawn(host, &label, super::sync::Mode::Background);
        }
    }
}

/// Starts the ticker once (a thread of the feature, contained).
pub fn start_ticker(host: &dyn Host) {
    let Some(v) = vaults(host) else { return };
    if v.ticker.swap(true, Ordering::SeqCst) {
        return;
    }
    let Some(scope) = super::sync::scope_of(host) else {
        v.ticker.store(false, Ordering::SeqCst);
        return;
    };
    let handle = host.clone_host();
    let started = scope.spawn("git-cadence", move |token| {
        while token.sleep(Duration::from_secs(1)) {
            match vaults(&*handle) {
                Some(v) if !v.stopped() => {}
                _ => break,
            }
            if crate::features::is_live_host(&*handle, ID) {
                tick(&*handle, Instant::now());
            }
        }
    });
    if let Err(e) = started {
        log::warn!(target: "git", "git: could not start the cadence thread: {e}");
        v.ticker.store(false, Ordering::SeqCst);
    }
}

/// The window is closing or the app is exiting: save what is pending (short, no agent commit
/// waits and nothing while a turn runs: its commit comes at the turn's end).
pub fn flush(host: &dyn Host, label: &str) {
    let Some(v) = vaults(host) else { return };
    let Some(root) = v.root_of(label) else { return };
    if !active(&root) || v.turn_running(label) {
        return;
    }
    // on a scope thread, waited for the budget at most: a signer that waits for the user is
    // killed at the deadline (the commit fails closed, the change stays pending) and never holds
    // the caller's (the main) thread
    let scope = super::sync::scope_of(host).filter(|_| !v.held(label));
    if let Some(scope) = scope {
        let (tx, rx) = std::sync::mpsc::channel();
        let (handle, name) = (host.clone_host(), label.to_string());
        let started = scope.spawn("git-flush", move |_| {
            let _ = commit_user_with(
                &*handle,
                &name,
                git::ChatNotes::Commit,
                Some(super::sync::CLOSE_BUDGET),
            );
            let _ = tx.send(());
        });
        if started.is_ok()
            && rx
                .recv_timeout(super::sync::CLOSE_BUDGET + super::sync::CLOSE_GRACE)
                .is_err()
        {
            log::warn!(target: "git", "git: the save at close did not finish in time");
        }
    }
    // a short sync so the other devices have it (spec "Cadence"): on a scope thread with one
    // deadline, waited for a few seconds at most, never on the caller's (the main) thread
    if super::sync::ready(&root, false) && !v.is_syncing(label) {
        super::sync::run_bounded(host, label);
    }
}

// ---- the agent's points -----------------------------------------------------------------------

/// `agent.turn-started`: save the user's pending edits, then mark the turn running (no user commit
/// until it ends), so the turn's commit holds only the agent's files. Then note the repository's
/// state for the chat (`git::baseline`), so a file a shell command changes can be compared with
/// what it was; nothing is noted when the commit above could not run (the chat's earlier note is
/// dropped either way).
pub fn turn_started(host: &dyn Host, args: &TurnStarted) {
    turn_started_within(host, args, TURN_START_BUDGET);
}

/// [`turn_started`] with its time budget as a parameter (tests shorten it).
pub(super) fn turn_started_within(host: &dyn Host, args: &TurnStarted, budget: Duration) {
    let Some(v) = vaults(host).filter(|v| !v.stopped()) else {
        return;
    };
    let root = args
        .root
        .canonicalize()
        .unwrap_or_else(|_| args.root.clone());
    let key = (root.clone(), args.chat_id.clone());
    let hook_began = Instant::now();
    let deadline = hook_began + budget;
    // the start this one replaces (never a newer turn's, when this hook came late)
    {
        let mut starts = v.turn_starts.lock();
        if starts.get(&key).is_some_and(|(t, _)| *t <= args.turn) {
            starts.remove(&key);
        }
    }
    let labels = v.labels_of(&root);
    let mut vouchable = !labels.is_empty();
    let first_label = labels.first().cloned();
    for label in labels {
        if active(&root) && !v.turn_running(&label) {
            // an error (no identity, a merge begun, ...) or a sync that holds the repository:
            // the history was not brought up to the start of the turn
            // a signature that failed a moment ago holds the commits: nothing is tried, and no
            // baseline is vouched for
            let began = Instant::now();
            let ok = if git::signing::in_progress(&root) {
                log::info!(target: "git", "git: turn start: the save is skipped, a signer is waiting on this repository (it may be locked)");
                false
            } else if v.held(&label) {
                log::info!(target: "git", "git: turn start: the save is skipped, a signature failed a moment ago (the signer is known blocked)");
                false
            } else if !commit_ended_turns(host, &v, &label, deadline) {
                log::warn!(target: "git", "git: turn start: the save is skipped, an earlier turn's version could not be made yet");
                false
            } else {
                let saved = commit_user_with(
                    host,
                    &label,
                    git::ChatNotes::Hold,
                    Some(deadline.saturating_duration_since(Instant::now())),
                );
                match &saved {
                    Ok(_) => {
                        log::info!(target: "git", "git: turn start: the save took {}ms", began.elapsed().as_millis())
                    }
                    Err(git::Error::Signing { .. }) => {
                        log::warn!(target: "git", "git: turn start: the save met a signer that failed or did not answer after {}ms; the turn starts without a baseline", began.elapsed().as_millis())
                    }
                    Err(_) => {
                        log::warn!(target: "git", "git: turn start: the save did not run ({}ms: the repository stayed busy or the commit failed); the turn starts without a baseline", began.elapsed().as_millis())
                    }
                }
                saved.is_ok()
            };
            vouchable &= ok && !v.is_syncing(&label);
        } else {
            vouchable &= active(&root);
        }
        v.with(&label, |vault| {
            vault
                .cadence
                .turn_started(&args.chat_id, args.turn, hook_began, Instant::now())
        });
    }
    if let (true, Some(label)) = (vouchable && !v.stopped(), first_label) {
        let lfs = lfs_of(host, &label, false);
        // under the repository's write lock: no commit, sync or restore moves the branch or the
        // files between the commit that was read and the status that was taken
        let lock = v.write_lock(&root);
        let waited = if git::signing::in_progress(&root) {
            None
        } else {
            lock.try_lock_until(deadline)
        };
        match waited {
            Some(_write) => {
                // a state read after the budget may hold the turn's own first edits
                let start = git::baseline::record(&root, lfs).filter(|_| Instant::now() < deadline);
                if let Some(start) = start {
                    let mut starts = v.turn_starts.lock();
                    // a late hook never overwrites a newer turn's start
                    if !starts.get(&key).is_some_and(|(t, _)| *t > args.turn) {
                        starts.insert(key, (args.turn, Arc::new(start)));
                    }
                }
            }
            // not vouched: the turn starts without a baseline, as when the save could not run
            None => {
                log::warn!(target: "git", "git: the repository stayed busy, the turn starts without a baseline")
            }
        }
    }
}

/// `agent.turn-baseline`: the files as they were when the chat's turn `turn` started, those the
/// history can vouch for (`git::baseline::answer`), positionally; no answer for a turn it did not
/// record (a message queued during a turn starts one `turn-started` does not announce) and for
/// anything it cannot vouch for.
pub fn turn_baseline(host: &dyn Host, query: &TurnBaseline) -> Option<Vec<Option<Baseline>>> {
    let v = vaults(host).filter(|v| !v.stopped())?;
    let root = query
        .root
        .canonicalize()
        .unwrap_or_else(|_| query.root.clone());
    let start = {
        let starts = v.turn_starts.lock();
        let (turn, start) = starts.get(&(root.clone(), query.chat_id.clone()))?;
        (*turn == query.turn).then(|| Arc::clone(start))?
    };
    Some(
        git::baseline::answer(&root, &start, &query.paths, BASELINE_MAX_BYTES)
            .into_iter()
            .map(|found| {
                found.map(|v| match v {
                    git::baseline::Vouched::Bytes(bytes) => Baseline::Bytes(bytes),
                    git::baseline::Vouched::Absent => Baseline::Absent,
                })
            })
            .collect(),
    )
}

fn touched(files: &[FileChange]) -> Vec<String> {
    let mut out = Vec::new();
    for f in files {
        out.push(f.path.clone());
        if f.kind == FileChangeKind::Move {
            out.extend(f.from.clone());
        }
    }
    out
}

/// `agent.turn-finished`: queue the turn's commit (the ticker runs it first, before the quiet timer).
pub fn turn_finished(host: &dyn Host, args: &TurnFinished) {
    let Some(v) = vaults(host).filter(|v| !v.stopped()) else {
        return;
    };
    let root = args
        .root
        .canonicalize()
        .unwrap_or_else(|_| args.root.clone());
    // the turn is over: what it started from answers for it no more
    // (a finish that came late, behind a newer turn's start, leaves that turn's)
    {
        let mut starts = v.turn_starts.lock();
        let key = (root.clone(), args.chat_id.clone());
        if starts.get(&key).is_some_and(|(t, _)| *t <= args.turn) {
            starts.remove(&key);
        }
    }
    for label in v.labels_of(&root) {
        let cfg = config_of(host, &label);
        let commit = (cfg.agent_commits && !args.files.is_empty()).then(|| AgentTurn {
            chat_id: args.chat_id.clone(),
            turn_id: args.turn_id.clone(),
            backend: args.backend.clone(),
            title: args.title.clone().unwrap_or_default(),
            models: args.models.clone(),
            files: touched(&args.files),
        });
        v.with(&label, |vault| {
            vault
                .cadence
                .turn_ended(&args.chat_id, args.turn, Instant::now(), commit)
        });
    }
}

#[cfg(test)]
mod stamper_tests {
    use super::*;
    use crate::features::TauriHost;
    use crate::note_stamp::stamper;

    fn root() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let r = d.path().canonicalize().unwrap();
        (d, r)
    }

    #[test]
    fn one_stamper_per_vault_root_lives_while_any_window_has_the_vault_open() {
        let (_d, r) = root();
        let v = Vaults::default();
        v.open("a", &r);
        v.open("b", &r);
        let first = stamper::of(&r).expect("opened");
        assert!(Arc::ptr_eq(&first, &stamper::of(&r).unwrap()));
        assert_eq!(v.close("a"), Some(r.clone()));
        assert!(stamper::of(&r).is_some(), "the other window still has it");
        v.close("b");
        assert!(stamper::of(&r).is_none());
        // an exit forgets every vault's stamper without waiting for anything
        v.open("c", &r);
        v.shutdown();
        assert!(stamper::of(&r).is_none());
    }

    #[test]
    fn the_stamper_goes_only_where_git_is_live_and_waits_while_a_turn_or_a_sync_runs() {
        use crate::note_stamp::stamper::Gate;
        let (_d, r) = root();
        let v = Vaults::default();
        v.open("a", &r);
        assert_eq!(stamp_gate(&v, &r, false, true), Gate::Off);
        assert_eq!(stamp_gate(&v, &r, true, true), Gate::Go);
        v.with("a", |vault| {
            vault
                .cadence
                .turn_started("chat", 1, Instant::now(), Instant::now())
        });
        assert!(v.turn_running_at(&r));
        assert_eq!(stamp_gate(&v, &r, true, true), Gate::Wait);
        // not live wins over a running turn: nothing is kept for later
        assert_eq!(stamp_gate(&v, &r, false, true), Gate::Off);
        // a window of another vault is not held by it
        let (_e, other) = root();
        v.open("b", &other);
        assert!(!v.turn_running_at(&other));
        assert_eq!(stamp_gate(&v, &other, true, true), Gate::Go);
        assert!(v.begin_sync("b"));
        assert_eq!(stamp_gate(&v, &other, true, true), Gate::Wait);
    }

    #[test]
    fn a_pass_over_a_vault_where_git_is_not_set_up_forgets_what_waits_and_writes_nothing() {
        let (_d, r) = root();
        std::fs::create_dir_all(r.join(".writer")).unwrap();
        std::fs::write(
            r.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        crate::note_stamp::forget_switch(&r);
        std::fs::write(r.join("a.md"), "x\n").unwrap();
        let v = Vaults::default();
        v.open("a", &r);
        let s = stamper::of(&r).unwrap();
        s.observe(
            vec![stamper::Candidate {
                rel: "a.md".into(),
                stamp_hash: 1,
                updated_at: None,
                mtime_ms: 0,
                size: 0,
            }],
            0,
        );
        let app = tauri::test::mock_app();
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert!(s.is_empty());
        assert_eq!(std::fs::read_to_string(r.join("a.md")).unwrap(), "x\n");
    }

    /// A set-up repository holding `a.md` (version `v1`, committed) with the switch on, one window
    /// open, and the stamper live.
    fn live_vault(v: &Vaults) -> (tempfile::TempDir, PathBuf, Arc<stamper::Stamper>) {
        let (d, r) = root();
        git::Repo::init(&r).unwrap();
        let cfg = r.join(".git/config");
        let mut t = std::fs::read_to_string(&cfg).unwrap();
        t.push_str("[user]\n\tname = T\n\temail = t@example.test\n");
        std::fs::write(cfg, t).unwrap();
        std::fs::create_dir_all(r.join(".writer")).unwrap();
        std::fs::write(
            r.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        crate::note_stamp::forget_switch(&r);
        std::fs::write(r.join("a.md"), "---\ntitle: A\n---\nv1\n").unwrap();
        git::setup(&r, git::SetupMode::Existing, "T").unwrap();
        v.open("a", &r);
        let s = stamper::of(&r).unwrap();
        s.set_live(true);
        (d, r, s)
    }

    /// The candidate the index feed would hand over for the note as it is on disk now.
    fn observed(r: &Path, rel: &str) -> stamper::Candidate {
        let text = std::fs::read_to_string(r.join(rel)).unwrap();
        let meta = std::fs::metadata(r.join(rel)).unwrap();
        let facts = crate::note_stamp::facts(rel, &text, None);
        stamper::Candidate {
            rel: rel.into(),
            stamp_hash: facts.stamp_hash.unwrap(),
            updated_at: facts.updated_at,
            mtime_ms: crate::index::ms(meta.modified()).unwrap(),
            size: meta.len(),
        }
    }

    fn quiet_ago() -> i64 {
        crate::index::now_ms() - 2 * stamper::QUIET_MS
    }

    #[test]
    fn a_pass_stamps_an_outside_edit_once_and_a_second_pass_stamps_nothing() {
        let v = Vaults::default();
        let (_d, r, s) = live_vault(&v);
        let app = tauri::test::mock_app();
        std::fs::write(r.join("a.md"), "---\ntitle: A\n---\nv1, edited elsewhere\n").unwrap();
        s.observe(vec![observed(&r, "a.md")], quiet_ago());
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        let text = std::fs::read_to_string(r.join("a.md")).unwrap();
        assert!(text.contains("updated_at: "), "{text}");
        assert!(text.ends_with("v1, edited elsewhere\n"));
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert_eq!(std::fs::read_to_string(r.join("a.md")).unwrap(), text);
        assert!(s.is_empty());
    }

    #[test]
    fn a_note_that_holds_what_head_holds_is_a_checkout_not_an_edit() {
        let v = Vaults::default();
        let (_d, r, s) = live_vault(&v);
        let app = tauri::test::mock_app();
        // another version is committed, as a pull or a checkout run outside Writer leaves HEAD
        // and the working tree: the file is HEAD's
        let v2 = "---\ntitle: A\n---\nv2, from the remote\n";
        std::fs::write(r.join("a.md"), v2).unwrap();
        let repo = git::Repo::open(&r).unwrap().unwrap();
        let change = git::Change::Edit("a.md".into());
        let msg = git::message::Message::chore(git::message::Scope::Setup, "remote version", "T");
        repo.commit(&[change], &msg).unwrap();
        s.observe(vec![observed(&r, "a.md")], quiet_ago());
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert_eq!(std::fs::read_to_string(r.join("a.md")).unwrap(), v2);
        assert!(s.is_empty(), "forgotten, not kept for later");
        // an uncommitted edit on top is still stamped
        std::fs::write(r.join("a.md"), "---\ntitle: A\n---\nv3, typed elsewhere\n").unwrap();
        s.observe(vec![observed(&r, "a.md")], quiet_ago());
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert!(std::fs::read_to_string(r.join("a.md"))
            .unwrap()
            .contains("updated_at: "));
    }

    #[test]
    fn a_sync_in_any_window_or_a_taken_write_lock_makes_every_window_wait() {
        use crate::note_stamp::stamper::Gate;
        let (_d, r) = root();
        let v = Vaults::default();
        v.open("a", &r);
        v.open("b", &r);
        assert_eq!(stamp_gate(&v, &r, true, true), Gate::Go);
        assert!(v.begin_sync("a"));
        // the window that is not syncing is held too: both share the vault's files
        assert!(v.is_syncing_at(&r));
        assert_eq!(stamp_gate(&v, &r, true, true), Gate::Wait);
        v.end_sync("a", |_| {});
        assert_eq!(stamp_gate(&v, &r, true, true), Gate::Go);
        // the repository's write lock is somebody's (a commit, a restore): wait for it
        let lock = v.write_lock(&r);
        let guard = lock.lock();
        assert!(lock.try_lock().is_none());
        assert_eq!(
            stamp_gate(&v, &r, true, lock.try_lock().is_some()),
            Gate::Wait
        );
        drop(guard);
    }

    #[test]
    fn the_pass_tells_the_stamper_whether_outside_edits_are_stamped_now() {
        let v = Vaults::default();
        let (_d, r, s) = live_vault(&v);
        let app = tauri::test::mock_app();
        s.set_live(false);
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert!(s.is_live(), "set up, not paused, the switch on");
        std::fs::write(
            r.join(".writer/config"),
            "workspace.note-timestamps = false\n",
        )
        .unwrap();
        crate::note_stamp::forget_switch(&r);
        stamp_pass(&TauriHost::for_workspace(app.handle()), &v, "a");
        assert!(!s.is_live());
    }

    #[test]
    fn the_quiet_period_is_shorter_than_the_shortest_commit_delay() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../settings.schema.json")).unwrap();
        let entry = schema["settings"]
            .as_array()
            .or_else(|| schema.as_array())
            .and_then(|a| a.iter().find(|e| e["key"] == "git.commit-after"))
            .expect("the git.commit-after setting");
        let shortest_ms = entry["options"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|o| {
                let o = o.as_str()?;
                o.strip_suffix("min")
                    .and_then(|n| n.parse::<i64>().ok())
                    .map(|n| n * 60_000)
                    .or_else(|| o.strip_suffix('s')?.parse::<i64>().ok().map(|n| n * 1000))
            })
            .min()
            .expect("a timed option");
        assert!(
            stamper::QUIET_MS < shortest_ms,
            "edit and stamp land in one version"
        );
    }
}
