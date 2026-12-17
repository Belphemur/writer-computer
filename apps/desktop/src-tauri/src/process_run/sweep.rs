//! macOS: no process of a run survives its end (the temp folder's rule needs a folder that stops
//! changing when the run does, ADR 2026-12-17). A group kill misses a child that called `setsid`
//! and forked again: it leaves the group, and when its parent exits it is the child of launchd, so
//! no walk down from the run finds it either. So a run is followed while it goes and swept when it
//! ends, by two things a child cannot easily shed:
//!
//! - **descent**: every process seen with the run's process (or one already seen) as its parent
//!   is recorded with its start time (a pid reused later is another process);
//! - **the mark**: the run's environment carries `RUN_SWEEP_ID=<random>`, which the whole tree
//!   inherits; a process of this user that holds it is the run's, whatever its parent became.
//!
//! - **the pipe**: a process that still holds the write end of the run's stdout or stderr pipe is
//!   the run's too (a daemon that forgot to close its descriptors; found in the kernel's table of
//!   open files, so neither a new session nor a cleared environment hides it);
//!
//! At the end, every such process is killed and the table looked at again, until none is left.
//! What it does not catch: a process that cleared its own environment and double-forked between
//! two looks (about 2 ms) of a live run. Bubblewrap needs none of this (its own PID namespace
//! ends with the run); Landlock alone on Linux gets the group kill only.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The environment variable that marks a run's processes.
pub const MARK_ENV: &str = "RUN_SWEEP_ID";

/// How long a sweep keeps looking for more to kill.
const SWEEP_LIMIT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Id {
    pid: i32,
    start: (u64, u64),
}

struct Row {
    id: Id,
    ppid: i32,
}

pub struct Sweep {
    mark: String,
    uid: u32,
    /// The run's first process, then every descendant seen.
    seen: HashMap<i32, Id>,
    /// The leader, until it is reaped (its pid is another process's after that).
    leader: Option<i32>,
    /// The write ends of the run's output pipes, as the kernel numbers them.
    writers: Vec<u64>,
    done: bool,
}

impl Sweep {
    /// `outputs`: our read ends of the run's stdout and stderr pipes.
    pub fn new(mark: String, leader: u32, outputs: &[i32]) -> Sweep {
        Sweep {
            mark,
            // SAFETY: getuid has no preconditions
            uid: unsafe { libc::getuid() },
            seen: HashMap::new(),
            leader: Some(leader as i32),
            writers: outputs
                .iter()
                .filter_map(|fd| pipe_handles(std::process::id() as i32, *fd))
                .map(|(_, peer)| peer)
                .collect(),
            done: false,
        }
    }

    /// One process of this user as the kernel shows it now.
    fn row(&self, pid: i32) -> Option<Row> {
        // SAFETY: zeroed is a valid proc_bsdinfo, and the size passed is its own
        let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                (&mut info as *mut libc::proc_bsdinfo).cast(),
                size,
            )
        };
        (got == size && info.pbi_uid == self.uid).then_some(Row {
            id: Id {
                pid,
                start: (info.pbi_start_tvsec, info.pbi_start_tvusec),
            },
            ppid: info.pbi_ppid as i32,
        })
    }

    /// The table of this user's processes.
    fn table(&self) -> Vec<Row> {
        let mut pids = vec![0i32; 8192];
        // SAFETY: the buffer is `pids.len() * 4` bytes long
        let n = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
            )
        };
        pids.truncate(n.max(0) as usize);
        pids.into_iter()
            .filter(|p| *p > 1)
            .filter_map(|pid| self.row(pid))
            .collect()
    }

    /// The children of `pid` the kernel lists now.
    fn children(pid: i32) -> Vec<i32> {
        let mut pids = vec![0i32; 1024];
        // SAFETY: the buffer is `pids.len() * 4` bytes long
        let n = unsafe {
            libc::proc_listchildpids(
                pid,
                pids.as_mut_ptr().cast(),
                (pids.len() * std::mem::size_of::<i32>()) as libc::c_int,
            )
        };
        pids.truncate((n.max(0) as usize).min(pids.len()));
        pids.retain(|p| *p > 1);
        pids
    }

    /// Records the processes that descend from the run's, as the kernel lists the children of
    /// each (a few calls, so it can be asked every couple of milliseconds).
    pub fn poll(&mut self) {
        let mut frontier: Vec<i32> = self
            .leader
            .into_iter()
            .chain(self.seen.keys().copied())
            .collect();
        while let Some(parent) = frontier.pop() {
            for pid in Self::children(parent) {
                if self.seen.contains_key(&pid) {
                    continue;
                }
                if let Some(row) = self.row(pid) {
                    self.seen.insert(pid, row.id);
                    frontier.push(pid);
                }
            }
        }
    }

    fn adopt_descendants(&mut self, table: &[Row]) {
        loop {
            let before = self.seen.len();
            for r in table {
                if self.seen.contains_key(&r.id.pid) {
                    continue;
                }
                let child_of_run = Some(r.ppid) == self.leader || self.seen.contains_key(&r.ppid);
                if child_of_run {
                    self.seen.insert(r.id.pid, r.id);
                }
            }
            if self.seen.len() == before {
                return;
            }
        }
    }

    /// Does the process hold the write end of one of the run's output pipes?
    fn writes_to_run(&self, pid: i32) -> bool {
        if self.writers.is_empty() {
            return false;
        }
        let size = std::mem::size_of::<libc::proc_fdinfo>();
        let mut fds = vec![0u8; size * 256];
        // SAFETY: the buffer is `fds.len()` bytes long
        let got = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDLISTFDS,
                0,
                fds.as_mut_ptr().cast(),
                fds.len() as libc::c_int,
            )
        };
        let count = (got.max(0) as usize) / size;
        (0..count).any(|i| {
            // SAFETY: `i < count` entries were written; proc_fdinfo is plain data
            let info: libc::proc_fdinfo =
                unsafe { std::ptr::read_unaligned(fds.as_ptr().add(i * size).cast()) };
            info.proc_fdtype == libc::PROX_FDTYPE_PIPE as u32
                && pipe_handles(pid, info.proc_fd)
                    .is_some_and(|(handle, _)| self.writers.contains(&handle))
        })
    }

    /// Does the process hold the run's mark in its environment (or arguments)?
    fn marked(&self, pid: i32) -> bool {
        let needle = format!("{MARK_ENV}={}", self.mark);
        let mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut len: libc::size_t = 0;
        // SAFETY: a size query, then a read into a buffer of that size
        unsafe {
            if libc::sysctl(
                mib.as_ptr() as *mut _,
                3,
                std::ptr::null_mut(),
                &mut len,
                std::ptr::null_mut(),
                0,
            ) != 0
                || len == 0
            {
                return false;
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
                return false;
            }
            buf.truncate(len);
            buf.windows(needle.len()).any(|w| w == needle.as_bytes())
        }
    }

    /// The run has ended and its leader is reaped: kills every process of the run, and looks again
    /// until none is left (or the limit passes).
    pub fn finish(&mut self) {
        self.done = true;
        self.leader = None;
        let until = Instant::now() + SWEEP_LIMIT;
        loop {
            let table = self.table();
            // what was seen and is still that process; what descends from it; what is marked
            let alive: HashMap<i32, &Row> = table.iter().map(|r| (r.id.pid, r)).collect();
            self.seen
                .retain(|pid, id| alive.get(pid).is_some_and(|r| r.id == *id));
            self.adopt_descendants(&table);
            // (never this app, and never a child of it that is not the run's: a process spawned
            // at the same moment holds our pipe ends until it execs, and is no one's to kill)
            let me = std::process::id() as i32;
            let marked: Vec<Id> = table
                .iter()
                .filter(|r| {
                    r.id.pid != me
                        && r.ppid != me
                        && !self.seen.contains_key(&r.id.pid)
                        && (self.writes_to_run(r.id.pid) || self.marked(r.id.pid))
                })
                .map(|r| r.id)
                .collect();
            for id in marked {
                self.seen.insert(id.pid, id);
            }
            self.adopt_descendants(&table);
            if self.seen.is_empty() || Instant::now() > until {
                return;
            }
            for pid in self.seen.keys() {
                // SAFETY: a signal to a process of this run, by a pid just looked at
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Sweep {
    /// An early return (the scope stopped, an I/O error) still sweeps.
    fn drop(&mut self) {
        if !self.done {
            self.finish();
        }
    }
}

/// The kernel's handle of the pipe end `fd` of `pid` and of its other end (`PROC_PIDFDPIPEINFO`:
/// a `proc_fileinfo` of 24 bytes, a `vinfo_stat` of 136, then the two 64-bit handles).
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
