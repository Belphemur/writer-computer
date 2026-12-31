//! Edits of the repository's own `.git/config` and the remote bookkeeping that goes with it,
//! through gix (ADR 2026-11-24, replacing `git remote`, `git config --local` and
//! `git remote get-url`, so none of them needs a `git` binary).
//!
//! Every write is a [`gix::config::FileTransaction`] on the repository's local config: the file is
//! locked through `gix::lock` (`config.lock`, renamed over the file on commit, permissions and
//! symlinks kept), parsed without expanding includes and written back losslessly, so a hand-edited
//! file keeps its comments and order. The user's global, XDG and system config are never opened for
//! writing; reads honour them (`insteadOf` in [`remote_url`]). A `.git/config` that is a symlink is
//! followed and the target replaced, as git does: it is the user's own setup. A headless host, where
//! the agent could have put it there, writes none of this (`Location::writable`); its own repository is
//! outside the vault.

use super::location;
use super::repo::{git, open_gix, Result};
use gix::bstr::ByteSlice;
use gix::config::Source;
use gix::refs::transaction::{Change, PreviousValue, RefEdit, RefLog};
use std::path::Path;

/// One value of the local config: `[section "subsection"] key = value`.
#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    pub section: &'a str,
    pub subsection: Option<&'a str>,
    pub key: &'a str,
    pub value: &'a str,
}

fn transaction(root: &Path, repo: &gix::Repository) -> Result<gix::config::FileTransaction> {
    location::of(root).writable()?;
    let path = repo.config_path(Source::Local).map_err(git)?;
    repo.config_file_mut(path).map_err(git)
}

/// The fetch URL of remote `name` as git uses it: `url.<base>.insteadOf` applied, `None` when
/// there is no such remote (`git remote get-url`).
pub fn remote_url(root: &Path, name: &str) -> Result<Option<String>> {
    let repo = open_gix(root)?;
    let remote = match repo.try_find_remote(name) {
        None => return Ok(None),
        Some(found) => found.map_err(git)?,
    };
    Ok(remote
        .url(gix::remote::Direction::Fetch)
        .map(|u| u.to_bstring().to_string()))
}

/// The URL git pushes remote `name` to: `pushurl` or the fetch URL, `url.<base>.insteadOf` and
/// `pushInsteadOf` applied. `None` when there is no such remote.
pub fn remote_push_url(root: &Path, name: &str) -> Result<Option<String>> {
    let repo = open_gix(root)?;
    let remote = match repo.try_find_remote(name) {
        None => return Ok(None),
        Some(found) => found.map_err(git)?,
    };
    Ok(remote
        .url(gix::remote::Direction::Push)
        .map(|u| u.to_bstring().to_string()))
}

/// Links `url` as remote `name` (`git remote add`, or `set-url` when it is there): the URL is
/// stored as written, never rewritten, and a new remote gets git's default fetch refspec. A
/// change goes into the section that holds the `url` (never a second one beside it). A remote
/// that exists but is not defined in this file (an `include` has it) is refused: an edit here
/// would not change what git uses.
pub fn set_remote(root: &Path, name: &str, url: &str) -> Result<()> {
    let repo = open_gix(root)?;
    let mut tx = transaction(root, &repo)?;
    let holding: Vec<_> = tx
        .sections_and_ids_by_name("remote")
        .into_iter()
        .flatten()
        .filter(|(s, _)| {
            s.header()
                .subsection_name()
                .is_some_and(|n| n.as_bytes() == name.as_bytes())
        })
        .map(|(s, id)| (s.values("url").len(), id))
        .filter(|(urls, _)| *urls > 0)
        .collect();
    // git refuses to pick one of several (`remote.<name>.url has multiple values`)
    if holding.iter().map(|(n, _)| n).sum::<usize>() > 1 {
        return Err(git(format!("remote.{name}.url has multiple values")));
    }
    let holding = holding.first().map(|(_, id)| *id);
    if let Some(id) = holding {
        let mut section = tx.section_mut_by_id(id).expect("the id was just listed");
        section.set("url", url).map_err(git)?;
    } else {
        if repo
            .try_find_remote(name)
            .transpose()
            .map_err(git)?
            .is_some()
        {
            return Err(git(format!(
                "the remote {name} is defined outside this repository's own config"
            )));
        }
        let mut section = tx.section_mut_or_create_new("remote", name).map_err(git)?;
        section.push("url", url).map_err(git)?;
        let spec = format!("+refs/heads/*:refs/remotes/{name}/*");
        section.push("fetch", spec.as_str()).map_err(git)?;
    }
    tx.commit().map_err(git)
}

/// The branch tracks `<remote>/<branch>`: `branch.<b>.remote` and `branch.<b>.merge`, in the local
/// config (never the user's global one).
pub fn set_tracking(root: &Path, branch: &str, remote: &str) -> Result<()> {
    let merge = format!("refs/heads/{branch}");
    let entry = |key, value| Entry {
        section: "branch",
        subsection: Some(branch),
        key,
        value,
    };
    set_local(root, &[entry("remote", remote), entry("merge", &merge)])
}

/// Sets each entry in the local config (`git config --local key value`), under one lock.
pub fn set_local(root: &Path, entries: &[Entry<'_>]) -> Result<()> {
    let repo = open_gix(root)?;
    let mut tx = transaction(root, &repo)?;
    for e in entries {
        let mut section = tx
            .section_mut_or_create_new(e.section, e.subsection.map(gix::bstr::BStr::new))
            .map_err(git)?;
        section.set(e.key, e.value).map_err(git)?;
    }
    tx.commit().map_err(git)
}

/// `git remote remove <name>`: the tracking refs `refs/remotes/<name>/*` (`HEAD` included) go in
/// one ref transaction, then `remote.<name>` leaves the config together with what pointed at it:
/// `branch.<b>.remote` and `.merge` of a branch that tracked it, `branch.<b>.pushRemote` and
/// `remote.pushDefault` when they name it. A header the unset leaves empty goes too, one that
/// still holds a comment or another key stays, as in git. The refs go first, so a failure leaves the remote configured and the call can be
/// repeated.
pub fn remove_remote(root: &Path, name: &str) -> Result<()> {
    location::of(root).writable()?;
    let repo = open_gix(root)?;
    let prefix = format!("refs/remotes/{name}/");
    let mut edits = Vec::new();
    for reference in repo
        .references()
        .map_err(git)?
        .prefixed(prefix.as_str())
        .map_err(git)?
    {
        let reference = reference.map_err(git)?;
        edits.push(RefEdit {
            change: Change::Delete {
                expected: PreviousValue::Any,
                log: RefLog::AndReference,
            },
            name: reference.name().to_owned(),
            deref: false,
        });
    }
    if !edits.is_empty() {
        repo.edit_references(edits).map_err(git)?;
    }

    let mut tx = transaction(root, &repo)?;
    let names = |tx: &gix::config::FileTransaction, section: &str, key: &str| {
        tx.sections_and_ids_by_name(section)
            .into_iter()
            .flatten()
            .filter(|(s, _)| s.value(key).is_some_and(|v| v == name))
            .map(|(_, id)| id)
            .collect::<Vec<_>>()
    };
    let mut unset = Vec::new();
    for id in names(&tx, "branch", "remote") {
        unset.extend([(id, "remote"), (id, "merge")]);
    }
    for id in names(&tx, "branch", "pushRemote") {
        unset.push((id, "pushRemote"));
    }
    // `[remote] pushDefault` has no subsection; `[remote "<other>"]` never has the key
    for id in names(&tx, "remote", "pushDefault") {
        unset.push((id, "pushDefault"));
    }
    for (id, key) in unset {
        let Some(mut section) = tx.section_mut_by_id(id) else {
            continue;
        };
        while section.remove(key).is_some() {}
        // git drops a header the unset left empty, and keeps one that still holds a comment
        let void = section.num_values() == 0
            && section
                .to_bstring()
                .lines()
                .skip(1)
                .all(|l| l.trim().is_empty());
        if void {
            tx.remove_section_by_id(id);
        }
    }
    while tx.remove_section("remote", name).is_some() {}
    tx.commit().map_err(git)
}
