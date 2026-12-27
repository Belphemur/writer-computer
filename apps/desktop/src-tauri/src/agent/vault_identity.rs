//! Which folder a vault is, so a vault that shows nothing but hidden folders (a fresh one, chats
//! only) can be told from the empty mount point an unplugged disk leaves at the same path. What
//! tells them apart ([`Identity`]) is remembered the first time a chat note is seen in the vault; a
//! mount point is another folder and has another. A file in the vault could prove nothing: a
//! running host writes it again in the mount point. Kept in Writer's own data folder
//! ([`FILE`]), never in the vault. Tauri-free; the one reader is
//! [`super::chat_store::vault_is_readable`].

use crate::open_folder::Folder;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

const FILE: &str = "vaults-seen.json";

/// What the file system says of a folder.
#[derive(Debug, Clone, Copy)]
struct Facts {
    inode: u64,
    device: u64,
    /// Nanoseconds since the epoch; `None` where the file system or the kernel keeps none.
    born: Option<u64>,
}

impl Facts {
    /// `None` when the folder cannot be opened.
    fn of(root: &Path) -> Option<Self> {
        let meta = Folder::open(root).ok()?.stat().ok()?;
        let (inode, device) = inode_and_device(&meta)?;
        Some(Self {
            inode,
            device,
            born: born(&meta),
        })
    }
}

fn born(meta: &std::fs::Metadata) -> Option<u64> {
    #[cfg(test)]
    if NO_CREATION_TIME.get() {
        return None;
    }
    let born = meta.created().ok()?;
    let born = born.duration_since(std::time::UNIX_EPOCH).ok()?;
    // some file systems say the epoch for "not known"
    u64::try_from(born.as_nanos()).ok().filter(|at| *at != 0)
}

#[cfg(unix)]
fn inode_and_device(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((meta.ino(), meta.dev()))
}

#[cfg(not(unix))]
fn inode_and_device(_: &std::fs::Metadata) -> Option<(u64, u64)> {
    None
}

#[cfg(test)]
thread_local! {
    static NO_CREATION_TIME: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// A test's file system (or kernel) that keeps no creation time, on this thread until it is dropped.
#[cfg(test)]
pub(super) struct NoCreationTime(());

#[cfg(test)]
impl NoCreationTime {
    pub(super) fn new() -> Self {
        NO_CREATION_TIME.set(true);
        Self(())
    }
}

#[cfg(test)]
impl Drop for NoCreationTime {
    fn drop(&mut self) {
        NO_CREATION_TIME.set(false);
    }
}

/// Two folders are the same one only when these are equal. Whatever makes them differ for one and
/// the same folder is an answer of "not known", which is safe; a stranger taken for the vault is
/// not, because its chats would be announced as deleted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum Identity {
    /// For good: a new folder may get the inode of an old one, never its creation time too. Not the
    /// device, which has another number each time a disk is plugged in.
    Born { inode: u64, born: u64 },
    /// With no creation time, only within one run of Writer. While both are mounted, an empty mount
    /// point is on another device than the disk that was there, and on one device a folder that is
    /// still somewhere keeps its inode to itself. After a restart neither says anything: devices are
    /// numbered again, every disk's top folder has the same inode, and a shared folder of Docker may
    /// number its files anew.
    Mounted {
        inode: u64,
        device: u64,
        run: String,
    },
}

impl Identity {
    fn new(facts: Facts, run: &str) -> Self {
        let Facts {
            inode,
            device,
            born,
        } = facts;
        match born {
            Some(born) => Self::Born { inode, born },
            None => Self::Mounted {
                inode,
                device,
                run: run.to_string(),
            },
        }
    }
}

#[derive(Default)]
struct Seen {
    /// `None`: kept for this run only (a CLI call, a test).
    data_dir: Option<PathBuf>,
    /// This run of Writer, for [`Identity::Mounted`].
    run: String,
    roots: BTreeMap<PathBuf, Identity>,
}

impl Seen {
    const fn new() -> Self {
        Self {
            data_dir: None,
            run: String::new(),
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
            run: uuid::Uuid::new_v4().to_string(),
            roots,
        }
    }

    fn now(&self, root: &Path) -> Option<Identity> {
        Facts::of(root).map(|facts| Identity::new(facts, &self.run))
    }

    /// The first folder seen at `root` is the vault. Another one takes its place only when it
    /// shows something of the user's: a mount point with a chat written into it stays a stranger.
    fn saw(&mut self, root: &Path, shows_entries: impl FnOnce() -> bool) {
        let Some(now) = self.now(root) else {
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
            .is_some_and(|known| self.now(root).as_ref() == Some(known))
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

    /// A temporary folder with its links resolved, as a vault's path is.
    fn base() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap();
        (dir, path)
    }

    /// The disk at `root` is unplugged (moved to `away`), and its empty mount point is left.
    fn unplug(root: &Path, away: &Path) {
        std::fs::rename(root, away).unwrap();
        std::fs::create_dir(root).unwrap();
    }

    fn plug_in(root: &Path, away: &Path) {
        std::fs::remove_dir(root).unwrap();
        std::fs::rename(away, root).unwrap();
    }

    #[test]
    fn the_folder_chats_were_seen_in_is_known_after_a_restart_and_a_mount_point_is_not() {
        let (data, (_dir, base)) = (tempfile::tempdir().unwrap(), base());
        let (root, away) = (base.join("vault"), base.join("unplugged"));
        std::fs::create_dir(&root).unwrap();
        let mut seen = Seen::open(data.path());
        assert!(!seen.is_known(&root));
        seen.saw(&root, || false);
        assert!(seen.is_known(&root));
        assert!(Seen::open(data.path()).is_known(&root));

        // the disk is gone, and a chat is written into the folder it leaves behind
        unplug(&root, &away);
        for seen in [&mut seen, &mut Seen::open(data.path())] {
            seen.saw(&root, || false);
            assert!(!seen.is_known(&root));
        }
        // the disk is back
        plug_in(&root, &away);
        assert!(Seen::open(data.path()).is_known(&root));

        // the vault was copied to a new disk: its notes say so
        std::fs::remove_dir(&root).unwrap();
        std::fs::create_dir(&root).unwrap();
        seen.saw(&root, || true);
        assert!(Seen::open(data.path()).is_known(&root));
    }

    /// A container's bind mount or volume can be on a file system that keeps no creation time. The
    /// vault is known for as long as Writer runs; after a restart nobody can tell, until the vault
    /// shows an entry of the user's.
    #[test]
    fn with_no_creation_time_the_folder_is_known_until_a_restart_and_a_mount_point_never() {
        let _none = NoCreationTime::new();
        let (data, (_dir, base)) = (tempfile::tempdir().unwrap(), base());
        let (root, away) = (base.join("vault"), base.join("unplugged"));
        std::fs::create_dir(&root).unwrap();
        let mut seen = Seen::open(data.path());
        seen.saw(&root, || false);
        assert!(seen.is_known(&root));

        unplug(&root, &away);
        seen.saw(&root, || false);
        assert!(!seen.is_known(&root));
        plug_in(&root, &away);
        assert!(seen.is_known(&root));

        // the numbers are the same, and they are no proof any more
        let mut restarted = Seen::open(data.path());
        restarted.saw(&root, || false);
        assert!(!restarted.is_known(&root));
        // nor is a mount point the vault because it is the first folder this run sees a chat in
        unplug(&root, &away);
        restarted.saw(&root, || false);
        assert!(!restarted.is_known(&root));
        plug_in(&root, &away);
        restarted.saw(&root, || true);
        assert!(restarted.is_known(&root));
    }

    #[test]
    fn what_makes_two_folders_the_same_one() {
        let facts = |inode, device, born| Facts {
            inode,
            device,
            born,
        };
        let same = |a: Facts, b: Facts| Identity::new(a, "run") == Identity::new(b, "run");
        // a disk plugged in again has another device number
        assert!(same(facts(2, 7, Some(5)), facts(2, 8, Some(5))));
        assert!(!same(facts(2, 7, Some(5)), facts(2, 7, Some(6))));
        assert!(!same(facts(2, 7, Some(5)), facts(3, 7, Some(5))));
        assert!(same(facts(2, 7, None), facts(2, 7, None)));
        // every disk's top folder has the same inode
        assert!(!same(facts(2, 7, None), facts(2, 8, None)));
        assert!(!same(facts(2, 7, None), facts(3, 7, None)));
        // a kernel that began, or ceased, to give the creation time
        assert!(!same(facts(2, 7, None), facts(2, 7, Some(5))));
        let of = |run| Identity::new(facts(2, 7, None), run);
        assert_ne!(of("one"), of("two"));
    }

    /// The vault's own path is not followed when it became a link.
    #[test]
    fn a_link_in_the_place_of_the_vault_is_not_the_vault() {
        let (_dir, base) = base();
        let (root, moved) = (base.join("vault"), base.join("moved"));
        std::fs::create_dir(&root).unwrap();
        let mut seen = Seen::new();
        seen.saw(&root, || false);
        std::fs::rename(&root, &moved).unwrap();
        std::os::unix::fs::symlink(&moved, &root).unwrap();
        assert!(!seen.is_known(&root));
    }

    #[test]
    fn a_broken_file_knows_nothing_and_is_replaced() {
        let (data, (_dir, root)) = (tempfile::tempdir().unwrap(), base());
        std::fs::write(data.path().join(FILE), "{").unwrap();
        let mut seen = Seen::open(data.path());
        assert!(!seen.is_known(&root));
        seen.saw(&root, || false);
        assert!(Seen::open(data.path()).is_known(&root));
    }
}
