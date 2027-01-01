//! The settings of a headless host as its agent children read them (ADR 2026-12-30, addendum 2). A
//! `writer` in an agent's shell finds its data folder from its own environment, a folder the agent
//! may write and the host's settings are not in, so the host publishes a copy: one JSON file where a
//! child can read it and, in the container, not change it
//! ([`crate::spawn_identity::child_readable_dir`]), written by `ServeHost` alone when it starts and
//! at every change. [`SNAPSHOT_ENV`] names it, set with `WRITER_HOST` (`agent::env::with_vault`).
//!
//! In such a child the copy is the one source of the global settings
//! (`config::read_global_value`), whatever its own config folder says, and a copy that cannot be
//! read refuses the command (`cli::feature_off`): it never means "the defaults", which are on.
//!
//! It holds the settings the host and the desktop both know. A host-only feature's own (the Matrix
//! server, the bot, who may write to it) are read by the host alone and stay out, but for the one the
//! shell gate asks ([`COMMAND_APPROVALS`]); secrets are never settings.
//!
//! Beside them it says what Python can do on the host, and what the shell gate of a child needs to
//! judge a command as the host does ([`HostFacts`]): a backend whose plugin asks `writer shell_gate`
//! gets that answer in a child. The host's socket is in the same folder ([`host_dir`]).

use crate::config::{ConfigValue, Settings};
use crate::features::{HostKind, HOST_ENV};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The path of the copy, in the environment of a host's agent child.
pub const SNAPSHOT_ENV: &str = "WRITER_HOST_SETTINGS";
pub const SNAPSHOT_FILE: &str = "host-settings.json";
const VERSION: u32 = 3;
const UNREADABLE: &str = "the Writer server's settings cannot be read, so nothing was run";

/// May a chat with nobody at the screen run a shell command after an approval (`agent::gate_source`)?
pub const COMMAND_APPROVALS: &str = "gateway.command-approvals";

/// What the host is, for its children: what their shell gate needs, and what Python can do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostFacts {
    /// The host's private folder, which no command may touch.
    pub data_dir: PathBuf,
    /// The folder of its agents' own folders, on a server that has one (`SpawnIdentity::new`).
    pub agents: Option<PathBuf>,
    /// What else no command may touch.
    pub protected: Vec<PathBuf>,
    /// What the host's Python sandbox can run. A child is told and never looks: it is in the agents'
    /// confinement, where a sandbox of its own may not start though the host's does.
    pub python: crate::pysandbox::Mode,
}

#[derive(Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    host: HostFacts,
    settings: HashMap<String, ConfigValue>,
}

/// Writes the copy of `settings` in `dir`. When it cannot, an older one there is removed: a child is
/// then refused instead of following a switch that has changed.
pub fn write(dir: &Path, host: HostFacts, settings: &Settings) -> Result<(), String> {
    let settings = crate::config::settings_schema_with(HostKind::Host)
        .into_iter()
        .filter(|d| d.key == COMMAND_APPROVALS || crate::config::schema_default(&d.key).is_some())
        .filter_map(|d| {
            let value = settings.get_global_or_default(&d.key)?.clone();
            Some((d.key, value))
        })
        .collect();
    let version = VERSION;
    let snapshot = Snapshot {
        version,
        host,
        settings,
    };
    serde_json::to_vec(&snapshot)
        .map_err(|e| e.to_string())
        .and_then(|bytes| crate::plugins::write_atomic_mode(dir, SNAPSHOT_FILE, &bytes, 0o600))
        .map_err(|e| {
            let _ = std::fs::remove_file(dir.join(SNAPSHOT_FILE));
            format!("the settings for the agents could not be written ({e})")
        })
}

/// Where this process's global settings come from.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    /// Its own config file: the desktop, the host itself, a `writer` in the user's terminal.
    Own,
    /// A host's child: the copy at this path (`None`: the host named none, so nothing is known).
    Host(Option<PathBuf>),
}

impl Source {
    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Source {
        match var(SNAPSHOT_ENV).filter(|v| !v.is_empty()) {
            Some(path) => Source::Host(Some(path.into())),
            None if HostKind::is_child(var(HOST_ENV).as_deref()) => Source::Host(None),
            None => Source::Own,
        }
    }

    #[cfg(not(test))]
    fn current() -> Source {
        static SOURCE: std::sync::OnceLock<Source> = std::sync::OnceLock::new();
        SOURCE
            .get_or_init(|| Source::from_vars(|k| std::env::var_os(k)))
            .clone()
    }

    #[cfg(test)]
    fn current() -> Source {
        CHILD.with_borrow(|s| s.clone())
    }
}

#[cfg(test)]
thread_local! {
    static CHILD: std::cell::RefCell<Source> = const { std::cell::RefCell::new(Source::Own) };
}

/// Makes this test's thread (and no other) read its settings as a process with this environment
/// does, until it is dropped.
#[cfg(test)]
pub(crate) struct ChildGuard(Source);

#[cfg(test)]
impl ChildGuard {
    pub(crate) fn new(env: &[(String, String)]) -> Self {
        let source = Source::from_vars(|k| {
            let (_, v) = env.iter().find(|(name, _)| name == k)?;
            Some(v.into())
        });
        Self(CHILD.replace(source))
    }

    /// A child of a server whose Python can do `python`; the server's copy is written in `dir`.
    pub(crate) fn of_server(dir: &Path, python: crate::pysandbox::Mode) -> Self {
        let facts = HostFacts {
            data_dir: dir.to_path_buf(),
            agents: None,
            protected: Vec::new(),
            python,
        };
        let settings = Settings::new_with_schema(dir.to_path_buf(), HostKind::Host).unwrap();
        write(dir, facts, &settings).unwrap();
        let copy = dir.join(SNAPSHOT_FILE).to_string_lossy().into_owned();
        Self::new(&[(SNAPSHOT_ENV.to_string(), copy)])
    }
}

#[cfg(test)]
impl Drop for ChildGuard {
    fn drop(&mut self) {
        CHILD.set(self.0.clone());
    }
}

fn read(path: Option<&Path>) -> Result<Snapshot, String> {
    path.and_then(|p| std::fs::read(p).ok())
        .and_then(|bytes| serde_json::from_slice::<Snapshot>(&bytes).ok())
        .filter(|s| s.version == VERSION)
        .ok_or_else(|| UNREADABLE.to_string())
}

fn current() -> Option<Result<Snapshot, String>> {
    match Source::current() {
        Source::Own => None,
        Source::Host(path) => Some(read(path.as_deref())),
    }
}

/// What Python can do on the host this process is a child of; `None` for a process of no host. A copy
/// that cannot be read says nothing runs.
pub fn python() -> Option<crate::pysandbox::Mode> {
    Some(host()?.map_or_else(crate::pysandbox::Mode::Nothing, |h| h.python))
}

/// The folder the host this process is a child of keeps for its children, its socket included
/// (`spawn_identity::child_readable_dir`); `None` for a process of no host. A child's own data folder
/// is the agents'.
pub fn host_dir() -> Option<PathBuf> {
    match Source::current() {
        Source::Host(Some(path)) => path.parent().map(Path::to_path_buf),
        Source::Host(None) | Source::Own => None,
    }
}

/// The settings the host published for this process, read again at each call (`writer mcp` lives as
/// long as its chat); `None` for a process that has its own config file.
pub fn published() -> Option<Result<HashMap<String, ConfigValue>, String>> {
    Some(current()?.map(|s| s.settings))
}

/// What the host this process is a child of said of itself; `None` for a process of no host.
pub fn host() -> Option<Result<HostFacts, String>> {
    Some(current()?.map(|s| s.host))
}

/// Why this process cannot know its settings, when it is a host's child that cannot read them.
pub fn unreadable() -> Option<String> {
    published()?.err()
}
