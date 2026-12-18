//! Best effort, macOS only: end the processes of a run that a group kill misses. A child that
//! called `setsid` and forked again leaves the group, and when its parent exits it belongs to
//! launchd, so no walk down from the run finds it either. This is NOT kernel-enforced and does not
//! promise that no process of a run survives it; when it cannot say it ended everything it says
//! so ([`Sweep::finish`] returns `false`, the caller is told, and the chat's temp folder is
//! tainted). A run is followed while it goes and swept when it ends, by what a child cannot easily
//! shed:
//!
//! - **descent**: every process seen with the run's process (or one already seen) as its parent
//!   is recorded with its start time (a pid reused later is another process); a poll looks at a
//!   bounded number of processes, so a run with many of them is looked at in turns, and a poll
//!   that left work undone makes the end uncertain;
//! - **the mark**: the run's environment carries `RUN_SWEEP_ID=<random>`, which the whole tree
//!   inherits; a process of this user whose environment (not its arguments) holds it is the run's;
//! - **the pipe**: a process that still holds the write end of the run's stdout or stderr pipe as
//!   its own stdout or stderr is the run's too (found in the kernel's table of open files, so a
//!   new session or a cleared environment does not hide it). Not on a higher descriptor (a fork
//!   that raced the pipe's close-on-exec holds it there by chance), and the sweep keeps its own
//!   copies of the pipes' read ends open until it is over, because the kernel gives a closed
//!   pipe's number to the next pipe anyone makes;
//! - **the sandbox** (ADR 2026-12-18-find-a-runs-leftover-processes-on-macos-by-their-sandbox): a process cannot leave its sandbox, and the kernel says
//!   whether a process's sandbox may read one file Writer made for the run and may not read the
//!   file beside it ([`SandboxPair`], `sandbox_check.rs`). Nothing a child does hides it from that
//!   (a new session, a cleared environment, closed descriptors, a parent that is gone). Only a
//!   positive answer counts: a lookup that fails, or a process that is gone, is not a member. The
//!   answer follows the path, so a pair with either file gone speaks for no one: on every pass
//!   Writer's own process (no sandbox, never a member) is asked before and after the pair's
//!   questions and the pair must still be the files that were made, else none of that pass's
//!   hits is believed.
//!
//! A process any of them finds is the run's. At the end every such process is looked at again,
//! killed and the table looked at again, until two looks in a row find none and none could not be
//! made. A run with a pair has a positive control: a process of the run (its first, or one of the
//! others the other signals found, never one only the pair found) must answer as a member, else
//! the check does not work on this machine; and a pass that found the pair unusable (above) means
//! its answers were nothing: either way the sweep says it could not end everything. What it can miss without a pair (a run
//! that is not a Python run): a daemon that cleared its environment, closed its pipes and
//! double-forked between two polls (about 2 ms) of a live run, or past a poll's budget; one that
//! kept the run's pipe only above stderr; and, in a head-only run (no pipe signal), one that also
//! cleared its environment. A process that keeps forking faster than a scan can stay ahead of it:
//! the sweep then runs out of its time and says so. Bubblewrap needs none of this (its PID
//! namespace ends with the run); Landlock alone on Linux gets the group kill only.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use super::SandboxPair;
use crate::ipc::peer::{Info, Look, Pin, Processes};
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
const POLL_LOOKUPS: usize = 256;

/// The pipe signal counts only a process that holds the run's pipe on descriptor 0 to 2 (stdin,
/// stdout, stderr; the last one it counts). macOS has no atomic close-on-exec pipe: a process
/// forked by another thread between our `pipe()` and its `fcntl` (another run, a test, any spawn)
/// holds the write end on a higher descriptor for good, and is no one's of this run to kill.
const LAST_STD_FD: i32 = 2;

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
    /// The write ends of the run's output pipes, as the kernel numbers them, each with our own
    /// copy of the read end kept open until the sweep is over: the kernel gives the number of a
    /// pipe that is closed to the next pipe anyone makes, so without the copy the number would
    /// name some other process's new pipe and the sweep would kill whoever held it.
    pins: Vec<Pin>,
    /// An output pipe that was passed in could not be pinned: that signal was never used, so the
    /// end cannot say it ended everything ([`Sweep::finish`] returns `false`).
    blind: bool,
    done: bool,
    unswept: Option<Unswept>,
    /// Where the next poll goes on among the processes seen.
    cursor: usize,
    /// A poll ran out of budget with work left: what it did not look at may have forked away.
    starved: bool,
    /// [`SWEEP_LIMIT`]; a test shortens it.
    limit: Duration,
    /// The run's pair of files, when it has one.
    pair: Option<SandboxPair>,
    /// A process of the run itself (its first, or one the other signals found) was seen answering
    /// as a member of the pair: the positive control. Only [`Sweep::control`] sets it, never the
    /// machine-wide scan, which a stranger answering as a member would satisfy.
    controlled: bool,
    /// A pass found the pair unusable (Writer's own process answered like a member, or the files
    /// are not the ones that were made): the pair's word was discarded and the sweep can never
    /// say it ended everything. Stays set.
    pair_lost: bool,
}

/// What one look at the whole table found.
struct Pass {
    /// Processes of the run were seen (and are to be killed).
    found: bool,
    /// Something could not be looked at: the look says nothing about it.
    uncertain: bool,
}

impl Sweep {
    /// `outputs`: our read ends of the run's stdout and stderr pipes. `pair`: the run's
    /// [`SandboxPair`], if it has one. `unswept` is called once when the end could not end every
    /// process.
    pub fn new(
        procs: Arc<dyn Processes>,
        mark: String,
        leader: u32,
        outputs: &[i32],
        pair: Option<SandboxPair>,
        unswept: Option<Unswept>,
    ) -> Sweep {
        let start = match procs.info(leader) {
            Look::Found(i) => Some((leader, i.start)),
            _ => None,
        };
        let mut pins = Vec::new();
        let mut blind = false;
        for fd in outputs {
            match procs.pin_pipe(*fd) {
                Look::Found(pin) => pins.push(pin),
                // (the write end is closed already: no process holds it, nothing to look for)
                Look::Gone => {}
                Look::Failed => blind = true,
            }
        }
        Sweep {
            uid: procs.uid(),
            me: std::process::id(),
            pins,
            blind,
            procs,
            mark,
            seen: HashMap::new(),
            leader: start,
            done: false,
            unswept,
            cursor: 0,
            starved: false,
            limit: SWEEP_LIMIT,
            pair,
            controlled: false,
            pair_lost: false,
        }
    }

    /// Records the processes that descend from the run's, as the kernel lists the children of
    /// each (a few calls, so it can be asked every couple of milliseconds): only of a process that
    /// is still the one seen (a reused pid is not followed). At most [`POLL_LOOKUPS`] lookups: the
    /// run's own process first, with a share of its own, then what was seen, from where the last
    /// poll stopped; nothing seen is ever dropped for want of budget. A poll that left work
    /// undone says so ([`Sweep::finish`] then cannot call the sweep complete).
    pub fn poll(&mut self) {
        let procs = Arc::clone(&self.procs);
        if let Some((pid, start)) = self.leader {
            if matches!(procs.info(pid), Look::Found(i) if i.start == start) {
                self.control([pid]);
            } else {
                self.leader = None;
            }
        }
        if !self.controlled {
            // (a few of what was seen: the run's own process may have ended already)
            self.control(self.own());
        }
        let mut left = POLL_LOOKUPS;
        // (what was seen before this poll: what the leader just forked was looked at already)
        let mut pids: Vec<u32> = self.seen.keys().copied().collect();
        pids.sort_unstable();
        // (the run's own process first, so what it forks late is never behind what was seen)
        if let Some((leader, _)) = self.leader {
            if self.expand(leader, &mut left) {
                self.starved = true;
            }
        }
        let n = pids.len();
        let from = if n == 0 { 0 } else { self.cursor % n };
        for k in 0..n {
            let pid = pids[(from + k) % n];
            if left == 0 {
                self.cursor = from + k;
                self.starved = true;
                return;
            }
            left -= 1;
            let Some(&start) = self.seen.get(&pid) else {
                continue;
            };
            match procs.info(pid) {
                Look::Found(i) if i.start == start => {}
                // a lookup that failed keeps it: the end looks at it again
                Look::Failed => continue,
                _ => {
                    self.seen.remove(&pid);
                    continue;
                }
            }
            if self.expand(pid, &mut left) {
                self.starved = true;
                self.cursor = from + k;
                return;
            }
        }
        self.cursor = 0;
    }

    /// A few of the processes seen, lowest pid first: the run's own, which may answer the control.
    fn own(&self) -> Vec<u32> {
        let mut pids: Vec<u32> = self.seen.keys().copied().collect();
        pids.sort_unstable();
        pids.truncate(16);
        pids
    }

    /// The negative control: Writer has no sandbox, so it is never a member, and the pair is
    /// still the files that were made. Without it a pair with a file missing answers "denied" for
    /// that path for every process, and every process with no sandbox would read like a member.
    fn pair_sound(&self) -> bool {
        self.pair.as_ref().is_some_and(|pair| {
            pair.intact() && matches!(self.procs.in_pair(self.me, pair), Look::Found(false))
        })
    }

    /// The positive control: a process of the run answers as a member of the pair, which shows
    /// the identification works on this system. The run's first process, once it has taken its
    /// sandbox (it starts as the wrapper, which applies the profile and then becomes the program),
    /// or any process the other signals found (a first process that took its sandbox and ended
    /// between two polls is never seen as a member, a child of it is). A look that fails or says no
    /// is tried again at the next poll.
    fn control(&mut self, pids: impl IntoIterator<Item = u32>) {
        let Some(pair) = &self.pair else { return };
        for pid in pids {
            if self.controlled {
                return;
            }
            self.controlled = matches!(self.procs.in_pair(pid, pair), Look::Found(true));
        }
    }

    /// Records the children of `parent` not seen yet. `true`: the budget ran out first.
    fn expand(&mut self, parent: u32, budget: &mut usize) -> bool {
        let procs = Arc::clone(&self.procs);
        if *budget == 0 {
            return true;
        }
        *budget -= 1;
        let Look::Found(kids) = procs.children(parent) else {
            return false;
        };
        for pid in kids {
            if self.seen.contains_key(&pid) || pid == self.me {
                continue;
            }
            if *budget == 0 {
                return true;
            }
            *budget -= 1;
            if let Look::Found(i) = procs.info(pid) {
                if i.uid == self.uid {
                    self.seen.insert(pid, i.start);
                }
            }
        }
        false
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
        // (the pair's hits wait for the control that follows the questions)
        let mut pair_hits = Vec::new();
        let ask_pair = self.pair.is_some() && self.pair_sound();
        if self.pair.is_some() && !ask_pair {
            self.pair_lost = true;
        }
        for (pid, i) in &rows {
            if i.ppid == self.me || self.seen.contains_key(pid) {
                continue;
            }
            let mut is_run = false;
            // (first: the one signal a process cannot shed, and a few calls)
            if let (true, Some(pair)) = (ask_pair, &self.pair) {
                match procs.in_pair(*pid, pair) {
                    Look::Found(true) => pair_hits.push((*pid, i.start)),
                    Look::Found(false) | Look::Gone => {}
                    Look::Failed => uncertain = true,
                }
            }
            if !is_run && !self.pins.is_empty() {
                match procs.pipe_ends(*pid) {
                    Look::Found(ends) => {
                        is_run = ends.iter().any(|(fd, h)| {
                            *fd <= LAST_STD_FD && self.pins.iter().any(|p| p.peer == *h)
                        });
                    }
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
        // (the run's own processes answer the positive control; a hit of the machine-wide scan
        // never does)
        if !self.controlled {
            self.control(self.own());
        }
        // the pair's hits count only when the pair was sound before the questions and still is
        if ask_pair {
            if self.pair_sound() {
                self.seen.extend(pair_hits);
            } else {
                self.pair_lost = true;
            }
        }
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
            // each is looked at again just before: the same process (start time) of this user, and
            // one that cannot be looked at is not killed, and is not clean either
            let mut unverified = false;
            let mut kill = Vec::new();
            let mut gone = Vec::new();
            for (pid, start) in &self.seen {
                match self.procs.info(*pid) {
                    Look::Found(i) if i.start == *start && i.uid == self.uid => kill.push(*pid),
                    Look::Failed => unverified = true,
                    _ => gone.push(*pid),
                }
            }
            for pid in gone {
                self.seen.remove(&pid);
            }
            for pid in kill {
                self.procs.kill(pid);
            }
            if unverified {
                clean = 0;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        // (a poll that left work undone may have missed a process that went away from its parent,
        // and a pipe that could not be pinned was no signal at all; a pair that never recognised
        // the run's own process is a check that does not work here, and one that a pass found
        // unusable (a file missing or replaced answers "denied" for every process, so every process
        // with no sandbox read like a member) gave nothing: either way its "none found" says
        // nothing)
        let ended = ended
            && !self.starved
            && !self.blind
            && !self.pair_lost
            && self
                .pair
                .as_ref()
                .is_none_or(|p| self.controlled && p.intact());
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::Mutex;

    const ME: u32 = 1;
    const UID: u32 = 501;

    #[derive(Clone, Default)]
    struct P {
        uid: u32,
        ppid: u32,
        start: u64,
        pipes: Vec<u64>,
        /// The run's pipe write end held on a descriptor above stderr (a leak of another fork).
        leaked: Vec<u64>,
        env: Vec<String>,
        immortal: bool,
        /// Its sandbox reads the pair's readable file and not the other (a process of the run).
        member: bool,
    }

    /// What the fake says to a pin of a pipe.
    #[derive(Clone, Default)]
    enum PinAnswer {
        #[default]
        Held,
        /// The write end is closed already.
        Closed,
        Fails,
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
        /// `in_pair` fails this many more times (`usize::MAX`: always), for any process but this
        /// app (the negative control has its own switch, `control_fails`).
        pair_fails: AtomicUsize,
        /// `in_pair` of this app's own process (the negative control) fails.
        control_fails: AtomicBool,
        /// `in_pair` answers as the real kernel does for the files on disk: a member reads the
        /// readable file and never the denied one; any other process (this app included) has no
        /// sandbox, so each file is allowed when it exists and denied when it is missing, and a
        /// process is a member when it may read one and not the other.
        kernel_rule: AtomicBool,
        calls: AtomicUsize,
        pin: Mutex<PinAnswer>,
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
        fn pipe_ends(&self, pid: u32) -> Look<Vec<(i32, u64)>> {
            match self.procs.lock().unwrap().get(&pid) {
                Some(p) => Look::Found(
                    p.pipes
                        .iter()
                        .map(|h| (1, *h))
                        .chain(p.leaked.iter().map(|h| (7, *h)))
                        .collect(),
                ),
                None => Look::Gone,
            }
        }
        fn pin_pipe(&self, fd: i32) -> Look<Pin> {
            match self.pin.lock().unwrap().clone() {
                PinAnswer::Held => Look::Found(Pin::new(1000 + fd as u64, Box::new(()))),
                PinAnswer::Closed => Look::Gone,
                PinAnswer::Fails => Look::Failed,
            }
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
        fn in_pair(&self, pid: u32, pair: &SandboxPair) -> Look<bool> {
            if pid == ME {
                if self.control_fails.load(Ordering::SeqCst) {
                    return Look::Failed;
                }
            } else if self
                .pair_fails
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                return Look::Failed;
            }
            let procs = self.procs.lock().unwrap();
            let p = procs.get(&pid);
            if self.kernel_rule.load(Ordering::SeqCst) {
                let (readable, denied) = (pair.readable.exists(), pair.denied.exists());
                return Look::Found(match p {
                    Some(p) if p.member => readable,
                    Some(_) => readable && !denied,
                    // (this app is in no table; a process that is gone is denied everything)
                    None => pid == ME && readable && !denied,
                });
            }
            // (a process that is gone is no member)
            Look::Found(p.is_some_and(|p| p.member))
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
        let mut s = Sweep::new(t.clone(), MARK.into(), 10, &[5], None, hook);
        s.me = ME;
        s.limit = Duration::from_millis(150);
        s
    }

    /// A sweep of a run that has a real pair (it is looked at again at the end), kept in the
    /// folder that is returned: its leader (pid 10) is a member unless the test says not.
    fn sweep_with_pair(t: &Arc<Table>, hook: Option<Unswept>) -> (Sweep, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = sweep(t, hook);
        s.pair = Some(SandboxPair::make(&dir.path().join("pair")).unwrap());
        (s, dir)
    }

    fn member(ppid: u32, start: u64) -> P {
        P {
            ppid,
            start,
            member: true,
            ..P::default()
        }
    }

    use crate::process_run::testkit::counted;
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

    /// A process that inherited the run's pipe end by chance (a fork that raced the pipe's
    /// close-on-exec) holds it above stderr: it is not the run's, whatever it is, even an orphan.
    #[test]
    fn a_process_holding_the_runs_pipe_above_stderr_is_not_the_runs_and_is_left_alone() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        t.add(
            20,
            P {
                ppid: 0,
                start: 8,
                leaked: vec![1005],
                ..P::default()
            },
        );
        t.add(
            30,
            P {
                ppid: 0,
                start: 9,
                pipes: vec![1005],
                ..P::default()
            },
        );
        let mut s = sweep(&t, None);
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert!(t.alive(20), "a leaked descriptor is no identity");
        assert!(!t.alive(30), "its stdout is");
    }

    /// The kernel hands a closed pipe's number to the next pipe: the sweep keeps the run's pipes
    /// open, so no other process's pipe can carry the number it looks for.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_runs_pipe_numbers_are_not_reused_by_other_pipes_while_the_sweep_lives() {
        use crate::ipc::peer::SystemProcesses;
        let procs = SystemProcesses;
        let mut fds = [0i32; 2];
        // SAFETY: `fds` holds two ints
        assert_eq!(unsafe { libc::pipe(fds.as_mut_ptr()) }, 0);
        let mut s = Sweep::new(
            Arc::new(SystemProcesses),
            "m".into(),
            0,
            &[fds[0]],
            None,
            None,
        );
        // (nothing to sweep: do not scan the machine's table on drop)
        s.done = true;
        assert_eq!(s.pins.len(), 1);
        let writer = s.pins[0].peer;
        // (the drain thread is done with its end, and so is the child)
        // SAFETY: the two descriptors made above
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        for _ in 0..3000 {
            let mut f = [0i32; 2];
            // SAFETY: as above
            assert_eq!(unsafe { libc::pipe(f.as_mut_ptr()) }, 0);
            let seen = match procs.pin_pipe(f[0]) {
                Look::Found(pin) => Some(pin.peer),
                _ => None,
            };
            // SAFETY: as above
            unsafe {
                libc::close(f[0]);
                libc::close(f[1]);
            }
            assert_ne!(
                seen,
                Some(writer),
                "another pipe was given the run's number"
            );
        }
    }

    /// A pipe that cannot be pinned is a signal never used: the end says so, and the caller is told.
    #[test]
    fn a_pipe_that_cannot_be_pinned_is_not_a_clean_sweep() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        *t.pin.lock().unwrap() = PinAnswer::Fails;
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1, "the caller is told once");
    }

    /// A write end that is closed already has no holder to find: nothing to look for, not blind.
    #[test]
    fn a_pipe_whose_write_end_is_closed_leaves_nothing_to_look_for() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        *t.pin.lock().unwrap() = PinAnswer::Closed;
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        t.procs.lock().unwrap().remove(&10);
        assert!(s.pins.is_empty());
        assert!(s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    /// A head-only run passes no output pipes by design: not blind.
    #[test]
    fn a_run_without_output_pipes_is_not_blind() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        *t.pin.lock().unwrap() = PinAnswer::Fails;
        let mut s = Sweep::new(t.clone(), MARK.into(), 10, &[], None, None);
        s.me = ME;
        s.limit = Duration::from_millis(150);
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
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

    /// The run forks many idle children, then a late one forks a child that cleared its
    /// environment, holds no pipe and is left to the init when its parent goes: the descent
    /// finds it however many siblings there are, or the sweep says it could not.
    fn late_double_fork(decoys: u32) -> (Arc<Table>, bool, usize) {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        for i in 0..decoys {
            t.add(
                2000 + i,
                P {
                    ppid: 10,
                    start: u64::from(i) + 100,
                    ..P::default()
                },
            );
        }
        let (hook, n) = counted();
        let mut s = sweep(&t, Some(hook));
        for _ in 0..5 {
            s.poll();
        }
        t.add(
            5000,
            P {
                ppid: 10,
                start: 7000,
                ..P::default()
            },
        );
        for _ in 0..20 {
            s.poll();
        }
        t.add(
            5001,
            P {
                ppid: 5000,
                start: 7001,
                ..P::default()
            },
        );
        for _ in 0..20 {
            s.poll();
        }
        t.procs.lock().unwrap().remove(&5000);
        t.procs.lock().unwrap().get_mut(&5001).unwrap().ppid = 1;
        for _ in 0..5 {
            s.poll();
        }
        t.procs.lock().unwrap().remove(&10);
        let ended = s.finish();
        (t, ended, n.load(Ordering::SeqCst))
    }

    #[test]
    fn many_idle_children_do_not_starve_the_descent() {
        for decoys in [0, 10, 62, 70, 100] {
            let (t, ended, said) = late_double_fork(decoys);
            assert!(!t.alive(5001), "{decoys}: the grandchild survived");
            assert!(ended && said == 0, "{decoys}: ended={ended} said={said}");
        }
    }

    /// Past what a poll can look at the sweep says so rather than calling itself complete.
    #[test]
    fn a_poll_that_ran_out_of_budget_is_said_at_the_end() {
        let (t, ended, said) = late_double_fork(3000);
        assert!(
            !t.alive(5001) || (!ended && said == 1),
            "ended={ended} said={said}"
        );
        assert!(!ended && said == 1, "ended={ended} said={said}");
    }

    /// Before a kill the process is looked at again: another process under the pid, or one that
    /// cannot be looked at, is not killed.
    #[test]
    fn a_process_is_verified_before_it_is_killed() {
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
        let mut s = sweep(&t, None);
        t.procs.lock().unwrap().remove(&10);
        s.pass();
        assert!(s.seen.contains_key(&20));
        // the process went and another took its pid, with the mark's text in its environment
        t.procs.lock().unwrap().remove(&20);
        t.add(
            20,
            P {
                ppid: 0,
                start: 99,
                env: marked(),
                ..P::default()
            },
        );
        t.info_fails.lock().unwrap().insert(20);
        s.limit = Duration::from_millis(100);
        assert!(!s.finish());
        assert!(
            t.alive(20),
            "a process that cannot be looked at is not killed"
        );
        t.info_fails.lock().unwrap().clear();
        s.seen.insert(20, 8);
        s.limit = Duration::from_secs(2);
        // the old one is not this one: the entry is dropped, and the marked one found anew
        assert!(s.finish());
        assert_eq!(t.killed.lock().unwrap().len(), 1);
    }

    /// A daemon with no mark, no pipe and no parent, found by its sandbox alone.
    #[test]
    fn a_daemon_with_nothing_but_its_sandbox_is_found_and_killed_and_others_are_left() {
        let t = Arc::new(Table::default());
        t.add(10, member(ME, 7));
        t.add(20, member(0, 8));
        // another run's process, a process with no sandbox, another app's sandbox
        t.add(
            30,
            P {
                ppid: 0,
                start: 9,
                ..P::default()
            },
        );
        let (hook, n) = counted();
        let (mut s, _pair_dir) = sweep_with_pair(&t, Some(hook));
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert!(!t.alive(20), "the member is killed");
        assert!(
            t.alive(30),
            "a process that is not a member is never touched"
        );
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    /// Union: each of the other signals still finds a process the pair does not (a run that
    /// started under no profile of ours would be marked and nothing else).
    #[test]
    fn the_pair_adds_to_the_other_signals_and_replaces_none() {
        let t = Arc::new(Table::default());
        t.add(10, member(ME, 7));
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
            21,
            P {
                ppid: 0,
                start: 9,
                pipes: vec![1005],
                ..P::default()
            },
        );
        t.add(22, member(0, 10));
        let (mut s, _pair_dir) = sweep_with_pair(&t, None);
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert!([20, 21, 22].iter().all(|p| !t.alive(*p)));
    }

    /// The positive control: a run's first process that never answers as a member means the
    /// identification does not work here, so "none found" is not an answer.
    #[test]
    fn a_first_process_that_is_not_identified_means_the_sweep_could_not_end_everything() {
        let t = Arc::new(Table::default());
        // not a member: no sandbox applied, or the check answers wrongly on this machine
        run_with_leader(&t);
        let (hook, n) = counted();
        let (mut s, _pair_dir) = sweep_with_pair(&t, Some(hook));
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1, "said once");
    }

    /// The wrapper is not a member until it has applied the profile: a later poll is the control.
    #[test]
    fn the_control_waits_for_the_first_process_to_take_its_sandbox() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        let (mut s, _pair_dir) = sweep_with_pair(&t, None);
        s.poll();
        assert!(!s.controlled);
        t.procs.lock().unwrap().get_mut(&10).unwrap().member = true;
        s.poll();
        assert!(s.controlled);
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
    }

    /// A run with no pair (not a Python run) needs no control.
    #[test]
    fn a_run_without_a_pair_has_no_control() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        let mut s = sweep(&t, None);
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
    }

    /// `sandbox_check` failing is never read as "no process": the sweep cannot settle, says so
    /// (the caller marks the chat's folder), and kills nothing it could not look at.
    #[test]
    fn a_failing_sandbox_check_is_not_ended_and_says_so() {
        let t = Arc::new(Table::default());
        t.add(10, member(ME, 7));
        t.add(20, member(0, 8));
        t.pair_fails.store(usize::MAX, Ordering::SeqCst);
        let (hook, n) = counted();
        let (mut s, _pair_dir) = sweep_with_pair(&t, Some(hook));
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(
            t.alive(20),
            "a process nothing could identify is not killed"
        );
    }

    /// One failed look is looked at again: two clean looks in a row still end the sweep.
    #[test]
    fn a_failed_check_that_recovers_still_ends_the_sweep() {
        let t = Arc::new(Table::default());
        t.add(10, member(ME, 7));
        t.add(20, member(0, 8));
        let (mut s, _pair_dir) = sweep_with_pair(&t, None);
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        t.pair_fails.store(1, Ordering::SeqCst);
        assert!(s.finish());
        assert!(!t.alive(20));
    }

    /// The kill rechecks the start time: a pid that another process took after the look is left.
    #[test]
    fn a_member_whose_pid_was_taken_by_another_process_is_not_killed() {
        let t = Arc::new(Table::default());
        t.add(10, member(ME, 7));
        t.add(20, member(0, 8));
        let (mut s, _pair_dir) = sweep_with_pair(&t, None);
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        s.seen.insert(20, 8);
        // the daemon ends and an unrelated process takes its pid
        t.procs.lock().unwrap().remove(&20);
        t.add(
            20,
            P {
                ppid: 1,
                start: 99,
                ..P::default()
            },
        );
        assert!(s.finish());
        assert!(t.alive(20));
        assert!(t.killed.lock().unwrap().is_empty());
    }

    /// The pair answers by its path: one removed (or replaced) after the control passed answers
    /// "no" for every process, which is not "none left".
    #[test]
    fn a_pair_that_was_removed_or_replaced_under_a_live_run_is_not_ended() {
        for case in ["remove readable", "replace readable", "remove denied"] {
            let t = Arc::new(Table::default());
            t.kernel_rule.store(true, Ordering::SeqCst);
            t.add(10, member(ME, 7));
            t.add(20, member(0, 8));
            // a process with no sandbox at all
            t.add(
                30,
                P {
                    ppid: 0,
                    start: 9,
                    ..P::default()
                },
            );
            let (hook, n) = counted();
            let (mut s, _dir) = sweep_with_pair(&t, Some(hook));
            s.poll();
            assert!(s.controlled);
            let pair = s.pair.clone().unwrap();
            match case {
                "remove denied" => std::fs::remove_file(&pair.denied).unwrap(),
                _ => std::fs::remove_file(&pair.readable).unwrap(),
            }
            if case == "replace readable" {
                std::fs::write(&pair.readable, "x").unwrap();
            }
            t.procs.lock().unwrap().remove(&10);
            assert!(!s.finish(), "{case}");
            assert_eq!(n.load(Ordering::SeqCst), 1, "{case}");
            assert!(t.alive(30), "{case}: a stranger was ended");
        }
    }

    /// The denied file goes missing while the readable one stays: the kernel then answers
    /// "denied" for that path for every process, so every process with no sandbox answers like a
    /// member. The negative control (this app is no member, the pair is the files made) stops the
    /// pair from naming any of them: none is ended, none is adopted for being the child of one,
    /// and the sweep is not ended.
    #[test]
    fn a_pair_without_its_denied_file_names_no_stranger_and_ends_none() {
        for control_fails in [false, true] {
            let t = Arc::new(Table::default());
            t.kernel_rule.store(true, Ordering::SeqCst);
            t.control_fails.store(control_fails, Ordering::SeqCst);
            t.add(10, member(ME, 7));
            // two strangers, one the child of the other, and none with a sandbox
            t.add(
                30,
                P {
                    ppid: 0,
                    start: 9,
                    ..P::default()
                },
            );
            t.add(
                31,
                P {
                    ppid: 30,
                    start: 10,
                    ..P::default()
                },
            );
            let (hook, n) = counted();
            let (mut s, dir) = sweep_with_pair(&t, Some(hook));
            s.poll();
            std::fs::remove_file(&s.pair.as_ref().unwrap().denied).unwrap();
            t.procs.lock().unwrap().remove(&10);
            assert!(!s.finish(), "control_fails={control_fails}");
            assert!(
                t.alive(30) && t.alive(31) && t.killed.lock().unwrap().is_empty(),
                "a stranger was ended (control_fails={control_fails})"
            );
            assert!(s.seen.is_empty() && s.pair_lost);
            assert_eq!(n.load(Ordering::SeqCst), 1);
            drop(dir);
        }
    }

    /// Only a process of the run satisfies the positive control: a stranger that answers as a
    /// member in the machine-wide scan does not, so a run whose own process is never one says it
    /// could not end everything.
    #[test]
    fn a_stranger_answering_as_a_member_never_satisfies_the_positive_control() {
        let t = Arc::new(Table::default());
        // the run's first process is never a member; a stranger on the machine answers as one
        run_with_leader(&t);
        t.add(30, member(0, 9));
        let (hook, n) = counted();
        let (mut s, _dir) = sweep_with_pair(&t, Some(hook));
        s.poll();
        t.procs.lock().unwrap().remove(&10);
        assert!(!s.finish());
        assert!(!s.controlled);
        assert_eq!(n.load(Ordering::SeqCst), 1);
    }

    /// A first process that took its sandbox and ended between two polls is never seen as a
    /// member; a process the other signals found is, and that is the control.
    #[test]
    fn a_member_found_by_descent_is_the_control_when_the_first_process_was_never_seen_as_one() {
        let t = Arc::new(Table::default());
        run_with_leader(&t);
        // a child of the run's process, a member
        t.add(20, member(10, 8));
        let (hook, n) = counted();
        let (mut s, _dir) = sweep_with_pair(&t, Some(hook));
        // (the first poll sees the child, the next asks it)
        s.poll();
        s.poll();
        assert!(s.controlled);
        t.procs.lock().unwrap().remove(&10);
        assert!(s.finish());
        assert_eq!(n.load(Ordering::SeqCst), 0);
    }

    /// The real kernel and the pair alone: the table the sweep sees has no parent links, no pipe
    /// holders and no environments, so a daemon that left its session, cleared its environment,
    /// closed its descriptors and lost its parent is found only by its sandbox.
    #[cfg(target_os = "macos")]
    mod real {
        use super::*;
        use crate::ipc::peer::SystemProcesses;
        use std::process::{Command, Stdio};

        /// The real table with the three other signals blinded. `allowed`: when set, a kill of any
        /// other process is refused and recorded (a test that must never end a stranger).
        struct PairOnly {
            sys: SystemProcesses,
            allowed: Option<Vec<u32>>,
            refused: Mutex<Vec<u32>>,
        }

        impl PairOnly {
            fn new() -> Self {
                PairOnly {
                    sys: SystemProcesses,
                    allowed: None,
                    refused: Mutex::new(Vec::new()),
                }
            }
            fn only_killing(allowed: Vec<u32>) -> Self {
                PairOnly {
                    allowed: Some(allowed),
                    ..PairOnly::new()
                }
            }
        }

        impl Processes for PairOnly {
            fn start_time(&self, pid: u32) -> Option<u64> {
                self.sys.start_time(pid)
            }
            fn parent(&self, pid: u32) -> Option<u32> {
                self.sys.parent(pid)
            }
            fn exe(&self, pid: u32) -> Option<PathBuf> {
                self.sys.exe(pid)
            }
            fn list(&self) -> Look<Vec<u32>> {
                self.sys.list()
            }
            fn info(&self, pid: u32) -> Look<Info> {
                // (no parent: nothing is a child of anything)
                match self.sys.info(pid) {
                    Look::Found(i) => Look::Found(Info { ppid: 0, ..i }),
                    Look::Gone => Look::Gone,
                    Look::Failed => Look::Failed,
                }
            }
            fn children(&self, _: u32) -> Look<Vec<u32>> {
                Look::Found(Vec::new())
            }
            fn pipe_ends(&self, _: u32) -> Look<Vec<(i32, u64)>> {
                Look::Found(Vec::new())
            }
            fn has_env(&self, _: u32, _: &str) -> Look<bool> {
                Look::Found(false)
            }
            fn in_pair(&self, pid: u32, pair: &SandboxPair) -> Look<bool> {
                self.sys.in_pair(pid, pair)
            }
            fn kill(&self, pid: u32) {
                match &self.allowed {
                    Some(own) if !own.contains(&pid) => self.refused.lock().unwrap().push(pid),
                    _ => self.sys.kill(pid),
                }
            }
            fn uid(&self) -> u32 {
                self.sys.uid()
            }
        }

        fn sandboxed(pair: &SandboxPair, program: &str, args: &[&str]) -> Command {
            let profile = crate::process_run::testkit::deny_profile(pair);
            let mut cmd = Command::new("/usr/bin/sandbox-exec");
            cmd.args(["-p", &profile, program])
                .args(args)
                .env_clear()
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            cmd
        }

        #[test]
        fn a_daemon_that_shed_everything_but_its_sandbox_is_found_by_the_pair_alone() {
            let dir = tempfile::tempdir().unwrap();
            let dir = dir.path().canonicalize().unwrap();
            let pair = SandboxPair::make(&dir.join("pair")).unwrap();
            let log = dir.join("log");
            let program = crate::process_run::testkit::perl_daemon(&log);
            // a process with no sandbox, and one of another run's sandbox, which are never touched
            let mut plain = Command::new("/bin/sleep")
                .arg("120")
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let other_dir = dir.join("other");
            std::fs::create_dir(&other_dir).unwrap();
            let other_pair = SandboxPair::make(&other_dir).unwrap();
            let mut other = sandboxed(&other_pair, "/bin/sleep", &["120"])
                .spawn()
                .unwrap();
            let mut leader = sandboxed(&pair, "/usr/bin/perl", &["-e", &program])
                .spawn()
                .unwrap();
            let (hook, said) = counted();
            let mut sweep = Sweep::new(
                Arc::new(PairOnly::new()),
                "no-process-has-this".into(),
                leader.id(),
                &[],
                Some(pair),
                Some(hook),
            );
            sweep.limit = Duration::from_secs(20);
            // (the run: polled until its first process is over; a loaded machine takes its time)
            let until = Instant::now() + Duration::from_secs(60);
            while leader.try_wait().unwrap().is_none() && Instant::now() < until {
                sweep.poll();
                std::thread::sleep(Duration::from_millis(2));
            }
            assert!(leader.try_wait().unwrap().is_some(), "the run never ended");
            let ended = sweep.finish();
            let size = |p: &std::path::Path| std::fs::metadata(p).map_or(0, |m| m.len());
            let at_end = size(&log);
            std::thread::sleep(Duration::from_millis(600));
            let grew = size(&log) > at_end;
            let (plain_alive, other_alive) = (
                plain.try_wait().unwrap().is_none(),
                other.try_wait().unwrap().is_none(),
            );
            // (these two are the test's own children)
            plain.kill().unwrap();
            other.kill().unwrap();
            plain.wait().unwrap();
            other.wait().unwrap();
            assert!(at_end > 0, "the daemon never wrote");
            assert!(ended && !grew, "ended={ended} grew={grew}");
            assert_eq!(said.load(Ordering::SeqCst), 0);
            assert!(plain_alive, "a process with no sandbox was killed");
            assert!(other_alive, "another run's process was killed");
        }

        /// The kernel's own answer to a pair whose denied file is gone: every process with no
        /// sandbox reads like a member of it. A process of this test with no sandbox must live,
        /// and the sweep must say it could not end everything. (Kills of anything but the test's
        /// own sandboxed process are refused and counted, so even a bug ends no stranger.)
        #[test]
        fn a_pair_whose_denied_file_is_gone_ends_no_process_with_no_sandbox() {
            let dir = tempfile::tempdir().unwrap();
            let dir = dir.path().canonicalize().unwrap();
            let pair = SandboxPair::make(&dir.join("pair")).unwrap();
            let denied = pair.denied.clone();
            let mut plain = Command::new("/bin/sleep")
                .arg("120")
                .stdin(Stdio::null())
                .spawn()
                .unwrap();
            let mut leader = sandboxed(&pair, "/bin/sleep", &["120"]).spawn().unwrap();
            let procs = Arc::new(PairOnly::only_killing(vec![leader.id()]));
            let (hook, said) = counted();
            let mut sweep = Sweep::new(
                procs.clone(),
                "no-process-has-this".into(),
                leader.id(),
                &[],
                Some(pair),
                Some(hook),
            );
            sweep.limit = Duration::from_secs(10);
            // (the leader takes its sandbox: the positive control)
            let until = Instant::now() + Duration::from_secs(20);
            while !sweep.controlled && Instant::now() < until {
                sweep.poll();
                std::thread::sleep(Duration::from_millis(10));
            }
            let controlled = sweep.controlled;
            std::fs::remove_file(&denied).unwrap();
            let ended = sweep.finish();
            let plain_alive = plain.try_wait().unwrap().is_none();
            // (these two are the test's own children)
            plain.kill().unwrap();
            leader.kill().unwrap();
            plain.wait().unwrap();
            leader.wait().unwrap();
            assert!(controlled, "the leader never answered as a member");
            assert!(!ended, "a lost pair said the run was ended");
            assert!(plain_alive, "a process with no sandbox was killed");
            assert!(
                procs.refused.lock().unwrap().is_empty(),
                "the sweep tried to end a stranger"
            );
            assert_eq!(said.load(Ordering::SeqCst), 1);
        }
    }
}
