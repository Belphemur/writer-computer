//! Running a sync from the app (spec `SPECs/git-sync-spec.md` "Cadence" and "Sync"): the engine is
//! `crate::git::sync`; this file is the glue that owns when and how it runs here:
//!
//! - **who runs it**: a thread of the feature's scope started by the cadence (about 10 s after a
//!   commit, every `git.sync-interval`, when the vault opens: the ticker never waits on the
//!   network), "Sync now" (a command on the blocking pool), the window close and the exit (a scope
//!   thread with ONE deadline for all its rounds, [`CLOSE_BUDGET`]; the closing side waits for it
//!   that long at most and never runs network git itself). One at a time per window, and never while a commit runs; commits and agent commits
//!   wait for it (`runtime::commit_user_now`);
//! - **its children** (`git`, `gh`, `fj`) are the feature scope's (`Exec::new(scope.spawner())`): turning
//!   git off kills them, and the feature is busy (it asks first) for as long as a sync runs;
//! - **credentials**: Writer's own binary registered as the credential helper, with the source the
//!   user chose (`token` from the Keychain secret `features.git.token`, or a forge CLI: `gh`, `fj`); this file never
//!   reads a token;
//! - **what it tells the window**: `git:changed` (status), and `git:applying` (one payload,
//!   `runtime::Applying`) with the files about to be written, before they are, then with
//!   `done: true` and the files it did write, so the editors that have them open hold their saves,
//!   claim the watcher's events and apply them after the typing idle (`web/lib/remote-apply.ts`).

use super::runtime::{self, Needs, SyncFailure, Vaults};
use crate::agent_confinement::Confinement;
use crate::features::scope::FeatureScope;
use crate::features::{lifecycle, Host};
use crate::git::sync::{self as engine, Options};
use crate::git::transport::{self, Exec, Helper, Kind};
use crate::git::{self, device, state as local_state, vouch};
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// The cadence: honours the pause.
    Background,
    /// "Sync now": the user asked, the pause does not apply.
    Manual,
    /// The window is closing: short timeouts.
    Close,
}

/// The whole budget of a sync at close or exit, every call and round included.
pub const CLOSE_BUDGET: Duration = crate::close::FEATURE_BUDGET;
/// How long the closing side waits for that sync's thread beyond its budget (the local work after
/// the network).
pub const CLOSE_GRACE: Duration = crate::close::FEATURE_GRACE;
/// The secret the token source answers from.
pub const TOKEN_KEY: &str = vouch::TOKEN;

/// May this vault sync: set up, a remote linked, no merge or rebase under way, and (for the
/// cadence) not paused. `explicit` is "Sync now".
pub fn ready(root: &Path, explicit: bool) -> bool {
    git::is_set_up(root)
        && git::operation(root).is_none()
        && (explicit || !local_state::sync_paused(root))
        && !super::host_ssh::waits(root)
        && git::Repo::open(root)
            .ok()
            .flatten()
            .is_some_and(|r| git::has_remote(&r))
}

/// The credential helper for this build: Writer's own binary, the vault's chosen source and the
/// host its token was saved for. `None` when the binary's path is unknown or Writer has no
/// credential for the vault (no token saved): git then uses the user's own helpers. Only whether the
/// token is set is read, never its value.
pub fn helper_for(host: &dyn Host, root: &Path) -> Option<Helper> {
    let token_saved = token_saved(host);
    Helper::for_vault(root, std::env::current_exe().ok()?, token_saved)
}

/// The running feature's scope, `None` while it is off.
pub(super) fn scope_of(host: &dyn Host) -> Option<FeatureScope> {
    let features = host.features()?;
    lifecycle::scope_of(&features, runtime::ID)
}

/// Is a token saved for this host? Whether, never what.
fn token_saved(host: &dyn Host) -> bool {
    host.secrets().is_some_and(token_in)
}

/// The same of a store: for the CLI, which has no host.
pub(super) fn token_in(store: &crate::plugin_secrets::PluginSecrets) -> bool {
    crate::features::secrets::keys_set(store, runtime::ID)
        .is_ok_and(|keys| keys.iter().any(|k| k == TOKEN_KEY))
}

/// Does something keep the agents of this host from what its other children hold?
pub(super) fn agents_confined(host: &dyn Host) -> bool {
    host.spawn_identity()
        .is_some_and(|agents| agents.rule.by != Confinement::None)
}

/// The children runner of the running feature (its scope's), `None` while it is off.
pub fn exec_of(host: &dyn Host) -> Option<Exec> {
    let exec = Exec::new(scope_of(host)?.spawner())
        .on(host.features()?.host_kind)
        .with_vouch_ports(vouch::Ports::of(host))
        .with_agents_confined(agents_confined(host));
    // tests never read the user's git configuration (a global `commit.gpgsign` would call the
    // user's signer)
    #[cfg(test)]
    let exec = exec
        .with_env(tests_env())
        .with_path_prefix([fake_git::of(host), tests_path()].concat());
    Some(exec)
}

/// The environment git children get in this module's tests: the hermetic one of
/// `git::test_child` (a temporary `HOME`, no system config, an empty global file), shared by the
/// whole test run.
#[cfg(test)]
fn tests_env() -> Vec<(String, String)> {
    crate::git::test_child::env(tests_home(), &[])
}

#[cfg(test)]
fn tests_home() -> &'static std::path::Path {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    HOME.get_or_init(|| tempfile::tempdir().unwrap()).path()
}

/// What git children find first in this module's tests: programs that only fail in place of the
/// ones that would ask for the user's own sign-in (`gh`, `fj`) or open Apple's installer
/// (`xcode-select`). One test calls every command of the feature.
#[cfg(test)]
fn tests_path() -> Vec<std::path::PathBuf> {
    static TOOLS: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
    let tools = TOOLS.get_or_init(|| {
        let dir = tests_home().join("tools");
        crate::test_script::write_failing(&dir, &["gh", "fj", "xcode-select"]);
        dir
    });
    let git = crate::test_script::git_dir().map(std::path::Path::to_path_buf);
    std::iter::once(tools.clone()).chain(git).collect()
}

/// One short line for a failure (never a path or a credential).
pub(super) fn failure_line(e: &engine::Error) -> String {
    failure(e).line
}

pub(super) fn failure(e: &engine::Error) -> SyncFailure {
    match e {
        engine::Error::Transport(t) => SyncFailure {
            line: t.line.clone(),
            details: t.details.clone(),
            offline: matches!(t.kind, Kind::Offline | Kind::Timeout | Kind::LocalNetwork),
            kind: t.kind.name(),
        },
        engine::Error::Repo(r) => SyncFailure {
            line: runtime::error_line(r),
            details: runtime::error_details(r),
            offline: false,
            kind: runtime::error_kind(r),
        },
        engine::Error::Io(e) => SyncFailure {
            line: runtime::io_line(e),
            details: String::new(),
            offline: false,
            kind: Kind::Other.name(),
        },
        other => SyncFailure {
            line: other.to_string(),
            details: String::new(),
            offline: false,
            kind: Kind::Other.name(),
        },
    }
}

/// What the user has to put right after `e`. Unknown while the remote is out of reach: what was true
/// stays true.
pub(super) fn needs_after(e: &engine::Error, before: Needs) -> Needs {
    let kind = match e {
        engine::Error::Transport(t) => Some(t.kind),
        _ => None,
    };
    Needs {
        login: before.login || kind == Some(Kind::Auth),
        host_key: before.host_key || kind == Some(Kind::HostKey),
    }
}

/// A refused login in words that say what to do about it: that of a CLI whose saved login expires; and
/// on a server there is no other setup git could have used, so without a helper there was no login.
pub(super) fn said(
    mut e: transport::TransportError,
    root: &Path,
    helper: Option<&Helper>,
) -> transport::TransportError {
    if e.kind != Kind::Auth {
        return e;
    }
    let line = match helper {
        Some(h) => h.sign_in_again(),
        None if !git::location::hosted(root) => None,
        None if super::host_ssh::over_ssh(root) => Some("The remote does not know this key".into()),
        None => Some("This remote needs a token".into()),
    };
    e.line = line.unwrap_or(e.line);
    e
}

/// Why a requested sync did not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The feature is stopping or off.
    Stopped,
    /// The vault cannot sync now: not set up, no remote, a merge or rebase under way.
    NotReady,
    /// Another sync or a commit is running.
    Busy,
}

impl Skip {
    /// One terse line for whoever asked.
    pub fn line(self) -> &'static str {
        match self {
            Skip::Stopped => "Version history is turned off",
            Skip::NotReady => "Cannot sync now: finish the merge or rebase first",
            Skip::Busy => "A sync is already running: try again",
        }
    }
}

/// What [`run`] did: a whole sync with its result, or why it did not run.
#[derive(Debug, Clone)]
pub enum Ran {
    Done(Result<(), SyncFailure>),
    Skipped(Skip),
}

/// One whole sync of `label`'s vault: commit the pending changes, fetch, replay, push. Quiet when
/// another is running or the vault cannot sync (the cadence ignores that; [`Ran::Skipped`] says
/// which, for the callers that must not take a skipped sync for a finished one). The result is
/// also in the vault's [`SyncRecord`] (`runtime::Vaults::record_of`) and announced with
/// `git:changed`.
pub fn run(host: &dyn Host, label: &str, mode: Mode) -> Ran {
    let Some(v) = runtime::vaults(host).filter(|v| !v.stopped()) else {
        return Ran::Skipped(Skip::Stopped);
    };
    let Some(root) = v.root_of(label) else {
        return Ran::Skipped(Skip::Stopped);
    };
    if !ready(&root, mode == Mode::Manual) {
        return Ran::Skipped(Skip::NotReady);
    }
    if v.committing_now() || !v.begin_sync(label) {
        return Ran::Skipped(Skip::Busy);
    }
    run_started(host, &v, label, &root, mode)
}

/// [`run`] once the sync has begun: the pending changes, then the engine.
fn run_started(host: &dyn Host, v: &Vaults, label: &str, root: &Path, mode: Mode) -> Ran {
    let _busy = SyncBusy::new(v);
    runtime::announce_changed(host, label);
    let started = Instant::now();
    // step 1: the pending changes
    // (not while a failed signature holds the commits: the sync then goes on with what is made)
    if !v.held(label) {
        let budget = (mode == Mode::Close).then_some(CLOSE_BUDGET);
        let _ = runtime::commit_user_unchecked(host, v, label, budget);
    }
    let deadline = (mode == Mode::Close).then_some(started + CLOSE_BUDGET);
    run_begun(host, v, label, root, deadline, &engine::sync)
}

/// Brings the remote's history into the empty vault of a headless host (`git::host::clone`). The
/// caller has begun the sync.
pub(super) fn clone(host: &dyn Host, label: &str) {
    clone_by(host, label, &git::host::clone);
}

/// The same for one that a stop of the host cut short; without a network it is tried again later.
pub(super) fn clone_again(host: &dyn Host, label: &str) {
    clone_by(host, label, &git::host::clone_again);
    let Some(v) = runtime::vaults(host).filter(|v| !v.stopped()) else {
        return;
    };
    if v.root_of(label).is_some_and(|r| git::state::cloning(&r)) {
        v.clone_later(label);
    }
}

fn clone_by(host: &dyn Host, label: &str, work: &dyn Fn(&Path, &Options<'_>) -> engine::Outcome) {
    let Some(v) = runtime::vaults(host).filter(|v| !v.stopped()) else {
        return;
    };
    let Some(root) = v.root_of(label) else { return };
    let _busy = SyncBusy::new(&v);
    run_begun(host, &v, label, &root, None, work);
}

/// "Sync now" of a headless host's control command, whose answer already says that it runs: the caller
/// has begun it. It ends at once without a remote (a setup that brought none).
pub(super) fn go_on(host: &dyn Host, label: &str) {
    let Some(v) = runtime::vaults(host) else {
        return;
    };
    match v.root_of(label).filter(|root| ready(root, true)) {
        Some(root) => {
            run_started(host, &v, label, &root, Mode::Manual);
        }
        None => ended(host, &v, label),
    }
}

/// The sync the caller has begun does not run.
pub(super) fn ended(host: &dyn Host, v: &Vaults, label: &str) {
    v.end_sync(label, |_| {});
    runtime::announce_changed(host, label);
}

/// One run of the engine (`work`: a sync, or a clone) for a vault whose sync the caller has begun
/// ([`Vaults::begin_sync`]), and its end: what it did in the log, the record, `git:changed` and
/// `git.sync-attention`.
fn run_begun(
    host: &dyn Host,
    v: &Vaults,
    label: &str,
    root: &Path,
    deadline: Option<Instant>,
    work: &dyn Fn(&Path, &Options<'_>) -> engine::Outcome,
) -> Ran {
    let started = Instant::now();
    let Some(mut exec) = exec_of(host) else {
        v.end_sync(label, |_| {});
        return Ran::Skipped(Skip::Stopped);
    };
    if let Some(deadline) = deadline {
        exec = exec.with_deadline(deadline);
    }
    let helper = helper_for(host, root);
    let dev = device::name();
    runtime::ensure_lfs_installed(host, v, root, runtime::lfs_of(host, label, false));
    // the sync owns the repository for as long as it runs
    let lock = v.write_lock(root);
    let write = std::cell::RefCell::new(lock.lock());
    // large-file transfers run with the lock let go (they only append to the object store)
    let unlock = |f: &mut dyn FnMut()| {
        parking_lot::MutexGuard::unlocked(&mut *write.borrow_mut(), f);
    };
    let announce = |paths: &[String]| runtime::emit_applying(host, label, paths, false);
    let outcome = work(
        root,
        &Options {
            exec: &exec,
            helper: helper.as_ref(),
            secrets: Vec::new(),
            device: &dev,
            unlocked: Some(&unlock),
            announce: Some(&announce),
            stamping: crate::note_stamp::Stamping::system(),
        },
    );
    runtime::emit_applying(host, label, &outcome.report.written, true);
    let ms = started.elapsed().as_millis();
    let failed = outcome.error.as_ref().map(|e| match e {
        engine::Error::Transport(t) => failure(&said(t.clone(), root, helper.as_ref()).into()),
        e => failure(e),
    });
    let needs = outcome.error.as_ref().map_or(Needs::default(), |e| {
        needs_after(e, v.record_of(label).needs)
    });
    match &outcome.error {
        None => log::info!(
            target: "git",
            "git: synced in {ms} ms (pushed {}, pulled {}, conflicts {})",
            outcome.report.pushed,
            outcome.report.pulled,
            outcome.report.conflicts.len()
        ),
        Some(engine::Error::NoRemote) => {}
        Some(e) => {
            log::warn!(target: "git", "git: sync stopped after {ms} ms: {}", failure(e).line)
        }
    }
    for held in &outcome.report.held {
        // the plugin's id only, never a value
        log::info!(target: "git", "git: plugin {} settings held back from the push", held.id);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let result = failed.clone().map_or(Ok(()), Err);
    v.end_sync(label, |r| {
        if failed.is_none() {
            r.last_at = Some(now);
            r.pushed = outcome.report.pushed;
            r.pulled = outcome.report.pulled;
        }
        r.failure = failed;
        r.needs = needs;
    });
    v.identity.forget(root);
    drop(write);
    runtime::attend(host, v, root, needs);
    runtime::announce_changed(host, label);
    Ran::Done(result)
}

/// The first push of "Sign in with ...": one whole sync now, as a step's result. A sync that did
/// not run is a failed step, never a finished one. An already running sync is not waited for: it
/// started before the remote and the credential were set, so its outcome is not this one's, and
/// "try again" is true without any race.
pub fn first_push(host: &dyn Host, label: &str) -> Result<(), git::signin::StepError> {
    if let Some(v) = runtime::vaults(host) {
        v.start_clean(label);
    }
    match run(host, label, Mode::Manual) {
        Ran::Done(Ok(())) => Ok(()),
        Ran::Done(Err(f)) => Err(git::signin::StepError {
            line: f.line,
            kind: f.kind,
        }),
        Ran::Skipped(skip) => Err(git::signin::StepError {
            line: skip.line().into(),
            kind: Kind::Other.name(),
        }),
    }
}

/// Counts a running sync for [`Vaults::busy`].
struct SyncBusy<'a>(&'a Vaults);

impl<'a> SyncBusy<'a> {
    fn new(v: &'a Vaults) -> Self {
        v.syncing_counter()
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        SyncBusy(v)
    }
}

impl Drop for SyncBusy<'_> {
    fn drop(&mut self) {
        self.0
            .syncing_counter()
            .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// [`run`] on a thread of the feature's scope; the receiver hears when it is over. `None` while
/// the feature is off or the thread could not start.
pub fn spawn(host: &dyn Host, label: &str, mode: Mode) -> Option<mpsc::Receiver<()>> {
    let scope = scope_of(host)?;
    let (tx, rx) = mpsc::channel();
    let (handle, label) = (host.clone_host(), label.to_string());
    match scope.spawn("git-sync", move |_| {
        run(&*handle, &label, mode);
        let _ = tx.send(());
    }) {
        Ok(()) => Some(rx),
        Err(e) => {
            log::warn!(target: "git", "git: could not start a sync: {e}");
            None
        }
    }
}

/// The sync of a closing window or of the exit: on a scope thread with one deadline for all of
/// it, waited for [`CLOSE_BUDGET`] plus a grace at most. Past that the caller goes on; the thread
/// ends at its deadline (or when the scope stops and kills its child).
pub fn run_bounded(host: &dyn Host, label: &str) {
    if let Some(done) = spawn(host, label, Mode::Close) {
        if done.recv_timeout(CLOSE_BUDGET + CLOSE_GRACE).is_err() {
            log::warn!(target: "git", "git: the sync at close did not finish in time");
        }
    }
}

/// The `git` a test's headless host runs instead of the machine's.
#[cfg(test)]
pub(crate) mod fake_git {
    use crate::features::Host;
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::path::PathBuf;

    static BINS: Mutex<Option<HashMap<PathBuf, PathBuf>>> = Mutex::new(None);

    /// The host with this data dir finds `git` in `bin` (`None`: the machine's again).
    pub(crate) fn set(data_dir: PathBuf, bin: Option<PathBuf>) {
        let mut bins = BINS.lock();
        let bins = bins.get_or_insert_default();
        match bin {
            Some(bin) => bins.insert(data_dir, bin),
            None => bins.remove(&data_dir),
        };
    }

    pub(super) fn of(host: &dyn Host) -> Vec<PathBuf> {
        let dir = host.app_data_dir().unwrap_or_default();
        let bins = BINS.lock();
        bins.iter().filter_map(|b| b.get(&dir)).cloned().collect()
    }
}
