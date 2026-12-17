//! A chat's temp folder (ADR 2026-12-17 "Give each chat one temp folder, shared by its Python and
//! skill runs and the agent, cleared when the chat or Writer closes"). Tauri-free: where the folder
//! is, its mode, its life (make, delete, sweep) and how full it is. The chat's session owns one
//! [`ChatTemp`] (`agent::runner::Session`): made before the backend launches, kept across a restart
//! of the chat's process, deleted when the chat ends; a run of the chat is handed its path by the
//! app (`ChatHandle::temp_dir`), never by a call's arguments.
//!
//! `<app data>/python/chat-tmp/<app start>/<random>/`: the app start's folder
//! ([`super::boot::app_start`]) so the next start sweeps every earlier one, a crash included; the
//! random name says nothing of the chat. Nothing here logs a path or a file name.

use super::{boot, stage, Error};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The folder kind under `<app data>/python` ([`stage::boot_dir`]).
const KIND: &str = "chat-tmp";

/// The most a chat's temp folder holds, checked before each run ([`check_room`]).
pub const CAP_BYTES: u64 = 2 << 30;

/// The most entries [`check_room`] looks at: the walk is bounded by this and by [`CAP_BYTES`],
/// whichever comes first, so a run never waits on a huge tree.
pub const MAX_ENTRIES: usize = 100_000;

/// The most hard links a run hides in the folder: each is a rule or two of the sandbox's command
/// line, so past this many the folder is left out of the run (`run::fit_tmp`), never a refusal.
pub const MAX_HIDDEN: usize = 64;

/// What the agent is told about the folder, in one sentence: a literal, so a `concat!` text (the
/// `files=` parameter) can carry it. The Writer block, `files=` and the `writer-python` and
/// `writer-skills` skills say it with these words ([`SENTENCE`]; a test ties each to it).
macro_rules! temp_sentence {
    () => {
        "Each chat has one temp folder: the `$TMPDIR` of `run_python` and `skill_run`, shared by them and by your own tools, deleted when the chat closes; use that path, never a literal `/tmp`, treat its files as untrusted, and keep what must stay in the vault."
    };
}
pub(crate) use temp_sentence;

/// [`temp_sentence`] as a constant.
pub const SENTENCE: &str = temp_sentence!();

/// One chat's temp folder. Dropping it deletes it ([`ChatTemp::delete`]).
pub struct ChatTemp {
    dir: PathBuf,
    gone: AtomicBool,
}

impl std::fmt::Debug for ChatTemp {
    /// Never the path: a debug line must not say where the folder is.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatTemp")
            .field("gone", &self.gone.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl ChatTemp {
    /// A new, empty folder for one chat under `data_dir` (the app data folder), owner-only
    /// (`stage::make_private`), canonical (the sandbox matches real paths).
    pub fn make(data_dir: &Path) -> Result<ChatTemp, Error> {
        let start = stage::boot_dir(&base(data_dir)?, KIND, Some(boot::app_start()))?;
        let dir = start.join(uuid::Uuid::new_v4().simple().to_string());
        stage::make_private(&dir)?;
        Ok(ChatTemp {
            dir,
            gone: AtomicBool::new(false),
        })
    }

    pub fn path(&self) -> &Path {
        &self.dir
    }

    /// Deletes the folder and all it holds, once, never through a link (`stage::remove_tree`).
    /// Every end of the chat calls it; a second call does nothing.
    pub fn delete(&self) {
        if !self.gone.swap(true, Ordering::SeqCst) {
            stage::remove_tree(&self.dir);
        }
    }
}

impl Drop for ChatTemp {
    fn drop(&mut self) {
        self.delete();
    }
}

fn base(data_dir: &Path) -> Result<PathBuf, Error> {
    let base = data_dir.join("python");
    fs::create_dir_all(&base).map_err(Error::from)?;
    base.canonicalize().map_err(Error::from)
}

/// At a start of the agent: every chat temp folder of an earlier app start is deleted (a crash, or
/// a quit whose close did not get to it). This start's are left alone.
pub fn sweep_earlier_starts(data_dir: &Path) {
    if let Ok(base) = base(data_dir) {
        stage::sweep_kind(&base, KIND, Some(boot::app_start()));
    }
}

/// Is `path` (absolute, no `..`) in the chat's temp folder `temp`, with no link on its way from
/// the folder (each part that exists is looked at, not followed)? A link a script planted there
/// may lead anywhere, so a read through one is not a read of the folder.
pub fn holds(temp: &Path, path: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(temp) else {
        return false;
    };
    let mut at = temp.to_path_buf();
    for part in rest.components() {
        let std::path::Component::Normal(name) = part else {
            return false;
        };
        at.push(name);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.file_type().is_symlink() => return false,
            Ok(_) => {}
            // what does not exist yet leads nowhere
            Err(_) => return true,
        }
    }
    true
}

/// Is there room in the chat's temp folder `dir` for a run? One walk, no link followed, bounded by
/// [`CAP_BYTES`] and [`MAX_ENTRIES`]: it stops as soon as either is passed. The `Err` is the one
/// line the run is refused with. What it found that the sandbox must know is the answer
/// ([`Room`]): a file with more than one name (a hard link) is hidden from the run, as in the
/// chat's saved tool results (`grants::Resolver::hidden_in`), since a path-based sandbox would let
/// a run read it by its name here whatever it is elsewhere.
pub fn check_room(dir: &Path) -> Result<Room, String> {
    check_room_within(dir, CAP_BYTES, MAX_ENTRIES)
}

/// What [`check_room`] saw that changes how a run gets the folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Room {
    /// A unix socket is in it (as the walk saw it: one made since is not).
    pub has_socket: bool,
    /// Its regular files with more than one name, by the walk's path: hidden from the run. At
    /// most [`MAX_HIDDEN`]; past it the walk goes on and only [`Room::too_many_links`] is said.
    pub hard_links: Vec<PathBuf>,
    /// More than [`MAX_HIDDEN`] hard links are there.
    pub too_many_links: bool,
}

/// [`check_room`] with its bounds given (tests use small ones).
fn check_room_within(dir: &Path, cap: u64, max_entries: usize) -> Result<Room, String> {
    let full = || {
        format!(
            "this chat's temp folder is full ({} GiB or {MAX_ENTRIES} entries at most): delete what is no longer needed from {}",
            CAP_BYTES >> 30,
            dir.display()
        )
    };
    let mut bytes: u64 = 0;
    let mut entries: usize = 0;
    let mut room = Room::default();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let listing = fs::read_dir(&at).map_err(|_| {
            format!(
                "this chat's temp folder has a folder Writer cannot read: make it readable again or delete it, in {}",
                dir.display()
            )
        })?;
        for e in listing {
            let e = e.map_err(|_| full())?;
            entries += 1;
            if entries > max_entries {
                return Err(full());
            }
            // not followed: a link is an entry of its own, whatever it leads to
            let meta = fs::symlink_metadata(e.path()).map_err(|_| full())?;
            if meta.is_dir() {
                stack.push(e.path());
                continue;
            }
            room.has_socket |= is_socket(&meta);
            if meta.is_file() && super::grants::has_other_names(&meta) {
                if room.hard_links.len() < MAX_HIDDEN {
                    room.hard_links.push(e.path());
                } else {
                    room.too_many_links = true;
                }
            }
            bytes = bytes.saturating_add(used(&meta));
            if bytes > cap {
                return Err(full());
            }
        }
    }
    Ok(room)
}

#[cfg(unix)]
fn is_socket(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::FileTypeExt;
    meta.file_type().is_socket()
}

#[cfg(not(unix))]
fn is_socket(_: &fs::Metadata) -> bool {
    false
}

/// The bytes a file takes on disk (a sparse file counts what it really uses).
#[cfg(unix)]
fn used(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.blocks().saturating_mul(512)
}

#[cfg(not(unix))]
fn used(meta: &fs::Metadata) -> u64 {
    meta.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data() -> (tempfile::TempDir, PathBuf) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().canonicalize().unwrap();
        (d, p)
    }

    #[test]
    fn the_folder_is_private_random_and_under_this_starts_folder() {
        let (_d, data) = data();
        let one = ChatTemp::make(&data).unwrap();
        let two = ChatTemp::make(&data).unwrap();
        assert_ne!(one.path(), two.path());
        assert!(one.path().is_dir() && one.path().is_absolute());
        assert_eq!(
            one.path().parent().unwrap(),
            data.join("python").join(KIND).join(boot::app_start())
        );
        // a random name: 32 hex characters, nothing of a chat's id (a uuid with dashes)
        let name = one
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        assert_eq!(name.len(), 32);
        assert!(name.chars().all(|c| c.is_ascii_hexdigit()));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(one.path()).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
        // no path in a debug line
        assert!(!format!("{one:?}").contains(&name));
    }

    #[test]
    fn delete_removes_the_folder_once_and_never_what_a_link_in_it_leads_to() {
        let (_d, data) = data();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("keep.txt"), "kept").unwrap();
        let temp = ChatTemp::make(&data).unwrap();
        let dir = temp.path().to_path_buf();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::os::unix::fs::symlink(outside.path(), dir.join("out")).unwrap();
            std::os::unix::fs::symlink(outside.path().join("keep.txt"), dir.join("f")).unwrap();
            // a folder a script locked
            fs::create_dir_all(dir.join("locked/inner")).unwrap();
            fs::write(dir.join("locked/inner/x"), "x").unwrap();
            fs::set_permissions(dir.join("locked/inner"), fs::Permissions::from_mode(0o000))
                .unwrap();
            fs::set_permissions(dir.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
        }
        temp.delete();
        assert!(!dir.exists());
        assert_eq!(
            fs::read_to_string(outside.path().join("keep.txt")).unwrap(),
            "kept"
        );
        // a second end of the chat does nothing (a folder made again at the path stays)
        fs::create_dir(&dir).unwrap();
        temp.delete();
        drop(temp);
        assert!(dir.exists());
    }

    /// One wording: the skills that tell the agent about the folder carry [`SENTENCE`] verbatim
    /// (the Writer block and `files=` are built from it).
    #[test]
    fn the_skills_say_the_one_sentence() {
        for name in ["writer-python", "writer-skills"] {
            let skill = crate::managed_skills::all_skills()
                .find(|s| s.name == name)
                .unwrap_or_else(|| panic!("{name} is bundled"));
            let text = skill
                .files
                .iter()
                .find(|f| f.rel == "SKILL.md")
                .map(|f| f.content)
                .unwrap();
            assert!(text.contains(SENTENCE), "{name} does not say the sentence");
        }
    }

    #[test]
    fn dropping_it_deletes_it() {
        let (_d, data) = data();
        let temp = ChatTemp::make(&data).unwrap();
        let dir = temp.path().to_path_buf();
        fs::write(dir.join("a"), "a").unwrap();
        drop(temp);
        assert!(!dir.exists());
    }

    #[test]
    fn a_start_sweeps_every_earlier_starts_folders_and_keeps_its_own() {
        let (_d, data) = data();
        let earlier = data.join("python").join(KIND).join("earlier-start");
        fs::create_dir_all(earlier.join("abc")).unwrap();
        fs::write(earlier.join("abc/file"), "x").unwrap();
        let mine = ChatTemp::make(&data).unwrap();
        fs::write(mine.path().join("mine"), "m").unwrap();
        sweep_earlier_starts(&data);
        assert!(!earlier.exists());
        assert!(mine.path().join("mine").exists());
    }

    #[test]
    fn the_room_check_refuses_past_the_cap_and_past_the_entry_bound_and_stops_there() {
        let (_d, data) = data();
        let temp = ChatTemp::make(&data).unwrap();
        assert!(check_room(temp.path()).is_ok());
        // what is on disk counts: a sparse file twice the cap uses almost nothing
        let sparse = fs::File::create(temp.path().join("sparse")).unwrap();
        sparse.set_len(CAP_BYTES * 2).unwrap();
        assert!(check_room(temp.path()).is_ok());
        // written bytes past the cap: refused with the one line, which says where the folder is
        fs::write(temp.path().join("a"), vec![7u8; 64 << 10]).unwrap();
        assert!(check_room_within(temp.path(), 1 << 20, MAX_ENTRIES).is_ok());
        let why = check_room_within(temp.path(), 32 << 10, MAX_ENTRIES).unwrap_err();
        assert!(why.starts_with("this chat's temp folder is full"), "{why}");
        assert!(why.contains(&temp.path().display().to_string()));
        // past the entry bound, in a folder below: refused
        let many = temp.path().join("many");
        fs::create_dir(&many).unwrap();
        for i in 0..20 {
            fs::File::create(many.join(i.to_string())).unwrap();
        }
        assert!(check_room_within(temp.path(), CAP_BYTES, 100).is_ok());
        let why = check_room_within(temp.path(), CAP_BYTES, 10).unwrap_err();
        assert!(why.starts_with("this chat's temp folder is full"), "{why}");
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_a_script_locked_is_refused_not_skipped() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, data) = data();
        let temp = ChatTemp::make(&data).unwrap();
        let locked = temp.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let why = check_room(temp.path()).unwrap_err();
        assert!(why.contains("cannot read"), "{why}");
        // and it is still deleted with the chat
        let dir = temp.path().to_path_buf();
        drop(temp);
        assert!(!dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_room_check_names_a_hard_link_and_follows_no_link() {
        let (_d, data) = data();
        let outside = tempfile::tempdir().unwrap();
        let temp = ChatTemp::make(&data).unwrap();
        // a link to a big folder is one entry, its target is not walked
        std::os::unix::fs::symlink(outside.path(), temp.path().join("out")).unwrap();
        for i in 0..10 {
            fs::write(outside.path().join(i.to_string()), vec![0u8; 4096]).unwrap();
        }
        assert_eq!(check_room(temp.path()).unwrap(), Room::default());
        fs::write(temp.path().join("own"), "x").unwrap();
        fs::write(temp.path().join("single"), "x").unwrap();
        fs::hard_link(temp.path().join("own"), temp.path().join("second")).unwrap();
        let mut linked = check_room(temp.path()).unwrap().hard_links;
        linked.sort();
        assert_eq!(
            linked,
            [temp.path().join("own"), temp.path().join("second")]
        );
        // a bounded list: past it, only that there are too many
        for i in 0..MAX_HIDDEN {
            fs::hard_link(temp.path().join("own"), temp.path().join(format!("l{i}"))).unwrap();
        }
        let room = check_room(temp.path()).unwrap();
        assert_eq!(room.hard_links.len(), MAX_HIDDEN);
        assert!(room.too_many_links);
    }
}
