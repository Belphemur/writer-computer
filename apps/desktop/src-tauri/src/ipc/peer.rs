//! Who is on the other end of the socket (ADR 2026-12-02, decision D5). A chat id and its keys
//! are secrets the agent's own processes hold, but a same-user process that reads one (a file, an
//! environment) could act as the chat. So Writer also binds every chat-bound call to the process
//! that made it: the socket reads the peer's pid and walks its ancestry to the chat's own backend
//! process (the `claude` process, or OpenCode's server).
//!
//! * the **Agent** route (OpenCode's plugin tool) is served for a process that sits within the
//!   levels the backend allows below it (`agent_levels`) and whose executable is Writer's launcher.
//!   Claude's Agent route never comes over the socket: Writer serves its tools in-process (ADR
//!   2026-12-15), so its chats allow no level and only the Shell arm applies to them;
//! * the **Shell** route (a `writer` command in the agent's shell) is served for a descendant of
//!   the backend (the shell is a child of it) and, because a shell may run its one command by
//!   `exec`, for a direct launcher child too: then the key alone tells the two apart. It is open
//!   to ANY descendant, whatever its executable, on purpose: the agent may run `writer` through any
//!   shell, interpreter or script, and what makes a Shell call safe is not who calls but that it
//!   holds the chat's shell key (which only that process tree was given) and that every approval it
//!   reaches still shows its card (a standing "Always allow" never covers it, D4);
//! * anything else, and anything that cannot be read (no pid, a process that is gone, a table
//!   that errors, a chain deeper than [`DEPTH`]), is refused: it fails closed.
//!
//! For OpenCode this tree is only a coarse filter (one server runs every chat, and its shell can
//! run Writer's binary as a child of it too): the call bound to a running tool part, its tool and
//! its input decides (D6, `opencode/rust/plugin_calls.rs`).
//!
//! The keys stay a second factor, so a call needs the right process AND the right key. One
//! function ([`allowed`]) holds the rule, over the [`Processes`] port, so tests run it on a fake
//! process table; [`SystemProcesses`] is the real one (libc only: `proc_pidinfo` and
//! `proc_pidpath` on macOS, `/proc` on Linux).

use super::host::ToolRoute;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How many parents are walked from the peer before giving up. A shell under the agent is a
/// handful of levels; a cap keeps a cycle or a long chain from costing anything.
pub const DEPTH: usize = 32;

/// The process table, as far as the rule needs it.
pub trait Processes: Send + Sync {
    /// When `pid` started, in any unit that is the same for the same process and differs for a
    /// process that took the pid later (a reused pid): the process-start fingerprint.
    fn start_time(&self, pid: u32) -> Option<u64>;
    /// The parent of `pid`; `None` when it cannot be read (gone, not allowed).
    fn parent(&self, pid: u32) -> Option<u32>;
    /// The executable of `pid`; `None` when it cannot be read.
    fn exe(&self, pid: u32) -> Option<PathBuf>;

    // What a sweep of a run's processes needs (`process_run/sweep.rs`). The defaults say "cannot
    // look", so a platform that does not implement them never reports a clean sweep.

    /// Every process of the machine.
    fn list(&self) -> Look<Vec<u32>> {
        Look::Failed
    }
    /// What the kernel says of `pid` now.
    fn info(&self, _pid: u32) -> Look<Info> {
        Look::Failed
    }
    /// The children of `pid` the kernel lists now.
    fn children(&self, _pid: u32) -> Look<Vec<u32>> {
        Look::Failed
    }
    /// Each pipe end `pid` holds: its descriptor number there and the kernel's handle of the end.
    fn pipe_ends(&self, _pid: u32) -> Look<Vec<(i32, u64)>> {
        Look::Failed
    }
    /// Pins the pipe at this process's own descriptor `fd` and names its other end: the kernel's
    /// handle of the write end, valid only while the [`Pin`] lives (the kernel hands a closed
    /// pipe's number to the next pipe made by anyone), so a number never comes without its guard.
    /// `Gone`: the write end is already closed (handle 0), no process holds it and there is nothing
    /// to look for. `Failed`: it could not be pinned, so the pipe cannot be used as a signal.
    fn pin_pipe(&self, _fd: i32) -> Look<Pin> {
        Look::Failed
    }
    /// Does the environment (or arguments) of `pid` hold `needle` (`NAME=value`)? A process whose
    /// environment the system hides says no.
    fn has_env(&self, _pid: u32, _needle: &str) -> Look<bool> {
        Look::Failed
    }
    /// Sends SIGKILL to `pid`.
    fn kill(&self, _pid: u32) {}
    /// The user this process runs as.
    fn uid(&self) -> u32 {
        u32::MAX
    }
}

/// The kernel's handle of a pipe's write end together with a copy of our read end that keeps the
/// pipe open: the handle names this pipe only while the copy is kept ([`Processes::pin_pipe`]).
pub struct Pin {
    pub peer: u64,
    _guard: Box<dyn std::any::Any + Send>,
}

impl Pin {
    pub fn new(peer: u64, guard: Box<dyn std::any::Any + Send>) -> Pin {
        Pin {
            peer,
            _guard: guard,
        }
    }
}

/// What one lookup in the process table found: a lookup that failed is never read as "nothing
/// there".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Look<T> {
    Found(T),
    /// The process is not there (or is not this user's, so no one this app started).
    Gone,
    /// The system did not answer.
    Failed,
}

/// A process as the kernel shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    pub uid: u32,
    pub ppid: u32,
    /// Like [`Processes::start_time`].
    pub start: u64,
}

/// The routes a peer may use, from where it sits in the chat's process tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Allowed {
    pub agent: bool,
    pub shell: bool,
}

impl Allowed {
    pub fn permits(self, route: ToolRoute) -> bool {
        match route {
            ToolRoute::Agent => self.agent,
            ToolRoute::Shell => self.shell,
        }
    }
}

/// A peer as the socket saw it at accept: its pid and when that process started, so a pid that
/// is reused by another process between the accept and the walk is not mistaken for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerId {
    pub pid: u32,
    pub started: Option<u64>,
}

impl PeerId {
    /// The peer `pid`, with its start fingerprint read now (at accept).
    pub fn read(procs: &dyn Processes, pid: u32) -> PeerId {
        PeerId {
            pid,
            started: procs.start_time(pid),
        }
    }
}

/// The routes the process `peer` may use for a chat whose backend process is `backend`, with
/// `launcher` Writer's own `writer` command. `agent_levels` is how many levels below the backend
/// the Agent peer may sit: 0 for a backend whose Agent route is in-process (Claude, ADR 2026-12-15),
/// 1 a direct child, more for a backend whose plugin host adds levels. Nothing when anything cannot
/// be read, or when the process now at that pid is not the one the socket accepted.
pub fn allowed(
    procs: &dyn Processes,
    peer: PeerId,
    backend: u32,
    launcher: &Path,
    agent_levels: usize,
) -> Allowed {
    let none = Allowed::default();
    let Some(level) = level_below(procs, peer, backend) else {
        return none;
    };
    let is_launcher = procs
        .exe(peer.pid)
        .is_some_and(|exe| same_file(&exe, launcher));
    if level == 1 {
        // a child of the backend must be Writer's own binary to be either
        return Allowed {
            agent: is_launcher && agent_levels >= 1,
            shell: is_launcher,
        };
    }
    // deeper: the agent's shell and what it runs; Writer's own binary may also be the Agent peer
    // when the backend's plugin host sits between (`agent_levels`)
    Allowed {
        agent: is_launcher && level <= agent_levels,
        shell: true,
    }
}

/// How many levels below `ancestor` the process `peer` sits (1: its child), walking its parents:
/// the one ancestry walker (the chat routes above and the git credential vouch,
/// `git/vouch.rs`). `None` when anything cannot be read, when the process now at that pid is not
/// the one the socket accepted (the start fingerprint differs or is missing), when `ancestor`
/// is not above it within [`DEPTH`] levels: it fails closed.
pub fn level_below(procs: &dyn Processes, peer: PeerId, ancestor: u32) -> Option<usize> {
    // the fingerprint taken at accept must be there and still be the process's
    match (peer.started, procs.start_time(peer.pid)) {
        (Some(then), Some(now)) if then == now => {}
        _ => return None,
    }
    let mut level = 1;
    let mut at = peer.pid;
    loop {
        let up = procs.parent(at)?;
        if up == ancestor {
            return Some(level);
        }
        if up == at || up <= 1 || level >= DEPTH {
            return None;
        }
        at = up;
        level += 1;
    }
}

/// Is the executable of `pid` the file `exe` (links followed)? `false` when either cannot be read.
pub fn runs_file(procs: &dyn Processes, pid: u32, exe: &Path) -> bool {
    procs.exe(pid).is_some_and(|p| same_file(&p, exe))
}

/// Who is on the other end of a connected Unix socket, as the system says.
#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PeerCred {
    pub uid: u32,
    /// `LOCAL_PEERPID` on macOS, `SO_PEERCRED` on Linux; `None` when the system will not say.
    pub pid: Option<u32>,
}

/// The one reader of a socket's peer credentials, for the chat socket (`server.rs`) and the git
/// credential vouch (`git/vouch.rs`). `None` when the system will not give even the uid.
#[cfg(unix)]
pub fn peer_of(fd: std::os::fd::RawFd) -> Option<PeerCred> {
    #[cfg(target_os = "macos")]
    {
        let (mut uid, mut gid): (libc::uid_t, libc::gid_t) = (0, 0);
        // SAFETY: both are plain integers the call fills; `fd` is a socket the caller holds.
        if unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0 {
            return None;
        }
        let mut pid: libc::pid_t = 0;
        let mut len = std::mem::size_of::<libc::pid_t>() as libc::socklen_t;
        // SAFETY: `pid` and `len` are the size the option writes.
        let r = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_LOCAL,
                libc::LOCAL_PEERPID,
                (&mut pid as *mut libc::pid_t).cast(),
                &mut len,
            )
        };
        Some(PeerCred {
            uid,
            pid: (r == 0 && pid > 0).then_some(pid as u32),
        })
    }
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: as above, with the `ucred` the option fills.
        let r = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut cred as *mut libc::ucred).cast(),
                &mut len,
            )
        };
        (r == 0).then_some(PeerCred {
            uid: cred.uid,
            pid: (cred.pid > 0).then_some(cred.pid as u32),
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = fd;
        None
    }
}

/// Are these the same file once links are followed? A path that cannot be resolved is not.
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The peer of one connection, as the call sees it.
#[derive(Clone)]
pub struct Peer {
    /// The peer as read at accept, when the socket could read it.
    pub id: Option<PeerId>,
    pub procs: Arc<dyn Processes>,
    /// Writer's own `writer` command (`<app data>/bin/writer`).
    pub launcher: Option<PathBuf>,
}

impl Peer {
    /// The routes this peer may use for a chat whose backend process is `backend`
    /// (`agent_levels`: see [`allowed`]).
    pub fn allowed(&self, backend: Option<u32>, agent_levels: usize) -> Allowed {
        match (self.id, backend, self.launcher.as_deref()) {
            (Some(peer), Some(backend), Some(launcher)) => {
                allowed(self.procs.as_ref(), peer, backend, launcher, agent_levels)
            }
            _ => Allowed::default(),
        }
    }
}

/// The machine's own process table.
pub struct SystemProcesses;

impl Processes for SystemProcesses {
    #[cfg(target_os = "macos")]
    fn parent(&self, pid: u32) -> Option<u32> {
        // SAFETY: `info` is a plain-old-data struct the call fills; the size passed is its own.
        unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
            let got = libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            );
            (got == size).then_some(info.pbi_ppid)
        }
    }

    #[cfg(target_os = "macos")]
    fn start_time(&self, pid: u32) -> Option<u64> {
        // SAFETY: as in `parent`.
        unsafe {
            let mut info: libc::proc_bsdinfo = std::mem::zeroed();
            let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
            let got = libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            );
            (got == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
        }
    }

    #[cfg(target_os = "macos")]
    fn exe(&self, pid: u32) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt;
        let mut buf = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        // SAFETY: the buffer is as long as the size passed.
        let n = unsafe {
            libc::proc_pidpath(
                pid as libc::c_int,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
            )
        };
        if n <= 0 {
            return None;
        }
        buf.truncate(n as usize);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buf)))
    }

    #[cfg(target_os = "macos")]
    fn list(&self) -> Look<Vec<u32>> {
        // (the call returns a count of pids) a size query, then the read into a buffer with room
        // for more than that
        // SAFETY: a null buffer asks for the size only
        let want = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        if want <= 0 {
            return Look::Failed;
        }
        let mut pids = vec![0i32; want as usize + 512];
        // SAFETY: the buffer is `pids.len() * 4` bytes long
        let n = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
            )
        };
        if n <= 0 {
            return Look::Failed;
        }
        // (the call returns a count of pids; a full buffer may have cut the list)
        let n = n as usize;
        if n >= pids.len() {
            return Look::Failed;
        }
        pids.truncate(n);
        Look::Found(
            pids.into_iter()
                .filter(|p| *p > 1)
                .map(|p| p as u32)
                .collect(),
        )
    }

    #[cfg(target_os = "macos")]
    fn info(&self, pid: u32) -> Look<Info> {
        // SAFETY: zeroed is a valid proc_bsdinfo, and the size passed is its own
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let got = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        if got == size {
            return Look::Found(Info {
                uid: info.pbi_uid,
                ppid: info.pbi_ppid,
                start: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
            });
        }
        look_failed(got)
    }

    #[cfg(target_os = "macos")]
    fn children(&self, pid: u32) -> Look<Vec<u32>> {
        let mut pids = vec![0i32; 1024];
        // SAFETY: the buffer is `pids.len() * 4` bytes long
        let n = unsafe {
            libc::proc_listchildpids(
                pid as libc::c_int,
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
            )
        };
        if n < 0 {
            return look_failed(0);
        }
        // (a count of pids; a full buffer may have cut the list)
        if n as usize >= pids.len() {
            return Look::Failed;
        }
        pids.truncate(n as usize);
        Look::Found(
            pids.into_iter()
                .filter(|p| *p > 1)
                .map(|p| p as u32)
                .collect(),
        )
    }

    #[cfg(target_os = "macos")]
    fn pipe_ends(&self, pid: u32) -> Look<Vec<(i32, u64)>> {
        let size = std::mem::size_of::<libc::proc_fdinfo>();
        // how much there is, then the read into a buffer with room for more than that: any process
        // of the user is looked at, and a server or a browser holds thousands
        // SAFETY: a null buffer asks for the size only
        let want = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDLISTFDS,
                0,
                std::ptr::null_mut(),
                0,
            )
        };
        if want <= 0 {
            return self.unreadable(pid);
        }
        let mut fds = vec![0u8; (want as usize + size * 256).max(size * 1024)];
        // libproc answers 0 for an error and for an empty list: only an error sets errno
        // SAFETY: errno is this thread's own
        unsafe { *libc::__error() = 0 };
        // SAFETY: the buffer is `fds.len()` bytes long
        let got = unsafe {
            libc::proc_pidinfo(
                pid as libc::c_int,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                fds.len() as libc::c_int,
            )
        };
        if got == 0 && std::io::Error::last_os_error().raw_os_error() == Some(0) {
            // a live process may have closed every file it had
            return match self.info(pid) {
                Look::Found(_) => Look::Found(Vec::new()),
                Look::Gone => Look::Gone,
                Look::Failed => Look::Failed,
            };
        }
        if got <= 0 {
            return self.unreadable(pid);
        }
        // (a full buffer may have cut the list)
        if got as usize >= fds.len() {
            return Look::Failed;
        }
        let mut ends = Vec::new();
        for i in 0..(got as usize) / size {
            // SAFETY: `i < got / size` entries were written; proc_fdinfo is plain data
            let info: libc::proc_fdinfo =
                unsafe { std::ptr::read_unaligned(fds.as_ptr().add(i * size).cast()) };
            if info.proc_fdtype == libc::PROX_FDTYPE_PIPE as u32 {
                if let Some((handle, _)) = pipe_handles(pid as i32, info.proc_fd) {
                    ends.push((info.proc_fd, handle));
                }
            }
        }
        Look::Found(ends)
    }

    #[cfg(target_os = "macos")]
    fn pin_pipe(&self, fd: i32) -> Look<Pin> {
        use std::os::fd::FromRawFd;
        // SAFETY: duplicating a descriptor has no preconditions
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if copy < 0 {
            return Look::Failed;
        }
        // SAFETY: `copy` is a new descriptor nothing else owns
        let held = unsafe { std::os::fd::OwnedFd::from_raw_fd(copy) };
        // (read through the copy: the handle is taken while the pipe is held)
        match pipe_handles(std::process::id() as i32, copy) {
            Some((_, 0)) => Look::Gone,
            Some((_, peer)) => Look::Found(Pin::new(peer, Box::new(held))),
            None => Look::Failed,
        }
    }

    #[cfg(target_os = "macos")]
    fn has_env(&self, pid: u32, needle: &str) -> Look<bool> {
        let mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as libc::c_int];
        let mut len: libc::size_t = 0;
        // SAFETY: a size query, then a read into a buffer of that size
        let buf = unsafe {
            if libc::sysctl(
                mib.as_ptr() as *mut _,
                3,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return self.unreadable(pid);
            }
            if len == 0 {
                return Look::Found(false);
            }
            let mut buf = vec![0u8; len];
            if libc::sysctl(
                mib.as_ptr() as *mut _,
                3,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
            {
                return self.unreadable(pid);
            }
            buf.truncate(len);
            buf
        };
        Look::Found(env_of(&buf).contains(&needle.as_bytes()))
    }

    #[cfg(target_os = "macos")]
    fn kill(&self, pid: u32) {
        // SAFETY: a signal to a process the caller just looked at
        unsafe { libc::kill(pid as libc::c_int, libc::SIGKILL) };
    }

    #[cfg(target_os = "macos")]
    fn uid(&self) -> u32 {
        // SAFETY: getuid has no preconditions
        unsafe { libc::getuid() }
    }

    #[cfg(target_os = "linux")]
    fn parent(&self, pid: u32) -> Option<u32> {
        parent_from_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    #[cfg(target_os = "linux")]
    fn start_time(&self, pid: u32) -> Option<u64> {
        start_from_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
    }

    #[cfg(target_os = "linux")]
    fn exe(&self, pid: u32) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn start_time(&self, _pid: u32) -> Option<u64> {
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn parent(&self, _pid: u32) -> Option<u32> {
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    fn exe(&self, _pid: u32) -> Option<PathBuf> {
        None
    }
}

/// The parent pid out of a `/proc/<pid>/stat` line: the command name is in parentheses and may
/// hold spaces and parentheses, so the fields start after the LAST `)`: state, then ppid.
#[cfg(any(target_os = "linux", test))]
fn parent_from_stat(stat: &str) -> Option<u32> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(1)?.parse().ok()
}

/// The start time (field 22 of `/proc/<pid>/stat`, in clock ticks since boot): the fields after the
/// last `)` start at field 3, so it is the 20th of them.
#[cfg(any(target_os = "linux", test))]
fn start_from_stat(stat: &str) -> Option<u64> {
    let after = &stat[stat.rfind(')')? + 1..];
    after.split_whitespace().nth(19)?.parse().ok()
}

/// The strings of the environment in a `KERN_PROCARGS2` buffer: `argc` (an int), the executable's
/// path, NUL padding, the `argc` arguments, then the environment. Arguments are never read as it.
#[cfg(any(target_os = "macos", test))]
fn env_of(buf: &[u8]) -> Vec<&[u8]> {
    let Some(head) = buf.get(..4) else {
        return Vec::new();
    };
    let argc = i32::from_ne_bytes(head.try_into().unwrap_or_default()).max(0);
    let mut at = 4;
    let next = |from: &mut usize| -> Option<&[u8]> {
        let rest = buf.get(*from..)?;
        let end = rest.iter().position(|b| *b == 0)?;
        *from += end + 1;
        Some(&rest[..end])
    };
    // the executable's path, then the padding after it
    if next(&mut at).is_none() {
        return Vec::new();
    }
    while buf.get(at) == Some(&0) {
        at += 1;
    }
    for _ in 0..argc {
        if next(&mut at).is_none() {
            return Vec::new();
        }
    }
    let mut env = Vec::new();
    while let Some(one) = next(&mut at) {
        if !one.is_empty() {
            env.push(one);
        }
    }
    env
}

#[cfg(target_os = "macos")]
impl SystemProcesses {
    /// A table call on `pid` did not answer: gone when the process is not there any more, and a
    /// failure otherwise (a process that is there and cannot be read is not "nothing found").
    fn unreadable<T>(&self, pid: u32) -> Look<T> {
        match self.info(pid) {
            Look::Gone => Look::Gone,
            _ => Look::Failed,
        }
    }
}

/// A failed `proc_*` call (`got`, with errno): the process is not there or not this user's (so no
/// one this app started), or the system did not answer.
#[cfg(target_os = "macos")]
fn look_failed<T>(got: libc::c_int) -> Look<T> {
    if got != 0 {
        // a short answer is not an answer
        return Look::Failed;
    }
    errno_look()
}

#[cfg(target_os = "macos")]
fn errno_look<T>() -> Look<T> {
    match std::io::Error::last_os_error().raw_os_error() {
        Some(libc::ESRCH | libc::EPERM | libc::EINVAL | libc::ENOENT | libc::EACCES) => Look::Gone,
        _ => Look::Failed,
    }
}

/// The kernel's handle of the pipe end `fd` of `pid` and of its other end (`PROC_PIDFDPIPEINFO`:
/// a `proc_fileinfo` of 24 bytes, a `vinfo_stat` of 136, then the two 64-bit handles).
#[cfg(target_os = "macos")]
fn pipe_handles(pid: i32, fd: i32) -> Option<(u64, u64)> {
    const PROC_PIDFDPIPEINFO: libc::c_int = 6;
    let mut buf = [0u8; 256];
    // SAFETY: the buffer is 256 bytes long
    let got = unsafe {
        libc::proc_pidfdinfo(
            pid,
            fd,
            PROC_PIDFDPIPEINFO,
            buf.as_mut_ptr().cast(),
            buf.len() as libc::c_int,
        )
    };
    if got < 176 {
        return None;
    }
    let word = |at: usize| u64::from_ne_bytes(buf[at..at + 8].try_into().unwrap_or_default());
    Some((word(160), word(168)))
}

#[cfg(test)]
pub(crate) mod testkit {
    //! A fake process table for tests of the rule and of everything that asks it.
    use super::*;
    use std::collections::HashMap;

    /// The backend process of the chat the tests use.
    pub const BACKEND_PID: u32 = 1000;
    /// A process that is a child of [`BACKEND_PID`] running the launcher: the agent's MCP server.
    pub const AGENT_PEER: u32 = 1100;
    /// A shell under the backend, and a `writer` command it runs.
    pub const SHELL: u32 = 1200;
    pub const SHELL_PEER: u32 = 1210;
    /// Another chat's backend, its MCP server and a shell command under it.
    pub const OTHER_BACKEND: u32 = 2000;
    pub const OTHER_AGENT_PEER: u32 = 2100;
    pub const OTHER_SHELL_PEER: u32 = 2210;
    /// A same-user process in no chat's tree.
    pub const OUTSIDER: u32 = 3000;

    #[derive(Default)]
    pub struct Table {
        pub parents: HashMap<u32, u32>,
        pub exes: HashMap<u32, PathBuf>,
        pub starts: HashMap<u32, u64>,
    }

    impl Table {
        /// Two chats' trees and an outsider; the launcher is a file made by [`Table::with_launcher`].
        pub fn standard(launcher: &Path) -> Table {
            let mut t = Table::default();
            for (pid, parent) in [
                (BACKEND_PID, 1),
                (AGENT_PEER, BACKEND_PID),
                (SHELL, BACKEND_PID),
                (SHELL_PEER, SHELL),
                (OTHER_BACKEND, 1),
                (OTHER_AGENT_PEER, OTHER_BACKEND),
                (OTHER_SHELL_PEER, 2200),
                (2200, OTHER_BACKEND),
                (OUTSIDER, 1),
            ] {
                t.parents.insert(pid, parent);
                t.starts.insert(pid, u64::from(pid) * 10);
            }
            for pid in [AGENT_PEER, SHELL_PEER, OTHER_AGENT_PEER, OTHER_SHELL_PEER] {
                t.exes.insert(pid, launcher.to_path_buf());
            }
            t.exes.insert(SHELL, PathBuf::from("/bin/sh"));
            t
        }
    }

    impl Processes for Table {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.starts.get(&pid).copied()
        }
        fn parent(&self, pid: u32) -> Option<u32> {
            self.parents.get(&pid).copied()
        }
        fn exe(&self, pid: u32) -> Option<PathBuf> {
            self.exes.get(&pid).cloned()
        }
    }

    /// A launcher file that exists (the rule resolves links), in a folder that lives as long as
    /// the returned guard.
    pub fn launcher_file() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("writer");
        std::fs::write(&path, b"").unwrap();
        (dir, path)
    }

    /// The agent's own MCP server as a peer (for tests of a command that is not about the peer).
    pub fn agent_peer() -> Peer {
        let dir = launcher_file();
        let peer = peer(Some(AGENT_PEER), &dir);
        std::mem::forget(dir); // the launcher file outlives the test's call
        peer
    }

    /// The peer `pid` over the standard table.
    pub fn peer(pid: Option<u32>, dir: &(tempfile::TempDir, PathBuf)) -> Peer {
        let table = Table::standard(&dir.1);
        Peer {
            // read at "accept", as the socket does
            id: pid.map(|p| PeerId::read(&table, p)),
            procs: Arc::new(table),
            launcher: Some(dir.1.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testkit::*;
    use super::*;

    fn rule(peer: u32) -> Allowed {
        let dir = launcher_file();
        let t = Table::standard(&dir.1);
        allowed(&t, PeerId::read(&t, peer), BACKEND_PID, &dir.1, 1)
    }

    #[test]
    fn the_agents_server_is_the_agent_peer_and_a_shell_command_is_a_shell_peer() {
        assert_eq!(
            rule(AGENT_PEER),
            Allowed {
                agent: true,
                shell: true
            },
            "a direct launcher child: the key tells an exec'd shell command from the server"
        );
        assert_eq!(
            rule(SHELL_PEER),
            Allowed {
                agent: false,
                shell: true
            }
        );
    }

    /// ADR 2026-12-15: a backend whose Agent route is in-process (Claude, `agent_levels` 0) has no
    /// Agent peer at any level: its direct launcher child and its shell's commands are the shell.
    #[test]
    fn with_no_agent_level_a_launcher_child_is_only_a_shell_peer() {
        let dir = launcher_file();
        let t = Table::standard(&dir.1);
        for pid in [AGENT_PEER, SHELL_PEER] {
            assert_eq!(
                allowed(&t, PeerId::read(&t, pid), BACKEND_PID, &dir.1, 0),
                Allowed {
                    agent: false,
                    shell: true
                },
                "{pid}"
            );
        }
    }

    #[test]
    fn a_process_outside_the_chats_tree_or_of_another_chat_is_nothing() {
        for pid in [
            OUTSIDER,
            OTHER_AGENT_PEER,
            OTHER_SHELL_PEER,
            BACKEND_PID,
            9999,
        ] {
            assert_eq!(rule(pid), Allowed::default(), "{pid}");
        }
    }

    #[test]
    fn a_direct_child_that_is_not_the_launcher_is_nothing() {
        let dir = launcher_file();
        let mut t = Table::standard(&dir.1);
        t.exes.insert(AGENT_PEER, PathBuf::from("/usr/bin/python3"));
        assert_eq!(
            allowed(&t, PeerId::read(&t, AGENT_PEER), BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
        // and one whose executable cannot be read
        t.exes.remove(&AGENT_PEER);
        assert_eq!(
            allowed(&t, PeerId::read(&t, AGENT_PEER), BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
    }

    #[test]
    fn an_ancestry_that_cannot_be_read_or_loops_or_is_too_deep_fails_closed() {
        let dir = launcher_file();
        let mut t = Table::standard(&dir.1);
        t.parents.remove(&SHELL); // the chain breaks
        assert_eq!(
            allowed(&t, PeerId::read(&t, SHELL_PEER), BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
        let mut t = Table::standard(&dir.1);
        t.parents.insert(SHELL, SHELL_PEER); // a loop that never reaches the backend
        assert_eq!(
            allowed(&t, PeerId::read(&t, SHELL_PEER), BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
        // a chain longer than the cap, which does reach the backend at its far end
        let mut t = Table::default();
        let mut parent = BACKEND_PID;
        for pid in 5000..5000 + DEPTH as u32 + 5 {
            t.parents.insert(pid, parent);
            parent = pid;
        }
        t.parents.insert(BACKEND_PID, 1);
        assert_eq!(
            allowed(&t, PeerId::read(&t, parent), BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
    }

    /// A pid that another process took between the accept and the walk is not the peer.
    #[test]
    fn a_peer_whose_start_time_changed_or_is_unreadable_is_refused() {
        let dir = launcher_file();
        let mut t = Table::standard(&dir.1);
        let seen = PeerId::read(&t, AGENT_PEER);
        assert!(allowed(&t, seen, BACKEND_PID, &dir.1, 1).agent);
        // the pid is now another process: same pid, different start
        t.starts.insert(AGENT_PEER, 123_456);
        assert_eq!(
            allowed(&t, seen, BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
        // the start time could not be read at accept, or cannot be now
        let unread = PeerId {
            pid: AGENT_PEER,
            started: None,
        };
        assert_eq!(
            allowed(&t, unread, BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
        t.starts.remove(&AGENT_PEER);
        assert_eq!(
            allowed(&t, seen, BACKEND_PID, &dir.1, 1),
            Allowed::default()
        );
    }

    /// Only the environment part of a process's arguments is the environment: the same text in an
    /// argument is not the run's mark.
    #[test]
    fn the_environment_is_read_after_the_arguments_and_never_from_them() {
        let mut buf = 2i32.to_ne_bytes().to_vec();
        buf.extend(b"/bin/sh\0\0\0");
        buf.extend(b"sh\0RUN_SWEEP_ID=in-an-argument\0");
        buf.extend(b"A=1\0RUN_SWEEP_ID=real\0\0");
        let env = env_of(&buf);
        assert_eq!(env, vec![&b"A=1"[..], &b"RUN_SWEEP_ID=real"[..]]);
        assert!(env_of(&[1, 0]).is_empty());
    }

    #[test]
    fn the_start_time_is_field_22_of_a_proc_stat_line() {
        let line = "42 (a b) c) S 7 42 42 0 -1 4194560 100 0 0 0 1 2 0 0 20 0 1 0 987654 1000 10";
        assert_eq!(start_from_stat(line), Some(987_654));
        assert_eq!(start_from_stat("42 (x) S 1"), None);
    }

    #[test]
    fn a_peer_with_no_pid_no_backend_or_no_launcher_is_nothing() {
        let dir = launcher_file();
        let p = peer(None, &dir);
        assert_eq!(p.allowed(Some(BACKEND_PID), 1), Allowed::default());
        let p = peer(Some(AGENT_PEER), &dir);
        assert_eq!(p.allowed(None, 1), Allowed::default());
        let mut p = peer(Some(AGENT_PEER), &dir);
        p.launcher = None;
        assert_eq!(p.allowed(Some(BACKEND_PID), 1), Allowed::default());
    }

    /// The tree recorded with the real Claude Code (`fixtures/claude-tree.json`): its MCP server
    /// and a plain Bash command and an `exec`'d one, as the rule reads them. The peers' executable
    /// stands for Writer's launcher.
    fn recorded_claude() -> (Table, u32, serde_json::Value, (tempfile::TempDir, PathBuf)) {
        let fx: serde_json::Value =
            serde_json::from_str(include_str!("fixtures/claude-tree.json")).unwrap();
        let dir = launcher_file();
        let mut t = Table::default();
        for (pid, p) in fx["processes"].as_object().unwrap() {
            let pid: u32 = pid.parse().unwrap();
            t.parents.insert(pid, p["ppid"].as_u64().unwrap() as u32);
            t.exes
                .insert(pid, PathBuf::from(p["exe"].as_str().unwrap()));
            t.starts.insert(pid, u64::from(pid) * 10);
        }
        for peer in fx["peers"].as_object().unwrap().values() {
            t.exes.insert(peer.as_u64().unwrap() as u32, dir.1.clone());
        }
        let claude = fx["claude"].as_u64().unwrap() as u32;
        (t, claude, fx, dir)
    }

    #[test]
    fn the_tree_of_the_real_claude_gives_its_server_the_agent_route_and_its_shell_commands_the_shell(
    ) {
        let (t, claude, fx, dir) = recorded_claude();
        let peer = |name: &str| fx["peers"][name].as_u64().unwrap() as u32;
        let rule = |pid: u32| allowed(&t, PeerId::read(&t, pid), claude, &dir.1, 1);
        // the MCP server is a direct child of claude: the Agent route
        assert!(rule(peer("mcp-server")).agent);
        // a Bash command runs under the user's shell, which is a direct child of claude (no
        // wrapper level): a Shell peer, never the Agent
        assert_eq!(
            rule(peer("bash-plain")),
            Allowed {
                agent: false,
                shell: true
            }
        );
        // an `exec`'d command is a direct child itself: the key tells it from the server
        assert!(rule(peer("bash-exec")).shell);
        // and no process of this tree reaches another chat: its backend is not an ancestor
        let other_backend = 9_999;
        for name in ["mcp-server", "bash-plain", "bash-exec"] {
            let id = PeerId::read(&t, peer(name));
            assert_eq!(
                allowed(&t, id, other_backend, &dir.1, 3),
                Allowed::default(),
                "{name}"
            );
        }
    }

    /// A backend whose plugin host adds levels: Writer's own binary below them is an Agent peer
    /// only when the backend allows that many levels, and nothing of another chat's tree ever is.
    #[test]
    fn a_nested_launcher_process_is_an_agent_peer_only_within_the_levels_a_backend_allows() {
        let dir = launcher_file();
        let mut t = Table::standard(&dir.1);
        // backend 1000 -> host 1300 -> the plugin's `writer tool` 1310
        t.parents.insert(1300, BACKEND_PID);
        t.parents.insert(1310, 1300);
        for pid in [1300u32, 1310] {
            t.starts.insert(pid, u64::from(pid) * 10);
        }
        t.exes.insert(1300, PathBuf::from("/bin/host"));
        t.exes.insert(1310, dir.1.clone());
        let id = PeerId::read(&t, 1310);
        assert!(!allowed(&t, id, BACKEND_PID, &dir.1, 1).agent);
        assert!(allowed(&t, id, BACKEND_PID, &dir.1, 2).agent);
        // not of another chat's tree, however many levels
        assert_eq!(
            allowed(&t, id, OTHER_BACKEND, &dir.1, 8),
            Allowed::default()
        );
        // and a nested process that is not Writer's binary is only ever a Shell peer
        t.exes.insert(1310, PathBuf::from("/usr/bin/python3"));
        assert_eq!(
            allowed(&t, id, BACKEND_PID, &dir.1, 8),
            Allowed {
                agent: false,
                shell: true
            }
        );
    }

    #[test]
    fn the_parent_is_read_after_the_last_parenthesis_of_a_proc_stat_line() {
        assert_eq!(parent_from_stat("42 (bash) S 7 42 42 0"), Some(7));
        assert_eq!(parent_from_stat("42 (a) b (c)) S 9 1"), Some(9));
        assert_eq!(parent_from_stat("garbage"), None);
        assert_eq!(parent_from_stat("42 (x) S"), None);
    }

    /// The real table, on this machine: this process's parent is read and is not itself, its
    /// executable is a file, and a pid that does not exist reads as nothing.
    #[test]
    fn the_system_table_reads_this_process_and_refuses_one_that_is_not_there() {
        let me = std::process::id();
        let parent = SystemProcesses.parent(me).expect("our parent");
        assert!(parent > 0 && parent != me);
        let exe = SystemProcesses.exe(me).expect("our executable");
        assert!(exe.exists(), "{exe:?}");
        assert!(SystemProcesses.start_time(me).is_some_and(|s| s > 0));
        assert_eq!(
            SystemProcesses.start_time(me),
            SystemProcesses.start_time(me)
        );
        assert_eq!(SystemProcesses.parent(u32::MAX - 7), None);
    }

    /// A process with thousands of open files is read like any other. When it was not, every sweep
    /// on the machine (`process_run/sweep.rs`) called itself incomplete while such a process lived.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_with_thousands_of_open_files_is_read_in_full() {
        const OPEN: usize = 1500;
        // SAFETY: plain calls on this process's own limit; only the soft limit goes up
        unsafe {
            let mut limit: libc::rlimit = std::mem::zeroed();
            assert_eq!(libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit), 0);
            limit.rlim_cur = limit.rlim_cur.max(8192).min(limit.rlim_max);
            assert_eq!(libc::setrlimit(libc::RLIMIT_NOFILE, &limit), 0);
        }
        let (read, _write) = std::io::pipe().unwrap();
        let copies: Vec<_> = (0..OPEN).map(|_| read.try_clone().unwrap()).collect();
        let Look::Found(ends) = SystemProcesses.pipe_ends(std::process::id()) else {
            panic!("could not be read");
        };
        assert!(ends.len() > copies.len(), "{} ends", ends.len());
    }

    /// A process that closed every file it had is read, and holds none; one that ended is gone.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_process_with_no_open_files_is_read_and_holds_none() {
        use std::os::unix::process::CommandExt;
        // it closes whatever it was given: what starts the tests (a CI runner) may have left it
        // more open files than the usual three, and here it gets one more end of its stdin's pipe
        let close_all = "for f in /dev/fd/*; do eval \"exec ${f##*/}>&-\"; done";
        let mut command = std::process::Command::new("/bin/bash");
        command
            .args(["-c", &format!("{close_all}\n{}", crate::test_script::HANG)])
            .stdin(std::process::Stdio::piped());
        // SAFETY: `dup` is all that runs between the fork and the exec
        unsafe {
            command.pre_exec(|| match libc::dup(0) {
                -1 => Err(std::io::Error::last_os_error()),
                _ => Ok(()),
            })
        };
        let mut child = command.spawn().unwrap();
        let until = std::time::Instant::now() + crate::test_script::PATIENCE;
        // it holds its stdin's pipe until it closed both ends it has
        let seen = loop {
            let look = SystemProcesses.pipe_ends(child.id());
            let holds = matches!(&look, Look::Found(ends) if !ends.is_empty());
            if !holds || std::time::Instant::now() > until {
                break look;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let _ = child.kill();
        child.wait().unwrap();
        assert!(matches!(seen, Look::Found(ends) if ends.is_empty()));
        assert!(matches!(SystemProcesses.pipe_ends(child.id()), Look::Gone));
    }
}
