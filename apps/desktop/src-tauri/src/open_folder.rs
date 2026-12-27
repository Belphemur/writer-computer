//! A folder of the vault held open, and the files read, made and renamed by name inside it.
//! Tauri-free.
//!
//! A path that was checked (`vault_ops::confine`) can be another file by the time it is opened: on a
//! host the agent runs as its own user, writes in the vault, and can swap a file or a folder above
//! it for a link into what only Writer may read. So the file operations of the vault name a file by
//! the folder that holds it, reached one step at a time from `/` with no link followed
//! ([`pysandbox::nofollow`](crate::pysandbox)), and everything after that happens in that very
//! folder, wherever its path leads by then. A path must therefore come with its links resolved, as
//! `confine` answers it. The first folder is the one exception (`/var` and `/tmp` are links on
//! macOS): only the system can put a link in `/`.

use std::ffi::OsStr;
use std::fs::{File, Permissions};
use std::io::{Error, ErrorKind, Read, Result};
use std::path::Path;

pub use imp::Folder;

impl Folder {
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

/// Removes the file at `path`; a link there goes itself, never what it leads to.
pub fn remove(path: &Path) -> Result<()> {
    let (folder, name) = Folder::of(path)?;
    folder.remove(name)
}

/// Moves the file or folder at `path` to the system's trash; a link there goes itself.
///
/// The trash of every system takes a path, so this one cannot happen in the opened folder: the
/// folder is reached with no link followed right before, and a link put on the way between that and
/// the trash's own use of the path is still followed.
pub fn trash(path: &Path) -> std::result::Result<(), String> {
    trash_by(path, |p| ::trash::delete(p).map_err(|e| e.to_string()))
}

fn trash_by(
    path: &Path,
    to_trash: impl FnOnce(&Path) -> std::result::Result<(), String>,
) -> std::result::Result<(), String> {
    Folder::of(path).map_err(|e| e.to_string())?;
    to_trash(path)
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
    use crate::pysandbox::nofollow;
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

    pub struct Folder(OwnedFd);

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

    impl Folder {
        /// The folder at `dir`, an absolute path whose links are resolved.
        pub fn open(dir: &Path) -> Result<Folder> {
            Folder::walk(dir, false)
        }

        /// [`Self::open`] that makes the folders that are missing.
        pub fn make(dir: &Path) -> Result<Folder> {
            Folder::walk(dir, true)
        }

        fn walk(dir: &Path, make: bool) -> Result<Folder> {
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
            Ok(Folder(at))
        }

        fn fd(&self) -> RawFd {
            self.0.as_raw_fd()
        }

        /// The regular file `name`, for reading (`O_NONBLOCK`: a pipe is refused, not waited on).
        pub fn open_file(&self, name: &OsStr) -> Result<File> {
            let flags = libc::O_RDONLY | libc::O_NONBLOCK;
            let fd = nofollow::open_at(self.fd(), &c(name)?, flags, 0)
                .map_err(Error::from_raw_os_error)?;
            regular(File::from(fd))
        }

        /// A file `name` that must not exist, for writing.
        pub fn create_file(&self, name: &OsStr) -> Result<File> {
            let flags = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
            nofollow::open_at(self.fd(), &c(name)?, flags, 0o666)
                .map(File::from)
                .map_err(Error::from_raw_os_error)
        }

        /// The permissions of the regular file `name`; `None` for anything else, a link included.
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

        /// Renames `name` of this folder over `to` in the folder `other`: a link at `to` is replaced.
        pub fn rename(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
            let (name, to) = (c(name)?, c(to)?);
            // SAFETY: names we own, relative to open descriptors
            done(unsafe { libc::renameat(self.fd(), name.as_ptr(), other.fd(), to.as_ptr()) })
        }

        /// Gives the file `name` of this folder a second name, `to` in the folder `other`; an error
        /// when anything is there.
        pub fn link(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
            let (name, to) = (c(name)?, c(to)?);
            // SAFETY: names we own, relative to open descriptors
            done(unsafe { libc::linkat(self.fd(), name.as_ptr(), other.fd(), to.as_ptr(), 0) })
        }

        /// Removes the file `name`.
        pub fn remove(&self, name: &OsStr) -> Result<()> {
            let name = c(name)?;
            // SAFETY: a name we own, relative to an open descriptor
            done(unsafe { libc::unlinkat(self.fd(), name.as_ptr(), 0) })
        }
    }

    fn step(dir: RawFd, name: &CStr) -> Result<OwnedFd> {
        nofollow::open_at(dir, name, STEP, 0).map_err(Error::from_raw_os_error)
    }
}

/// Off Unix a folder is its path: Writer runs no agent under another user there.
#[cfg(not(unix))]
mod imp {
    use super::*;
    use std::path::PathBuf;

    pub struct Folder(PathBuf);

    impl Folder {
        pub fn open(dir: &Path) -> Result<Folder> {
            Ok(Folder(dir.to_path_buf()))
        }

        pub fn make(dir: &Path) -> Result<Folder> {
            std::fs::create_dir_all(dir)?;
            Folder::open(dir)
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

        pub fn rename(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
            std::fs::rename(self.0.join(name), other.0.join(to))
        }

        pub fn link(&self, name: &OsStr, other: &Folder, to: &OsStr) -> Result<()> {
            std::fs::hard_link(self.0.join(name), other.0.join(to))
        }

        pub fn remove(&self, name: &OsStr) -> Result<()> {
            std::fs::remove_file(self.0.join(name))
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
