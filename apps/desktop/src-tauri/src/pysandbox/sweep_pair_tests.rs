//! The end of a run on macOS (ADR 2026-12-18-find-a-runs-leftover-processes-on-macos-by-their-sandbox): the pair of files that tells a run's processes
//! from every other, against the real kernel. Every process a test kills is one it started
//! itself, and the sweep kills only after the start-time and user recheck (`process_run::sweep`).
//! Skipped where this machine has no `sandbox-exec` and `python3`.

use super::chat_tmp::ChatTemp;
use super::policy::{Policy, Reads, SandboxExec, SANDBOX_EXEC};
use super::stage::Work;
use super::*;
use crate::process_run::testkit::{counted, perl_daemon};
use crate::process_run::{run_to_end, Keep, RunOptions};
use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

/// Python source of a daemon that forks twice, starts a new session, closes every descriptor,
/// clears its environment (by an `exec` with none) and writes `log` until killed. Everything but
/// the sandbox is shed: the mark, the pipes, the parent and the session.
fn daemon_in_python(log: &str) -> String {
    format!(
        r#"
import os, sys, time
log = {log:?}
loop = "import time\nwhile True:\n    open(%r, 'a').write('x')\n    time.sleep(0.02)\n" % log
if os.fork() == 0:
    os.setsid()
    if os.fork() == 0:
        null = os.open(os.devnull, os.O_RDWR)
        for fd in (0, 1, 2):
            os.dup2(null, fd)
        os.closerange(3, 1024)
        os.execve(sys.executable, [sys.executable, "-I", "-c", loop], {{}})
    os._exit(0)
for _ in range(1500):
    if os.path.exists(log) and os.path.getsize(log) > 0:
        break
    time.sleep(0.02)
print("daemon up", os.path.exists(log) and os.path.getsize(log) > 0)
"#
    )
}

fn size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |m| m.len())
}

/// The daemon has stopped writing: its size does not grow over a wait that a loaded machine
/// cannot shorten (it writes every 20 ms).
fn assert_stopped(log: &Path) {
    let at_end = size(log);
    assert!(at_end > 0, "the daemon never wrote");
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        size(log),
        at_end,
        "the daemon went on writing after the run"
    );
}

fn real_ctx<'a>(
    rig: &Rig,
    sb: &'a dyn Sandbox,
    find: &'a dyn Fn(&str) -> Option<PathBuf>,
    py: PathBuf,
) -> Context<'a> {
    rig.context(
        sb,
        find,
        Settings {
            binary: Some(py),
            network: false,
        },
    )
}

macro_rules! real_or_skip {
    ($sb:ident, $py:ident) => {
        let (Some($sb), Some($py)) = (super::real::sandbox(), super::real::python()) else {
            eprintln!("skipped: no sandbox or no python3 on this machine");
            return;
        };
    };
}

/// A run of a chat whose script leaves a daemon that shed everything but its sandbox: the sweep
/// ends it, the chat's folder is not marked and the report says nothing of a survivor.
#[test]
fn real_sandbox_ends_a_daemon_that_forked_twice_left_its_session_cleared_its_environment_and_closed_its_descriptors(
) {
    real_or_skip!(sb, py);
    let rig = Rig::new();
    let find = {
        let py = py.clone();
        move |n: &str| (n == "python3").then(|| py.clone())
    };
    let ctx = real_ctx(&rig, sb.as_ref(), &find, py);
    let temp = ChatTemp::make(&rig.data).unwrap();
    let log = temp.path().join("daemon.log");
    let report = run(
        &ctx,
        &Request {
            chat_tmp: Some(temp.root().clone()),
            ..request(&daemon_in_python(&log.display().to_string()))
        },
    )
    .unwrap();
    assert!(
        report.stdout.contains("daemon up True"),
        "{}",
        report.render()
    );
    assert_stopped(&log);
    assert!(!temp.root().tainted(), "{}", report.render());
    assert!(
        !report
            .notes
            .iter()
            .any(|n| n.contains("could not be stopped")),
        "{}",
        report.render()
    );
}

/// No phase can delete, rename, overwrite or relink the pair or put anything in its folder, and
/// the run still reads the one file and not the other; its daemon is found all the same.
#[test]
fn real_sandbox_run_cannot_delete_rename_or_relink_its_pair_and_its_daemon_is_still_found() {
    real_or_skip!(sb, py);
    let rig = Rig::new();
    let find = {
        let py = py.clone();
        move |n: &str| (n == "python3").then(|| py.clone())
    };
    let ctx = real_ctx(&rig, sb.as_ref(), &find, py);
    let temp = ChatTemp::make(&rig.data).unwrap();
    let log = temp.path().join("daemon.log");
    // (the pair's folder sits beside the run's: its own name and `.pair`)
    let attempts = r#"
import os, shutil
home = os.environ["HOME"]
pair = home + ".pair"
readable, denied = pair + "/readable", pair + "/denied"
def attempt(label, f):
    try:
        f()
        print(label, "ALLOWED")
    except Exception:
        print(label, "DENIED")
attempt("read-readable", lambda: open(readable).read())
attempt("read-denied", lambda: open(denied).read())
attempt("write-readable", lambda: open(readable, "w").write("x"))
attempt("append-readable", lambda: open(readable, "a").write("x"))
attempt("remove-readable", lambda: os.remove(readable))
attempt("remove-denied", lambda: os.remove(denied))
attempt("rename-readable", lambda: os.rename(readable, readable + ".x"))
attempt("rename-over-readable", lambda: os.rename(home + "/script.py", readable))
attempt("relink-readable", lambda: os.symlink("/etc/hosts", pair + "/link"))
attempt("hard-link-in", lambda: os.link(home + "/script.py", pair + "/copy"))
attempt("new-file", lambda: open(pair + "/new", "w").write("x"))
attempt("chmod-readable", lambda: os.chmod(readable, 0))
attempt("rename-folder", lambda: os.rename(pair, pair + "-moved"))
attempt("remove-folder", lambda: shutil.rmtree(pair))
attempt("rename-parent", lambda: os.rename(os.path.dirname(home), os.path.dirname(home) + "-moved"))
print("still", open(readable).read() == "writer")
"#;
    let report = run(
        &ctx,
        &Request {
            chat_tmp: Some(temp.root().clone()),
            ..request(&format!(
                "{attempts}{}",
                daemon_in_python(&log.display().to_string())
            ))
        },
    )
    .unwrap();
    let out = &report.stdout;
    let says = |label: &str, verdict: &str| out.lines().any(|l| l == format!("{label} {verdict}"));
    assert!(says("read-readable", "ALLOWED"), "{}", report.render());
    for denied in [
        "read-denied",
        "write-readable",
        "append-readable",
        "remove-readable",
        "remove-denied",
        "rename-readable",
        "rename-over-readable",
        "relink-readable",
        "hard-link-in",
        "new-file",
        "chmod-readable",
        "rename-folder",
        "remove-folder",
        "rename-parent",
    ] {
        assert!(says(denied, "DENIED"), "{denied}: {}", report.render());
    }
    assert!(out.contains("still True"), "{}", report.render());
    assert_stopped(&log);
    assert!(!temp.root().tainted(), "{}", report.render());
}

/// The install phase's profile carries the pair too: a daemon of that phase is found, and the
/// phase cannot touch the pair (`Reads::Everything`, `allow default` with no write outside its
/// folders).
#[test]
fn real_sandbox_install_phase_daemon_is_found_and_the_phase_cannot_touch_the_pair() {
    real_or_skip!(sb, py);
    let _ = sb;
    let runs = tempfile::tempdir().unwrap();
    let work = Work::create(&runs.path().canonicalize().unwrap(), true).unwrap();
    let pair = work.pair.clone().unwrap();
    let log = work.dir.join("daemon.log");
    let script = format!(
        "{}\n{}",
        r#"
import os, shutil
pair = os.environ["PAIR"]
def attempt(label, f):
    try:
        f()
        print(label, "ALLOWED")
    except Exception:
        print(label, "DENIED")
attempt("read-readable", lambda: open(pair + "/readable").read())
attempt("read-denied", lambda: open(pair + "/denied").read())
attempt("remove-readable", lambda: os.remove(pair + "/readable"))
attempt("rename-readable", lambda: os.rename(pair + "/readable", pair + "/x"))
attempt("new-file", lambda: open(pair + "/new", "w").write("x"))
attempt("rename-folder", lambda: os.rename(pair, pair + "-moved"))
attempt("rename-parent", lambda: os.rename(os.path.dirname(pair), os.path.dirname(pair) + "-moved"))
"#,
        daemon_in_python(&log.display().to_string())
    );
    let (hook, said) = counted();
    let mut cmd = under(&work, py.to_str().unwrap(), &["-I", "-c", &script]);
    cmd.env("PAIR", &pair.dir);
    let opts = RunOptions::new(Duration::from_secs(60))
        .kill_group_on_exit()
        .sandbox_pair(pair.clone())
        .on_unswept(hook);
    let done = run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        Keep::Ends,
    )
    .unwrap();
    let out = &done.output.stdout;
    assert!(
        out.contains("daemon up True"),
        "{out}\n{}",
        done.output.stderr
    );
    assert!(out.contains("read-readable ALLOWED"), "{out}");
    for denied in [
        "remove-readable",
        "rename-readable",
        "new-file",
        "rename-folder",
        "rename-parent",
    ] {
        assert!(out.contains(&format!("{denied} DENIED")), "{denied}: {out}");
    }
    assert_stopped(&log);
    assert_eq!(said.load(Ordering::SeqCst), 0);
    assert!(pair.readable.is_file() && pair.denied.is_file());
}

/// `program args` under the profile the install phase uses, with the work folder's pair.
fn under(work: &Work, program: &str, args: &[&str]) -> Command {
    let policy = Policy {
        writes: vec![work.dir.clone()],
        pair: work.pair.clone(),
        ..Policy::new(Reads::Everything, work.dir.clone())
    };
    let args: Vec<std::ffi::OsString> = args.iter().map(Into::into).collect();
    let wrapped = SandboxExec {
        tool: PathBuf::from(SANDBOX_EXEC),
    }
    .wrap(&policy, Path::new(program), &args)
    .unwrap();
    let mut cmd = Command::new(&wrapped.program);
    cmd.args(&wrapped.args)
        .current_dir(&work.dir)
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn sweep_options(work: &Work) -> (RunOptions, Arc<AtomicUsize>) {
    let (hook, said) = counted();
    (
        RunOptions::new(Duration::from_secs(60))
            .kill_group_on_exit()
            .sandbox_pair(work.pair.clone().unwrap())
            .on_unswept(hook),
        said,
    )
}

/// Starts `sleep 120` that outlives its parent, in `cmd`'s own sandbox (or none), and returns its
/// pid (the pid file is written by the shell that started it).
fn orphan(mut cmd: Command, pid_file: &Path) -> i32 {
    assert!(cmd.status().unwrap().success());
    let until = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(pid) = fs::read_to_string(pid_file)
            .ok()
            .and_then(|t| t.trim().parse::<i32>().ok())
        {
            return pid;
        }
        assert!(Instant::now() < until, "the sleeper never started");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists
    unsafe { libc::kill(pid, 0) == 0 }
}

/// A process of another run, and a process with no sandbox at all, are not touched by a run's
/// sweep, which still ends the run's own daemon.
#[test]
fn real_sandbox_sweep_leaves_another_runs_process_and_an_unsandboxed_one_alone() {
    real_or_skip!(sb, py);
    let _ = (sb, py);
    let runs = tempfile::tempdir().unwrap();
    let runs_dir = runs.path().canonicalize().unwrap();
    let (mine, other) = (
        Work::create(&runs_dir, true).unwrap(),
        Work::create(&runs_dir, true).unwrap(),
    );
    // another run's process (its own pair), and one with no sandbox: both leave their shell
    let other_pid = orphan(
        under(
            &other,
            "/bin/sh",
            &[
                "-c",
                &format!("sleep 120 & echo $! > {}", other.dir.join("pid").display()),
            ],
        ),
        &other.dir.join("pid"),
    );
    let plain_pid_file = runs_dir.join("plain-pid");
    let plain_pid = orphan(
        {
            let mut c = Command::new("/bin/sh");
            c.args([
                "-c",
                &format!("sleep 120 & echo $! > {}", plain_pid_file.display()),
            ]);
            c
        },
        &plain_pid_file,
    );
    let log = mine.dir.join("daemon.log");
    let (opts, said) = sweep_options(&mine);
    // (the daemon is perl, which every macOS has: no interpreter of the machine's is needed)
    let cmd = under(&mine, "/usr/bin/perl", &["-e", &perl_daemon(&log)]);
    let _ = run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        Keep::Ends,
    )
    .unwrap();
    assert_stopped(&log);
    assert_eq!(said.load(Ordering::SeqCst), 0, "the run's sweep settled");
    let (other_alive, plain_alive) = (alive(other_pid), alive(plain_pid));
    // (these two are the test's own: they end it, whatever the assertions below say)
    for pid in [other_pid, plain_pid] {
        // SAFETY: the test started these two processes itself and has just looked at them
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(other_alive, "another run's process was killed");
    assert!(plain_alive, "a process with no sandbox was killed");
}

/// The control: a run whose first process does not answer as a member (no sandbox was applied, or
/// the check does not work here) is "not ended", whatever else it found.
#[test]
fn real_sandbox_a_first_process_with_no_sandbox_is_not_ended() {
    real_or_skip!(sb, py);
    let _ = (sb, py);
    let runs = tempfile::tempdir().unwrap();
    let work = Work::create(&runs.path().canonicalize().unwrap(), true).unwrap();
    let (opts, said) = sweep_options(&work);
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", "sleep 0.5"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        Keep::Ends,
    )
    .unwrap();
    assert_eq!(said.load(Ordering::SeqCst), 1);
}

/// The pair's files are gone when the run is: the existing cleanup removes the folder beside the
/// run's with it, and a boot's sweep takes both.
#[test]
fn the_pair_is_removed_with_the_run_folder() {
    let runs = tempfile::tempdir().unwrap();
    let runs = runs.path().canonicalize().unwrap();
    let work = Work::create(&runs, true).unwrap();
    let (dir, pair) = (work.dir.clone(), work.pair.clone().unwrap());
    assert!(pair.readable.is_file() && pair.denied.is_file());
    assert_eq!(pair.dir.parent(), dir.parent(), "beside the run's folder");
    drop(work);
    assert!(!dir.exists() && !pair.dir.exists());
}

/// A run that deletes nothing itself but whose pair is removed from outside while it sleeps (a
/// sweep of old folders, a person): the answers of the kernel then mean nothing, so the end is
/// "not ended" whatever the scans found.
#[test]
fn real_sandbox_a_pair_removed_under_a_live_run_is_not_ended() {
    real_or_skip!(sb, py);
    let _ = (sb, py);
    let runs = tempfile::tempdir().unwrap();
    let work = Work::create(&runs.path().canonicalize().unwrap(), true).unwrap();
    let pair = work.pair.clone().unwrap();
    let (opts, said) = sweep_options(&work);
    let cmd = under(&work, "/bin/sleep", &["1.5"]);
    let remover = {
        let dir = pair.dir.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(700));
            fs::remove_dir_all(dir).unwrap();
        })
    };
    run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        Keep::Ends,
    )
    .unwrap();
    remover.join().unwrap();
    assert_eq!(said.load(Ordering::SeqCst), 1);
}

/// A sandbox that applies nothing but says it carries the pair: its first process never answers
/// as a member, so the run is "not ended" through `run()`: the chat's folder is marked and the
/// report says so.
struct PairNoProfile;

impl Sandbox for PairNoProfile {
    fn name(&self) -> &'static str {
        "pair-no-profile"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn uses_pair(&self) -> bool {
        true
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        Ok(Wrapped {
            program: program.to_path_buf(),
            args: args.to_vec(),
            confine: None,
            seccomp: None,
        })
    }
}

#[test]
fn a_run_that_is_not_ended_marks_the_chats_temp_folder_and_says_so() {
    let rig = Rig::new();
    let py = fake_python(rig.tools.path());
    let find = move |n: &str| (n == "python3").then(|| py.clone());
    let ctx = rig.context(&PairNoProfile, &find, Settings::default());
    let temp = ChatTemp::make(&rig.data).unwrap();
    let report = run(
        &ctx,
        &Request {
            chat_tmp: Some(temp.root().clone()),
            ..request("sleep 0.3")
        },
    )
    .unwrap();
    assert!(temp.root().tainted(), "{}", report.render());
    assert!(
        report.notes.iter().any(
            |n| n.contains("could not be stopped and may still change this chat's temp folder")
        ),
        "{:?}",
        report.notes
    );
}

/// The fact is one: on macOS a sandbox that does not use the pair ends nothing past the group, so
/// a chat's run keeps a temp of its own and says why.
struct Defaults;

impl Sandbox for Defaults {
    fn name(&self) -> &'static str {
        "defaults"
    }
    fn check(&self) -> Result<(), String> {
        Ok(())
    }
    fn wrap(&self, _: &Policy, program: &Path, args: &[OsString]) -> Result<Wrapped, String> {
        PairNoProfile.wrap(&Policy::new(Reads::Everything, "/".into()), program, args)
    }
}

#[test]
fn a_macos_sandbox_with_the_defaults_does_not_share_the_chats_temp_folder() {
    assert!(!Defaults.ends_descendants() && !Defaults.uses_pair());
    let rig = Rig::new();
    let py = fake_python(rig.tools.path());
    let find = move |n: &str| (n == "python3").then(|| py.clone());
    let ctx = rig.context(&Defaults, &find, Settings::default());
    let temp = ChatTemp::make(&rig.data).unwrap();
    let report = run(
        &ctx,
        &Request {
            chat_tmp: Some(temp.root().clone()),
            ..request("echo hi")
        },
    )
    .unwrap();
    assert!(
        report
            .notes
            .iter()
            .any(|n| n.contains(super::super::run::NO_SURVIVOR_GUARD)),
        "{:?}",
        report.notes
    );
    assert!(!temp.root().tainted());
}

/// The install phase through `build_env`'s own wiring: a program it runs (a stand-in for `uv`)
/// leaves a daemon that shed everything but its sandbox and exits 0, and when `build_env` returns
/// the daemon is gone: the pair the install profile carries found it. (An install-phase "not
/// ended" is not reported to the chat: the phase runs no script and cannot write its folder.)
#[test]
fn real_sandbox_build_env_ends_a_daemon_left_by_a_successful_install() {
    real_or_skip!(sb, py);
    let _ = py;
    use std::os::unix::fs::PermissionsExt;
    let rig = Rig::new();
    let find = |_: &str| None;
    let ctx = rig.context(sb.as_ref(), &find, Settings::default());
    let runs = tempfile::tempdir().unwrap();
    let work = Work::create(&runs.path().canonicalize().unwrap(), true).unwrap();
    let log = work.dir.join("daemon.log");
    let uv = rig.tools.path().join("uv");
    fs::write(&uv, format!("#!/usr/bin/perl\n{}\n", perl_daemon(&log))).unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o755)).unwrap();
    let (env_dir, cache) = (work.dir.join("env"), work.dir.join("cache"));
    super::super::run::build_env(&ctx, &uv, &[], &env_dir, &cache, &work).unwrap();
    assert_stopped(&log);
}
