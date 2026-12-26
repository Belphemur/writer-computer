//! The one component-wise open that follows no link: each folder of a path is opened relative to
//! the descriptor of the one before it with `O_NOFOLLOW`, so a link a script planted anywhere on the
//! way is refused, never followed, and a folder swapped for a link between two steps is refused
//! too. A step-by-step walk instead of `openat2` or `O_NOFOLLOW_ANY` because it is the same on macOS
//! and on every Linux kernel. Its users are the layer's file open (`writeback::open_source`), the
//! chat's temp storage tools (`chat_tmp_files`) and the vault's file operations (`open_folder`); an errno is returned as is, each caller says it in
//! its own words.

use std::ffi::{CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::Path;

fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

pub fn cstring(name: &str) -> Result<CString, i32> {
    CString::new(name).map_err(|_| libc::EINVAL)
}

fn own(fd: libc::c_int) -> Result<OwnedFd, i32> {
    if fd < 0 {
        return Err(errno());
    }
    // SAFETY: a descriptor just opened and owned here
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `name` relative to the folder `dir`, with `O_NOFOLLOW | O_CLOEXEC` added to `flags`.
pub fn open_at(
    dir: RawFd,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> Result<OwnedFd, i32> {
    // SAFETY: a name we own, relative to a descriptor that is open
    own(unsafe {
        libc::openat(
            dir,
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            libc::c_uint::from(mode),
        )
    })
}

const DIR_FLAGS: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY;

/// The folder at `path` (a link at its last component is refused too), as a descriptor.
pub fn open_dir_path(path: &Path) -> Result<OwnedFd, i32> {
    use std::os::unix::ffi::OsStrExt;
    let c = CString::new(path.as_os_str().as_bytes()).map_err(|_| libc::EINVAL)?;
    // SAFETY: a NUL-terminated path we own
    own(unsafe { libc::open(c.as_ptr(), DIR_FLAGS | libc::O_NOFOLLOW | libc::O_CLOEXEC) })
}

/// The folder `parts` below `base` (a fresh descriptor for `base` itself when `parts` is empty),
/// each step opened without following a link. With `make`, a folder that is not there is made
/// (owner-only), as a write needs.
pub fn open_dir_at(base: RawFd, parts: &[&str], make: bool) -> Result<OwnedFd, i32> {
    let mut at = open_at(base, c".", DIR_FLAGS, 0)?;
    for part in parts {
        let name = cstring(part)?;
        at = match open_at(at.as_raw_fd(), &name, DIR_FLAGS, 0) {
            Ok(next) => next,
            Err(libc::ENOENT) if make => {
                // SAFETY: a name we own, relative to an open descriptor
                let made = unsafe { libc::mkdirat(at.as_raw_fd(), name.as_ptr(), 0o700) };
                // a folder made meanwhile by a run is looked at again, never assumed
                if made != 0 && errno() != libc::EEXIST {
                    return Err(errno());
                }
                open_at(at.as_raw_fd(), &name, DIR_FLAGS, 0)?
            }
            Err(e) => return Err(e),
        };
    }
    Ok(at)
}

/// The entry `name` of the folder `dir` opened for reading with no link followed and no wait on a
/// pipe (`O_NONBLOCK`, so one planted in the name is judged by its type, not waited on), with what
/// the open file is (`fstat`). The caller judges the type: this does not say a regular file.
pub fn open_file_at(dir: RawFd, name: &str) -> Result<(std::fs::File, libc::stat), i32> {
    let name = cstring(name)?;
    let fd = open_at(dir, &name, libc::O_RDONLY | libc::O_NONBLOCK, 0)?;
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a stat buffer we own, a descriptor that is open
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
        return Err(errno());
    }
    Ok((std::fs::File::from(fd), st))
}

/// Is `st` a regular file?
pub fn is_regular(st: &libc::stat) -> bool {
    st.st_mode & libc::S_IFMT == libc::S_IFREG
}
