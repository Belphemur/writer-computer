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
//! agent's work out of versions are said in the status ([`attention`]), never silent.
//!
//! **An empty vault is not an edit.** A vault folder that comes up empty while the history holds notes
//! is a volume that was not mounted, or a new one: a version of it would delete everything, here and on
//! every other device. It is found when the vault opens ([`opened`]) and nothing is versioned or synced
//! until the folder has its notes again or `git.setup` brings them back.

use super::location::{self, Decided, Kind};
use super::message::{Change, Message, Scope};
use super::repo::Repo;
use super::sync::{self, Options, Outcome, Report};
use super::transport::{self, Transport, TransportError};
use super::{config_write, ignore, state};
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

/// Sets the served vault at `root` up. Everything is checked before anything is written; the caller
/// holds the repository's write lock.
pub fn setup(root: &Path, want: &Setup<'_>) -> Result<Next, TransportError> {
    let failed = |e: super::Error| transport::config_error(root, &e);
    let url = want
        .url
        .map(|url| transport::remote_for(root, url))
        .transpose()?;
    if location::decide(root).map_err(|e| failed(e.into()))? == Decided::Clone {
        return match url {
            Some(_) => Err(TransportError::line(ONLY_SHOWN)),
            None => Ok(Next::Shown),
        };
    }
    let known = Repo::open(root).map_err(failed)?;
    let blank = known.as_ref().is_none_or(|r| !r.holds_notes()) && is_blank(root);
    let clone = url.is_some() && blank;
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
        let host = remote.as_deref().and_then(transport::https_host);
        state::set_token_host(root, host).map_err(|e| failed(e.into()))?;
    }
    state::set_stopped(root, false).map_err(|e| failed(e.into()))?;
    state::set_cloning(root, clone).map_err(|e| failed(e.into()))?;
    Ok(match clone {
        true => Next::Clone,
        false => Next::Version,
    })
}

/// Is there nothing of a user's in the vault: no file but Writer's own `.gitignore` and `.writer`?
fn is_blank(root: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.into_iter().all(|entry| {
        entry.is_ok_and(|e| match e.file_name().to_str() {
            Some(".writer" | ".DS_Store") => true,
            Some(ignore::FILE) => only_ours(root),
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
    if state::emptied(root) {
        sync::bring_back(root, device).map_err(super::sync_error)?;
        state::set_emptied(root, false)?;
        return Ok(());
    }
    let repo = Repo::open(root)?.ok_or(super::Error::NotARepo)?;
    restore_rules(root)?;
    if !repo.has_commits() {
        super::finish_setup(&repo, device)?;
    }
    Ok(())
}

/// Brings the remote's history and files into an empty vault: its default branch, then one sync, which
/// adopts a history a repository without a version has not. Runs again after a restart
/// ([`state::cloning`]). When it fails the vault is as it was, and so is the host: no repository.
pub fn clone(root: &Path, opts: &Options<'_>) -> Outcome {
    let mut report = Report::default();
    let rules = super::read_rules(root, ignore::FILE).unwrap_or_default();
    let error = match clone_into(root, opts, &mut report) {
        Ok(()) => None,
        // the host is stopping: what is here stays, and the next start goes on with it
        Err(sync::Error::Transport(e)) if e.kind == transport::Kind::Cancelled => Some(e.into()),
        Err(e) => {
            if let Err(e) = undo(root).and_then(|()| put_rules_back(root, &rules)) {
                log::warn!(target: "git", "git: a failed clone was not taken back: {}", e.kind());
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
    if let Some(e) = done.error {
        return Err(e);
    }
    // from here on it is a vault like any other: what follows is an ordinary version
    state::set_cloning(root, false)?;
    let repo = Repo::open(root)?.ok_or(super::Error::NotARepo)?;
    let changed = restore_rules(root)?;
    if repo.identities().is_err() {
        return Ok(());
    }
    if !repo.has_commits() {
        super::finish_setup(&repo, opts.device)?;
    } else if changed {
        let rules = Change::Edit(ignore::FILE.into());
        let message = Message::chore(Scope::Ignore, "update ignored files", opts.device);
        repo.commit(&[rules], &message)?;
    }
    Ok(())
}

/// Takes a clone that failed back: the files it wrote that are still what it wrote, the folders that
/// leaves empty, and the repository.
fn undo(root: &Path) -> std::io::Result<()> {
    let failed = |e: super::Error| std::io::Error::other(e.to_string());
    if let Some(repo) = Repo::open(root).map_err(failed)? {
        if let Some(head) = repo.head_id_string() {
            let mut folders = std::collections::BTreeSet::new();
            for change in repo.tree_changes(None, Some(&head)).map_err(failed)? {
                if sync::take_back(&repo, root, &change) {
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

/// Looks at a served vault as it opens: did it come up empty over a history that holds notes?
pub(super) fn opened(root: &Path, repo: &Repo) -> std::io::Result<()> {
    let emptied = !state::cloning(root) && !sync::interrupted(root) && repo.holds_notes() && {
        let shows = |e: std::io::Result<std::fs::DirEntry>| {
            e.is_ok_and(|e| !e.file_name().to_string_lossy().starts_with('.'))
        };
        !std::fs::read_dir(root)?.any(shows)
    };
    if emptied != state::emptied(root) {
        state::set_emptied(root, emptied)?;
    }
    if emptied {
        log::warn!(target: "git", "git: the vault came up empty; nothing is versioned or synced until it is set up again");
    }
    Ok(())
}

/// Puts Writer's block of the vault's `.gitignore` back; returns whether the file changed. Git reads no
/// `.gitignore` that is a link, and Writer writes none through one: a link there is taken away.
pub(super) fn restore_rules(root: &Path) -> std::io::Result<bool> {
    let path = root.join(ignore::FILE);
    if std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
        crate::open_folder::remove(&path)?;
    }
    ignore::ensure(root)
}

/// What the vault's rules keep out of the versions of what an agent turn changed: how many of `files`
/// are there, are in no version and would not be in one.
pub fn kept_out(root: &Path, files: &[String]) -> usize {
    match (location::of(root).kind, Repo::open(root)) {
        (Kind::Private, Ok(Some(repo))) => repo.unversioned(files).len(),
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
    if state::emptied(root) {
        return Some("The vault folder is empty: mount it, or set up again to restore it".into());
    }
    let repo = Repo::open(root).ok().flatten()?;
    if !repo.has_commits() {
        return None;
    }
    let rules = super::read_rules(root, ignore::FILE);
    if !rules.is_ok_and(|text| ignore::apply(&text) == text) {
        return Some(
            "Writer's lines in .gitignore were changed: the next version restores them".into(),
        );
    }
    let probe = format!("{}.md", uuid::Uuid::new_v4());
    if repo.ignores(&probe) {
        return Some(".gitignore keeps new notes out of versions".into());
    }
    (kept_out > 0).then(|| match kept_out {
        1 => "1 file of the last agent turn is kept out of versions".into(),
        n => format!("{n} files of the last agent turn are kept out of versions"),
    })
}

#[cfg(test)]
#[path = "host_tests.rs"]
mod tests;
