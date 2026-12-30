//! The `writer` command for the spawned agent, with no user setup (spec "Writer CLI for the
//! agent"). The Writer binary is itself the CLI (`main.rs` dispatches on argv[0]'s basename), so
//! the launcher is a symlink `<app data>/bin/writer` to the running binary, created or refreshed
//! when the first chat of a run starts and put first on the child's PATH (`env.rs`). Nothing
//! outside the app's own data directory is touched: no shell profile, no `/usr/local/bin` (that
//! one stays the user's "Install 'writer' Command Line Tool" choice).
//!
//! Tauri-free: the caller passes the directory and the executable.

use crate::spawn_identity::{child_readable_root, ChildFiles, SpawnIdentity};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// A chat's `writer` launcher: the folder put first on the child's PATH, and the app data folder of
/// the Writer it belongs to (what an in-process tool reads its settings from, and where the route
/// memory and the chat's temp folder live). Two facts, not one: a host with its own agent user keeps
/// the launcher where that user reaches it, outside the app data folder it must not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launcher {
    pub dir: PathBuf,
    pub app_data: PathBuf,
}

/// The launcher's file name; `main.rs` runs the CLI when argv[0]'s basename is this.
pub const LAUNCHER_NAME: &str = "writer";

/// Make `dir/writer` a symlink to `exe` (replacing a stale link, e.g. after the app moved or was
/// updated) and return `dir`. A regular file named `writer` is left alone and is an error, so the
/// directory is never reported as a launcher it is not.
#[cfg(unix)]
pub fn ensure(dir: &Path, exe: &Path) -> std::io::Result<PathBuf> {
    use std::io::{Error, ErrorKind};
    std::fs::create_dir_all(dir)?;
    let link = dir.join(LAUNCHER_NAME);
    match link.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => {
            if std::fs::read_link(&link)? == exe {
                return Ok(dir.to_path_buf());
            }
            std::fs::remove_file(&link)?;
        }
        Ok(_) => {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                "the launcher path is occupied by a file that is not a symlink",
            ))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    std::os::unix::fs::symlink(exe, &link)?;
    Ok(dir.to_path_buf())
}

/// The launcher of the agent children of this process ([`dir_for`]) with the app data folder it
/// belongs to: what a chat is started with, on the desktop and on every host.
pub fn given(identity: Option<&SpawnIdentity>, app_data: &Path) -> Option<Launcher> {
    dir_for(identity, app_data).map(|dir| Launcher {
        dir,
        app_data: app_data.to_path_buf(),
    })
}

/// Where the launcher of the agent children is, made or not: `bin` in the folder a child reads
/// (`spawn_identity::ChildFiles`), which is the app data folder, or the agents' shared folder when
/// they run as another user (`identity`): that user enters it and cannot put another program in the
/// launcher's place. The one place the folder is decided, for every backend, every host and the
/// shell gate that recognises it.
pub fn folder(identity: Option<&SpawnIdentity>, app_data: &Path) -> PathBuf {
    child_readable_root(identity, app_data).join("bin")
}

/// [`folder`] holding the launcher for the agent children of this process, made once per run;
/// `None` (logged once) when it could not be made, so an agent is told there is no `writer` command
/// instead of being promised one. Blocking: file IO.
pub fn dir_for(identity: Option<&SpawnIdentity>, app_data: &Path) -> Option<PathBuf> {
    static MADE: Mutex<BTreeMap<PathBuf, Option<PathBuf>>> = Mutex::new(BTreeMap::new());
    let dir = folder(identity, app_data);
    let made = |dir: &Path| {
        ChildFiles::new(identity, app_data)?.make_folder(dir)?;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        ensure(dir, &exe).map_err(|e| e.to_string())
    };
    MADE.lock()
        .entry(dir)
        .or_insert_with_key(|dir| {
            made(dir)
                .inspect_err(|e| log::warn!(target: "agent", "agent: no writer launcher: {e}"))
                .ok()
        })
        .clone()
}

/// [`dir_for`] where agent children run as the user.
pub fn shared_dir(app_data: &Path) -> Option<PathBuf> {
    dir_for(None, app_data)
}

/// No launcher outside Unix (the CLI shim is macOS-first): the agent is told there is no CLI.
#[cfg(not(unix))]
pub fn ensure(_dir: &Path, _exe: &Path) -> std::io::Result<PathBuf> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "the writer launcher needs a Unix symlink",
    ))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn creates_the_symlink_and_is_idempotent() {
        let d = tempfile::tempdir().unwrap();
        let exe = d.path().join("Writer");
        std::fs::write(&exe, "").unwrap();
        let dir = d.path().join("data/bin");
        assert_eq!(ensure(&dir, &exe).unwrap(), dir);
        assert_eq!(std::fs::read_link(dir.join("writer")).unwrap(), exe);
        assert_eq!(ensure(&dir, &exe).unwrap(), dir);
    }

    #[test]
    fn refreshes_a_stale_link() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("bin");
        ensure(&dir, &d.path().join("old")).unwrap();
        let new = d.path().join("new");
        ensure(&dir, &new).unwrap();
        assert_eq!(std::fs::read_link(dir.join("writer")).unwrap(), new);
    }

    /// A child that runs as another user finds the command where it reads and does not write; any
    /// other in Writer's folder. Each data folder has its own.
    #[test]
    fn the_folder_is_one_the_child_can_enter() {
        use crate::spawn_identity::tests_support::identity_for_current_user;
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let data = d.path().join("writer");
        let id = identity_for_current_user(&data);
        let shared = id.shared_dir.join("bin");
        assert_eq!(dir_for(Some(&id), &data), Some(shared.clone()));
        assert!(shared.join(LAUNCHER_NAME).is_symlink());
        assert_eq!(
            std::fs::metadata(&shared).unwrap().permissions().mode() & 0o777,
            0o750
        );
        assert!(!data.exists(), "nothing in the private folder");
        for data in [data, d.path().join("other")] {
            assert_eq!(dir_for(None, &data), Some(data.join("bin")));
        }
    }

    #[test]
    fn never_replaces_a_regular_file() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("bin");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("writer"), "mine").unwrap();
        assert!(ensure(&dir, &d.path().join("Writer")).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("writer")).unwrap(), "mine");
    }
}
