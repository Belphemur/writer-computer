//! Where the repository of a vault is and what may be done with it: the one answer the engine, its
//! device-local state and its `git` children all follow (ADR 2026-12-30 "make the host feature plan
//! complete", decision 4).
//!
//! - **On the desktop** the repository is the vault's own: `<root>/.git`, with the device-local state
//!   in `<root>/.writer/git`.
//! - **A vault a headless host serves** ([`serve`]) is one the agent writes too, as another user of
//!   the machine. Writer's repository of it is therefore not in it:
//!   `<data dir>/git/<vault id>/.git`, in a folder only the host may enter, with the vault as its
//!   work tree (`core.worktree`) and the state beside it. Nothing the agent writes names a program, a
//!   remote or a path for it.
//! - **A folder that came to the host as a clone** has a `.git` of its own. It is read as data (no
//!   link followed, no section of its config trusted) and nothing is written: its remote and state are
//!   shown.
//!
//! **Which of the two a served vault is, is decided once** ([`decide`], when it is set up) and kept in
//! the host's private folder: the agent can make a `.git` in the vault or take one away, and with that
//! it must neither stop a history nor start one. Until then the vault is only read. What a root is
//! served from is kept by root, so one process may hold vaults of both kinds.
//!
//! This is the only place that spells the git dir (a test scans the sources).

use super::repo::{Error, Result};
use crate::features::HostKind;
use parking_lot::RwLock;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The folder of the private repositories in a host's data dir.
const PRIVATE_DIR: &str = "git";
const GIT_DIR: &str = ".git";
/// The file of the private folder that says what the vault is ([`Decided`]).
const KIND_FILE: &str = "kind";

/// How the folder of a repository that is being made starts.
const FRESH: &str = "new-";

/// What a served vault was found to be when it was set up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decided {
    /// The host keeps the history, in its own repository.
    Private,
    /// The folder is somebody's clone: shown, never written.
    Clone,
}

impl Decided {
    const ALL: [Decided; 2] = [Decided::Private, Decided::Clone];

    fn word(self) -> &'static str {
        match self {
            Decided::Private => "private",
            Decided::Clone => "clone",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The vault's own `.git`, which Writer writes.
    Vault,
    /// The host's own, outside the vault.
    Private,
    /// The vault's own `.git` on a headless host: read, never written.
    ReadOnly,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    pub kind: Kind,
    pub git_dir: PathBuf,
    /// The folder the names of [`Location::local`] start from, and the prefix they get there.
    base: PathBuf,
    prefix: &'static str,
}

struct Served {
    /// The private folder of its repository.
    base: PathBuf,
    /// Was it looked at since it opened ([`looked`])?
    looked: bool,
}

/// By vault root (canonical).
static SERVED: RwLock<BTreeMap<PathBuf, Served>> = RwLock::new(BTreeMap::new());

/// The vault at `root` is served by a headless host whose data dir is `data_dir`. Called once, as the
/// host is made, before anything opens the vault.
pub fn serve(root: &Path, data_dir: &Path) {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let id = crate::agent::pending_delete::vault_id(&root);
    let data_dir = data_dir
        .canonicalize()
        .unwrap_or_else(|_| data_dir.to_path_buf());
    let base = data_dir.join(PRIVATE_DIR).join(id);
    let looked = false;
    SERVED.write().insert(root, Served { base, looked });
}

/// The vault at `root` (canonical) opens: what is in it may be another folder than before.
pub fn opens(root: &Path) {
    if let Some(served) = SERVED.write().get_mut(root) {
        served.looked = false;
    }
}

/// Was the served vault at `root` looked at since it opened (`host::opened`)?
pub(super) fn looked(root: &Path) -> bool {
    in_served(root, |s| s.looked).unwrap_or(true)
}

pub(super) fn set_looked(root: &Path) {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    if let Some(served) = SERVED.write().get_mut(&root) {
        served.looked = true;
    }
}

/// The private folder of the vault at `root`, `None` for one no host serves.
fn private_folder(root: &Path) -> Option<PathBuf> {
    in_served(root, |s| s.base.clone())
}

fn in_served<T>(root: &Path, of: impl FnOnce(&Served) -> T) -> Option<T> {
    let served = SERVED.read();
    if served.is_empty() {
        return None;
    }
    served
        .get(root)
        .or_else(|| served.get(&root.canonicalize().ok()?))
        .map(of)
}

/// Is anything at `path`, a link included (which is not followed)?
fn there(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// Is the vault at `root` one a headless host serves?
pub fn served(root: &Path) -> bool {
    private_folder(root).is_some()
}

/// Is the vault at `root` in a headless host's hands: is nothing about its repository a user's own
/// setup? Also in a host process for a root it does not serve, whose repository is only read.
pub fn hosted(root: &Path) -> bool {
    of(root).kind != Kind::Vault
}

/// What the served vault at `root` was set up as; `None` before that, and for a vault no host
/// serves.
pub fn decided(root: &Path) -> Option<Decided> {
    decided_in(&private_folder(root)?)
}

fn decided_in(base: &Path) -> Option<Decided> {
    let word = std::fs::read_to_string(base.join(KIND_FILE)).ok()?;
    Decided::ALL.into_iter().find(|d| d.word() == word.trim())
}

/// Decides what the served vault at `root` is, by whether it holds a `.git` now, and records it; the
/// earlier decision when there is one, whatever the vault holds since. An error for a vault no host
/// serves.
pub fn decide(root: &Path) -> std::io::Result<Decided> {
    let base = private_folder(root)
        .ok_or_else(|| std::io::Error::other("this vault is not a server's"))?;
    if let Some(known) = decided_in(&base) {
        return Ok(known);
    }
    if there(&base.join(KIND_FILE)) {
        return Err(std::io::Error::other(
            "what this vault was set up as cannot be read",
        ));
    }
    let now = if there(&root.join(GIT_DIR)) {
        Decided::Clone
    } else {
        Decided::Private
    };
    crate::open_folder::Folder::make(&base)?;
    if let Some(all) = base.parent() {
        crate::plugins::make_private_dir(all)?;
    }
    crate::plugins::make_private_dir(&base)?;
    crate::plugins::write_atomic_private(&base, KIND_FILE, now.word().as_bytes(), 0o600)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(now)
}

pub fn of(root: &Path) -> Location {
    let own = root.join(GIT_DIR);
    if let Some(base) = private_folder(root) {
        let private = decided_in(&base) == Some(Decided::Private);
        return Location {
            kind: if private {
                Kind::Private
            } else {
                Kind::ReadOnly
            },
            git_dir: if private { base.join(GIT_DIR) } else { own },
            base,
            prefix: "",
        };
    }
    Location {
        kind: match HostKind::running() {
            HostKind::Desktop => Kind::Vault,
            HostKind::Host => Kind::ReadOnly,
        },
        git_dir: own,
        base: root.to_path_buf(),
        prefix: super::LOCAL_DIR,
    }
}

impl Location {
    /// Is there a repository?
    pub fn exists(&self) -> bool {
        self.git_dir.exists()
    }

    /// Is this the `.git` in a vault a host serves, which the agent can fill with anything? What there
    /// is to show of it is read as data (`served::clone_remote`), never through gix.
    pub fn only_shown(&self) -> bool {
        self.kind == Kind::ReadOnly && self.prefix.is_empty()
    }

    /// gix writes in the git dir by its path (objects, refs, their logs, the index, the config), so a
    /// link put there would take the write elsewhere. Writer therefore writes only where nobody else
    /// may put one: not in a vault's own `.git` on a headless host. The one refusal, asked by everything
    /// here that writes.
    pub fn writable(&self) -> Result<()> {
        if self.kind == Kind::ReadOnly {
            return Err(Error::Operation(
                "a Writer server reads this repository and does not write to it".into(),
            ));
        }
        Ok(())
    }

    /// May a remote's history and files be brought into it, and taken back out of the vault when that
    /// fails? Only where the repository and its state are the host's own: what a vault's own state file
    /// says is anybody's word.
    pub fn takes_clone(&self) -> bool {
        self.kind == Kind::Private
    }

    /// The folder and the name in it of the device-local file `name` (`state.json`).
    pub fn local(&self, name: &str) -> (&Path, String) {
        let rel = match self.prefix {
            "" => name.to_string(),
            dir => format!("{dir}/{name}"),
        };
        (&self.base, rel)
    }

    /// The folder of the private repository, `None` for one in a vault.
    pub fn private(&self) -> Option<&Path> {
        (self.kind == Kind::Private).then_some(self.base.as_path())
    }

    /// The name in the private folder of a repository that is being made; a crash can leave it.
    pub(super) fn fresh_name() -> String {
        format!("{FRESH}{}", uuid::Uuid::new_v4())
    }

    /// Removes what a crash left of a repository that was being made. The caller holds the
    /// repository's write lock.
    pub(super) fn sweep(&self) -> std::io::Result<()> {
        let Some(base) = self.private() else {
            return Ok(());
        };
        for entry in std::fs::read_dir(base)? {
            let entry = entry?;
            if entry.file_name().to_string_lossy().starts_with(FRESH) {
                crate::open_folder::remove_tree(&entry.path())?;
            }
        }
        Ok(())
    }

    /// The git dir of a repository made with its work tree at `at` (gix makes it there first).
    pub(super) fn made_in(at: &Path) -> PathBuf {
        at.join(GIT_DIR)
    }

    /// The private repository is the host's alone: its folder and its git dir are folders, not links,
    /// of this user, and closed to every other. Asked before the config in it is trusted.
    pub fn check_private(&self) -> Result<()> {
        let refused = || Error::Git("the server's own repository is not private".into());
        for dir in [&self.base, &self.git_dir] {
            let folder = crate::open_folder::Folder::open(dir).map_err(|_| refused())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let stat = folder.stat().map_err(|_| refused())?;
                // SAFETY: `geteuid` has no preconditions.
                let mine = stat.uid() == unsafe { libc::geteuid() };
                if !mine || (*dir == self.base && stat.mode() & 0o077 != 0) {
                    return Err(refused());
                }
            }
            #[cfg(not(unix))]
            let _ = folder;
        }
        Ok(())
    }

    /// Forgets the private repository and its state (a clone that failed), not that the vault is the
    /// host's to version (a second try must not find another answer) nor how its remote is reached over
    /// SSH.
    pub fn remove_private(&self) -> std::io::Result<()> {
        let Some(base) = self.private() else {
            return Ok(());
        };
        for entry in std::fs::read_dir(base)? {
            let entry = entry?;
            if entry.file_name() != KIND_FILE && !super::ssh::is_file(&entry.file_name()) {
                crate::open_folder::remove_tree(&entry.path())?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "location_tests.rs"]
mod tests;
