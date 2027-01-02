//! Local version history for a vault: the engine behind the built-in feature `git` (ADR
//! 2026-11-18 "sync vaults with a built-in Git feature", spec `SPECs/git-sync-spec.md`; phase 1 is
//! local history only, no remote and no network). Tauri-free, so the app and the `writer git:*`
//! CLI commands (and through them the MCP tools and the agent skill) run the same code.
//!
//! This module is the only code that names `gix` (a test scans the sources for it):
//!
//! - `repo.rs`: open, init, status, commit of a set of paths, history of a path, the commit
//!   identity exactly as `git commit` resolves it (never guessed);
//! - `message.rs`: the commit message builder (`type(scope): subject` plus trailers) and its reader;
//! - `ignore.rs`: the managed block of the vault's `.gitignore`;
//! - `scheduler.rs`: the cadence state machine (pure, time is an argument);
//! - `config_write.rs`: the repository's own config and remote bookkeeping (add, set-url, remove, tracking
//!   branch) through gix, never the user's config;
//! - `note_history.rs`: the one pass over the history that gives every note its last content
//!   commit and its first commit (the note-timestamps migration);
//! - `history.rs`: file versions, deleted files, diffs and Restore (shared text diff);
//! - `baseline.rs`: what the history can vouch for about a file as it was when an agent turn began
//!   (the agent's `agent.turn-baseline`, ADR 2026-11-23);
//! - `state.rs`: the pause and stop flags; `device.rs`: the device name.
//!
//! [`setup`] and [`commit_user`] are the two operations the app and the CLI share.

pub mod api;
pub mod baseline;
pub mod config_write;
#[cfg(test)]
mod config_write_tests;
pub mod conflicts;
pub mod credential;
pub mod deploy_keys;
pub mod device;
pub mod forge;
pub mod forge_hosts;
pub mod forgejo;
pub mod github;
pub mod guard;
pub mod history;
pub mod host;
#[cfg(test)]
pub(crate) mod host_rig;
pub mod ignore;
pub mod lfs;
#[cfg(test)]
mod lfs_tests;
pub mod location;
#[cfg(test)]
pub(crate) mod log_tests;
pub mod merge;
mod merge_chat;
pub mod message;
pub mod note_history;
pub mod plugin_scan;
pub mod remote_url;
pub mod renames;
pub mod repo;
pub mod resolve;
pub mod scheduler;
pub mod served;
pub mod signin;
pub mod signing;
#[cfg(test)]
mod signing_tests;
pub mod ssh;
pub mod state;
pub mod sync;
#[cfg(test)]
pub(crate) mod test_child;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;
pub mod transport;
pub mod vouch;

pub use lfs::Lfs;
pub use message::Change;
pub use repo::{Error, Identities, Identity, LogEntry, Repo, Result};
pub use signing::Signing;

use crate::agent::api::{chat_note, ChatNote};
use message::{Message, Scope, TemplateCtx};
use std::path::Path;
use sync::RemoteInfo;

/// The feature's device-local folder in a vault (`state.json`, `conflicts.json`,
/// `sync-state.json`, `plugin-scan.json`): kept out of the repository by the managed ignore block,
/// and never written by a sync, whatever a remote tree holds.
pub const LOCAL_DIR: &str = ".writer/git";

/// The one write of a device-local file: atomic (`vault_ops::write_bytes`), the folder made first.
pub fn write_local(root: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let at = location::of(root);
    // one is never written for a folder the host only reads
    at.writable().map_err(std::io::Error::other)?;
    let (base, rel) = at.local(name);
    crate::vault_ops::write_settings(base, &rel, text.as_bytes())
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Larger than any device-local file; a bigger one is not read.
const MAX_LOCAL_BYTES: u64 = 16 * 1024 * 1024;

/// A device-local file, `None` when there is none. One that is there and does not read (a link, not
/// text, not JSON) is an error and never "nothing": the user may have stopped the vault's history
/// in it, or a file may be in conflict. Its readers go on as stopped or paused, and no write
/// replaces it. The error says how to go on, and is logged once until the file reads again (the
/// status is asked every few seconds).
fn read_local<T: serde::de::DeserializeOwned>(
    root: &Path,
    name: &str,
) -> std::io::Result<Option<T>> {
    static TOLD: crate::told_once::ToldOnce = crate::told_once::ToldOnce::new();
    let at = location::of(root);
    let (base, rel) = at.local(name);
    if at.kind != location::Kind::Vault && !base.exists() {
        return Ok(None);
    }
    let read = crate::vault_ops::read_json_settings(base, &rel, MAX_LOCAL_BYTES);
    TOLD.read(&base.join(&rel), read, |e| {
        log::warn!(target: "git", "git: a file of the version history cannot be read: {e}");
    })
    .map_err(|e| std::io::Error::other(format!("{e}: fix it or delete it")))
}

/// The text of the rule file `rel` of the vault (`.gitignore`, `.gitattributes`), empty when there
/// is none. A link that leads out of the vault is the user's own setup on the desktop and an error
/// on a headless host (`vault_ops::follows_own_links`).
pub fn read_rules(root: &Path, rel: &str) -> std::io::Result<String> {
    if location::served(root) {
        // the agent's to write: any size, any kind of file
        let bytes = served::rules_at(&root.canonicalize()?.join(rel))?;
        return String::from_utf8(bytes).map_err(std::io::Error::other);
    }
    let read = crate::vault_ops::settle_own(root, rel);
    match read.and_then(|abs| crate::vault_ops::read_text(&abs)) {
        Err(crate::vault_ops::VaultOpError::NotFound(_)) => Ok(String::new()),
        read => read.map_err(|e| std::io::Error::other(e.to_string())),
    }
}

/// Writes what [`read_rules`] reads, atomically.
pub fn write_rules(root: &Path, rel: &str, text: &str) -> std::io::Result<()> {
    crate::vault_ops::settle_own(root, rel)
        .and_then(|abs| crate::vault_ops::write_text(&abs, text))
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// Removes a device-local file; one already gone is fine.
pub fn remove_local(root: &Path, name: &str) -> std::io::Result<()> {
    let at = location::of(root);
    let (base, rel) = at.local(name);
    if at.kind != location::Kind::Vault && !base.exists() {
        return Ok(());
    }
    crate::vault_ops::settle_own(base, &rel)
        .and_then(|abs| crate::vault_ops::remove_file(&abs))
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// How the vault gets its history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupMode {
    /// `git init` when the vault is not a repository.
    LocalOnly,
    /// The vault already is a repository; its history and branch are kept as they are.
    Existing,
}

/// A merge, rebase or the like that the user (or a tool) has under way in the repository: Writer
/// commits nothing while one is, and the vault resumes by itself when the markers go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operation {
    Merge,
    CherryPick,
    Revert,
    Rebase,
    Bisect,
    DetachedHead,
    /// A headless host found the vault empty where the history holds notes (`host::opened`).
    EmptyVault,
}

impl Operation {
    /// `merge in progress`, `detached HEAD` ...
    pub fn label(self) -> &'static str {
        match self {
            Operation::Merge => "merge in progress",
            Operation::CherryPick => "cherry-pick in progress",
            Operation::Revert => "revert in progress",
            Operation::Rebase => "rebase in progress",
            Operation::Bisect => "bisect in progress",
            Operation::DetachedHead => "detached HEAD",
            Operation::EmptyVault => "the vault folder is empty",
        }
    }
}

/// What the repository at `root` is in the middle of, read from the markers git leaves in `.git`
/// (`MERGE_HEAD`, `CHERRY_PICK_HEAD`, `REVERT_HEAD`, `rebase-merge/`, `rebase-apply/`,
/// `BISECT_LOG`) and from a `HEAD` that names no branch. `None` when it is idle (or not a
/// repository with its own `.git` folder).
pub fn operation(root: &Path) -> Option<Operation> {
    let at = location::of(root);
    let dir = &at.git_dir;
    if at.only_shown() || !dir.is_dir() {
        return None;
    }
    if at.kind == location::Kind::Private && state::emptied(root) {
        return Some(Operation::EmptyVault);
    }
    const MARKERS: [(&str, Operation); 6] = [
        ("MERGE_HEAD", Operation::Merge),
        ("CHERRY_PICK_HEAD", Operation::CherryPick),
        ("REVERT_HEAD", Operation::Revert),
        ("rebase-merge", Operation::Rebase),
        ("rebase-apply", Operation::Rebase),
        ("BISECT_LOG", Operation::Bisect),
    ];
    if let Some((_, op)) = MARKERS.iter().find(|(m, _)| dir.join(m).exists()) {
        return Some(*op);
    }
    // only whether it names a branch is kept, never what it says
    let head = std::fs::read_to_string(dir.join("HEAD")).ok()?;
    let head = head.trim();
    (!head.is_empty() && !head.starts_with("ref:")).then_some(Operation::DetachedHead)
}

/// A vault is set up when it is a repository holding Writer's managed ignore block and the user has
/// not chosen "Stop version history" for it. In a vault a headless host serves the block is in the
/// agent's reach, so what counts there is that the host's own repository was made (and is not still
/// being filled by a clone); the block is put back before each version ([`before_commit`]).
pub fn is_set_up(root: &Path) -> bool {
    let at = location::of(root);
    let made = match at.kind {
        location::Kind::ReadOnly => false,
        location::Kind::Private => at.exists() && !state::cloning(root),
        location::Kind::Vault => {
            at.exists() && read_rules(root, ignore::FILE).is_ok_and(|t| ignore::has_block(&t))
        }
    };
    made && !state::stopped(root)
}

/// A folder above the vault is a repository (a docs folder in a code repo): Writer never sets
/// history up there by itself, and never commits into that repository.
pub fn in_parent_repo(root: &Path) -> bool {
    root.ancestors()
        .skip(1)
        .any(|dir| dir.join(".git").exists())
}

/// What [`auto_setup`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Auto {
    /// The vault was already set up.
    Already,
    /// The user chose "Stop version history" for this vault.
    Stopped,
    /// A folder above the vault is a repository: the user chooses (never a silent commit there).
    InParentRepo,
    /// A merge, rebase or the like is under way in the repository: nothing is written.
    Paused,
    /// The vault came to a headless host as a clone, or `git.setup` never ran for it: nothing is
    /// written.
    ReadOnly,
    /// The vault is now set up. `committed` is false when git has no identity (the first commit
    /// comes with the first commit after the user sets one) or when the vault was already a
    /// repository (no extra commit until there are changes).
    Done { committed: bool },
}

/// Sets a vault up by default when it opens (spec "Setup", the user 2026-11-20): a vault that is
/// itself a repository is used as it is (the managed ignore block is written, no commit); one
/// inside another repository is left for the user to choose; any other gets `git init`, the ignore
/// block and the first commit `chore(setup)`. No identity: the repository and the block are made
/// but no commit, and the "Set your git name and email" state follows.
///
/// A headless host makes no history by itself: `git.setup` does ([`host::setup`]), because it brings
/// the name the versions carry. A vault it has set up is looked at as it opens ([`host::opened`]).
pub fn auto_setup(root: &Path, device: &str) -> Result<Auto> {
    match location::of(root).kind {
        location::Kind::ReadOnly => return Ok(Auto::ReadOnly),
        location::Kind::Private => {
            host::opened(root).map_err(sync_error)?;
            return Ok(Auto::Already);
        }
        location::Kind::Vault => {}
    }
    if state::stopped(root) {
        return Ok(Auto::Stopped);
    }
    if is_set_up(root) {
        return Ok(Auto::Already);
    }
    if operation(root).is_some() {
        return Ok(Auto::Paused);
    }
    if Repo::open(root)?.is_some() {
        sync::recover(root, None, device).map_err(sync_error)?;
        ignore::ensure(root)?;
        return Ok(Auto::Done { committed: false });
    }
    if in_parent_repo(root) {
        return Ok(Auto::InParentRepo);
    }
    let repo = Repo::init(root)?;
    ignore::ensure(root)?;
    finish_setup(root, &repo, device)
}

/// The first commit of a freshly made repository, when git has an identity for it. It holds what any
/// version may ([`pending`]).
fn finish_setup(root: &Path, repo: &Repo, device: &str) -> Result<Auto> {
    if repo.identities().is_err() {
        return Ok(Auto::Done { committed: false });
    }
    let changes = pending(root, repo)?;
    let message = Message::chore(Scope::Setup, "start version history", device);
    repo.commit(&changes, &message)?;
    Ok(Auto::Done { committed: true })
}

/// "Stop version history" for one vault: Writer forgets its setup (device-local), commits nothing
/// more by itself and does not set the vault up again. `.git` and the history stay untouched.
pub fn stop(root: &Path) -> std::io::Result<()> {
    state::set_stopped(root, true)
}

/// Sets the vault up: the repository, the ignore block, and the first commit (`chore(setup)`) of a
/// repository with no history, or a `chore(ignore)` commit of the `.gitignore` alone when the
/// block changed. Fails with [`Error::NoIdentity`] before writing anything into the vault when git
/// has no name and email (a `git init` done by this call stays: it is what the user asked for).
pub fn setup(root: &Path, mode: SetupMode, device: &str) -> Result<()> {
    let repo = match mode {
        SetupMode::LocalOnly => Repo::init(root)?,
        SetupMode::Existing => Repo::open(root)?.ok_or(Error::NotARepo)?,
    };
    repo.identities()?;
    sync::recover(root, None, device).map_err(sync_error)?;
    state::set_stopped(root, false)?;
    let ignore_changed = ignore::ensure(root)?;
    if !repo.has_commits() {
        let changes = repo.changes()?;
        let message = Message::chore(Scope::Setup, "start version history", device);
        repo.commit(&changes, &message)?;
    } else if ignore_changed {
        let message = Message::chore(Scope::Ignore, "update ignored files", device);
        repo.commit(&[Change::Edit(".gitignore".into())], &message)?;
    }
    Ok(())
}

/// The "Sign commits" switch: `commit.gpgsign` in the vault's own `.git/config`, never the global
/// one. Turning it on needs a signing key that resolves (Writer reads none, and never runs a
/// signer to find out); turning it off writes `false` locally, which also overrides a global `true`.
pub fn set_signing(root: &Path, on: bool) -> std::result::Result<(), String> {
    if on
        && !Repo::open(root)
            .ok()
            .flatten()
            .is_some_and(|r| r.signing_key_resolves())
    {
        return Err("Set up a signing key in git first".into());
    }
    signing::set_local(root, on).map_err(|_| "Could not change the setting".to_string())
}

/// Whether a commit in this vault runs a signer (the budget of a commit then needs room for it).
/// A repository that cannot be opened answers `false`: no commit is made there at all.
pub fn signs_commits(root: &Path) -> bool {
    Repo::open(root)
        .ok()
        .flatten()
        .is_some_and(|r| r.signs_commits())
}

/// Whether a remote is linked (`remote.origin.url`).
pub fn has_remote(repo: &Repo) -> bool {
    repo.config_string(&format!("remote.{}.url", transport::REMOTE))
        .is_some()
}

/// What every commit does first (user, agent, setup), under the caller's write lock: finish a sync
/// that was interrupted after it moved the branch (otherwise the files it had not written yet
/// would be committed back at their old version, reverting the other device's changes), then
/// forget the conflicts the user settled. `None` when the vault is not a repository.
fn before_commit(root: &Path, device: &str) -> Result<Option<Repo>> {
    let at = location::of(root);
    if at.only_shown() && at.exists() {
        at.writable()?;
    }
    sync::recover(root, None, device).map_err(sync_error)?;
    let Some(repo) = Repo::open(root)? else {
        return Ok(None);
    };
    if location::of(root).kind == location::Kind::Private && operation(root).is_none() {
        host::restore_rules(root)?;
    }
    conflicts::forget_settled(root, &looked_over(root, &repo)?)?;
    Ok(Some(repo))
}

/// The changes of the vault; what a host's look at it found that no version will hold is kept for its
/// status ([`host::attention`]).
fn looked_over(root: &Path, repo: &Repo) -> Result<Vec<Change>> {
    let (changes, hidden) = repo.changes_and_hidden()?;
    if location::of(root).kind == location::Kind::Private {
        state::set_hidden(root, hidden)?;
    }
    Ok(changes)
}

/// A sync failure met by a commit's recovery, as the engine's error.
fn sync_error(e: sync::Error) -> Error {
    match e {
        sync::Error::Repo(r) => r,
        sync::Error::Io(e) => Error::Io(e),
        other => Error::Operation(other.to_string()),
    }
}

/// Splits `changes` into what a version may hold and the plugin settings the token scan holds back.
/// Never in a version: a file the last sync could not settle (`blocked`, of `conflicts.json`) and,
/// while a remote is linked, a plugin's `data.json` that looks like it holds a token (spec "Plugin
/// settings and secrets"). Both stay on disk as pending changes the status does not count.
fn committable(
    root: &Path,
    repo: &Repo,
    changes: Vec<Change>,
    blocked: &[String],
) -> (Vec<Change>, Vec<plugin_scan::Held>) {
    // what the managed block names stays out of a host's versions whatever the vault's other rules
    // say: the agent can write a `!` line after the block
    let private = location::of(root).kind == location::Kind::Private;
    let changes: Vec<Change> = changes
        .into_iter()
        .filter(|c| !private || matches!(c, Change::Delete(_)) || !ignore::device_local(c.path()))
        .collect();
    let scan = has_remote(repo);
    let held = if scan {
        plugin_scan::held_among(
            root,
            changes
                .iter()
                .filter(|c| !matches!(c, Change::Delete(_)))
                .map(|c| c.path()),
        )
    } else {
        Vec::new()
    };
    let keep = changes
        .into_iter()
        .filter(|c| {
            !blocked.iter().any(|b| b == c.path()) && !held.iter().any(|h| h.path == c.path())
        })
        .collect();
    (keep, held)
}

/// The pending changes a version made now may hold ([`committable`]).
fn pending(root: &Path, repo: &Repo) -> Result<Vec<Change>> {
    let blocked = conflicts::paths(root)?;
    Ok(committable(root, repo, repo.changes()?, &blocked).0)
}

/// With LFS enabled, `git lfs install --local` in the vault's repository, once (it is skipped
/// when the repository's config already has the filter): the filters and hooks for the user's
/// own git; Writer records pointers itself. Idempotent, local config only.
pub fn ensure_lfs(
    exec: &transport::Exec,
    root: &Path,
    lfs: Lfs,
) -> std::result::Result<(), transport::TransportError> {
    // its filters and hooks are for the user's own git, and nobody has one in a host's repository
    if !lfs.enabled || location::hosted(root) {
        return Ok(());
    }
    let configured = Repo::open(root)
        .ok()
        .flatten()
        .is_some_and(|r| lfs::installed_in(r.common_dir()));
    if configured {
        return Ok(());
    }
    transport::Transport {
        exec,
        root,
        helper: None,
        secrets: Vec::new(),
    }
    .lfs_install()
}

/// Whether a user commit also commits the chat notes that changed (as `agent(chat)`, a commit of
/// their own). A turn's own commit takes its chat's note, so the commit made when a turn is about
/// to start holds them back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatNotes {
    Commit,
    Hold,
}

/// Commits the user's pending changes, then the chat notes' own `agent(chat)` commit: chat notes
/// are never part of a user commit. `None` when there is nothing to commit.
pub fn commit_user(
    root: &Path,
    template: &str,
    ctx: &TemplateCtx,
    device: &str,
    lfs: Lfs,
) -> Result<Option<String>> {
    commit_user_with(root, template, ctx, device, lfs, ChatNotes::Commit, None)
}

/// The repository for a commit: LFS settings, and git's children (the signer) run through `exec`
/// (the feature's scope) when one is given, else through a runner with no scope (the CLI).
fn configured(repo: Repo, lfs: Lfs, exec: Option<&transport::Exec>) -> Repo {
    let repo = repo.with_lfs(lfs);
    match exec {
        Some(e) => repo.with_exec(e.clone()),
        None => repo,
    }
}

pub fn commit_user_with(
    root: &Path,
    template: &str,
    ctx: &TemplateCtx,
    device: &str,
    lfs: Lfs,
    chats: ChatNotes,
    exec: Option<&transport::Exec>,
) -> Result<Option<String>> {
    let Some(repo) = before_commit(root, device)?.map(|r| configured(r, lfs, exec)) else {
        return Ok(None);
    };
    let changes = pending(root, &repo)?;
    if changes.is_empty() {
        return Ok(None);
    }
    // the first commit of an empty repository is the setup commit (an automatic setup that had no
    // git identity yet): it holds everything there is
    if !repo.has_commits() {
        let message = Message::chore(Scope::Setup, "start version history", device);
        return repo.commit(&changes, &message).map(Some);
    }
    let (notes, changes): (Vec<Change>, Vec<Change>) =
        changes.into_iter().partition(message::is_chat_change);
    let mut made = None;
    if !changes.is_empty() {
        let message = Message::user(&changes, template, ctx, device);
        made = Some(repo.commit(&changes, &message)?);
    }
    if chats == ChatNotes::Commit && !notes.is_empty() {
        // a fresh repository: the first commit moved the branch and the index
        let repo = configured(Repo::open(root)?.ok_or(Error::NotARepo)?, lfs, exec);
        let message = Message::chat(&chat_refs(root, &repo, &notes), device);
        match repo.commit(&notes, &message) {
            Ok(id) => made = Some(id),
            // the user's files are committed: that is the answer, the notes stay pending
            Err(Error::OutOfTime) if made.is_some() => {}
            Err(e) => return Err(e),
        }
    }
    Ok(made)
}

/// Commits, as one commit with `message`, exactly the pending changes `pick` accepts and nothing
/// else (the rest of the working tree stays pending): what a bulk operation of Writer's own that
/// must not sweep up the user's other edits uses (the note-timestamps migration). `None` when
/// none of them is pending. Refuses like every commit during a merge, a rebase and the like.
pub fn commit_picked(
    root: &Path,
    device: &str,
    pick: &dyn Fn(&Change) -> bool,
    message: &Message,
    lfs: Lfs,
    exec: Option<&transport::Exec>,
) -> Result<Option<String>> {
    let Some(repo) = before_commit(root, device)?.map(|r| configured(r, lfs, exec)) else {
        return Ok(None);
    };
    let picked: Vec<Change> = pending(root, &repo)?
        .into_iter()
        .filter(|c| pick(c))
        .collect();
    if picked.is_empty() {
        return Ok(None);
    }
    repo.commit(&picked, message).map(Some)
}

/// The chat a changed chat note is (id and title from its note, the committed one for a delete).
fn chat_note_of(root: &Path, repo: &Repo, change: &Change) -> Option<ChatNote> {
    // the front matter is at the top: no more than this is read of a note that can be a megabyte
    const HEAD: usize = 64 * 1024;
    let bytes = match change {
        Change::Delete(rel) => {
            let id = repo.blob_id_at("HEAD", rel).ok()??;
            let mut b = repo.blob(&id).ok()?;
            b.truncate(HEAD);
            b
        }
        other => {
            use std::io::Read;
            let mut b = Vec::new();
            let path = crate::vault_ops::settle(root, &root.join(other.path())).ok()?;
            crate::open_folder::open(&path)
                .ok()?
                .take(HEAD as u64)
                .read_to_end(&mut b)
                .ok()?;
            b
        }
    };
    chat_note(&String::from_utf8_lossy(&bytes))
}

/// `(chat id, title)` of the chats `notes` belong to, one per chat. A note that cannot be read as
/// a chat note is named "Chat" and has no id.
fn chat_refs(root: &Path, repo: &Repo, notes: &[Change]) -> Vec<(Option<String>, String)> {
    let mut out: Vec<(Option<String>, String)> = Vec::new();
    for change in notes {
        let entry = match chat_note_of(root, repo, change) {
            Some(n) => (Some(n.id), n.title),
            None => (None, "Chat".to_string()),
        };
        if entry.0.is_none() || !out.iter().any(|(id, _)| *id == entry.0) {
            out.push(entry);
        }
    }
    out
}

/// The `agent(chat)` message of `changes` when they are all chat notes (a restore of one, the
/// edits of one kept before it): chat notes are never filed as the user's own. `None` otherwise.
pub(crate) fn chat_message(
    root: &Path,
    repo: &Repo,
    changes: &[Change],
    device: &str,
) -> Option<Message> {
    (!changes.is_empty() && changes.iter().all(message::is_chat_change))
        .then(|| Message::chat(&chat_refs(root, repo, changes), device))
}

/// Commits the files a finished agent turn changed (those still different from HEAD), with its
/// chat's note when that changed too: one turn is one commit. `None` when none of them is.
pub fn commit_agent(
    root: &Path,
    turn: &scheduler::AgentTurn,
    fallback_title: &str,
    device: &str,
    lfs: Lfs,
) -> Result<Option<String>> {
    commit_agent_with(root, turn, fallback_title, device, lfs, None)
}

pub fn commit_agent_with(
    root: &Path,
    turn: &scheduler::AgentTurn,
    fallback_title: &str,
    device: &str,
    lfs: Lfs,
    exec: Option<&transport::Exec>,
) -> Result<Option<String>> {
    let Some(repo) = before_commit(root, device)?.map(|r| configured(r, lfs, exec)) else {
        return Ok(None);
    };
    let touched: std::collections::BTreeSet<&str> = turn.files.iter().map(String::as_str).collect();
    let (notes, rest): (Vec<Change>, Vec<Change>) = pending(root, &repo)?
        .into_iter()
        .partition(message::is_chat_change);
    let mut changes: Vec<Change> = rest
        .into_iter()
        .filter(|c| match c {
            Change::Move { from, to } => {
                touched.contains(from.as_str()) || touched.contains(to.as_str())
            }
            other => touched.contains(other.path()),
        })
        .collect();
    // this chat's note only: another chat's goes in its own `agent(chat)` commit
    let own: Vec<Change> = notes
        .into_iter()
        .filter(|c| chat_note_of(root, &repo, c).is_some_and(|n| n.id == turn.chat_id))
        .collect();
    if changes.is_empty() && own.is_empty() {
        return Ok(None);
    }
    let message = if changes.is_empty() {
        let mut m = Message::chat(&chat_refs(root, &repo, &own), device);
        m.trailers.turn = turn.turn_id.clone();
        m
    } else {
        let title = if turn.title.trim().is_empty() {
            fallback_title
        } else {
            &turn.title
        };
        Message::agent(&changes, title, turn.info(), device)
    };
    changes.extend(own);
    repo.commit(&changes, &message).map(Some)
}

/// The vault's state for the status item and `writer git:status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The vault is a repository (set up by Writer or not).
    pub has_repo: bool,
    pub set_up: bool,
    /// A folder above the vault is a repository: setup is the user's choice.
    pub parent_repo: bool,
    /// The user chose "Stop version history" for this vault.
    pub stopped: bool,
    /// A merge, rebase or the like is under way: Writer commits nothing until it is over.
    pub operation: Option<Operation>,
    pub paused: bool,
    pub changes: Vec<Change>,
    /// Committer time of HEAD, seconds.
    pub last_commit: Option<i64>,
    /// Files over the size Writer versions (LFS off, or git-lfs missing), vault-relative.
    pub too_large: Vec<String>,
    /// Files Writer's `.gitattributes` block tracks in LFS (as pointers in HEAD).
    pub lfs_files: usize,
    /// The identity problem that would stop a commit, if any.
    pub identity_error: bool,
    /// What git says about signing commits here (the vault's own config included).
    pub signing: Signing,
    /// The remote, ahead and behind; `url: None` without one.
    pub remote: RemoteInfo,
    pub sync_paused: bool,
    /// Files the last sync could not settle: their version stays on disk, never committed.
    pub conflicts: Vec<conflicts::Record>,
    /// Binaries kept beside the remote's version, `(file, copy)`.
    pub copies: Vec<(String, String)>,
    /// Files restored because one side deleted what the other edited.
    pub restored: Vec<String>,
    /// Paths a remote tree held that the sync refused to write.
    pub refused: Vec<String>,
    /// Plugin settings the token scan holds back from versions and from the push.
    pub held: Vec<plugin_scan::Held>,
}

/// Whether git has an identity for a vault, and what it says about signing, remembered per vault so
/// the status poll does not resolve the identity and read the config every few seconds. Refreshed when the settings page opens and when a commit fails
/// (`status(.., refresh = true)`, [`IdentityCache::forget`]). Owned by the caller (the feature's
/// `Vaults`, or a CLI command's own), never a static.
#[derive(Default)]
pub struct IdentityCache {
    missing: parking_lot::Mutex<std::collections::HashMap<std::path::PathBuf, bool>>,
    signing: parking_lot::Mutex<std::collections::HashMap<std::path::PathBuf, Signing>>,
}

impl IdentityCache {
    pub fn forget(&self, root: &Path) {
        self.missing.lock().remove(root);
        self.signing.lock().remove(root);
    }

    fn signing(&self, repo: &Repo, refresh: bool) -> Signing {
        if !refresh {
            if let Some(known) = self.signing.lock().get(repo.root()) {
                return *known;
            }
        }
        let now = repo.signing();
        self.signing.lock().insert(repo.root().to_path_buf(), now);
        now
    }

    fn is_missing(&self, repo: &Repo, refresh: bool) -> bool {
        if !refresh {
            if let Some(known) = self.missing.lock().get(repo.root()) {
                return *known;
            }
        }
        let missing = matches!(
            repo.identities(),
            Err(Error::NoIdentity | Error::NoServerIdentity)
        );
        self.missing
            .lock()
            .insert(repo.root().to_path_buf(), missing);
        missing
    }
}

pub fn status(root: &Path, identity: &IdentityCache, refresh: bool, lfs: Lfs) -> Result<Status> {
    let Some(repo) = Repo::open_with(root, lfs)? else {
        // a clone in a served vault is shown, not compared
        let at = location::of(root);
        return Ok(Status {
            has_repo: at.only_shown() && at.exists(),
            set_up: false,
            parent_repo: in_parent_repo(root),
            stopped: state::stopped(root),
            operation: None,
            paused: false,
            changes: Vec::new(),
            last_commit: None,
            too_large: Vec::new(),
            lfs_files: 0,
            identity_error: false,
            signing: Signing::default(),
            remote: sync::remote_info(root),
            sync_paused: false,
            conflicts: Vec::new(),
            copies: Vec::new(),
            restored: Vec::new(),
            refused: Vec::new(),
            held: Vec::new(),
        });
    };
    let (raw, too_large) = repo.changes_and_skipped()?;
    // read-only: a conflict the user settled is left out here and forgotten by the next commit or
    // sync, under the write lock (`conflicts::forget_settled`)
    // (one that cannot be read shows as paused)
    let book = conflicts::read(root).unwrap_or_default();
    let open = conflicts::open_among(root, &book, &raw);
    let blocked: Vec<String> = book.files.iter().map(|r| r.path.clone()).collect();
    let (changes, held) = committable(root, &repo, raw, &blocked);
    Ok(Status {
        has_repo: true,
        set_up: is_set_up(root),
        parent_repo: in_parent_repo(root),
        stopped: state::stopped(root),
        operation: operation(root),
        paused: state::paused(root),
        changes,
        last_commit: repo.last_commit_time(),
        too_large,
        lfs_files: repo.lfs_files().len(),
        identity_error: identity.is_missing(&repo, refresh),
        signing: identity.signing(&repo, refresh),
        remote: sync::remote_info(root),
        sync_paused: state::sync_paused(root),
        conflicts: open,
        copies: book.copies,
        restored: book.restored,
        refused: book.refused,
        held,
    })
}

/// Placeholder values for a message written now: the local date and time, and the device name.
pub fn template_ctx(device: &str) -> TemplateCtx {
    let now = gix_now();
    TemplateCtx {
        date: now.chars().take(16).collect(),
        hostname: device.to_string(),
    }
}

/// `2026-11-20 14:03:00 -0500`
fn gix_now() -> String {
    repo::now_iso()
}
