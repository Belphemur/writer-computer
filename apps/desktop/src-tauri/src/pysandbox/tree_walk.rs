//! The one bounded walk of a folder Writer does not trust (a chat's temp folder, ADR 2026-12-17):
//! no link followed, no path race. Every directory is opened by name relative to its parent's
//! descriptor with `O_NOFOLLOW`, so a folder swapped for a link while the walk runs is refused, not
//! entered, and what a visitor reads or removes is reached by the same descriptor and name it was
//! looked at by. The room look, the walk under a folder named to a link-following command and the
//! secret scan are visitors of this walk.

use std::ffi::{CStr, CString};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

/// How deep the walk goes; deeper is "cut".
const MAX_DEPTH: usize = 64;

/// One entry, as the walk meets it.
pub struct Entry<'a> {
    dirfd: libc::c_int,
    name: &'a CStr,
    pub path: PathBuf,
    pub stat: libc::stat,
}

impl Entry<'_> {
    fn kind(&self) -> libc::mode_t {
        self.stat.st_mode & libc::S_IFMT
    }
    pub fn is_dir(&self) -> bool {
        self.kind() == libc::S_IFDIR
    }
    pub fn is_file(&self) -> bool {
        self.kind() == libc::S_IFREG
    }
    pub fn is_link(&self) -> bool {
        self.kind() == libc::S_IFLNK
    }
    pub fn is_socket(&self) -> bool {
        self.kind() == libc::S_IFSOCK
    }
    /// A pipe, a device: what a read would wait on or a program would misread.
    pub fn is_special(&self) -> bool {
        !(self.is_dir() || self.is_file() || self.is_link() || self.is_socket())
    }
    /// More than one name (a regular file).
    pub fn has_other_names(&self) -> bool {
        self.is_file() && self.stat.st_nlink > 1
    }
    /// Bytes it takes on disk (a sparse file counts what it really uses).
    pub fn used(&self) -> u64 {
        (self.stat.st_blocks.max(0) as u64).saturating_mul(512)
    }
    /// Seconds and nanoseconds of the change time (a run cannot set it back).
    pub fn changed(&self) -> std::time::SystemTime {
        let (s, n) = (self.stat.st_ctime, self.stat.st_ctime_nsec);
        std::time::UNIX_EPOCH
            + std::time::Duration::new(s.max(0) as u64, n.clamp(0, 999_999_999) as u32)
    }

    /// Opens the regular file for reading by the descriptor and name it was looked at by: no link
    /// followed, no wait on a pipe, and it must still be a regular file once open.
    pub fn open_file(&self) -> Option<std::fs::File> {
        use std::os::fd::FromRawFd;
        // SAFETY: a name we own, relative to a descriptor that is open for the visit
        let fd = unsafe {
            libc::openat(
                self.dirfd,
                self.name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return None;
        }
        // SAFETY: a descriptor just opened and owned here
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a stat buffer we own
        let ok =
            unsafe { libc::fstat(fd, &mut st) } == 0 && st.st_mode & libc::S_IFMT == libc::S_IFREG;
        ok.then_some(file)
    }

    /// Removes the entry by the descriptor and name it was looked at by (never through a link).
    pub fn unlink(&self) -> bool {
        // SAFETY: a name we own, relative to a descriptor that is open for the visit
        unsafe { libc::unlinkat(self.dirfd, self.name.as_ptr(), 0) == 0 }
    }
}

/// How a walk ended.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct End {
    /// The entry bound (or the depth bound) was passed: part of the tree was not looked at.
    pub cut: bool,
    /// A folder could not be opened or listed: it was not looked at.
    pub unreadable: bool,
    /// The visitor stopped the walk.
    pub stopped: bool,
}

impl End {
    /// Did the walk look at everything?
    pub fn complete(self) -> bool {
        !(self.cut || self.unreadable)
    }
}

/// Visits every entry below `root` (not `root` itself), a folder's entries before it is entered
/// (the visitor may stop the walk). At most `max_entries` entries are looked at.
pub fn walk(
    root: &Path,
    max_entries: usize,
    visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
) -> End {
    use std::os::unix::ffi::OsStrExt;
    let mut end = End::default();
    let Ok(c) = CString::new(root.as_os_str().as_bytes()) else {
        end.unreadable = true;
        return end;
    };
    // SAFETY: a NUL-terminated path we own
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        end.unreadable = true;
        return end;
    }
    let mut left = max_entries;
    descend(fd, root, 0, &mut left, visit, &mut end);
    // SAFETY: closing the descriptor opened above (descend works on duplicates)
    unsafe { libc::close(fd) };
    end
}

fn descend(
    fd: libc::c_int,
    path: &Path,
    depth: usize,
    left: &mut usize,
    visit: &mut dyn FnMut(&Entry<'_>) -> ControlFlow<()>,
    end: &mut End,
) {
    use std::os::unix::ffi::OsStrExt;
    // SAFETY: `fdopendir` takes ownership of the duplicate and `closedir` closes it
    let dup = unsafe { libc::dup(fd) };
    if dup < 0 {
        end.unreadable = true;
        return;
    }
    let dir = unsafe { libc::fdopendir(dup) };
    if dir.is_null() {
        unsafe { libc::close(dup) };
        end.unreadable = true;
        return;
    }
    let mut names: Vec<CString> = Vec::new();
    loop {
        // SAFETY: `dir` is an open directory stream
        let ent = unsafe { libc::readdir(dir) };
        if ent.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated
        let name = unsafe { CStr::from_ptr((*ent).d_name.as_ptr()) };
        if name.to_bytes() != b"." && name.to_bytes() != b".." {
            names.push(name.to_owned());
        }
    }
    // SAFETY: closing the stream (and its duplicate descriptor) opened above
    unsafe { libc::closedir(dir) };
    for name in &names {
        if end.stopped {
            return;
        }
        if *left == 0 {
            end.cut = true;
            return;
        }
        *left -= 1;
        let mut stat: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: a name we own, a stat buffer we own
        if unsafe { libc::fstatat(fd, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
            end.unreadable = true;
            continue;
        }
        let child = path.join(std::ffi::OsStr::from_bytes(name.to_bytes()));
        let entry = Entry {
            dirfd: fd,
            name,
            path: child,
            stat,
        };
        if visit(&entry).is_break() {
            end.stopped = true;
            return;
        }
        if entry.is_dir() {
            if depth + 1 >= MAX_DEPTH {
                end.cut = true;
                continue;
            }
            // SAFETY: a name we own, relative to an open descriptor; a link is refused
            let sub = unsafe {
                libc::openat(
                    fd,
                    name.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
            if sub < 0 {
                end.unreadable = true;
                continue;
            }
            descend(sub, &entry.path, depth + 1, left, visit, end);
            // SAFETY: closing the descriptor opened above
            unsafe { libc::close(sub) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A folder swapped for a link between the look at it and the step into it is refused, not
    /// entered: nothing outside is looked at, read or removed, and the walk says it was not whole.
    #[test]
    fn a_folder_swapped_for_a_link_while_the_walk_runs_is_not_entered() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap().join("t");
        let outside = d.path().canonicalize().unwrap().join("outside");
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("private"), "x").unwrap();
        let mut seen = Vec::new();
        let end = walk(&root, 100, &mut |e| {
            seen.push(e.path.clone());
            if e.path.ends_with("sub") {
                // the swap, after the walk looked at `sub` and before it steps in
                fs::remove_dir(&e.path).unwrap();
                std::os::unix::fs::symlink(&outside, &e.path).unwrap();
            }
            ControlFlow::Continue(())
        });
        assert!(end.unreadable && !end.complete(), "{end:?}");
        assert_eq!(seen, [root.join("sub")], "nothing under the link was met");
        assert!(outside.join("private").exists());
    }

    #[test]
    fn the_walk_is_bounded_by_entries_and_depth_and_says_so() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        for i in 0..6 {
            fs::File::create(root.join(i.to_string())).unwrap();
        }
        assert!(walk(&root, 6, &mut |_| ControlFlow::Continue(())).complete());
        let cut = walk(&root, 5, &mut |_| ControlFlow::Continue(()));
        assert!(cut.cut && !cut.complete());
        let stopped = walk(&root, 100, &mut |_| ControlFlow::Break(()));
        assert!(stopped.stopped);
    }
}
