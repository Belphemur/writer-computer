//! A pseudo-terminal for a CLI that expects one (`claude setup-token`); what such a CLI writes is
//! read by `plain_text`. The terminal is wide, so nothing it prints is wrapped: a token cut over two
//! lines would be read as a shorter one.

use std::fs::File;
use std::io;
use std::process::{Command, Stdio};

/// Columns of the terminal: more than any token or sign-in link needs.
const COLUMNS: u16 = 1000;
const ROWS: u16 = 50;

/// Gives `cmd` a new terminal as its stdin, stdout and stderr and returns our end of it: reading
/// is what the program shows, writing is typing. Reading ends when no program holds the terminal
/// any more, `cmd` included, so drop it once the child runs.
#[cfg(unix)]
pub(crate) fn attach(cmd: &mut Command) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let size = libc::winsize {
        ws_row: ROWS,
        ws_col: COLUMNS,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    let (mut ours, mut theirs) = (-1, -1);
    // SAFETY: both descriptors are out-parameters we own, the name and the settings may be null,
    // and `size` lives through the call (macOS takes it as `*mut` and only reads it).
    let opened = unsafe {
        libc::openpty(
            &mut ours,
            &mut theirs,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &size as *const libc::winsize as *mut libc::winsize,
        )
    };
    if opened != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openpty` succeeded, so both are open and nobody else owns them.
    let (ours, theirs) = unsafe { (File::from_raw_fd(ours), File::from_raw_fd(theirs)) };
    for file in [&ours, &theirs] {
        // SAFETY: an open descriptor; the flag keeps it out of every other child of the app.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
            return Err(io::Error::last_os_error());
        }
    }
    // What we type is not shown back, and a line ends in `\n` alone.
    // SAFETY: a zeroed `termios` is filled by `tcgetattr` before it is used.
    let set = unsafe {
        let mut mode: libc::termios = std::mem::zeroed();
        libc::tcgetattr(theirs.as_raw_fd(), &mut mode) == 0 && {
            mode.c_lflag &= !(libc::ECHO | libc::ECHOE | libc::ECHOK | libc::ECHONL);
            mode.c_oflag &= !libc::ONLCR;
            libc::tcsetattr(theirs.as_raw_fd(), libc::TCSANOW, &mode) == 0
        }
    };
    if !set {
        return Err(io::Error::last_os_error());
    }
    cmd.stdin(Stdio::from(theirs.try_clone()?))
        .stdout(Stdio::from(theirs.try_clone()?))
        .stderr(Stdio::from(theirs))
        .env("TERM", "xterm-256color");
    Ok(ours)
}

#[cfg(not(unix))]
pub(crate) fn attach(_cmd: &mut Command) -> io::Result<File> {
    Err(io::ErrorKind::Unsupported.into())
}
