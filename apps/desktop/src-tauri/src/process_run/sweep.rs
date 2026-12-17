//! No process of a run survives its end (the temp folder's rule needs a folder that stops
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

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use crate::ipc::peer::{Info, Look, Processes};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The environment variable that marks a run's processes.
pub const MARK_ENV: &str = "RUN_SWEEP_ID";

/// How long a sweep keeps looking for more to kill.
const SWEEP_LIMIT: Duration = Duration::from_secs(3);

/// The most lookups one [`Sweep::poll`] makes (descent of a run that forks without end must not
/// make the wait loop cost more and more); what it leaves is looked at by the next poll and by
/// the end's full table walk.
const POLL_LOOKUPS: usize = 64;

/// How many clean looks in a row end a sweep: one look can have missed a process that was
/// between two states, a second one a little later says it is stable.
const CLEAN_PASSES: usize = 2;

/// Said when the run's processes could not all be ended.
pub type Unswept = Arc<dyn Fn() + Send + Sync>;

pub struct Sweep {
    procs: Arc<dyn Processes>,
    mark: String,
    uid: u32,
    me: u32,
    /// Every descendant seen, with its start time (a pid reused later is another process).
    seen: HashMap<u32, u64>,
    /// The run's first process and its start time, until it is reaped (its pid is another
    /// process's after that).
    leader: Option<(u32, u64)>,
    /// The write ends of the run's output pipes, as the kernel numbers them.
    writers: Vec<u64>,
    done: bool,
    unswept: Option<Unswept>,
    /// [`SWEEP_LIMIT`]; a test shortens it.
    limit: Duration,
}

/// What one look at the whole table found.
struct Pass {
    /// Processes of the run were seen (and are to be killed).
    found: bool,
    /// Something could not be looked at: the look says nothing about it.
    uncertain: bool,
}

impl Sweep {
    /// `outputs`: our read ends of the run's stdout and stderr pipes. `unswept` is called once
    /// when the end could not end every process.
    pub fn new(
        procs: Arc<dyn Processes>,
        mark: String,
        leader: u32,
        outputs: &[i32],
        unswept: Option<Unswept>,
    ) -> Sweep {
        let start = match procs.info(leader) {
            Look::Found(i) => Some((leader, i.start)),
            _ => None,
        };
        Sweep {
            uid: procs.uid(),
            me: std::process::id(),
            writers: outputs
                .iter()
                .filter_map(|fd| procs.pipe_peer(*fd))
                .collect(),
            procs,
            mark,
            seen: HashMap::new(),
            leader: start,
            done: false,
            unswept,
            limit: SWEEP_LIMIT,
        }
    }

    /// Records the processes that descend from the run's, as the kernel lists the children of
    /// each (a few calls, so it can be asked every couple of milliseconds): only of a process that
    /// is still the one seen (a reused pid is not followed), and at most [`POLL_LOOKUPS`] lookups.
    pub fn poll(&mut self) {
        let mut budget = POLL_LOOKUPS;
        let spend = |n: &mut usize| {
            *n = n.saturating_sub(1);
            *n > 0
        };
        // what is gone, or is another process under the same pid, is forgotten
        let procs = Arc::clone(&self.procs);
        let mut keep = HashMap::new();
        for (pid, start) in std::mem::take(&mut self.seen) {
            match procs.info(pid) {
                Look::Found(i) if i.start == start => {
                    keep.insert(pid, start);
                }
                // a lookup that failed keeps it: the end looks at it again
                Look::Failed => {
                    keep.insert(pid, start);
                }
                _ => {}
            }
            if !spend(&mut budget) {
                break;
            }
        }
        self.seen = keep;
        if let Some((pid, start)) = self.leader {
            if !matches!(procs.info(pid), Look::Found(i) if i.start == start) {
                self.leader = None;
            }
        }
        let mut frontier: Vec<u32> = self
            .leader
            .map(|(p, _)| p)
            .into_iter()
            .chain(self.seen.keys().copied())
            .collect();
        while let Some(parent) = frontier.pop() {
            if !spend(&mut budget) {
                return;
            }
            let Look::Found(kids) = procs.children(parent) else {
                continue;
            };
            for pid in kids {
                if self.seen.contains_key(&pid) || pid == self.me {
                    continue;
                }
                if !spend(&mut budget) {
                    return;
                }
                if let Look::Found(i) = procs.info(pid) {
                    if i.uid == self.uid {
                        self.seen.insert(pid, i.start);
                        frontier.push(pid);
                    }
                }
            }
        }
    }

    fn adopt_descendants(&mut self, rows: &[(u32, Info)]) {
        loop {
            let before = self.seen.len();
            for (pid, i) in rows {
                if self.seen.contains_key(pid) {
                    continue;
                }
                let child_of_run =
                    Some(i.ppid) == self.leader.map(|(p, _)| p) || self.seen.contains_key(&i.ppid);
                if child_of_run {
                    self.seen.insert(*pid, i.start);
                }
            }
            if self.seen.len() == before {
                return;
            }
        }
    }

    /// One look at the whole table: what of the run is still there.
    fn pass(&mut self) -> Pass {
        let procs = Arc::clone(&self.procs);
        let Look::Found(pids) = procs.list() else {
            return Pass {
                found: !self.seen.is_empty(),
                uncertain: true,
            };
        };
        let mut uncertain = false;
        let mut rows: Vec<(u32, Info)> = Vec::new();
        let mut unreadable: HashSet<u32> = HashSet::new();
        for pid in pids {
            if pid == self.me {
                continue;
            }
            match procs.info(pid) {
                Look::Found(i) if i.uid == self.uid => rows.push((pid, i)),
                Look::Found(_) | Look::Gone => {}
                Look::Failed => {
                    uncertain = true;
                    unreadable.insert(pid);
                }
            }
        }
        // what was seen and is still that process (or could not be looked at, so is not cleared)
        self.seen.retain(|pid, start| {
            unreadable.contains(pid) || rows.iter().any(|(p, i)| p == pid && i.start == *start)
        });
        self.adopt_descendants(&rows);
        // (never this app, and never a child of it that is not the run's: a process spawned at
        // the same moment holds our pipe ends until it execs, and is no one's to kill)
        let mut more = Vec::new();
        for (pid, i) in &rows {
            if i.ppid == self.me || self.seen.contains_key(pid) {
                continue;
            }
            let mut is_run = false;
            if !self.writers.is_empty() {
                match procs.pipe_ends(*pid) {
                    Look::Found(ends) => is_run = ends.iter().any(|h| self.writers.contains(h)),
                    Look::Gone => {}
                    Look::Failed => uncertain = true,
                }
            }
            if !is_run {
                match procs.has_env(*pid, &format!("{MARK_ENV}={}", self.mark)) {
                    Look::Found(yes) => is_run = yes,
                    Look::Gone => {}
                    Look::Failed => uncertain = true,
                }
            }
            if is_run {
                more.push((*pid, i.start));
            }
        }
        self.seen.extend(more);
        self.adopt_descendants(&rows);
        Pass {
            found: !self.seen.is_empty(),
            uncertain,
        }
    }

    /// The run has ended and its leader is reaped: kills every process of the run and looks again
    /// until two looks in a row find none and could not fail to see one. `false`: the limit
    /// passed first (a process that survives its kill, or a table that cannot be read), and
    /// [`Unswept`] was called.
    pub fn finish(&mut self) -> bool {
        self.done = true;
        self.leader = None;
        let until = Instant::now() + self.limit;
        let mut clean = 0;
        let ended = loop {
            let pass = self.pass();
            if !pass.found && !pass.uncertain {
                clean += 1;
                if clean >= CLEAN_PASSES {
                    break true;
                }
            } else {
                clean = 0;
            }
            if Instant::now() > until {
                break false;
            }
            for pid in self.seen.keys() {
                self.procs.kill(*pid);
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        if !ended {
            if let Some(hook) = &self.unswept {
                hook();
            }
        }
        ended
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;

    const ME: u32 = 1;
    const UID: u32 = 501;

    #[derive(Clone, Default)]
    struct P {
        uid: u32,
        ppid: u32,
        start: u64,
        pipes: Vec<u64>,
        env: Vec<String>,
        immortal: bool,
    }

    /// A fake process table: what the kernel would list, with failures on demand.
    #[derive(Default)]
    struct Table {
        procs: Mutex<HashMap<u32, P>>,
        /// `info` of these pids fails.
        info_fails: Mutex<HashSet<u32>>,
        /// `list` fails this many more times.
        list_fails: AtomicUsize,
        /// `has_env` fails this many more times.
        env_fails: AtomicUsize,
        calls: AtomicUsize,
        killed: Mutex<Vec<u32>>,
    }

    impl Table {
        fn add(&self, pid: u32, p: P) {
            self.procs.lock().unwrap().insert(pid, P { uid: UID, ..p });
        }
        fn alive(&self, pid: u32) -> bool {
            self.procs.lock().unwrap().contains_key(&pid)
        }
    }

    impl Processes for Table {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.procs.lock().unwrap().get(&pid).map(|p| p.start)
        }
        fn parent(&self, pid: u32) -> Option<u32> {
            self.procs.lock().unwrap().get(&pid).map(|p| p.ppid)
        }
        fn exe(&self, _: u32) -> Option<PathBuf> {
            None
        }
        fn list(&self) -> Look<Vec<u32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self
                .list_fails
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Look::Failed;
            }
            Look::Found(self.procs.lock().unwrap().keys().copied().collect())
        }
        fn info(&self, pid: u32) -> Look<Info> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.info_fails.lock().unwrap().contains(&pid) {
                return Look::Failed;
            }
            match self.procs.lock().unwrap().get(&pid) {
                Some(p) => Look::Found(Info {
                    uid: p.uid,
                    ppid: p.ppid,
                    start: p.start,
                }),
                None => Look::Gone,
            }
        }
        fn children(&self, pid: u32) -> Look<Vec<u32>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Look::Found(
                self.procs
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, p)| p.ppid == pid)
                    .map(|(k, _)| *k)
                    .collect(),
            )
        }
        fn pipe_ends(&self, pid: u32) -> Look<Vec<u64>> {
            match self.procs.lock().unwrap().get(&pid) {
                Some(p) => Look::Found(p.pipes.clone()),
                None => Look::Gone,
            }
        }
        fn pipe_peer(&self, fd: i32) -> Option<u64> {
            Some(1000 + fd as u64)
        }
        fn has_env(&self, pid: u32, needle: &str) -> Look<bool> {
            if self
                .env_fails
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Look::Failed;
            }
            match self.procs.lock().unwrap().get(&pid) {
                Some(p) => Look::Found(p.env.iter().any(|e| e == needle)),
                None => Look::Gone,
            }
        }
        fn kill(&self, pid: u32) {
            let mut procs = self.procs.lock().unwrap();
            if procs.get(&pid).is_some_and(|p| !p.immortal) {
                procs.remove(&pid);
                self.killed.lock().unwrap().push(pid);
            }
        }
        fn uid(&self) -> u32 {
            UID
        }
    }

    const MARK: &str = "abc";
    fn marked() -> Vec<String> {
        vec![format!("{MARK_ENV}={MARK}")]
    }

    fn sweep(t: &Arc<Table>, hook: Option<Unswept>) -> Sweep {
        // the run's leader (pid 10, a child of this app) and its stdout read end (fd 5)
        let mut s = Sweep::new(t.clone(), MARK.into(), 10, &[5], hook);
        s.me = ME;
        s.limit = Duration::from_millis(150);
        s
    }

    fn counted() -> (Unswept, Arc<AtomicUsize>) {
        let n = Arc::new(AtomicUsize::new(0));
        let m = n.clone();
        (
            Arc::new(move || {
                m.fetch_add(1, Ordering::SeqCst);
            }),
            n,
        )
    }
    fn run_with_leader(t: &Table) {
        t.add(
            10,
            P {
                ppid: ME,
                start: 7,
                ..P::default()
            },
        );
    }

    /// A daemon that left the group, whose parent is gone, found by its mark.
    #[test]
    fn a_daemon_with_the_mark_is_found_and_killed_and_the_sweep_says_it_ended_everything() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                env: marked(),
                ..P::default()
            },
        );
        t.add(
            30,
            P {
                ppid: 0,
                start: 9,
                ..P::default()
            },
        );
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert!(!t.alive(20) && t.alive(30), "only the run's process dies");
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    /// A daemon that cleared its environment is found by the pipe it still holds.
    #[test]
    fn a_daemon_that_cleared_its_environment_is_found_by_the_pipe_it_holds() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        // holds the write end of stdout (the peer of our read end 5)
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                pipes: vec![1005],
                ..P::default()
            },
        );
        t.add(
            30,
            P {
                ppid: 0,
                start: 9,
                pipes: vec![4242],
                ..P::default()
            },
        );
        let mut s = sweep(&t, None);
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert!(!t.alive(20), "the pipe holder is killed");
        assert!(t.alive(30), "a pipe that is not the run's is left");
    }

    /// A pid reused by an unrelated process is not followed: its children are not adopted.
    #[test]
    fn a_reused_pid_is_not_followed_and_its_children_are_not_killed() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 10,
                start: 8,
                ..P::default()
            },
        );
        let mut s = sweep(&t, None);
        s.poll();
        assert!(s.seen.contains_key(&20));
        // the run's process 20 ends; an unrelated process takes the pid and has a child
        t.procs.lock().unwrap().remove(&20);
        t.add(
            20,
            P {
                ppid: 1,
                start: 99,
                ..P::default()
            },
        );
        t.add(
            21,
            P {
                ppid: 20,
                start: 100,
                ..P::default()
            },
        );
        t.procs.lock().unwrap().remove(&10);
        s.poll();
        assert!(!s.seen.contains_key(&20) && !s.seen.contains_key(&21));
        assert!(s.finish());
        assert!(
            t.alive(20) && t.alive(21),
            "unrelated processes are never killed"
        );
    }

    /// A lookup that failed is not "nothing found": the sweep neither calls itself done nor
    /// stops looking, and says so when it ran out of time.
    #[test]
    fn a_failed_lookup_is_not_a_clean_sweep() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                env: marked(),
                ..P::default()
            },
        );
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        // the table cannot be read at all
        t.list_fails.store(usize::MAX, Ordering::SeqCst);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1, "the caller is told once");
        assert!(t.alive(20));
        // a table that fails for a while and then answers: the daemon is killed, and it ends clean
        t.list_fails.store(3, Ordering::SeqCst);
        t.env_fails.store(2, Ordering::SeqCst);
        let mut s = sweep(&t, None);
        s.limit = Duration::from_secs(5);
        assert!(s.finish());
        assert!(!t.alive(20));
    }

    /// A process the sweep cannot look at (its lookup fails) is not read as gone.
    #[test]
    fn a_process_that_cannot_be_looked_at_keeps_the_sweep_from_saying_it_ended() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                ..P::default()
            },
        );
        t.info_fails.lock().unwrap().insert(20);
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    /// A process that outlives SIGKILL is a sweep that did not end everything.
    #[test]
    fn a_process_that_survives_its_kill_is_said_so() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                env: marked(),
                immortal: true,
                ..P::default()
            },
        );
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(t.alive(20));
    }

    /// A run that forks without end costs a poll no more than its bound.
    #[test]
    fn a_poll_makes_a_bounded_number_of_lookups() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        for pid in 100..1100 {
            t.add(
                pid,
                P {
                    ppid: 10,
                    start: u64::from(pid),
                    ..P::default()
                },
            );
        }
        let mut s = sweep(&t, None);
        let before = t.calls.load(Ordering::SeqCst);
        s.poll();
        let used = t.calls.load(Ordering::SeqCst) - before;
        assert!(used <= POLL_LOOKUPS + 2, "{used} lookups in one poll");
    }
}
