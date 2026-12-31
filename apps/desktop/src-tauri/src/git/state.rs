//! Device-local state of the feature in a vault: `.writer/git/state.json` (the managed ignore
//! block keeps `.writer/git/` out of the repository, so it never syncs): the pause flag and
//! "stopped", Writer's setup record seen from the other side. Stopping version history for a
//! vault never touches `.git`; it only records that Writer must not set the vault up again by
//! itself. A file that is there and cannot be read says stopped and paused, and is never replaced.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
struct State {
    #[serde(default)]
    paused: bool,
    /// The user chose "Stop version history": no automatic setup, no automatic commit.
    #[serde(default)]
    stopped: bool,
    /// "Pause sync": versions go on, nothing is fetched or pushed.
    #[serde(default)]
    sync_paused: bool,
    /// Where HTTPS passwords come from (`token` or `gh`), the choice of Settings > Git.
    #[serde(default)]
    credentials: Option<String>,
    /// The host the token was saved for: Writer's helper answers no other.
    #[serde(default)]
    token_host: Option<String>,
    /// A headless host is bringing a remote's history into the vault (`host::clone`).
    #[serde(default)]
    cloning: bool,
    /// The notes of a served vault that its last scan found in no version and that none will hold.
    #[serde(default)]
    hidden: super::served::Hidden,
    /// A served vault came up empty over a history that holds notes (`host::opened`).
    #[serde(default)]
    emptied: bool,
}

const FILE: &str = "state.json";

fn load(root: &Path) -> io::Result<State> {
    Ok(super::read_local(root, FILE)?.unwrap_or_default())
}

fn read(root: &Path) -> State {
    load(root).unwrap_or_else(|_| State {
        paused: true,
        stopped: true,
        sync_paused: true,
        ..State::default()
    })
}

/// The one write: what `change` leaves of the file as it reads now.
fn update(root: &Path, change: impl FnOnce(&mut State)) -> io::Result<()> {
    let mut state = load(root)?;
    change(&mut state);
    let text = serde_json::to_string_pretty(&state).map_err(io::Error::other)?;
    super::write_local(root, FILE, &text)
}

/// Also while the vault's conflicts cannot be read: a commit would take a file in conflict along.
pub fn paused(root: &Path) -> bool {
    read(root).paused || super::conflicts::read(root).is_err()
}

pub fn stopped(root: &Path) -> bool {
    read(root).stopped
}

/// Resuming says what still holds the vault back.
pub fn set_paused(root: &Path, paused: bool) -> io::Result<()> {
    if !paused {
        super::conflicts::read(root)?;
    }
    update(root, |s| s.paused = paused)
}

pub fn set_stopped(root: &Path, stopped: bool) -> io::Result<()> {
    update(root, |s| s.stopped = stopped)
}

pub fn sync_paused(root: &Path) -> bool {
    read(root).sync_paused
}

pub fn set_sync_paused(root: &Path, sync_paused: bool) -> io::Result<()> {
    update(root, |s| s.sync_paused = sync_paused)
}

/// The credential source the user chose for this vault's remote (the token by default).
pub fn credential_source(root: &Path) -> super::transport::Source {
    read(root)
        .credentials
        .as_deref()
        .and_then(super::transport::Source::parse)
        .unwrap_or(super::transport::Source::Token)
}

pub fn set_credential_source(root: &Path, source: super::transport::Source) -> io::Result<()> {
    update(root, |s| s.credentials = Some(source.arg().to_string()))
}

/// A clone is under way, or was when the host stopped.
pub fn cloning(root: &Path) -> bool {
    read(root).cloning
}

pub(super) fn set_cloning(root: &Path, cloning: bool) -> io::Result<()> {
    update(root, |s| s.cloning = cloning)
}

pub(super) fn emptied(root: &Path) -> bool {
    read(root).emptied
}

pub(super) fn set_emptied(root: &Path, emptied: bool) -> io::Result<()> {
    update(root, |s| s.emptied = emptied)
}

pub(super) fn hidden(root: &Path) -> super::served::Hidden {
    read(root).hidden
}

/// Written only when it changes: it is told with every look at the vault.
pub(super) fn set_hidden(root: &Path, hidden: super::served::Hidden) -> io::Result<()> {
    if load(root)?.hidden == hidden {
        return Ok(());
    }
    update(root, |s| s.hidden = hidden)
}

/// The host the saved token belongs to.
pub fn token_host(root: &Path) -> Option<String> {
    read(root).token_host
}

pub fn set_token_host(root: &Path, host: Option<String>) -> io::Result<()> {
    update(root, |s| s.token_host = host)
}
