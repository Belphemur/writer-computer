//! The one bounded process runner: start a prepared [`Command`] through the owning scope's
//! [`Spawner`] (so turning the feature off kills it), optionally feed it text on stdin, read its
//! piped stdout and stderr up to a cap, and wait for it to end, for the timeout, or until the
//! scope stops. `git`, `gh` (`git/transport.rs`) and the fixed `claude` probes and chat-title call
//! (`agent/binary.rs`) all run here; callers only build the command (program, environment, cwd,
//! which pipes). Nothing here names `std::process::Child` or logs anything.

#[cfg(any(target_os = "macos", test))]
mod sweep;

use crate::features::scope::{ScopedChild, Spawner};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// The limit of a program that should answer at once, `limit` in the app. A test build waits ten
/// times as long: a machine that runs the whole suite starts a process late.
pub(crate) fn answer_limit(limit: Duration) -> Duration {
    if cfg!(test) {
        limit * 10
    } else {
        limit
    }
}

/// `cmd`, and what it starts, inherits the open file `fd`, which is close-on-exec for every other
/// child. The caller keeps it open until `cmd` has been spawned.
#[cfg(unix)]
pub(crate) fn inherit(cmd: &mut Command, fd: std::os::fd::RawFd) {
    use std::os::unix::process::CommandExt;
    // SAFETY: one `fcntl(2)` between fork and exec. It changes the child's own table only.
    unsafe {
        cmd.pre_exec(move || match libc::fcntl(fd, libc::F_SETFD, 0) {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// A crash of `cmd`, or of what it starts, writes no memory to a file.
#[cfg(unix)]
pub(crate) fn no_core_dump(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: one `setrlimit(2)` between fork and exec, of the child itself.
    unsafe {
        cmd.pre_exec(move || match libc::setrlimit(libc::RLIMIT_CORE, &none) {
            -1 => Err(std::io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
}

/// Per-stream output cap when the caller names none.
pub const DEFAULT_MAX_OUT: u64 = 4 << 20;

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl Output {
    pub fn ok(&self) -> bool {
        self.code == Some(0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// The program is not installed.
    Absent,
    Timeout,
    /// The scope stopped (the feature was turned off or the app quits).
    Cancelled,
    Io(String),
}

/// How one run is bounded.
#[derive(Debug, Clone)]
pub struct RunOptions {
    pub timeout: Duration,
    /// `timeout` bounds the silence, not the run: it counts from the last byte read of a piped
    /// stream ([`Self::while_printing`]).
    pub while_printing: bool,
    /// Written to stdin, then stdin is closed.
    pub stdin: Option<Vec<u8>>,
    /// At most this many bytes are kept of each of stdout and stderr.
    pub max_out: u64,
    /// Kill the child's whole process group when the child exits by itself, so a background
    /// process it left behind (`sleep 60 &`) cannot outlive the run or hold its pipes open.
    /// Off for `git` and the like, whose helpers may be meant to stay.
    pub kill_group_on_exit: bool,
    /// Called with the child's pid right after it is spawned (git's credential vouch records it).
    pub on_spawn: Option<SpawnHook>,
    /// Called when a run that asked for [`Self::kill_group_on_exit`] ended and a process of it
    /// could not be ended (macOS, `sweep`): the caller says what that costs. Never on a run whose
    /// every process ended.
    pub on_unswept: Option<UnsweptHook>,
}

/// The sweep of a run's processes, where the system has one: macOS. Elsewhere there is none (an
/// uninhabited type, never started), so the run loop is the same on every system.
#[cfg(target_os = "macos")]
mod os_sweep {
    use super::*;
    use std::sync::Arc;
    pub type Sweeper = sweep::Sweep;

    /// The run's mark, which every process of its tree inherits (set in `cmd`'s environment).
    pub fn mark(cmd: &mut Command, opts: &RunOptions) -> Option<String> {
        opts.kill_group_on_exit.then(|| {
            let mark = uuid::Uuid::new_v4().simple().to_string();
            cmd.env(sweep::MARK_ENV, &mark);
            mark
        })
    }

    pub fn start(
        child: &ScopedChild,
        mark: Option<String>,
        keep: Keep,
        unswept: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Option<Sweeper> {
        use std::os::fd::AsRawFd;
        let mark = mark?;
        // The sweep holds the pipes' read ends open to trust their numbers (`sweep`). A head-only
        // run stops reading at its cap and relies on the pipe closing (the child's next write
        // meets a closed pipe): holding it would leave the child blocked on a full one. So it is
        // swept by descent and the mark, without the pipe signal.
        let outputs: Vec<i32> = if keep == Keep::Head {
            Vec::new()
        } else {
            [
                child.stdout_fd().map(|f| f.as_raw_fd()),
                child.stderr_fd().map(|f| f.as_raw_fd()),
            ]
            .into_iter()
            .flatten()
            .collect()
        };
        Some(sweep::Sweep::new(
            Arc::new(crate::ipc::peer::SystemProcesses),
            mark,
            child.id(),
            &outputs,
            unswept,
        ))
    }
}

#[cfg(not(target_os = "macos"))]
mod os_sweep {
    use super::*;
    use std::sync::Arc;

    /// No sweep on this system: never made.
    pub enum Sweeper {}

    impl Sweeper {
        pub fn poll(&mut self) {
            match *self {}
        }
        pub fn finish(&mut self) -> bool {
            match *self {}
        }
    }

    pub fn mark(_: &mut Command, _: &RunOptions) -> Option<String> {
        None
    }

    /// The hook is the sweep's to call, and there is no sweep: it is never called here.
    pub fn start(
        _: &ScopedChild,
        _: Option<String>,
        _: Keep,
        _unswept: Option<Arc<dyn Fn() + Send + Sync>>,
    ) -> Option<Sweeper> {
        None
    }
}

/// A callback for [`RunOptions::on_unswept`].
#[derive(Clone)]
pub struct UnsweptHook(pub std::sync::Arc<dyn Fn() + Send + Sync>);

impl std::fmt::Debug for UnsweptHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UnsweptHook")
    }
}

/// A callback for [`RunOptions::on_spawn`].
#[derive(Clone)]
pub struct SpawnHook(pub std::sync::Arc<dyn Fn(u32) + Send + Sync>);

impl std::fmt::Debug for SpawnHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SpawnHook")
    }
}

impl RunOptions {
    pub fn new(timeout: Duration) -> Self {
        Self {
            timeout,
            while_printing: false,
            stdin: None,
            max_out: DEFAULT_MAX_OUT,
            kill_group_on_exit: false,
            on_spawn: None,
            on_unswept: None,
        }
    }

    /// The run goes on for as long as it prints, and ends once it has printed nothing for the
    /// timeout. For a run whose length nobody can know (a download) and that the user can stop.
    pub fn while_printing(mut self) -> Self {
        self.while_printing = true;
        self
    }

    /// Is a run that began `elapsed` ago, and last printed `printed` after it began, over its limit?
    fn is_over(&self, elapsed: Duration, printed: Duration) -> bool {
        let since = if self.while_printing {
            printed
        } else {
            Duration::ZERO
        };
        elapsed > since + self.timeout
    }

    pub fn stdin(mut self, text: impl Into<String>) -> Self {
        self.stdin = Some(text.into().into_bytes());
        self
    }

    /// Like [`RunOptions::stdin`] with exact bytes (a commit message that is not UTF-8).
    pub fn stdin_bytes(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }

    pub fn max_out(mut self, bytes: u64) -> Self {
        self.max_out = bytes;
        self
    }

    pub fn kill_group_on_exit(mut self) -> Self {
        self.kill_group_on_exit = true;
        self
    }

    /// `hook` runs when a process of the run could not be ended with it ([`Self::on_unswept`]).
    pub fn on_unswept(mut self, hook: std::sync::Arc<dyn Fn() + Send + Sync>) -> Self {
        self.on_unswept = Some(UnsweptHook(hook));
        self
    }

    /// `hook` runs with the child's pid as soon as it is spawned.
    pub fn on_spawn(mut self, hook: std::sync::Arc<dyn Fn(u32) + Send + Sync>) -> Self {
        self.on_spawn = Some(SpawnHook(hook));
        self
    }
}

impl From<Duration> for RunOptions {
    fn from(timeout: Duration) -> Self {
        Self::new(timeout)
    }
}

/// How much of a stream [`run_to_end`] keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Keep {
    /// The first `RunOptions::max_out` bytes; the reader then stops, so a child that goes on
    /// writing meets a closed pipe (what [`run`] does).
    Head,
    /// The first and the last `RunOptions::max_out / 2` bytes, with a note where the middle was
    /// cut; the pipe is drained to its end, so the child is never blocked by it. For output a
    /// person or a model reads, where the end (a traceback) matters as much as the start.
    Ends,
}

/// What [`run_to_end`] reports: the output, whether the timeout ended the run, and how many bytes
/// [`Keep::Ends`] cut from the middle of the streams.
#[derive(Debug)]
pub struct Finished {
    pub output: Output,
    pub timed_out: bool,
    pub cut: u64,
    /// The two streams as bytes, with where each was cut, for a caller that must work on them
    /// before they are decoded (the secret scrubber: a lossy decode shifts the join).
    pub raw: [Kept; 2],
}

/// One stream as kept: its first bytes, its last bytes and how many were cut between them.
/// Without a cut `tail` is empty and `head` is everything (`read_kept` guarantees it).
#[derive(Debug, Default, Clone)]
pub struct Kept {
    pub head: Vec<u8>,
    pub tail: Vec<u8>,
    pub cut: u64,
}

impl Kept {
    fn text(&self) -> String {
        let mut all = self.head.clone();
        all.extend_from_slice(&self.tail);
        String::from_utf8_lossy(&all).into_owned()
    }
}

/// Has the child exited, without reaping it? Its process group id stays reserved until it is
/// reaped, so the group can be signalled with no risk of hitting a reused id.
#[cfg(unix)]
fn exited_unreaped(pid: u32) -> bool {
    // SAFETY: `waitid` with WNOWAIT only reads the state of a child of this process into `info`.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        let r = libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            &mut info,
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        #[cfg(target_os = "linux")]
        let waited = info.si_pid();
        #[cfg(not(target_os = "linux"))]
        let waited = info.si_pid;
        r == 0 && waited != 0
    }
}

#[cfg(not(unix))]
fn exited_unreaped(_: u32) -> bool {
    false
}

/// A pipe that notes when it last gave something, in milliseconds since `start`.
struct Noted<R> {
    pipe: R,
    start: Instant,
    last: Arc<AtomicU64>,
}

impl<R: Read> Read for Noted<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.pipe.read(buf)?;
        if n > 0 {
            let now = self.start.elapsed().as_millis() as u64;
            self.last.fetch_max(now, Ordering::Relaxed);
        }
        Ok(n)
    }
}

/// One stream's reader: the kept bytes and the number of bytes left out.
pub(crate) fn read_kept(pipe: &mut dyn Read, keep: Keep, cap: u64) -> Kept {
    if keep == Keep::Head {
        let mut buf = Vec::new();
        let _ = pipe.take(cap).read_to_end(&mut buf);
        return Kept {
            head: buf,
            ..Kept::default()
        };
    }
    let half = (cap / 2) as usize;
    let (mut head, mut tail) = (Vec::new(), std::collections::VecDeque::<u8>::new());
    let (mut cut, mut chunk) = (0u64, [0u8; 8192]);
    loop {
        let n = match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        let room = half.saturating_sub(head.len()).min(n);
        head.extend_from_slice(&chunk[..room]);
        tail.extend(&chunk[room..n]);
        let excess = tail.len().saturating_sub(half);
        tail.drain(..excess);
        cut += excess as u64;
    }
    let mut tail: Vec<u8> = tail.into_iter().collect();
    if cut == 0 {
        // nothing was cut: the stream is one contiguous buffer, not a head and a tail (a value
        // that straddles the half-way byte must be found whole)
        head.append(&mut tail);
    }
    Kept { head, tail, cut }
}

/// [`run`] to its end, with the choice of what to keep ([`Keep`]) and the output of a run the
/// timeout ended (the whole group is killed first). `Ends` keeps the cut's position out of the
/// text: the caller says that it cut, from [`Finished::cut`].
pub fn run_to_end(
    spawner: &Spawner,
    mut cmd: Command,
    opts: &RunOptions,
    keep: Keep,
) -> Result<Finished, RunError> {
    if opts.stdin.is_some() {
        cmd.stdin(Stdio::piped());
    }
    // the run's mark: every process of its tree inherits it (`sweep`)
    let mark = os_sweep::mark(&mut cmd, opts);
    let mut child: ScopedChild = match spawner.process(&mut cmd) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(RunError::Absent),
        Err(_) if spawner.token().is_cancelled() => return Err(RunError::Cancelled),
        Err(e) => return Err(RunError::Io(e.kind().to_string())),
    };
    if let Some(SpawnHook(hook)) = &opts.on_spawn {
        hook(child.id());
    }
    // no process of the run survives its end (macOS: `sweep`; bubblewrap's PID namespace ends
    // with the run, Landlock alone gets the group kill): the same steps on every system, the
    // sweep itself exists on macOS only (`os_sweep`)
    let mut sweep = os_sweep::start(
        &child,
        mark,
        keep,
        opts.on_unswept.as_ref().map(|h| h.0.clone()),
    );
    if let (Some(text), Some(mut si)) = (opts.stdin.clone(), child.take_stdin()) {
        // on a thread: a child that never reads must not outlive the timeout; one that exits
        // early closes the pipe and its exit status tells the story
        let fed = spawner.spawn("run-stdin", move |_| {
            let _ = si.write_all(&text);
        });
        if fed.is_err() {
            child.kill();
            return Err(RunError::Cancelled);
        }
    }
    let (tx, rx) = mpsc::channel::<(bool, Kept)>();
    let cap = opts.max_out;
    let start = Instant::now();
    let printed = Arc::new(AtomicU64::new(0));
    let drain = |is_err: bool, pipe: Box<dyn Read + Send>| {
        let tx = tx.clone();
        let mut pipe = Noted {
            pipe,
            start,
            last: Arc::clone(&printed),
        };
        spawner.spawn("run-io", move |_| {
            let _ = tx.send((is_err, read_kept(&mut pipe, keep, cap)));
        })
    };
    let mut pending = 0;
    if let Some(out) = child.take_stdout() {
        if drain(false, Box::new(out)).is_err() {
            child.kill();
            return Err(RunError::Cancelled);
        }
        pending += 1;
    }
    if let Some(err) = child.take_stderr() {
        if drain(true, Box::new(err)).is_err() {
            child.kill();
            return Err(RunError::Cancelled);
        }
        pending += 1;
    }
    drop(tx);
    // only where something is polled (macOS, a run that is swept) the wait is short
    let sweeping = cfg!(target_os = "macos") && opts.kill_group_on_exit;
    let mut timed_out = false;
    let mut last_poll = Instant::now();
    let status = loop {
        if let Some(s) = sweep.as_mut() {
            if last_poll.elapsed() >= Duration::from_millis(2) {
                s.poll();
                last_poll = Instant::now();
            }
        }
        if opts.kill_group_on_exit && exited_unreaped(child.id()) {
            // kills the group's leftovers, then reaps (the exit status is kept)
            child.kill();
        }
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {}
            Err(e) => return Err(RunError::Io(e.kind().to_string())),
        }
        if spawner.token().is_cancelled() {
            child.kill();
            return Err(RunError::Cancelled);
        }
        let printed = Duration::from_millis(printed.load(Ordering::Relaxed));
        if opts.is_over(start.elapsed(), printed) {
            child.kill();
            timed_out = true;
            break None;
        }
        // (a run swept at its end is looked at every couple of milliseconds)
        std::thread::sleep(Duration::from_millis(if sweeping { 2 } else { 10 }));
    };
    if let Some(s) = sweep.as_mut() {
        s.finish();
    }
    if !timed_out && spawner.token().is_cancelled() {
        // the scope stopped and killed the child's group under us
        return Err(RunError::Cancelled);
    }
    if timed_out && keep == Keep::Head {
        // `run`'s callers get no output from a timeout: do not wait for pipes a grandchild may
        // hold open
        return Ok(Finished {
            output: Output {
                code: None,
                stdout: String::new(),
                stderr: String::new(),
            },
            timed_out,
            cut: 0,
            raw: [Kept::default(), Kept::default()],
        });
    }
    let wait = Duration::from_secs(if timed_out { 2 } else { 5 });
    let mut raw = [Kept::default(), Kept::default()];
    for _ in 0..pending {
        match rx.recv_timeout(wait) {
            Ok((is_err, k)) => raw[usize::from(is_err)] = k,
            Err(_) => break,
        }
    }
    let cut = raw[0].cut + raw[1].cut;
    Ok(Finished {
        output: Output {
            code: status.and_then(|s| s.code()),
            stdout: raw[0].text(),
            stderr: raw[1].text(),
        },
        timed_out,
        cut,
        raw,
    })
}

/// Runs `cmd` to its end, to `opts.timeout`, or until the scope stops (the whole process group is
/// killed then). Pipes the caller left as `Stdio::piped()` are drained; the others are ignored.
pub fn run(spawner: &Spawner, cmd: Command, opts: &RunOptions) -> Result<Output, RunError> {
    run_keeping(spawner, cmd, opts, Keep::Head)
}

/// [`run`] with the choice of what to keep: a run the timeout ended is [`RunError::Timeout`],
/// whatever it printed.
pub fn run_keeping(
    spawner: &Spawner,
    cmd: Command,
    opts: &RunOptions,
    keep: Keep,
) -> Result<Output, RunError> {
    match run_to_end(spawner, cmd, opts, keep)? {
        f if f.timed_out => Err(RunError::Timeout),
        f => Ok(f.output),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// `script` in the shell. On macOS that is bash itself: `/bin/sh` there starts it, a program
    /// more (`test_script`).
    fn sh(script: &str) -> Command {
        let shell = if cfg!(target_os = "macos") {
            "/bin/bash"
        } else {
            "/bin/sh"
        };
        let mut c = Command::new(shell);
        c.args(["-c", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        c
    }

    fn opts(ms: u64) -> RunOptions {
        RunOptions::new(Duration::from_millis(ms))
    }

    #[test]
    fn stdin_text_is_written_then_closed() {
        // `cat` only ends when stdin closes
        let out = run(
            &Spawner::detached(),
            sh("cat"),
            &opts(60_000).stdin("hello\nworld"),
        )
        .unwrap();
        assert!(out.ok());
        assert_eq!(out.stdout, "hello\nworld");
    }

    #[test]
    fn output_is_capped_per_stream_and_the_exit_code_kept() {
        let out = run(
            &Spawner::detached(),
            sh("printf aaaaaaaaaa; printf bbbbbbbbbb >&2; exit 3"),
            &opts(60_000).max_out(4),
        )
        .unwrap();
        assert_eq!(out.code, Some(3));
        assert_eq!(out.stdout, "aaaa");
        assert_eq!(out.stderr, "bbbb");
    }

    #[test]
    fn a_child_that_outlives_the_timeout_is_killed() {
        let t = Instant::now();
        let r = run(&Spawner::detached(), sh("sleep 30"), &opts(200));
        assert_eq!(r.unwrap_err(), RunError::Timeout);
        assert!(t.elapsed() < Duration::from_secs(25));
    }

    /// The time limit is the whole run's, or with `while_printing` the silence's: what the run
    /// printed is noted as it is read, on whichever stream.
    #[test]
    fn a_limit_is_the_whole_runs_or_its_silences() {
        let secs = Duration::from_secs;
        let whole = opts(10_000);
        let silence = opts(10_000).while_printing();
        for (elapsed, printed, over_whole, over_silence) in [
            (9, 0, false, false),
            (11, 0, true, true),
            (11, 5, true, false),
            (3600, 3595, true, false),
            (3600, 3580, true, true),
        ] {
            let (elapsed, printed) = (secs(elapsed), secs(printed));
            assert_eq!(whole.is_over(elapsed, printed), over_whole, "{elapsed:?}");
            assert_eq!(
                silence.is_over(elapsed, printed),
                over_silence,
                "{elapsed:?}"
            );
        }
        let start = Instant::now() - secs(7);
        let last = Arc::new(AtomicU64::new(0));
        let noted = |pipe: &'static [u8]| {
            let last = Arc::clone(&last);
            let mut noted = Noted { pipe, start, last };
            read_kept(&mut noted, Keep::Ends, 64);
            noted.last.load(Ordering::Relaxed)
        };
        assert_eq!(noted(b""), 0, "the end of a stream is no output");
        assert!(noted(b"layer 1\n") >= 7000);
    }

    #[test]
    fn a_child_that_never_reads_stdin_does_not_hang_the_run() {
        let big = "x".repeat(1 << 20);
        let r = run(&Spawner::detached(), sh("sleep 30"), &opts(200).stdin(big));
        assert_eq!(r.unwrap_err(), RunError::Timeout);
    }

    fn finished(script: &str, ms: u64, keep: Keep, max_out: u64, kill: bool) -> Finished {
        let mut o = opts(ms).max_out(max_out);
        o.kill_group_on_exit = kill;
        run_to_end(&Spawner::detached(), sh(script), &o, keep).unwrap()
    }

    #[test]
    fn ends_keeps_the_first_and_last_halves_and_counts_the_cut() {
        let f = finished(
            "printf 0123456789; printf abcdefghij",
            60_000,
            Keep::Ends,
            8,
            false,
        );
        assert_eq!(f.output.stdout, "0123ghij");
        assert_eq!(f.cut, 12);
        // under the cap nothing is cut
        let f = finished("printf hello", 60_000, Keep::Ends, 64, false);
        assert_eq!((f.output.stdout.as_str(), f.cut), ("hello", 0));
    }

    #[test]
    fn a_timed_out_run_with_ends_returns_what_it_printed() {
        let t = Instant::now();
        let f = finished("echo begun; sleep 60", 15_000, Keep::Ends, 64, false);
        assert!(f.timed_out && f.output.code.is_none());
        assert_eq!(f.output.stdout, "begun\n");
        assert!(t.elapsed() < Duration::from_secs(50));
        // `run_keeping` calls that a timeout, whatever it printed
        let script = "echo begun; sleep 30";
        let r = run_keeping(&Spawner::detached(), sh(script), &opts(300), Keep::Ends);
        assert_eq!(r.unwrap_err(), RunError::Timeout);
        // `run` keeps its old answer, at once
        let t = Instant::now();
        let r = run(
            &Spawner::detached(),
            sh("sleep 30 & echo x; sleep 30"),
            &opts(300),
        );
        assert_eq!(r.unwrap_err(), RunError::Timeout);
        assert!(t.elapsed() < Duration::from_secs(25));
    }

    #[cfg(unix)]
    #[test]
    fn a_background_child_does_not_outlive_a_run_that_asked_for_its_group_killed() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let script = format!("sleep 60 &\necho $! > {}\necho hi", pid_file.display());
        let t = Instant::now();
        let f = finished(&script, 50_000, Keep::Ends, 64, true);
        assert_eq!((f.output.code, f.output.stdout.as_str()), (Some(0), "hi\n"));
        assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        std::thread::sleep(Duration::from_millis(100));
        // SAFETY: signal 0 only asks whether the process exists
        assert_ne!(
            unsafe { libc::kill(pid, 0) },
            0,
            "the background child is alive"
        );
    }

    /// A script that starts a daemon which left the group (`setsid`), whose parent is gone (the
    /// child of launchd), and which keeps writing `log`; then `tail`.
    #[cfg(target_os = "macos")]
    fn with_daemon(log: &std::path::Path, tail: &str) -> String {
        format!(
            "perl -e 'use POSIX; if (!fork) {{ POSIX::setsid(); if (!fork) {{ for (1..3000) {{ open(F, q{{>>}}, q{{{log}}}); print F q{{x}}; close F; select(undef, undef, undef, 0.02); }} }} exit 0 }}'\nfor i in $(seq 1 200); do [ -s {log} ] && break; sleep 0.05; done\n{tail}",
            log = log.display()
        )
    }

    /// The daemon is a process of the run all the same: gone when the run ends, whether or not it
    /// kept its environment is the one thing a sweep cannot see.
    #[cfg(target_os = "macos")]
    fn assert_daemon_gone(log: &std::path::Path) {
        let size = || std::fs::metadata(log).map_or(0, |m| m.len());
        let at_end = size();
        assert!(at_end > 0, "the daemon never wrote");
        std::thread::sleep(Duration::from_millis(400));
        assert_eq!(size(), at_end, "the daemon went on writing after the run");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_setsid_grandchild_that_keeps_writing_is_gone_when_the_run_ends() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let f = finished(&with_daemon(&log, "echo hi"), 20_000, Keep::Ends, 64, true);
        assert_eq!(f.output.stdout, "hi\n");
        assert_daemon_gone(&log);
    }

    /// A daemon with no mark (`env -i`) that keeps the run's stdout is found by that pipe alone.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_daemon_without_the_mark_that_keeps_stdout_is_gone_when_the_run_ends() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let script = with_daemon(&log, "echo hi").replacen("perl", "env -i /usr/bin/perl", 1);
        let f = finished(&script, 50_000, Keep::Ends, 64, true);
        assert_eq!(f.output.stdout, "hi\n");
        assert_daemon_gone(&log);
    }

    /// The other ways a run ends: the timeout, and a Stop (the chat's token, which a dropped
    /// call and the chat's close fire too).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_setsid_grandchild_is_gone_when_the_run_times_out() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        // (the script waits for the daemon's first write, then sleeps past the timeout)
        let f = finished(&with_daemon(&log, "sleep 30"), 15_000, Keep::Ends, 64, true);
        assert!(f.timed_out);
        assert_daemon_gone(&log);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_setsid_grandchild_is_gone_when_the_run_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("log");
        let token = crate::features::scope::CancelToken::default();
        let stopper = token.clone();
        let watched = log.clone();
        let t = std::thread::spawn(move || {
            // Stop once the daemon is up and writing (a loaded machine starts it late), then a
            // moment more
            let until = Instant::now() + Duration::from_secs(20);
            while std::fs::metadata(&watched).map_or(0, |m| m.len()) == 0 && Instant::now() < until
            {
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(100));
            stopper.cancel();
        });
        let mut o = opts(20_000);
        o.kill_group_on_exit = true;
        let spawner = Spawner::detached().with_token(token);
        let r = run_to_end(&spawner, sh(&with_daemon(&log, "sleep 30")), &o, Keep::Ends);
        t.join().unwrap();
        assert_eq!(r.unwrap_err(), RunError::Cancelled);
        assert_daemon_gone(&log);
    }

    /// A head-only run stops reading at its cap: the sweep's held copy of the read end must not
    /// keep the pipe open, or a child writing past the cap blocks on a full pipe until the timeout
    /// instead of meeting a closed one.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_swept_head_only_run_does_not_stall_a_child_writing_past_the_cap() {
        let t = Instant::now();
        let f = finished("head -c 300000 /dev/zero", 60_000, Keep::Head, 4, true);
        assert!(!f.timed_out, "the child blocked on a pipe nobody reads");
        assert!(t.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn a_missing_program_is_absent() {
        let r = run(
            &Spawner::detached(),
            Command::new("/nonexistent/writer-test-program"),
            &opts(1000),
        );
        assert_eq!(r.unwrap_err(), RunError::Absent);
    }
}
