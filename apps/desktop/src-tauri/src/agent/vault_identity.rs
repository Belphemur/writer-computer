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
use std::collections::{BTreeMap, BTreeSet};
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
    /// The chats a vault must hold ([`expect`]).
    expected: BTreeMap<PathBuf, BTreeSet<String>>,
}

/// What is known of a vault, taken out of the lock: the file system is asked without it.
struct Known {
    run: String,
    identity: Option<Identity>,
    /// The vault must hold chats, and none of those seen now is one of them.
    awaited: bool,
}

impl Known {
    fn now(&self, root: &Path) -> Option<Identity> {
        Facts::of(root).map(|facts| Identity::new(facts, &self.run))
    }

    fn is(&self, root: &Path) -> bool {
        self.identity.is_some() && self.now(root) == self.identity
    }

    /// Another folder is at `root` for certain. Not when nobody can tell: nothing is known, or what
    /// is known held for another run only.
    fn is_stranger(&self, root: &Path) -> bool {
        let (Some(known), Some(now)) = (&self.identity, self.now(root)) else {
            return false;
        };
        match (known, &now) {
            (Identity::Mounted { run, .. }, _) if *run != self.run => false,
            // the creation time was known and is not any more: the inode is what is left
            (Identity::Born { inode, .. }, Identity::Mounted { inode: other, .. }) => {
                inode != other
            }
            _ => *known != now,
        }
    }

    /// The identity to keep now that a chat was seen. The first folder seen at `root` is the vault,
    /// unless other chats must be in it. Any other takes its place only when it shows something of
    /// the user's: a mount point with a chat written into it stays a stranger.
    fn news(&self, root: &Path, shows_entries: impl FnOnce() -> bool) -> Option<Identity> {
        let now = self.now(root)?;
        if self.identity.as_ref() == Some(&now) {
            return None;
        }
        let first = self.identity.is_none() && !self.awaited;
        (first || shows_entries()).then_some(now)
    }
}

impl Seen {
    const fn new() -> Self {
        Self {
            data_dir: None,
            run: String::new(),
            roots: BTreeMap::new(),
            expected: BTreeMap::new(),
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
            expected: BTreeMap::new(),
        }
    }

    fn known(&self, root: &Path, chats: &[&str]) -> Known {
        Known {
            run: self.run.clone(),
            identity: self.roots.get(root).cloned(),
            awaited: self.expected.get(root).is_some_and(|ids| {
                !chats
                    .iter()
                    .any(|id| ids.contains(&id.to_ascii_lowercase()))
            }),
        }
    }

    /// Keeps `now`, unless another thread decided since `known` was taken.
    fn record(&mut self, root: &Path, known: &Known, now: Identity) {
        if self.roots.get(root) != known.identity.as_ref() {
            return;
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
        // a path that is not UTF-8 has no JSON form: it is known for this run, and the others are kept
        let roots: BTreeMap<&str, &Identity> = self
            .roots
            .iter()
            .filter_map(|(root, identity)| Some((root.to_str()?, identity)))
            .collect();
        let bytes = serde_json::to_vec_pretty(&roots).map_err(|_| "not encoded")?;
        // the error text may name the folder
        crate::plugins::write_atomic_private(dir, FILE, &bytes, 0o600)
            .map_err(|_| "the data folder was not writable".to_string())
    }
}

static SEEN: Mutex<Seen> = Mutex::new(Seen::new());

/// Called once at start by the app and by `writer serve`, before a vault opens.
pub fn use_data_dir(data_dir: &Path) {
    *SEEN.lock() = Seen::open(data_dir);
}

/// The chats the vault at `root` must hold: a server's bindings, told before any note is read.
pub(super) fn expect<'a>(root: &Path, chats: impl Iterator<Item = &'a str>) {
    let ids: BTreeSet<String> = chats.map(str::to_ascii_lowercase).collect();
    if !ids.is_empty() {
        SEEN.lock().expected.insert(root.to_path_buf(), ids);
    }
}

/// The notes of `chats` were seen in `root`. `shows_entries`: whether the folder holds anything
/// that is not hidden, asked only when that decides.
pub(super) fn saw(root: &Path, chats: &[&str], shows_entries: impl FnOnce() -> bool) {
    let known = SEEN.lock().known(root, chats);
    if let Some(now) = known.news(root, shows_entries) {
        SEEN.lock().record(root, &known, now);
    }
}

fn known(root: &Path) -> Known {
    SEEN.lock().known(root, &[])
}

/// Whether the folder at `root` now is the one chats were seen in.
pub(super) fn is_known(root: &Path) -> bool {
    known(root).is(root)
}

/// Whether the folder at `root` now is certainly another than the one chats were seen in. Not the
/// opposite of [`is_known`]: with nothing to compare with, both are false.
pub(super) fn is_stranger(root: &Path) -> bool {
    known(root).is_stranger(root)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    impl Seen {
        fn saw(&mut self, root: &Path, shows_entries: impl FnOnce() -> bool) {
            self.saw_chats(root, &[], shows_entries);
        }

        fn saw_chats(&mut self, root: &Path, ids: &[&str], shows_entries: impl FnOnce() -> bool) {
            let known = self.known(root, ids);
            if let Some(now) = known.news(root, shows_entries) {
                self.record(root, &known, now);
            }
        }

        fn is_known(&self, root: &Path) -> bool {
            self.known(root, &[]).is(root)
        }

        fn is_stranger(&self, root: &Path) -> bool {
            self.known(root, &[]).is_stranger(root)
        }
    }

    /// A server that starts with its vault's disk unplugged, and no record of the vault yet: a chat
    /// written into the mount point is not one of those the vault must hold, so it proves nothing.
    #[test]
    fn a_folder_without_the_chats_it_must_hold_is_not_taken_for_the_vault() {
        let (data, (_dir, root)) = (tempfile::tempdir().unwrap(), base());
        let mut seen = Seen::open(data.path());
        seen.expected
            .insert(root.clone(), BTreeSet::from(["bound".to_string()]));
        seen.saw_chats(&root, &["new"], || false);
        assert!(!seen.is_known(&root));
        seen.saw_chats(&root, &["new", "BOUND"], || false);
        assert!(seen.is_known(&root));
        // nor does what the user has in the folder need a bound chat beside it
        let mut other = Seen::new();
        other
            .expected
            .insert(root.clone(), BTreeSet::from(["bound".to_string()]));
        other.saw_chats(&root, &["new"], || true);
        assert!(other.is_known(&root));
    }

    /// Only a certain answer keeps a new chat from being written.
    #[test]
    fn another_folder_is_a_stranger_only_when_that_is_certain() {
        let (data, (_dir, base)) = (tempfile::tempdir().unwrap(), base());
        let (root, away) = (base.join("vault"), base.join("unplugged"));
        std::fs::create_dir(&root).unwrap();
        let mut seen = Seen::open(data.path());
        assert!(!seen.is_stranger(&root), "nothing is known");
        seen.saw(&root, || false);
        assert!(!seen.is_stranger(&root));
        unplug(&root, &away);
        assert!(seen.is_stranger(&root));
        assert!(Seen::open(data.path()).is_stranger(&root));

        // with no creation time what was known holds for one run
        let _none = NoCreationTime::new();
        let mut seen = Seen::open(data.path());
        seen.roots.clear();
        seen.saw(&root, || false);
        assert!(!seen.is_stranger(&root));
        std::fs::remove_dir(&root).unwrap();
        std::fs::rename(&away, &root).unwrap();
        assert!(seen.is_stranger(&root));
        assert!(!Seen::open(data.path()).is_stranger(&root));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_vault_whose_path_is_not_utf_8_does_not_keep_the_others_from_being_saved() {
        use std::os::unix::ffi::OsStrExt;
        let (data, (_dir, base)) = (tempfile::tempdir().unwrap(), base());
        let odd = base.join(std::ffi::OsStr::from_bytes(b"va\xffult"));
        std::fs::create_dir(&odd).unwrap();
        let mut seen = Seen::open(data.path());
        seen.saw(&odd, || false);
        seen.saw(&base, || false);
        assert!(seen.is_known(&odd));
        assert!(Seen::open(data.path()).is_known(&base));
    }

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
