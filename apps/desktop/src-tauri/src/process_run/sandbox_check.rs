//! macOS only: what the kernel says of one process's sandbox for one path, through `sandbox_check`
//! of `/usr/lib/libsandbox.1.dylib`. The function is a system interface with no public header, so
//! this one module declares it (variadic, as the C function is: the path travels as a variadic
//! argument, which on arm64 is not where a fixed parameter would go) and its test pins how it
//! answers on a real sandbox. Nothing else calls it; no crate is added.
//!
//! The use is `process_run/sweep.rs`: a run's processes are the ones whose sandbox may read one
//! file Writer made and may not read the one beside it ([`SandboxPair`]), which a child cannot
//! shed by a new session, a cleared environment or closed descriptors.
//!
//! Facts probed on macOS 27.2 (2026-12-18) that the answers rest on: a path that does not exist
//! answers "denied" for every process, and so does a process that is gone (or a zombie); the answer
//! follows the path, not the file; another app's sandbox denies both files of a pair; a process
//! with no sandbox allows both, unless one of the two is missing: then it answers like a member
//! (the reason for the controls in `sweep.rs` and for asking whether it is sandboxed at all:
//! `sandbox_check(pid, NULL, 0)` answers 0 for a process with no sandbox, 1 for a sandboxed one
//! and for one that is gone).

use super::SandboxPair;
use std::ffi::{c_char, c_int, CString};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[link(name = "sandbox")]
extern "C" {
    fn sandbox_check(pid: libc::pid_t, operation: *const c_char, kind: c_int, ...) -> c_int;
}

/// `SANDBOX_FILTER_PATH`: the one variadic argument is a path.
const FILTER_PATH: c_int = 1;
/// `SANDBOX_CHECK_NO_REPORT`: the question is not logged as a violation.
const NO_REPORT: c_int = 0x4000_0000;

/// What the kernel answered for one process and one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allowed,
    Denied,
    /// Anything else (`-1`, a path that cannot be handed over): the call says nothing.
    Error,
}

/// May `pid`'s sandbox read the data of `path`?
pub fn may_read(pid: u32, path: &Path) -> Verdict {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return Verdict::Error;
    };
    let operation = c"file-read-data";
    // SAFETY: two NUL-terminated strings that outlive the call; the variadic argument is the one
    // `char *` the path filter reads.
    let answer = unsafe {
        sandbox_check(
            pid as libc::pid_t,
            operation.as_ptr(),
            FILTER_PATH | NO_REPORT,
            path.as_ptr(),
        )
    };
    match answer {
        0 => Verdict::Allowed,
        1 => Verdict::Denied,
        _ => Verdict::Error,
    }
}

/// Is `pid` sandboxed at all (`sandbox_check` with no operation: 1 sandboxed, 0 not)? A process
/// that is gone answers 1 too, so this is asked between two questions, never alone. `None`: the
/// call says nothing.
fn is_sandboxed(pid: u32) -> Option<bool> {
    // SAFETY: no operation and no filter: the variadic part is empty.
    match unsafe { sandbox_check(pid as libc::pid_t, std::ptr::null(), 0) } {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    }
}

/// Does `pid` carry a run's sandbox: it is sandboxed, may read the pair's readable file AND may
/// not read the other? `None`: a call failed, so nothing is known.
pub fn is_member(pid: u32, pair: &SandboxPair) -> Option<bool> {
    member_by(|path| may_read(pid, path), || is_sandboxed(pid), pair)
}

/// The rule over any way of asking. A process that is gone (or on its way out, or being replaced
/// by `exec`) answers "denied" for every path, so a process that was alive for the first question
/// and gone for the second reads exactly like a member (proved: about 1 in 400 short-lived
/// processes with no sandbox at all did, which would end a stranger's process and call a run's
/// check working). The readable file is asked again after the denied one, and only a process that
/// still answers "allowed" is a member. And the process must be sandboxed at all, asked between the
/// two readable questions (an exiting process answers "sandboxed" too): a process with no sandbox
/// answers like a member for a denied path that is missing, which is not its sandbox speaking.
fn member_by(
    mut ask: impl FnMut(&Path) -> Verdict,
    mut sandboxed: impl FnMut() -> Option<bool>,
    pair: &SandboxPair,
) -> Option<bool> {
    match ask(&pair.readable) {
        Verdict::Error => return None,
        // (also what a process that is gone or another app's sandbox answers)
        Verdict::Denied => return Some(false),
        Verdict::Allowed => {}
    }
    match ask(&pair.denied) {
        Verdict::Error => None,
        Verdict::Allowed => Some(false),
        Verdict::Denied => match sandboxed() {
            None => None,
            Some(false) => Some(false),
            Some(true) => match ask(&pair.readable) {
                Verdict::Error => None,
                Verdict::Allowed => Some(true),
                Verdict::Denied => Some(false),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    /// The facts the module rests on, against the real kernel: a process under a profile that
    /// reads one file and not its neighbour is a member; this process (no sandbox) is not; a
    /// missing path and a process that is gone answer "denied", never an error.
    /// A process that went away between two questions answers "denied" to the second: it is no
    /// member; only one that still reads the readable file after the denied one is.
    #[test]
    fn a_process_that_vanishes_between_the_questions_is_no_member() {
        let dir = tempfile::tempdir().unwrap();
        let pair = SandboxPair::make(&dir.path().canonicalize().unwrap().join("pair")).unwrap();
        let script = |answers: [Verdict; 3], sandboxed: Option<bool>| {
            let mut left = answers.into_iter();
            member_by(|_| left.next().unwrap(), || sandboxed, &pair)
        };
        use Verdict::*;
        assert_eq!(script([Allowed, Denied, Denied], Some(true)), Some(false));
        assert_eq!(script([Allowed, Denied, Allowed], Some(true)), Some(true));
        assert_eq!(script([Allowed, Denied, Error], Some(true)), None);
        assert_eq!(script([Denied, Denied, Denied], Some(true)), Some(false));
        assert_eq!(script([Allowed, Allowed, Allowed], Some(true)), Some(false));
        assert_eq!(script([Error, Denied, Denied], Some(true)), None);
        // no sandbox at all: a missing denied file made it look like a member
        assert_eq!(script([Allowed, Denied, Allowed], Some(false)), Some(false));
        assert_eq!(script([Allowed, Denied, Allowed], None), None);
    }

    /// Against the real kernel: processes with no sandbox at all, asked about again and again as
    /// they exit, are never members (before the readable file was asked a second time, about 1 in
    /// 400 answered as one).
    #[test]
    fn a_process_with_no_sandbox_is_never_a_member_even_as_it_exits() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let pair = SandboxPair::make(&dir.join("pair")).unwrap();
        let mut members = 0;
        let mut total = 0;
        for _ in 0..400 {
            let mut c = Command::new("/bin/sleep").arg("0.002").spawn().unwrap();
            let pid = c.id();
            for _ in 0..200 {
                total += 1;
                if is_member(pid, &pair) == Some(true) {
                    members += 1;
                }
            }
            let _ = c.wait();
        }
        assert_eq!(
            members, 0,
            "{members} of {total} answers named a stranger a member"
        );
    }

    #[test]
    fn the_kernel_tells_a_sandbox_that_reads_one_file_and_not_its_neighbour() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let pair = SandboxPair::make(&dir.join("pair")).unwrap();
        let profile = crate::process_run::testkit::deny_profile(&pair);
        let mut child = Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile, "/bin/sleep", "30"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        // (sandbox-exec applies its profile, then replaces itself by `sleep`: wait for it)
        let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while is_member(child.id(), &pair) != Some(true) && std::time::Instant::now() < until {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(is_member(child.id(), &pair), Some(true));
        assert_eq!(may_read(child.id(), &pair.readable), Verdict::Allowed);
        assert_eq!(may_read(child.id(), &pair.denied), Verdict::Denied);
        // the answer follows the path, not the file
        assert_eq!(may_read(child.id(), &dir.join("missing")), Verdict::Denied);
        // no sandbox: both are readable, so it is not a member
        assert_eq!(is_member(std::process::id(), &pair), Some(false));
        assert_eq!(is_sandboxed(child.id()), Some(true));
        assert_eq!(is_sandboxed(std::process::id()), Some(false));
        child.kill().unwrap();
        child.wait().unwrap();
        // gone: denied, not an error, so never a member
        assert_eq!(is_member(child.id(), &pair), Some(false));
    }
}
