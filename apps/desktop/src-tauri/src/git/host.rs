//! The history of a vault a headless host serves, from its setup on (ADR 2026-12-30 "make the host
//! feature plan complete", decisions 4 to 8): what `git.setup` makes, the clone of a remote into an
//! empty vault, and what the host puts right or says about a vault the agent writes too. Tauri-free;
//! when it runs is the feature's (`features/git/rust/host.rs`).
//!
//! **Nothing here is asked of the vault that the agent could answer.** What the vault is (the host's to
//! version, or somebody's clone that is only shown) was decided once ([`location::decide`]); the
//! repository, its identity, its remote and its state are the host's own. What stays the vault's is its
//! `.gitignore`: a file of the user's that syncs, which the agent can edit. Its rules are obeyed, with
//! two limits. Writer's own block is put back before every version ([`restore_rules`]), and what the
//! block names stays out whatever another line says (`super::committable`). Rules that keep the
//! agent's work out of versions are said in the status ([`attention`]): the notes the last look at the
//! vault found that no version holds, and the files of the last turn. What was in a version stays
//! versioned whatever a rule, or a `.git` made beside it, says.
//!
//! **An empty vault is not an edit.** A vault that opens with not one of the files its history holds is
//! on a volume that was not mounted, or a new one: a version of it would delete everything, here and on
//! every other device. It is asked before anything else is done with the vault ([`opened`]), and
//! nothing is versioned or synced until the folder has its notes again or `git.setup` brings them back.
//! A vault that has some of its files is taken as it is: there a delete is what it looks like, and the
//! history holds the rest.
//!
//! **Nothing in the vault can hold the host up**: gix opens nothing of it (`super::served`).

use super::location::{self, Decided, Kind};
use super::message::{Change, Message, Scope};
use super::repo::{Repo, Share};
use super::sync::{self, Options, Outcome, Report};
use super::transport::{self, Transport, TransportError};
use super::{config_write, ignore, remote_url, state};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

/// A clone is a whole history: the one transfer with no reason to be quick.
const CLONE_TIMEOUT: Duration = Duration::from_secs(1800);

/// What `git.setup` brings.
#[derive(Debug, Default, Clone, Copy)]
pub struct Setup<'a> {
    pub url: Option<&'a str>,
    pub name: Option<&'a str>,
    pub email: Option<&'a str>,
    /// The token in the store is for the host of `url` (or of the remote there is).
    pub token_for_url: bool,
}

/// What is left to do after [`setup`], which touches no network.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// The vault is somebody's clone: nothing was written.
    Shown,
    /// The remote's history comes into the empty vault: [`clone`].
    Clone,
    /// The first version, or the files the history holds: [`first_version`].
    Version,
}

/// The line of a folder that is a clone.
pub const ONLY_SHOWN: &str = "This folder is a Git clone: the server shows it and does not sync it";

/// The line of a name or email no version can carry (Git writes `Name <email>` on one line).
const NOT_A_NAME: &str = "The name and email cannot hold <, > or a line break";

/// Sets the served vault at `root` up. Everything is checked before anything is written; the caller
/// holds the repository's write lock.
pub fn setup(root: &Path, want: &Setup<'_>) -> Result<Next, TransportError> {
    let failed = |e: super::Error| transport::config_error(root, &e);
    let url = want
        .url
        .map(|url| transport::remote_for(root, url))
        .transpose()?;
    for given in [want.name, want.email].into_iter().flatten() {
        if given
            .chars()
            .any(|c| matches!(c, '<' | '>') || c.is_control())
        {
            return Err(TransportError::line(NOT_A_NAME));
        }
    }
    if location::decide(root).map_err(|e| failed(e.into()))? == Decided::Clone {
        return match url {
            Some(_) => Err(TransportError::line(ONLY_SHOWN)),
            None => Ok(Next::Shown),
        };
    }
    let known = Repo::open(root).map_err(failed)?;
    // a history that ever held something is kept, and synced with the remote like any other
    let held = known.as_ref().map(Repo::ever_held_files).transpose();
    let clone = url.is_some() && !held.map_err(failed)?.unwrap_or(false) && is_blank(root);
    let mut identity = match &known {
        Some(repo) => [
            repo.config_string("user.name"),
            repo.config_string("user.email"),
        ],
        None => [None, None],
    };
    if clone && known.as_ref().is_some_and(Repo::has_commits) {
        // a history of nothing (the first version of an empty vault): the remote's is the one to have
        location::of(root)
            .remove_private()
            .map_err(|e| failed(e.into()))?;
    }
    Repo::init(root).map_err(failed)?;
    for (slot, given) in identity.iter_mut().zip([want.name, want.email]) {
        if let Some(given) = given.map(str::trim).filter(|g| !g.is_empty()) {
            *slot = Some(given.to_string());
        }
    }
    let entries: Vec<_> = ["name", "email"]
        .into_iter()
        .zip(&identity)
        .filter_map(|(key, value)| {
            Some(config_write::Entry {
                section: "user",
                subsection: None,
                key,
                value: value.as_deref()?,
            })
        })
        .collect();
    config_write::set_local(root, &entries).map_err(failed)?;
    if let Some(url) = &url {
        config_write::set_remote(root, transport::REMOTE, url).map_err(failed)?;
    }
    if want.token_for_url {
        let remote = config_write::remote_url(root, transport::REMOTE).map_err(failed)?;
        let host = remote.as_deref().and_then(remote_url::https_host);
        state::set_token_host(root, host).map_err(|e| failed(e.into()))?;
    }
    state::set_stopped(root, false).map_err(|e| failed(e.into()))?;
    state::set_cloning(root, clone).map_err(|e| failed(e.into()))?;
    Ok(match clone {
        true => Next::Clone,
        false => Next::Version,
    })
}

/// Where a served vault syncs, and the host its token is for.
#[derive(Debug, Clone)]
pub struct Route {
    pub url: String,
    token_host: Option<String>,
}

/// The route of the vault at `root`, when it was seen to work: a branch of the remote is known here.
pub fn route(root: &Path) -> Option<Route> {
    let url = config_write::remote_url(root, transport::REMOTE).ok()??;
    let repo = Repo::open(root).ok()??;
    let branch = repo.head_branch()?;
    repo.ref_id(&format!("refs/remotes/{}/{branch}", transport::REMOTE))?;
    Some(Route {
        url,
        token_host: state::token_host(root),
    })
}

/// Makes `route` the one of the vault again. The caller holds the repository's write lock.
pub fn restore(root: &Path, route: &Route) -> Result<(), TransportError> {
    let failed = |e: super::Error| transport::config_error(root, &e);
    config_write::set_remote(root, transport::REMOTE, &route.url).map_err(failed)?;
    state::set_token_host(root, route.token_host.clone()).map_err(|e| failed(e.into()))
}

/// Is there nothing of a user's in the vault: no file but Writer's own `.gitignore` and `.writer`?
fn is_blank(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.into_iter().all(|entry| {
        entry.is_ok_and(|e| match e.file_name().to_str() {
            Some(".writer" | ".DS_Store" | "lost+found") => true,
            Some(ignore::FILE) => only_ours(root),
            // left by a write or a removal that a crash cut short
            Some(name) if crate::vault_ops::is_temp_name(name) => true,
            _ => false,
        })
    })
}

/// Does the vault's `.gitignore` hold Writer's block and nothing else?
fn only_ours(root: &Path) -> bool {
    super::read_rules(root, ignore::FILE)
        .is_ok_and(|text| ignore::replace_block(&text, "").trim().is_empty())
}

/// The version `git.setup` ends with: the first of a new history, or, for a vault that came up empty
/// ([`opened`]), the notes of the history written back into it (and no version).
pub fn first_version(root: &Path, device: &str) -> super::Result<()> {
    let was = state::emptied(root);
    opened(root).map_err(super::sync_error)?;
    if was || state::emptied(root) {
        sync::bring_back(root, device).map_err(super::sync_error)?;
        state::set_emptied(root, false)?;
        return Ok(());
    }
    let repo = Repo::open(root)?.ok_or(super::Error::NotARepo)?;
    restore_rules(root)?;
    if !repo.has_commits() {
        super::finish_setup(root, &repo, device)?;
    }
    Ok(())
}

/// Brings the remote's history and files into an empty vault: its default branch, then one sync, which
/// adopts a history a repository without a version has not. When that fails the vault is as it was, and so
/// is the host: no repository. What fails after it is only said: the vault has its history by then, and
/// the next version does the rest.
pub fn clone(root: &Path, opts: &Options<'_>) -> Outcome {
    clone_or(root, opts, &|kind| kind == transport::Kind::Cancelled)
}

/// [`clone`] of one that a stop of the host cut short ([`state::cloning`]). Nobody is there to set it up
/// again: without a network it stays a clone under way, for the next try.
pub fn clone_again(root: &Path, opts: &Options<'_>) -> Outcome {
    clone_or(root, opts, &passes)
}

/// Is it a failure that passes by itself, after which a clone under way stays one?
pub fn passes(kind: transport::Kind) -> bool {
    use transport::Kind::{Cancelled, LocalNetwork, Offline, Timeout};
    matches!(kind, Cancelled | Offline | Timeout | LocalNetwork)
}

/// `stays`: after which failures what is here stays, and a later try goes on with it.
fn clone_or(root: &Path, opts: &Options<'_>, stays: &dyn Fn(transport::Kind) -> bool) -> Outcome {
    let mut report = Report::default();
    if !location::of(root).takes_clone() {
        let error = std::io::Error::other("only a vault a server serves takes a clone");
        let error = Some(error.into());
        return Outcome { report, error };
    }
    let rules = super::read_rules(root, ignore::FILE).unwrap_or_default();
    let error = match clone_into(root, opts, &mut report) {
        Ok(()) => cloned(root, opts.device).err().map(sync::Error::Repo),
        Err(sync::Error::Transport(e)) if stays(e.kind) => Some(e.into()),
        Err(e) => {
            // each by itself: rules that are gone are back also when the repository could not go
            for undone in [undo(root, &report.written), put_rules_back(root, &rules)] {
                if let Err(e) = undone {
                    log::warn!(target: "git", "git: a failed clone was not all taken back: {}", e.kind());
                }
            }
            Some(e)
        }
    };
    Outcome { report, error }
}

fn clone_into(root: &Path, opts: &Options<'_>, report: &mut Report) -> Result<(), sync::Error> {
    let transport = Transport {
        exec: opts.exec,
        root,
        helper: opts.helper,
        secrets: opts.secrets.clone(),
    };
    let repo = Repo::open(root)?.ok_or(super::Error::NotARepo)?;
    if !repo.has_commits() {
        if let Some(branch) = transport.default_branch()? {
            repo.start_branch(&branch)?;
            transport.fetch_within(&branch, CLONE_TIMEOUT)?;
        }
        // Writer's own rules make way for the remote's, which they join afterwards
        if is_blank(root) && root.join(ignore::FILE).exists() {
            crate::open_folder::remove(&root.join(ignore::FILE))?;
        }
    }
    let done = sync::sync(root, opts);
    *report = done.report;
    done.error.map_or(Ok(()), Err)
}

/// The vault has the remote's history and files: from here on it is one like any other, and what
/// follows is an ordinary version.
fn cloned(root: &Path, device: &str) -> super::Result<()> {
    state::set_cloning(root, false)?;
    let repo = Repo::open(root)?.ok_or(super::Error::NotARepo)?;
    let changed = restore_rules(root)?;
    if repo.identities().is_err() {
        return Ok(());
    }
    if !repo.has_commits() {
        super::finish_setup(root, &repo, device)?;
    } else if changed {
        let rules = Change::Edit(ignore::FILE.into());
        let message = Message::chore(Scope::Ignore, "update ignored files", device);
        repo.commit(&[rules], &message)?;
    }
    Ok(())
}

/// Takes the setup of a clone back that did not get as far as writing anything: its remote cannot be
/// read, or not written to.
pub fn not_cloned(root: &Path) -> std::io::Result<()> {
    undo(root, &[])
}

/// Takes a clone that failed back: the files it wrote (`written`: one that was there already, with the
/// same bytes too, is the user's) that are still what it wrote, the folders that leaves empty, and the
/// repository.
fn undo(root: &Path, written: &[String]) -> std::io::Result<()> {
    let written: BTreeSet<&str> = written.iter().map(String::as_str).collect();
    let failed = |e: super::Error| std::io::Error::other(e.to_string());
    if let Some(repo) = Repo::open(root).map_err(failed)? {
        if let Some(head) = repo.head_id_string() {
            let mut folders = BTreeSet::new();
            for change in repo.tree_changes(None, Some(&head)).map_err(failed)? {
                if written.contains(change.path.as_str()) && sync::take_back(&repo, root, &change) {
                    let above = Path::new(&change.path).ancestors().skip(1);
                    folders.extend(above.filter(|p| *p != Path::new("")).map(Path::to_path_buf));
                }
            }
            // the deepest first; one that still holds something stays
            for folder in folders.iter().rev() {
                let _ = crate::open_folder::remove_dir(&root.join(folder));
            }
        }
    }
    location::of(root).remove_private()
}

/// The `.gitignore` a failed clone made way with.
fn put_rules_back(root: &Path, rules: &str) -> std::io::Result<()> {
    if rules.is_empty() || root.join(ignore::FILE).exists() {
        return Ok(());
    }
    super::write_rules(root, ignore::FILE, rules)
}

/// Looks at a served vault before the first thing done with it since it opened ([`location::opens`]):
/// did it come up empty ([`Repo::is_there`])? One that did stays so until half of its files are back,
/// so that the first note somebody writes there is not taken for the vault. A sync that was cut short is
/// asked about what the vault held before it.
pub(super) fn opened(root: &Path) -> Result<(), sync::Error> {
    let at = location::of(root);
    let was = at.kind == Kind::Private && state::emptied(root);
    if at.kind != Kind::Private || (location::looked(root) && !was) {
        return Ok(());
    }
    at.sweep()?;
    let Some(repo) = Repo::open(root)? else {
        return Ok(());
    };
    let there = |rev: Option<&str>| repo.is_there(rev, if was { Share::Half } else { Share::One });
    let emptied = !state::cloning(root)
        && !match sync::held_before(root)? {
            None => there(None)?,
            Some(None) => true,
            Some(Some(before)) => there(Some(&before))?,
        };
    if emptied != was {
        state::set_emptied(root, emptied)?;
    }
    if emptied && !was {
        log::warn!(target: "git", "git: the vault came up empty; nothing is versioned or synced until it is set up again");
    }
    location::set_looked(root);
    Ok(())
}

/// Puts Writer's block of the vault's `.gitignore` back; returns whether the file changed. What is
/// there and is no file (a link, which git does not read and Writer does not write through, a pipe)
/// holds nobody's text and is taken away.
pub(super) fn restore_rules(root: &Path) -> std::io::Result<bool> {
    let path = root.join(ignore::FILE);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| !m.is_file() && !m.is_dir()) {
        crate::open_folder::remove(&path)?;
    }
    ignore::ensure(root)
}

/// What the vault's rules keep out of the versions of what an agent turn changed: how many of `files`
/// are there, are in no version and would not be in one.
pub fn kept_out(root: &Path, files: &[String]) -> usize {
    // (asked first: this is called after every agent turn, on a desktop too)
    if location::of(root).kind != Kind::Private {
        return 0;
    }
    match Repo::open(root) {
        Ok(Some(repo)) => repo.unversioned(files).len(),
        _ => 0,
    }
}

/// One line about a served vault that needs the user's eye, `None` when all is well.
pub fn attention(root: &Path, kept_out: usize) -> Option<String> {
    let at = location::of(root);
    if location::decided(root) == Some(Decided::Clone) {
        return Some(ONLY_SHOWN.into());
    }
    if at.kind != Kind::Private {
        return None;
    }
    if !at.exists() {
        // a deploy key can be there before the history is
        let line = "Version history is not set up: set it up again";
        return (!super::ssh::waiting(root)).then(|| line.into());
    }
    if state::emptied(root) {
        return Some("The vault folder is empty: mount it, or set up again to restore it".into());
    }
    let repo = Repo::open(root).ok().flatten()?;
    if !repo.has_commits() {
        return None;
    }
    let rules = super::read_rules(root, ignore::FILE);
    if rules.as_ref().is_err_and(super::repo::rules_too_large) {
        return Some(super::repo::RULES_TOO_LARGE.into());
    }
    if rules
        .as_ref()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::PermissionDenied)
    {
        return Some("The server cannot read .gitignore: nothing is saved until it can".into());
    }
    if !rules.is_ok_and(|text| ignore::apply(&text) == text) {
        return Some(
            "Writer's lines in .gitignore were changed: the next version restores them".into(),
        );
    }
    let probe = format!("{}.md", uuid::Uuid::new_v4());
    if repo.ignores(&probe) {
        return Some(".gitignore keeps new notes out of versions".into());
    }
    let counted = |n: usize, one: &str, many: &str| {
        (n > 0).then(|| match n {
            1 => format!("1 {one}"),
            n => format!("{n} {many}"),
        })
    };
    let hidden = state::hidden(root);
    counted(
        hidden.closed,
        "file or folder cannot be read by the server and is left out of versions",
        "files or folders cannot be read by the server and are left out of versions",
    )
    .or_else(|| {
        counted(
            kept_out,
            "file of the last agent turn is kept out of versions",
            "files of the last agent turn are kept out of versions",
        )
    })
    .or_else(|| {
        counted(
            hidden.nested,
            "note is in a folder with its own .git and in no version",
            "notes are in folders with their own .git and in no version",
        )
    })
    .or_else(|| {
        counted(
            hidden.by_rules,
            "note is kept out of versions by .gitignore",
            "notes are kept out of versions by .gitignore",
        )
    })
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
