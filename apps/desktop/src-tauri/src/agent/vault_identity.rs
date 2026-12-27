//! Which folder a vault is, so a vault that shows nothing but hidden folders (a fresh one, chats
//! only) can be told from the empty mount point an unplugged disk leaves at the same path. The
//! folder's inode and creation time are remembered the first time a chat note is seen in it; a
//! mount point is another folder and has others. A file in the vault could prove nothing: a
//! running host writes it again in the mount point. Kept in Writer's own data folder
//! ([`FILE`]), never in the vault. Tauri-free; the one reader is
//! [`super::chat_store::vault_is_readable`].

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FILE: &str = "vaults-seen.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Identity {
    inode: u64,
    /// Nanoseconds since the epoch.
    born: u64,
}

impl Identity {
    /// `None` when the folder is not there or its filesystem keeps no creation time: an inode
    /// alone is no proof, because a new folder may get an old one's.
    fn of(root: &Path) -> Option<Self> {
        let meta = std::fs::metadata(root).ok()?;
        let born = meta.created().ok()?;
        let born = born.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            inode: inode(&meta)?,
            born: u64::try_from(born.as_nanos()).ok()?,
        })
    }
}

#[cfg(unix)]
fn inode(meta: &std::fs::Metadata) -> Option<u64> {
    Some(std::os::unix::fs::MetadataExt::ino(meta))
}

#[cfg(not(unix))]
fn inode(_: &std::fs::Metadata) -> Option<u64> {
    None
}

#[derive(Default)]
struct Seen {
    /// `None`: kept for this run only (a CLI call, a test).
    data_dir: Option<PathBuf>,
    roots: BTreeMap<PathBuf, Identity>,
}

impl Seen {
    const fn new() -> Self {
        Self {
            data_dir: None,
            roots: BTreeMap::new(),
        }
    }

    fn open(data_dir: &Path) -> Self {
        let roots = match std::fs::read(data_dir.join(FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|_| {
                log::warn!("vault identities: the file is not readable, starting a new one");
                BTreeMap::new()
            }),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    log::warn!("vault identities: not read: {:?}", e.kind());
                }
                BTreeMap::new()
            }
        };
        Self {
            data_dir: Some(data_dir.to_path_buf()),
            roots,
        }
    }

    /// The first folder seen at `root` is the vault. Another one takes its place only when it
    /// shows something of the user's: a mount point with a chat written into it stays a stranger.
    fn saw(&mut self, root: &Path, shows_entries: impl FnOnce() -> bool) {
        let Some(now) = Identity::of(root) else {
            return;
        };
        match self.roots.get(root) {
            Some(known) if *known == now => return,
            Some(_) if !shows_entries() => return,
            _ => {}
        }
        self.roots.insert(root.to_path_buf(), now);
        if let Err(kind) = self.write() {
            log::warn!("vault identities: not saved: {kind}");
        }
    }

    fn write(&self) -> Result<(), String> {
        let Some(dir) = &self.data_dir else {
            return Ok(());
        };
        let bytes = serde_json::to_vec_pretty(&self.roots).map_err(|_| "not encoded")?;
        // the error text may name the folder
        crate::plugins::write_atomic_private(dir, FILE, &bytes, 0o600)
            .map_err(|_| "the data folder was not writable".to_string())
    }

    fn is_known(&self, root: &Path) -> bool {
        self.roots
            .get(root)
            .is_some_and(|known| Identity::of(root).as_ref() == Some(known))
    }
}

static SEEN: Mutex<Seen> = Mutex::new(Seen::new());

/// Called once at start by the app and by `writer serve`, before a vault opens.
pub fn use_data_dir(data_dir: &Path) {
    *SEEN.lock() = Seen::open(data_dir);
}

/// A chat note was seen in `root`. `shows_entries`: whether the folder holds anything that is not
/// hidden, asked only when another folder was known there.
pub(super) fn saw(root: &Path, shows_entries: impl FnOnce() -> bool) {
    SEEN.lock().saw(root, shows_entries);
}

/// Whether the folder at `root` now is the one chats were seen in.
pub(super) fn is_known(root: &Path) -> bool {
    SEEN.lock().is_known(root)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_folder_chats_were_seen_in_is_known_after_a_restart_and_a_mount_point_is_not() {
        let data = tempfile::tempdir().unwrap();
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("vault");
        let away = base.path().join("unplugged");
        std::fs::create_dir(&root).unwrap();
        let mut seen = Seen::open(data.path());
        assert!(!seen.is_known(&root));
        seen.saw(&root, || false);
        assert!(seen.is_known(&root));
        assert!(Seen::open(data.path()).is_known(&root));

        // the disk is gone, and a chat is written into the folder it leaves behind
        std::fs::rename(&root, &away).unwrap();
        assert!(!seen.is_known(&root));
        std::fs::create_dir(&root).unwrap();
        for seen in [&mut seen, &mut Seen::open(data.path())] {
            seen.saw(&root, || false);
            assert!(!seen.is_known(&root));
        }
        // the disk is back
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(&away, &root).unwrap();
        assert!(Seen::open(data.path()).is_known(&root));

        // the vault was copied to a new disk: its notes say so
        std::fs::remove_dir(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        seen.saw(&root, || true);
        assert!(Seen::open(data.path()).is_known(&root));
    }

    #[test]
    fn a_broken_file_knows_nothing_and_is_replaced() {
        let data = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        std::fs::write(data.path().join(FILE), "{").unwrap();
        let mut seen = Seen::open(data.path());
        assert!(!seen.is_known(root.path()));
        seen.saw(root.path(), || false);
        assert!(Seen::open(data.path()).is_known(root.path()));
    }
}
