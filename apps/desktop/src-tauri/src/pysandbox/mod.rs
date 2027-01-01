//! Sandboxed Python for every agent (ADR 2026-11-30 "Run the agent's Python in a sandbox through
//! Writer's MCP server", spec `SPECs/agent-python-sandbox-spec.md`). Tauri-free: the `run_python`
//! tool is the `writer run_python` command of the built-in feature `python`
//! (`features/python/`), served to every backend by `writer mcp`; this module is the engine.
//!
//! A run, in order:
//!
//! 1. the requirements (`deps`) and the toolchain (`toolchain`: `uv`, else `python3`) are decided,
//!    and a sandbox is found (`policy::host`). With none, nothing runs.
//! 2. a fresh private folder is made (`stage`) and the script written to it. The whole vault is
//!    laid out in its `vault/` as a copy-on-write layer (`layer`, ADR 2026-12-11: the script
//!    starts there, at the vault root, and every change it makes is applied after it ends, with no
//!    approval); on a machine with no layer only the listed vault files are, read-only.
//! 3. with uv, a virtual environment holding the requirements is made once per requirement set
//!    and kept (`run::ensure_env`): the only phase with network, run by `uv` alone, wheels only
//!    (`--no-build`: no package code runs while installing), writing only to uv's cache and the
//!    environment.
//! 4. the script runs with `python -I` in the sandbox (`policy`): reads only the system, the
//!    interpreter and the environment, writes only its folder, no network unless the setting
//!    says so; a wall-clock timeout kills the process group; output is capped to its first and
//!    last bytes; memory and file size are limited where the OS can.
//!
//! A run may also be granted folders of the user's home (`grants`, ADR 2026-12-04): bound into the
//! sandbox at their real paths, read-only unless the grant says `rw`, with the variables the
//! tool needs to find them.
//!
//! Nothing here installs a tool, writes outside Writer's own folder or logs a script, its output
//! or a path.

pub mod app_run;
mod boot;
pub mod chat_tmp;
pub mod chat_tmp_files;
mod deps;
mod engine;
mod envs;
pub mod grants;
pub(crate) mod landlock_sandbox;
mod layer;
mod mode;
mod policy;
mod run;
pub mod secrets;
mod skill;
mod stage;
pub use layer::RootChanges;
pub use stage::{inputs_digest, sandbox_visible};
pub(crate) use tree_walk::read_names;
pub(crate) mod nofollow;
mod seccomp;
#[cfg(test)]
pub(crate) mod testkit;
mod toolchain;
mod tree_walk;
pub mod writeback;

pub use deps::parse_list as file_list;
pub use engine::{decide_layer, parse_timeout, settings_from_config, sweep_old_runs, Engine};
pub use mode::{mode, mode_of_host, Mode};
pub use policy::{
    host, install_hint, pick, Bubblewrap, Landlock, Layer, Overlay, Policy, Reads, Sandbox,
    SandboxExec, Wrapped, OVERLAY_SKILL_DATA_WRITES,
};
#[cfg(test)]
pub use run::env_names_set_by_the_sandbox;
pub use run::{run, Context, Report};
pub use toolchain::Toolchain;

use std::path::{Path, PathBuf};
use std::time::Duration;

/// How to install uv, for a message (the agent relays it; nothing here runs it).
pub const UV_HINT: &str = "brew install uv, or curl -LsSf https://astral.sh/uv/install.sh | sh";

/// What a run may use up.
#[derive(Debug, Clone)]
pub struct Limits {
    /// The most the install phase may take.
    pub install_timeout: Duration,
    /// Bytes kept of each of stdout and stderr (their first and last halves).
    pub max_out: u64,
    /// Address space of the script (Linux; macOS does not enforce it).
    pub memory: u64,
    /// The largest file the script can write.
    pub file: u64,
    /// The most kept environments and the most bytes they take (least recently used go first).
    pub max_envs: usize,
    pub max_env_bytes: u64,
    /// An environment used within this long is not trimmed (see `envs::trim`).
    pub env_grace: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            install_timeout: INSTALL_TIMEOUT,
            max_out: 64 * 1024,
            memory: 4 << 30,
            file: 256 << 20,
            max_envs: 8,
            max_env_bytes: 2 << 30,
            env_grace: Duration::from_secs(60),
        }
    }
}

/// The person's settings (`agent.python.*`).
#[derive(Debug, Clone, Default)]
pub struct Settings {
    /// `agent.python.binary`: a `uv` or `python` to use instead of searching.
    pub binary: Option<PathBuf>,
    /// `agent.python.network`: scripts may use the network (off by default).
    pub network: bool,
}

/// Is there a program to run a script with: the setting, else `uv`, else `python3`. One of the
/// two checks a run makes first (the other is the sandbox, [`host`]), so what the agent is told
/// ([`crate::features::guidance`]) is what the tool does.
pub fn runtime_found(settings: &Settings, find: &dyn Fn(&str) -> Option<PathBuf>) -> bool {
    toolchain::select(settings.binary.as_deref(), find, false).is_ok()
}

/// Where a run would start, as the runner judges an interpreter there: the environment it gets
/// (its `HOME`) and Writer's data folder ([`toolchain::prefix`]).
#[derive(Clone, Copy)]
pub struct Machine<'a> {
    pub settings: &'a Settings,
    pub find: &'a dyn Fn(&str) -> Option<PathBuf>,
    pub env: &'a [(String, String)],
    pub data_dir: &'a Path,
    /// The owning scope's spawner when one exists (a host child runs with its identity).
    pub spawner: Option<&'a crate::features::scope::Spawner>,
}

/// Can a run on a staged root start here: the python [`toolchain::staged`] picks (the setting's, a
/// `uv` or bad setting being no python), whose prefix the runner takes ([`toolchain::prefix`]),
/// and it starts ([`toolchain::interpreter_runs`]).
pub fn staged_root_runs(m: &Machine) -> bool {
    toolchain::staged(m.settings.binary.as_deref(), m.find).is_ok_and(|python| {
        toolchain::prefix(&python, m.env, None, m.data_dir).is_ok()
            && toolchain::interpreter_runs(&python, m.spawner)
    })
}

/// Can `skill_update`'s `code` run here (ADR 2026-12-16): a runtime, a sandbox and a staged root's
/// python that starts. The one machine test of that route, which the list (`sandbox`: the
/// machine's, [`sandbox_found`]) and the app (its engine's own sandbox) both ask.
pub fn skill_code_runs(m: &Machine, sandbox: impl FnOnce() -> bool) -> bool {
    runtime_found(m.settings, m.find) && sandbox() && staged_root_runs(m)
}

/// Can a script run here: a sandbox and a runtime, looked up by `find`. The one test of whether the
/// Python sandbox is usable on this machine: the python feature's guidance and secrets tools ask
/// it, and a tool list asks [`skill_code_runs`] through [`sandbox_found`].
pub fn available(settings: &Settings, find: &dyn Fn(&str) -> Option<PathBuf>) -> bool {
    runtime_found(settings, find) && sandbox_found(find)
}

/// Is there a sandbox on this machine ([`host`]). One that worked once keeps working for the
/// process: its probe starts a program, so it is not repeated (a missing one is probed again, the
/// person may have installed it). In a `writer` of a server's agent it is the server's ([`mode`]).
pub fn sandbox_found(find: &dyn Fn(&str) -> Option<PathBuf>) -> bool {
    if let Some(server) = crate::settings_snapshot::python() {
        return !matches!(server, Mode::Nothing(_));
    }
    use std::sync::atomic::{AtomicBool, Ordering};
    static SANDBOX_FOUND: AtomicBool = AtomicBool::new(false);
    SANDBOX_FOUND.load(Ordering::Relaxed)
        || (host(crate::platform::Os::current(), find).is_ok() && {
            SANDBOX_FOUND.store(true, Ordering::Relaxed);
            true
        })
}

/// The default and the most a script may run, in seconds (`run_python`'s `timeout=`, a skill's
/// `metadata.writer-timeout`). Each number is written once, in its macro, so a text built at
/// compile time (`concat!`, a tool's parameter) says the same as the constant; every wait that
/// must outlast a run derives from [`MAX_TIMEOUT_SECS`] (`app_run::RUN_WAIT`, `skills:write`).
macro_rules! default_timeout_secs {
    () => {
        30
    };
}
macro_rules! max_timeout_secs {
    () => {
        1800
    };
}
// crate-internal: used as `crate::pysandbox::default_timeout_secs!()`
pub(crate) use {default_timeout_secs, max_timeout_secs};
pub const DEFAULT_TIMEOUT_SECS: u64 = default_timeout_secs!();
pub const MAX_TIMEOUT_SECS: u64 = max_timeout_secs!();
/// The most the install phase may take ([`Limits::install_timeout`]): a constant so the waits
/// that must outlast a run can be static.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);

/// One call of the tool.
#[derive(Debug, Clone)]
pub struct Request {
    pub code: String,
    /// The `dependencies` parameter as given: one requirement per line.
    pub dependencies: String,
    /// Vault-relative files or folders the script may read.
    pub files: Vec<String>,
    /// A skill run's whole folder (ADR
    /// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
    /// addendum 2026-12-15): skill-relative paths (`SKILL.md`, `scripts/run.py`,
    /// `references/table.md`) and their bytes, from the one read the card and the trust hash
    /// used. Staged read-only under the run's own root (`stage::SKILL_ROOT`). Empty for
    /// `run_python`, which writes `code` alone.
    pub staged_skill: Vec<(String, Vec<u8>)>,
    /// The staged entry's skill-relative path (`scripts/run.py`): staged itself and executed
    /// itself, so its folder is Python's `sys.path[0]` and sibling imports resolve, and
    /// `Path(__file__).parent.parent` is the skill's folder for an entry directly in `scripts/`
    /// (a nested one counts one more parent per level). `None` for `run_python`.
    pub staged_entry: Option<String>,
    /// The skill's vault-relative folder (`.agents/skills/<name>`), where the run also sees the
    /// staged tree read-only in its vault view; `None` for a skill outside the vault (a global
    /// one) and for `run_python`.
    pub skill_view: Option<String>,
    /// The script's command-line arguments (`python -I <script> <args...>`): a skill's run. Empty
    /// for `run_python`.
    pub args: Vec<String>,
    /// The digest of the files this run reads that its caller approved (`inputs_digest`): the run
    /// stages them itself and refuses to go on when what it staged is not that. `None` for a run
    /// nobody approved by digest.
    pub staged_digest: Option<String>,
    /// Folders of the user's home this run is granted (ADR 2026-12-04), as declared. Whoever sets
    /// them has had them approved (a card, or a person at a plain shell); the run resolves them
    /// again, checks the rules and gives the sandbox the real folders.
    pub grants: Vec<grants::GrantLine>,
    /// The real folders (`grants::keys`) the caller's card approved, when one did (a skill's run):
    /// the run resolves `grants` again and refuses to go on when they are other folders, a link
    /// that was re-pointed since. `None`: the run's own approval, which sees the resolved ones.
    pub approved_folders: Option<Vec<String>>,
    /// The real folders that had unix sockets allowed when the user approved (a skill's card or
    /// "Always allow"); `None` for a run the approver decides (its snapshot is asked of it). A
    /// folder with sockets allowed now that is not in the set was allowed after the approval: the
    /// run does not start.
    pub approved_sockets: Option<Vec<String>>,
    /// The user's folder choices the grants are resolved with (`grants::Choices`): filled by the
    /// app from its store (`app_run::run_in_app`), never by a caller's arguments. Empty from a
    /// plain shell, where nothing was ever chosen.
    pub allowed: grants::Choices,
    pub timeout: Duration,
    /// The names of the secrets this run asks for. The values are never part of a request: after
    /// the files are staged the context's [`secrets::Approver`] decides and reads them, they are
    /// set in the script's environment only, and are replaced by `[NAME]` in the output. Empty for
    /// an ordinary run.
    pub secrets: Vec<String>,
    /// Vault ` rw` lines the caller dropped because this machine gives scripts a copy-on-write
    /// vault (`grants::without_vault_lines`, ADR 2026-12-11): the run says they were ignored.
    pub ignored_vault_lines: Vec<String>,
    /// The folder where the chat's agent saved its large tool results for its session
    /// (`ChatHandle::agent_results`): the one folder under a denied one this run may read,
    /// read-only (`grants::Reading`). Filled by the app from the chat that asked, never from a
    /// caller's arguments; `None` for a run of no chat and for a skill's run.
    pub agent_results: Option<std::path::PathBuf>,
    /// A `files=` line named `agent_results` or a file in it (`grants::Reading::outside_reach`
    /// took it out): a run whose reach is not bound then says so, even when the folder is not
    /// there yet; a run that named nothing stays silent when nothing is saved.
    pub reach_named: bool,
    /// The chat's temp folder (`ChatHandle::temp_root`, ADR 2026-12-17): the run's `TMPDIR`, read
    /// and write, shared with the chat's other runs. Filled by the app from the chat
    /// that asked, never from a caller's arguments; in no approval, digest or key. `None` (the run
    /// gets a temp of its own, deleted with it) for a run of no chat and a staged root.
    pub chat_tmp: Option<chat_tmp::TempRoot>,
    /// The run's root in place of the vault (ADR 2026-12-16, a `skill_update` with `code`): these
    /// files (relative path and bytes) are written, writable, where the vault would be, the script
    /// starts there, and the vault itself is never laid out, cloned, mounted or looked through.
    /// After a run that ended by itself, what the script left there comes back on
    /// [`Report::root`]. Such a run has nothing else: no `files`, grants, secrets, dependencies or
    /// staged skill (refused otherwise, before anything is made). `None` for every other run.
    pub staged_root: Option<StagedRoot>,
    /// How a longer run is asked for, said when this one times out: what the caller's own tool
    /// takes (`skill_update run_timeout=` for a skill's script). `None`: `run_python`'s
    /// `timeout=`.
    pub timeout_raise: Option<String>,
}

/// A run's root in place of the vault ([`Request::staged_root`]).
#[derive(Debug, Clone)]
pub struct StagedRoot {
    /// The files written there: relative path and bytes.
    pub files: Vec<(String, Vec<u8>)>,
    /// The most of what the script leaves there that is read back (the caller's own limits): past
    /// them nothing is read and nothing comes back ([`RootChanges::over`]).
    pub caps: writeback::Caps,
}

impl Request {
    /// A run whose root is `files` (relative path and bytes) in place of the vault, and nothing
    /// else: no vault files, folders, secrets, dependencies, arguments or staged skill (ADR
    /// 2026-12-16, `skill_update`'s `code`). The caller runs it offline, with no approver.
    pub fn on_staged_root(
        code: String,
        files: Vec<(String, Vec<u8>)>,
        caps: writeback::Caps,
        timeout: Duration,
    ) -> Request {
        Request {
            code,
            dependencies: String::new(),
            files: Vec::new(),
            staged_skill: Vec::new(),
            staged_entry: None,
            skill_view: None,
            args: Vec::new(),
            staged_digest: None,
            grants: Vec::new(),
            approved_folders: None,
            approved_sockets: None,
            allowed: grants::Choices::default(),
            timeout,
            secrets: Vec::new(),
            ignored_vault_lines: Vec::new(),
            staged_root: Some(StagedRoot { files, caps }),
            timeout_raise: None,
            // a script on a private copy of a skill reads nothing of the home folder
            agent_results: None,
            reach_named: false,
            // and shares no chat's temp folder: its temp is its own (ADR 2026-12-17)
            chat_tmp: None,
        }
    }
}

/// Why a run did not happen. The text is what the agent reads, so it says what to do.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no Python found. Install uv ({UV_HINT}) or Python 3, or point agent.python.binary in Writer's settings at one; Writer installs nothing by itself")]
    NoRuntime,
    #[error("the script needs dependencies, which only uv installs, and uv was not found. Install it ({UV_HINT}), or use the standard library only")]
    NeedsUv,
    #[error("agent.python.binary: {0}")]
    BadBinary(String),
    #[error("{0}")]
    BadDependency(String),
    #[error("{0}")]
    BadFile(String),
    /// A folder grant that breaks a rule or is not there (`grants.rs`): the text says which.
    #[error("{0}")]
    BadGrant(String),
    #[error("no sandbox on this machine ({0}); Writer does not run code without one")]
    NoSandbox(String),
    #[error("installing the dependencies failed: {0}")]
    Install(String),
    #[error("could not run the script: {0}")]
    Io(String),
    /// The run names secrets and was not approved (or could not be): no value was read.
    #[error("{0}")]
    Denied(secrets::Denied),
}

impl Error {
    /// The same error with every secret form taken out of its text: a failure after the values
    /// were read (a sandbox or an install message) is a channel too.
    pub(crate) fn scrubbed(self, scrub: &secrets::Scrubber) -> Self {
        match self {
            Error::BadBinary(m) => Error::BadBinary(scrub.text(&m)),
            Error::BadDependency(m) => Error::BadDependency(scrub.text(&m)),
            Error::BadFile(m) => Error::BadFile(scrub.text(&m)),
            Error::BadGrant(m) => Error::BadGrant(scrub.text(&m)),
            Error::NoSandbox(m) => Error::NoSandbox(scrub.text(&m)),
            Error::Install(m) => Error::Install(scrub.text(&m)),
            Error::Io(m) => Error::Io(scrub.text(&m)),
            Error::Denied(secrets::Denied::Refused(m)) => {
                Error::Denied(secrets::Denied::Refused(scrub.text(&m)))
            }
            Error::Denied(secrets::Denied::Unavailable(m)) => {
                Error::Denied(secrets::Denied::Unavailable(scrub.text(&m)))
            }
            other @ (Error::NoRuntime
            | Error::NeedsUv
            | Error::Denied(secrets::Denied::Waiting)) => other,
        }
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e.kind().to_string())
    }
}

#[cfg(test)]
mod tests;
