//! A folder of the vault held open, and the files read, made and renamed by name inside it.
//! Tauri-free.
//!
//! A path that was checked (`vault_ops::confine`) can be another file by the time it is opened: on a
//! host the agent is kept from the server's own folders, but writes in the vault, and can swap a file
//! or a folder above it for a link into what only Writer may read. So the file operations of the vault name a file by
//! the folder that holds it, reached one step at a time from `/` with no link followed
//! ([`pysandbox::nofollow`](crate::pysandbox)), and everything after that happens in that very
//! folder, wherever its path leads by then. A path must therefore come with its links resolved, as
//! `confine` answers it. The first folder is the one exception (`/var` and `/tmp` are links on
//! macOS): only the system can put a link in `/`.

use crate::features::HostKind;
use crate::vault_writes::{changing, changing_when, making_folders, moving};
use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata, Permissions};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::{Path, PathBuf};

/// A folder held open. What changes it says so to whoever listens (`vault_writes`), here and nowhere
/// else: the calls of the system are `imp`'s, and no other code makes them.
pub struct Folder {
    dir: imp::Dir,
    /// How it was reached: what a change is told by, never how anything is opened.
    path: PathBuf,
}

impl Folder {
    /// The folder at `dir`, an absolute path whose links are resolved.
    pub fn open(dir: &Path) -> Result<Folder> {
        Ok(Folder {
            dir: imp::Dir::open(dir)?,
            path: dir.to_path_buf(),
        })
    }

    /// [`Self::open`] that makes the folders that are missing.
    pub fn make(dir: &Path) -> Result<Folder> {
        let missing = || {
            let up = dir.ancestors().take_while(|d| !d.exists());
            let mut missing: Vec<PathBuf> = up.map(Path::to_path_buf).collect();
            missing.reverse();
            missing
        };
        let made = making_folders(missing, || imp::Dir::make(dir))?;
        Ok(Folder {
            dir: made,
            path: dir.to_path_buf(),
        })
    }

    /// What the system says of this very folder.
    pub fn stat(&self) -> Result<Metadata> {
        self.dir.stat()
    }

    /// The regular file `name`, for reading (a pipe is refused, not waited on).
    pub fn open_file(&self, name: &OsStr) -> Result<File> {
        self.dir.open_file(name)
    }

    /// The permissions of the regular file `name`; `None` for anything else, a link included.
    pub fn permissions(&self, name: &OsStr) -> Option<Permissions> {
        self.dir.permissions(name)
    }

    /// The names in this folder.
    pub fn names(&self) -> Result<Vec<OsString>> {
        self.dir.names()
    }

    /// A file `name` that must not exist, for writing.
    pub fn create_file(&self, name: &OsStr) -> Result<File> {
        changing(&self.path.join(name), || self.dir.create_file(name))
    }

    /// Renames `name` of this folder over `to` in the folder `other`: a link at `to` is replaced.
    pub fn rename(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
        moving(&self.path.join(name), &other.path.join(to), || {
            self.dir.rename(name, &other.dir, to)
        })
    }

    /// Gives the file `name` of this folder a second name, `to` in the folder `other`; an error
    /// when anything is there.
    pub fn link(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
        changing(&other.path.join(to), || self.dir.link(name, &other.dir, to))
    }

    /// Makes `name`, which must not exist, a link that says `target`. Not told: no tool makes one
    /// (the links of Writer's own skills are no change of the vault's content).
    #[cfg(unix)]
    pub fn symlink(&self, target: &Path, name: &OsStr) -> Result<()> {
        self.dir.symlink(target, name)
    }

    /// Removes the file `name`.
    pub fn remove(&self, name: &OsStr) -> Result<()> {
        changing(&self.path.join(name), || self.dir.remove(name))
    }

    /// Makes the folder `name`, which must not exist.
    pub fn create_dir(&self, name: &OsStr) -> Result<()> {
        making_folders(|| vec![self.path.join(name)], || self.dir.create_dir(name))
    }

    /// Removes the empty folder `name`.
    pub fn remove_dir(&self, name: &OsStr) -> Result<()> {
        self.dir.remove_dir(name)
    }

    /// Removes `name`, a folder with everything in it; a link goes itself.
    pub fn remove_tree(&self, name: &OsStr) -> Result<()> {
        // one that failed half way took files with it
        changing_when(
            &self.path.join(name),
            || self.dir.remove_tree(name),
            |_| true,
        )
    }

    /// The folder that holds `path`, which must be there, and the name of `path` in it.
    pub fn of(path: &Path) -> Result<(Folder, &OsStr)> {
        let (dir, name) = split(path)?;
        Ok((Folder::open(dir)?, name))
    }

    /// The whole of the regular file `name`; a link, a pipe or a folder there is an error.
    pub fn read(&self, name: &OsStr) -> Result<Vec<u8>> {
        let mut bytes = Vec::new();
        self.open_file(name)?.read_to_end(&mut bytes)?;
        Ok(bytes)
    }
}

fn split(path: &Path) -> Result<(&Path, &OsStr)> {
    path.parent()
        .zip(path.file_name())
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "no parent folder"))
}

/// The regular file at `path`, open for reading.
pub fn open(path: &Path) -> Result<File> {
    let (folder, name) = Folder::of(path)?;
    folder.open_file(name)
}

/// The whole of the regular file at `path`.
pub fn read(path: &Path) -> Result<Vec<u8>> {
    let (folder, name) = Folder::of(path)?;
    folder.read(name)
}

/// The first `cap + 1` bytes of the regular file at `path` (one byte over the cap says "it was
/// longer"), the one capped read of a skill's `SKILL.md`. Each caller decodes them its own way.
pub fn read_capped(path: &Path, cap: u64) -> Result<Vec<u8>> {
    capped(open(path)?, cap)
}

/// [`read_capped`] of a file the person picked in the system's dialog, anywhere on their computer:
/// their own links are followed, and no folder on the way is opened (macOS can allow the picked file
/// alone). A pipe is refused, not waited on, as everywhere here.
pub fn read_picked(path: &Path, cap: u64) -> Result<Vec<u8>> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    capped(regular(options.open(path)?)?, cap)
}

fn capped(file: File, cap: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file.take(cap.saturating_add(1)).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// Removes the file at `path`; a link there goes itself, never what it leads to.
pub fn remove(path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.remove(name)
}

/// Removes the file or folder at `path` with everything in it, never through a link: one there, or
/// anywhere below it, goes itself.
pub fn remove_tree(path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.remove_tree(name)
}

/// Makes the folder `path`, which must not exist, in a folder that must be there.
pub fn create_dir(path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.create_dir(name)
}

/// Removes the folder `path`, which must be empty.
pub fn remove_dir(path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.remove_dir(name)
}

/// Writer's own trash in a vault: where [`trash`] of a headless host puts an entry, one folder for
/// each delete so its name stays. The managed ignore block keeps it out of the repository.
pub const OWN_TRASH: &str = ".writer/trash";

/// Moves the file or folder at `path` to the trash; a link there goes itself.
///
/// On the desktop that is the system's. Its interface takes a path, so it cannot happen in the
/// opened folder: the folder is reached with no link followed right before, and a link put on the way
/// between that and the trash's own use of the path is still followed. A headless host has no
/// system trash the agent cannot lead away; its callers pass the vault `root` they know to
/// [`trash_in`].
pub fn trash(path: &Path) -> std::result::Result<(), String> {
    if HostKind::running() == HostKind::Host {
        return Err("a host's trash needs the vault root (open_folder::trash_in)".into());
    }
    trash_by(path, |p| ::trash::delete(p).map_err(|e| e.to_string()))
}

/// Moves the file or folder at `path` to the trash, with the vault `root` the caller knows.
///
/// On the desktop that is the system's ([`trash`]). On a headless host the entry is renamed, in the
/// opened folders, into [`OWN_TRASH`] of `root`; `root` is never guessed from the path: a vault
/// with no `.writer` folder refuses and keeps the entry, and a `.writer` folder inside another
/// folder of the vault is not the vault's.
pub fn trash_in(root: &Path, path: &Path) -> std::result::Result<(), String> {
    if HostKind::running() == HostKind::Host {
        return host_trash_in(root, path).map_err(|e| e.to_string());
    }
    trash(path)
}

fn host_trash_in(vault: &Path, path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    // the vault's own folder: no link at `.writer` either, and never a folder below the root
    Folder::open(&vault.join(".writer"))?;
    let now = std::time::UNIX_EPOCH.elapsed().unwrap_or_default();
    let own = format!("{}-{}", now.as_millis(), uuid::Uuid::new_v4());
    let into = vault.join(OWN_TRASH).join(own);
    let moved = Folder::make(&into).and_then(|into| folder.rename(name, &into, name));
    if moved.is_err() {
        let _ = remove_dir(&into);
    }
    moved
}

pub(crate) fn trash_by(
    path: &Path,
    to_trash: impl FnOnce(&Path) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    Folder::of(path).map_err(|e| e.to_string())?;
    changing(path, || to_trash(path))
}

/// Makes `path`, where nothing may be, a link that says `target` (written as it is, never followed).
#[cfg(unix)]
pub fn symlink(target: &Path, path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.symlink(target, name)
}

/// Gives the file or folder at `from` the path `to`, whose folder must be there.
pub fn rename(from: &Path, to: &Path) -> Result<()> {
    let ((folder, name), (into, as_name)) = (Folder::of(from)?, Folder::of(to)?);
    folder.rename(name, &into, as_name)
}

/// Makes the folder that holds `path`, and those above it, where they are missing.
pub fn make_parent(path: &Path) -> Result<()> {
    Folder::make(split(path)?.0).map(|_| ())
}

fn regular(file: File) -> Result<File> {
    if file.metadata()?.is_file() {
        return Ok(file);
    }
    Err(Error::new(ErrorKind::InvalidInput, "not a regular file"))
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::pysandbox::{nofollow, read_names};
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Component;

    /// How a folder on the way is opened: to pass through it, which needs no right to list it.
    #[cfg(target_os = "linux")]
    const STEP: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
    /// `O_SEARCH` (`O_EXEC | O_DIRECTORY` in `<sys/fcntl.h>`), which the libc crate does not name.
    #[cfg(target_os = "macos")]
    const STEP: libc::c_int = 0x4000_0000 | libc::O_DIRECTORY;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    const STEP: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY;

    pub struct Dir(OwnedFd);

    fn c(name: &OsStr) -> Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
    }

    fn done(code: libc::c_int) -> Result<()> {
        if code == 0 {
            Ok(())
        } else {
            Err(Error::last_os_error())
        }
    }

    impl Dir {
        pub fn open(dir: &Path) -> Result<Dir> {
            Dir::walk(dir, false)
        }

        pub fn make(dir: &Path) -> Result<Dir> {
            Dir::walk(dir, true)
        }

        fn walk(dir: &Path, make: bool) -> Result<Dir> {
            let not_plain = || Error::new(ErrorKind::InvalidInput, "not an absolute, plain path");
            let mut parts = dir.components();
            if parts.next() != Some(Component::RootDir) {
                return Err(not_plain());
            }
            // the system's own links (see the module's text); a first folder that is not there is
            // left to the steps below
            let top = parts.next();
            let top = match top {
                None => Path::new("/").to_path_buf(),
                Some(Component::Normal(name)) => {
                    let top = Path::new("/").join(name);
                    top.canonicalize().unwrap_or(top)
                }
                Some(_) => return Err(not_plain()),
            };
            let mut at =
                nofollow::open_dir_path(Path::new("/")).map_err(Error::from_raw_os_error)?;
            for part in top.components().skip(1).chain(parts) {
                let Component::Normal(name) = part else {
                    return Err(not_plain());
                };
                let name = c(name)?;
                at = match step(at.as_raw_fd(), &name) {
                    Err(e) if make && e.kind() == ErrorKind::NotFound => {
                        // SAFETY: a name we own, relative to an open descriptor
                        let made = unsafe { libc::mkdirat(at.as_raw_fd(), name.as_ptr(), 0o777) };
                        // one made meanwhile is looked at, never assumed
                        match done(made) {
                            Err(e) if e.kind() != ErrorKind::AlreadyExists => return Err(e),
                            _ => step(at.as_raw_fd(), &name)?,
                        }
                    }
                    other => other?,
                };
            }
            Ok(Dir(at))
        }

        fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        pub fn stat(&self) -> Result<Metadata> {
            File::from(self.0.try_clone()?).metadata()
        }

        /// (`O_NONBLOCK`: a pipe is refused, not waited on.)
        pub fn open_file(&self, name: &OsStr) -> Result<File> {
            let flags = libc::O_RDONLY | libc::O_NONBLOCK;
            let fd = nofollow::open_at(self.fd(), &c(name)?, flags, 0)
                .map_err(Error::from_raw_os_error)?;
            regular(File::from(fd))
        }

        pub fn create_file(&self, name: &OsStr) -> Result<File> {
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
            nofollow::open_at(self.fd(), &c(name)?, flags, 0o666)
                .map(File::from)
                .map_err(Error::from_raw_os_error)
        }

        #[allow(clippy::useless_conversion)] // the mode is a `u16` on macOS, a `u32` on Linux
        pub fn permissions(&self, name: &OsStr) -> Option<Permissions> {
            let name = c(name).ok()?;
            // SAFETY: a plain struct the call fills
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: a name and a buffer we own, relative to an open descriptor
            let code = unsafe {
                libc::fstatat(self.fd(), name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW)
            };
            (code == 0 && nofollow::is_regular(&st))
                .then(|| Permissions::from_mode(u32::from(st.st_mode) & 0o7777))
        }

        pub fn rename(&self, name: &OsStr, other: &Dir, to: &OsStr) -> Result<()> {
            let (name, to) = (c(name)?, c(to)?);
            // SAFETY: names we own, relative to open descriptors
            done(unsafe { libc::renameat(self.fd(), name.as_ptr(), other.fd(), to.as_ptr()) })
        }

        pub fn link(&self, name: &OsStr, other: &Dir, to: &OsStr) -> Result<()> {
            let (name, to) = (c(name)?, c(to)?);
            // SAFETY: names we own, relative to open descriptors
            done(unsafe { libc::linkat(self.fd(), name.as_ptr(), other.fd(), to.as_ptr(), 0) })
        }

        pub fn symlink(&self, target: &Path, name: &OsStr) -> Result<()> {
            let (target, name) = (c(target.as_os_str())?, c(name)?);
            // SAFETY: names we own, relative to an open descriptor
            done(unsafe { libc::symlinkat(target.as_ptr(), self.fd(), name.as_ptr()) })
        }

        pub fn remove(&self, name: &OsStr) -> Result<()> {
            let name = c(name)?;
            // SAFETY: a name we own, relative to an open descriptor
            done(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), 0) })
        }

        pub fn create_dir(&self, name: &OsStr) -> Result<()> {
            let name = c(name)?;
            // SAFETY: a name we own, relative to an open descriptor
            done(unsafe { libc::mkdirat(self.fd(), name.as_ptr(), 0o777) })
        }

        pub fn remove_dir(&self, name: &OsStr) -> Result<()> {
            rmdir(self.fd(), &c(name)?)
        }

        pub fn names(&self) -> Result<Vec<OsString>> {
            let names = list(&listable(self.fd(), c".")?)?;
            Ok(names
                .iter()
                .map(|n| OsStr::from_bytes(n.to_bytes()).to_owned())
                .collect())
        }

        pub fn remove_tree(&self, name: &OsStr) -> Result<()> {
            remove_tree_at(self.fd(), &c(name)?, 0)
        }
    }

    /// Deeper than any path a system can name; it bounds the recursion on a tree made to be deep.
    const MAX_DEPTH: usize = 2048;

    fn rmdir(dir: RawFd, name: &CStr) -> Result<()> {
        // SAFETY: a name we own, relative to an open descriptor
        done(unsafe { libc::unlinkat(dir, name.as_ptr(), libc::AT_REMOVEDIR) })
    }

    /// The folder `name` of `dir`, open to be listed.
    fn listable(dir: RawFd, name: &CStr) -> Result<OwnedFd> {
        nofollow::open_at(dir, name, libc::O_RDONLY | libc::O_DIRECTORY, 0)
            .map_err(Error::from_raw_os_error)
    }

    fn list(dir: &OwnedFd) -> Result<Vec<CString>> {
        read_names(dir.as_raw_fd(), usize::MAX)
            .filter(|read| !read.failed)
            .map(|read| read.names)
            .ok_or_else(|| Error::other("the folder could not be listed"))
    }

    fn remove_tree_at(dir: RawFd, name: &CStr, depth: usize) -> Result<()> {
        // a folder is opened by a call that follows no link, so what is no folder is told by it
        let inside = match listable(dir, name) {
            Ok(inside) => inside,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => {
                // SAFETY: a name we own, relative to an open descriptor
                return done(unsafe { libc::unlinkat(dir, name.as_ptr(), 0) });
            }
            Err(e) => return Err(e),
        };
        if depth == MAX_DEPTH {
            return Err(Error::other("the folder is too deep"));
        }
        for entry in list(&inside)? {
            remove_tree_at(inside.as_raw_fd(), &entry, depth + 1)?;
        }
        rmdir(dir, name)
    }

    fn step(dir: RawFd, name: &CStr) -> Result<OwnedFd> {
        nofollow::open_at(dir, name, STEP, 0).map_err(Error::from_raw_os_error)
    }
}

/// Off Unix a folder is its path: there is no server there, so nothing Writer reads is closed to its agent.
#[cfg(not(unix))]
mod imp {
    use super::*;
    pub struct Dir(PathBuf);

    impl Dir {
        pub fn open(dir: &Path) -> Result<Dir> {
            Ok(Dir(dir.to_path_buf()))
        }

        pub fn make(dir: &Path) -> Result<Dir> {
            std::fs::create_dir_all(dir)?;
            Dir::open(dir)
        }

        pub fn stat(&self) -> Result<Metadata> {
            std::fs::metadata(&self.0)
        }

        pub fn open_file(&self, name: &OsStr) -> Result<File> {
            regular(File::open(self.0.join(name))?)
        }

        pub fn create_file(&self, name: &OsStr) -> Result<File> {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(self.0.join(name))
        }

        pub fn permissions(&self, name: &OsStr) -> Option<Permissions> {
            let meta = std::fs::symlink_metadata(self.0.join(name)).ok()?;
            meta.is_file().then(|| meta.permissions())
        }

        pub fn rename(&self, name: &OsStr, other: &Dir, to: &OsStr) -> Result<()> {
            std::fs::rename(self.0.join(name), other.0.join(to))
        }

        pub fn link(&self, name: &OsStr, other: &Dir, to: &OsStr) -> Result<()> {
            std::fs::hard_link(self.0.join(name), other.0.join(to))
        }

        pub fn remove(&self, name: &OsStr) -> Result<()> {
            std::fs::remove_file(self.0.join(name))
        }

        pub fn create_dir(&self, name: &OsStr) -> Result<()> {
            std::fs::create_dir(self.0.join(name))
        }

        pub fn remove_dir(&self, name: &OsStr) -> Result<()> {
            std::fs::remove_dir(self.0.join(name))
        }

        pub fn names(&self) -> Result<Vec<OsString>> {
            std::fs::read_dir(&self.0)?
                .map(|e| e.map(|e| e.file_name()))
                .collect()
        }

        pub fn remove_tree(&self, name: &OsStr) -> Result<()> {
            let path = self.0.join(name);
            if std::fs::symlink_metadata(&path)?.is_dir() {
                return std::fs::remove_dir_all(path);
            }
            std::fs::remove_file(path)
        }
    }
}

#[cfg(unix)]
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn a_folder_is_reached_without_following_a_link() {
        let dir = tempfile::tempdir().unwrap();
        // a temporary folder can sit below a link of the system (`/var` on macOS), which is fine
        std::fs::create_dir(dir.path().join("real")).unwrap();
        std::fs::write(dir.path().join("real/a.md"), "a").unwrap();
        symlink(dir.path().join("real"), dir.path().join("link")).unwrap();
        let note = dir.path().join("real/a.md");
        let (folder, name) = Folder::of(&note).unwrap();
        assert_eq!(folder.read(name).unwrap(), b"a");
        assert!(Folder::of(&dir.path().join("link/a.md")).is_err());
        assert!(Folder::make(&dir.path().join("link/new")).is_err());
        for odd in ["relative/x", "/", "/tmp/../etc/hosts"] {
            assert!(Folder::of(Path::new(odd)).is_err(), "{odd}");
        }
    }

    /// The folder stays the one that was opened, whatever its path leads to afterwards.
    #[test]
    fn a_folder_swapped_after_it_was_opened_changes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (sub, private) = (dir.path().join("sub"), dir.path().join("private"));
        std::fs::create_dir(&sub).unwrap();
        std::fs::create_dir(&private).unwrap();
        let folder = Folder::open(&sub).unwrap();
        std::fs::rename(&sub, dir.path().join("old")).unwrap();
        symlink(&private, &sub).unwrap();
        folder
            .create_file(OsStr::new("x"))
            .unwrap()
            .write_all(b"x")
            .unwrap();
        assert!(!private.join("x").exists());
        assert_eq!(std::fs::read(dir.path().join("old/x")).unwrap(), b"x");
    }

    /// The operations on one path, after a folder of that path became a link: nothing behind the
    /// link is read, removed, moved or replaced. A link at the name itself is a name like another.
    #[test]
    fn a_path_whose_folder_became_a_link_reaches_nothing_behind_it() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir_all(at("private")).unwrap();
        std::fs::write(at("private/a"), "secret").unwrap();
        std::fs::write(at("mine"), "mine").unwrap();
        symlink(at("private"), at("sub")).unwrap();
        assert!(read(&at("sub/a")).is_err());
        assert!(open(&at("sub/a")).is_err());
        assert!(remove(&at("sub/a")).is_err());
        assert!(rename(&at("sub/a"), &at("taken")).is_err());
        assert!(rename(&at("mine"), &at("sub/a")).is_err());
        assert!(trash_by(&at("sub/a"), |_| panic!("the trash was asked")).is_err());
        assert_eq!(std::fs::read(at("private/a")).unwrap(), b"secret");
        assert_eq!(read(&at("mine")).unwrap(), b"mine");
        rename(&at("mine"), &at("private/b")).unwrap();
        assert_eq!(std::fs::read(at("private/b")).unwrap(), b"mine");
        remove(&at("sub")).unwrap();
        assert!(at("private/a").exists() && !at("sub").exists());
    }

    #[test]
    fn the_trash_is_asked_for_the_entry_itself_a_link_included() {
        let dir = tempfile::tempdir().unwrap();
        let link = dir.path().join("link");
        symlink("/etc/hosts", &link).unwrap();
        let mut asked = None;
        trash_by(&link, |p| {
            asked = Some(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        assert_eq!(asked, Some(link));
    }

    /// Security review R8: a folder goes with everything in it, and a link in it (or the link the
    /// whole became) goes itself; what it leads to stays.
    #[test]
    fn a_tree_is_removed_and_nothing_behind_its_links() {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| dir.path().join(name);
        std::fs::create_dir_all(at("private/sub")).unwrap();
        std::fs::write(at("private/sub/a"), "secret").unwrap();
        std::fs::create_dir_all(at("tree/b/c")).unwrap();
        std::fs::write(at("tree/b/c/f"), "x").unwrap();
        symlink(at("private"), at("tree/b/out")).unwrap();
        symlink(at("private/sub/a"), at("tree/file")).unwrap();
        symlink("nowhere", at("tree/dangling")).unwrap();
        let mut names = Folder::open(&at("tree")).unwrap().names().unwrap();
        names.sort();
        assert_eq!(names, ["b", "dangling", "file"]);
        assert!(remove_dir(&at("tree")).is_err(), "only an empty one");
        remove_tree(&at("tree")).unwrap();
        assert!(!at("tree").exists());
        symlink(at("private"), at("swapped")).unwrap();
        assert!(remove_tree(&at("swapped/sub")).is_err());
        assert!(create_dir(&at("swapped/new")).is_err());
        remove_tree(&at("swapped")).unwrap();
        assert!(std::fs::symlink_metadata(at("swapped")).is_err());
        assert_eq!(std::fs::read(at("private/sub/a")).unwrap(), b"secret");
        assert!(!at("private/new").exists());
        create_dir(&at("new")).unwrap();
        assert!(create_dir(&at("new")).is_err(), "never one that is there");
        remove_dir(&at("new")).unwrap();
        assert!(remove_tree(&at("gone")).is_err());
    }

    /// Security review R8: a host's trash is a folder of the vault, reached by renames in opened
    /// folders. The names stay, a second delete of a name replaces nothing, and through a link
    /// nothing is moved, whichever side it is on.
    #[test]
    fn the_trash_of_a_host_is_the_vaults_own_and_is_reached_through_no_link() {
        let _host = crate::features::HostGuard::host();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let vault = root.join("v");
        let at = |name: &str| root.join(name);
        std::fs::create_dir_all(vault.join(".writer")).unwrap();
        // a folder of the same name below the vault is not taken for the vault's
        std::fs::create_dir_all(vault.join("P/.writer")).unwrap();
        std::fs::create_dir_all(at("private/sub")).unwrap();
        let kept = || -> Vec<String> {
            let Ok(runs) = std::fs::read_dir(vault.join(OWN_TRASH)) else {
                return Vec::new();
            };
            let mut out: Vec<String> = runs
                .flat_map(|run| std::fs::read_dir(run.unwrap().path()).unwrap())
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            out.sort();
            out
        };
        for text in ["one", "two"] {
            std::fs::write(vault.join("P/a.md"), text).unwrap();
            trash_in(&vault, &vault.join("P/a.md")).unwrap();
            assert!(!vault.join("P/a.md").exists());
        }
        std::fs::create_dir_all(vault.join("P/folder/deep")).unwrap();
        trash_in(&vault, &vault.join("P/folder")).unwrap();
        symlink(at("private"), vault.join("link")).unwrap();
        assert!(trash_in(&vault, &vault.join("link/sub")).is_err());
        trash_in(&vault, &vault.join("link")).unwrap();
        assert_eq!(kept(), ["a.md", "a.md", "folder", "link"]);
        assert!(trash_in(&vault, &vault.join("gone")).is_err());
        assert_eq!(kept().len(), 4);

        // the trash itself became a link: nothing lands behind it, and the entry stays
        std::fs::remove_dir_all(vault.join(".writer/trash")).unwrap();
        symlink(at("private"), vault.join(".writer/trash")).unwrap();
        assert!(trash_in(&vault, &vault.join("P")).is_err());
        assert!(vault.join("P").is_dir());
        assert_eq!(std::fs::read_dir(at("private")).unwrap().count(), 1);
        assert!(at("private/sub").is_dir());
    }

    /// The host trash takes the vault root from its caller and never guesses an ancestor `.writer`.
    #[test]
    fn a_host_trash_uses_the_vault_root_it_is_given() {
        let _host = crate::features::HostGuard::host();
        let dir = tempfile::tempdir().unwrap();
        let outer = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(outer.join(".writer")).unwrap();
        // a vault nested under a folder that also has `.writer`: the entry stays in the vault
        let vault = outer.join("Notes");
        std::fs::create_dir_all(vault.join(".writer")).unwrap();
        std::fs::write(vault.join("a.md"), "a").unwrap();
        trash_in(&vault, &vault.join("a.md")).unwrap();
        assert!(!vault.join("a.md").exists());
        let vault_runs: Vec<_> = std::fs::read_dir(vault.join(OWN_TRASH))
            .unwrap()
            .map(|r| r.unwrap().path())
            .collect();
        assert_eq!(vault_runs.len(), 1);
        assert!(vault_runs[0].join("a.md").is_file());
        assert!(std::fs::read_dir(outer.join(".writer"))
            .unwrap()
            .next()
            .is_none());

        // a vault with no `.writer` is refused even when a child folder has one
        let bare = outer.join("Bare");
        std::fs::create_dir_all(bare.join("sub/.writer")).unwrap();
        std::fs::write(bare.join("sub/a.md"), "a").unwrap();
        assert!(trash_in(&bare, &bare.join("sub/a.md")).is_err());
        assert!(bare.join("sub/a.md").is_file());
        assert!(std::fs::read_dir(bare.join("sub/.writer"))
            .unwrap()
            .next()
            .is_none());

        // a link at `.writer` is refused and the entry stays
        let linked = outer.join("Linked");
        std::fs::create_dir_all(linked.join("real-writer")).unwrap();
        std::fs::write(linked.join("a.md"), "a").unwrap();
        symlink(linked.join("real-writer"), linked.join(".writer")).unwrap();
        assert!(trash_in(&linked, &linked.join("a.md")).is_err());
        assert!(linked.join("a.md").is_file());
        assert!(std::fs::read_dir(linked.join("real-writer"))
            .unwrap()
            .next()
            .is_none());
    }

    /// Passing through a folder needs no right to list it (`/home` of a shared machine).
    #[test]
    fn a_folder_that_cannot_be_listed_is_passed_through() {
        let dir = tempfile::tempdir().unwrap();
        let shut = dir.path().join("shut");
        std::fs::create_dir_all(shut.join("open")).unwrap();
        std::fs::write(shut.join("open/a"), "a").unwrap();
        std::fs::set_permissions(&shut, Permissions::from_mode(0o311)).unwrap();
        let inside = shut.join("open/a");
        let read = Folder::of(&inside).and_then(|(f, n)| f.read(n));
        std::fs::set_permissions(&shut, Permissions::from_mode(0o755)).unwrap();
        assert_eq!(read.unwrap(), b"a");
    }
}
