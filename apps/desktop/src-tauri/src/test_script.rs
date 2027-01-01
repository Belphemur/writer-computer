//! The one owner of the programs tests write and run: a fake `claude`, `docker`, `git-lfs` or `gh`.
//!
//! A program start is not free everywhere. A Mac with endpoint security software starts about four
//! programs a second **for the whole machine**, however many threads ask, so every start a fake
//! makes delays every other test (and lane) in the queue. Therefore:
//!
//! - [`write_program`] is how a test makes an executable. It also saves macOS's `/bin/sh` detour.
//!   A test that writes one itself fails now and then on Linux ([`write_executable`] says why);
//!   [`tests::only_this_file_writes_programs`] finds it.
//! - A fake uses what the shell has built in (`read`, `case`, `${x#y}`, `: > file`),
//!   not `cat`, `sed`, `touch`, `dirname` or `grep`.
//! - A fake that waits for its test uses a [`Gate`], never `while ...; do sleep 0.1; done`: that
//!   loop starts a program on every turn, and when its test dies it goes on for days.
//! - A fake that hangs until it is killed runs [`HANG`].
//!
//! [`tests::no_fake_polls_with_sleep`] finds the usual shape of such a loop, written on one line; no
//! test looks for a fake that hangs in another way.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

/// How long a test waits for something that will happen, before it says that it did not. A limit on
/// a hang, not on speed: on a machine that runs the whole suite a fake's few program starts take
/// half a minute. What must not be waited for (a background `sleep`) lasts longer: [`HANG`].
pub(crate) const PATIENCE: std::time::Duration = std::time::Duration::from_secs(120);

/// The shell command of a fake that never answers: one program, killed with the shell it replaces,
/// and over by itself when nothing kills it. Longer than any limit a test waits for.
pub(crate) const HANG: &str = "exec sleep 300";

/// Writes `body` to `path` as an executable program (its folder must be there).
pub(crate) fn write_program(path: &Path, body: &str) {
    write_executable(path, &direct_shell(body, cfg!(target_os = "macos")));
}

/// [`write_program`] for a script whose text is what the test is about: written as it is. A program
/// that is there is replaced whole: what starts it meanwhile gets the old one or the new one.
///
/// On Linux a program that any process holds open for writing does not start (`ETXTBSY`), and a
/// program another test starts at this moment holds what this process has open until its own
/// `exec`. So there this process never opens the file for writing: a child writes it, and is gone.
pub(crate) fn write_executable(path: &Path, text: &str) {
    let new = path.with_file_name(format!("{}.new", uuid::Uuid::new_v4().simple()));
    if cfg!(target_os = "linux") {
        write_by_a_child(&new, text);
    } else {
        std::fs::write(&new, text).unwrap();
    }
    std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::rename(&new, path).unwrap();
}

fn write_by_a_child(path: &Path, text: &str) {
    let mut tee = Command::new("tee");
    tee.arg(path).stdin(Stdio::piped()).stdout(Stdio::null());
    let mut child = tee.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(text.as_bytes()).unwrap();
    drop(stdin);
    assert!(child.wait().unwrap().success(), "write {}", path.display());
}

/// A new folder `dir` with programs that only fail: what a test puts first on a `PATH` in place of
/// the user's own `names`.
pub(crate) fn write_failing(dir: &Path, names: &[&str]) {
    std::fs::create_dir(dir).unwrap();
    for name in names {
        write_program(&dir.join(name), "#!/bin/sh\nexit 1\n");
    }
}

/// On macOS `/bin/sh` is a small program that starts `/bin/bash` in POSIX mode: two starts for one
/// script. The script names bash itself there, with the mode and the `echo` that `sh` has, and with
/// `-p`: like `sh`, it then reads no startup file (`BASH_ENV`) before it is in that mode.
fn direct_shell(body: &str, macos: bool) -> String {
    match body.strip_prefix("#!/bin/sh\n") {
        Some(rest) if macos => {
            format!("#!/bin/bash -p\nset -o posix; shopt -s xpg_echo\n{rest}")
        }
        _ => body.to_string(),
    }
}

/// Whether `program` is on the `PATH`, found without starting it.
pub(crate) fn installed(program: &str) -> bool {
    on_path(program).is_some()
}

/// Are OpenSSH's programs here, for a test of a server's own SSH? A test on a computer without them has
/// nothing to do; on CI that would be a test that passes and looks at nothing, so there it fails.
pub(crate) fn openssh() -> bool {
    let missing: Vec<&str> = ["ssh-keygen", "ssh-agent", "ssh-add"]
        .into_iter()
        .filter(|p| !installed(p))
        .collect();
    assert!(
        missing.is_empty() || std::env::var_os("CI").is_none(),
        "CI has no {missing:?}: these tests must not be skipped there"
    );
    missing.is_empty()
}

fn on_path(program: &str) -> Option<PathBuf> {
    let dirs: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH")?).collect();
    crate::plugin_env::which_in(program, &dirs).unwrap()
}

/// The installed `git`. macOS's `/usr/bin/git` is a stub that finds and starts the real one, two
/// starts for one command: it is asked where that is, once.
pub(crate) fn git() -> Command {
    match git_dir() {
        Some(dir) => Command::new(dir.join("git")),
        None => Command::new("git"),
    }
}

/// The folder of [`git`].
pub(crate) fn git_dir() -> Option<&'static Path> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let found = on_path("git")?;
        let stub = cfg!(target_os = "macos") && found == Path::new("/usr/bin/git");
        let real = stub.then(|| {
            let out = Command::new("/usr/bin/xcrun")
                .args(["--find", "git"])
                .output();
            out.ok()
                .filter(|o| o.status.success())
                .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim()))
        });
        let git = real.flatten().unwrap_or(found);
        git.parent().map(Path::to_path_buf)
    })
    .as_deref()
}

/// A place where a fake waits until its test lets it go: a named pipe. Waiting starts no program,
/// ends the moment the gate opens, and ends with the test's process, however that ends. (One window
/// is left: a test killed in the microseconds between a fake's `kill -0` and its open of the pipe
/// leaves that fake waiting.)
pub(crate) struct Gate {
    path: PathBuf,
    /// Both ends, so that opening the gate never blocks and what was let through is kept for a
    /// fake that comes later.
    pipe: File,
}

impl Gate {
    pub(crate) fn new(path: PathBuf) -> Gate {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        // SAFETY: a NUL-terminated path that lives through the call
        let made = unsafe { libc::mkfifo(name.as_ptr(), 0o600) };
        assert_eq!(made, 0, "mkfifo: {}", std::io::Error::last_os_error());
        let pipe = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&path)
            .unwrap();
        Gate { path, pipe }
    }

    /// The shell command that waits here. It fails when the test is gone.
    pub(crate) fn wait(&self) -> String {
        format!(
            "{{ kill -0 {} 2>/dev/null && read -r _ < {}; }}",
            std::process::id(),
            crate::agent::shell_gate::quote(&self.path.to_string_lossy())
        )
    }

    /// Lets one waiting fake (or the next one that comes) through.
    pub(crate) fn let_one_through(&self) {
        (&self.pipe).write_all(b"\n").unwrap();
    }

    /// Shut again: what was let through and not used is taken back.
    pub(crate) fn close(&self) {
        use std::io::Read;
        while (&self.pipe).read(&mut [0u8; 64]).is_ok_and(|n| n > 0) {}
    }

    /// Lets every fake through from here on (as many as a test can start).
    pub(crate) fn open(&self) {
        (&self.pipe).write_all(&[b'\n'; 64]).unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn a_program_runs_with_sh_semantics_and_names_the_shell_directly_on_macos() {
        let sh = "#!/bin/sh\necho a\n";
        assert_eq!(direct_shell(sh, false), sh);
        assert_eq!(
            direct_shell(sh, true),
            "#!/bin/bash -p\nset -o posix; shopt -s xpg_echo\necho a\n"
        );
        for other in [
            "#!/bin/bash\n:\n",
            "#!/bin/sh -e\n:\n",
            "#!/usr/bin/env node\n",
        ] {
            assert_eq!(direct_shell(other, true), other);
        }
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("p");
        let startup = dir.path().join("startup");
        std::fs::write(&startup, "echo noise\n").unwrap();
        let printed = |body: &str| {
            write_program(&program, &format!("#!/bin/sh\n{body}\n"));
            let mut cmd = Command::new(&program);
            cmd.arg("c").env("BASH_ENV", &startup);
            cmd.output().unwrap().stdout
        };
        assert_eq!(printed("printf 'a\\nb %s\\n' \"$1\""), b"a\nb c\n");
        // what `echo` does with a backslash is the system's `sh`'s own choice; on macOS it expands it
        if cfg!(target_os = "macos") {
            assert_eq!(printed("echo 'a\\nb' \"$1\""), b"a\nb c\n");
        }
    }

    /// Tests write programs and start them at the same time: each starts. (Linux only, where a
    /// program that somebody holds open for writing does not start; 800 starts cost minutes on a
    /// Mac.) On a slow machine it ends after the starts of 20 seconds.
    #[test]
    fn a_program_starts_while_other_tests_start_theirs() {
        if !cfg!(target_os = "linux") {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let end = Instant::now() + Duration::from_secs(20);
        let start = |t: usize, i: usize| {
            let path = dir.path().join(format!("{t}-{i}"));
            write_program(&path, "#!/bin/sh\n:\n");
            let started = Command::new(&path).stdin(Stdio::null()).status();
            started.map(drop).map_err(|e| format!("{e:?}"))
        };
        let starts: Vec<Result<(), String>> = std::thread::scope(|s| {
            let of = |t| {
                let in_time = move |_: &usize| Instant::now() < end;
                move || {
                    let turns = (0..100).take_while(in_time);
                    turns.map(|i| start(t, i)).collect::<Vec<_>>()
                }
            };
            let threads: Vec<_> = (0..8).map(|t| s.spawn(of(t))).collect();
            let done = threads.into_iter().map(|t| t.join().unwrap());
            done.flatten().collect()
        });
        let mut failed = std::collections::BTreeMap::new();
        for why in starts.iter().filter_map(|r| r.as_ref().err()) {
            *failed.entry(why).or_insert(0) += 1;
        }
        let all = starts.len();
        assert!(failed.is_empty(), "of {all} starts failed: {failed:?}");
    }

    #[test]
    fn a_program_a_child_writes_is_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("it's a program");
        write_by_a_child(&path, "#!/bin/sh\n: \\n %s\n");
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "#!/bin/sh\n: \\n %s\n");
    }

    /// Runs `script` and returns the child once it said it is there.
    fn waiting(dir: &Path, script: &str) -> std::process::Child {
        use std::io::Read;
        let program = dir.join("fake");
        write_program(&program, &format!("#!/bin/sh\necho x\n{script}\n"));
        let mut child = Command::new(&program)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = [0u8; 2];
        let out = child.stdout.as_mut().unwrap();
        out.read_exact(&mut said).unwrap();
        child
    }

    fn ends_within(child: &mut std::process::Child, limit: Duration) -> bool {
        let until = Instant::now() + limit;
        while Instant::now() < until {
            if child.try_wait().unwrap().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = child.kill();
        let _ = child.wait();
        false
    }

    #[test]
    fn a_gate_holds_a_fake_until_it_opens_and_keeps_what_came_early() {
        let dir = tempfile::tempdir().unwrap();
        let gate = Gate::new(dir.path().join("it's go"));
        let mut child = waiting(dir.path(), &format!("{0}\n{0}\nexit 7", gate.wait()));
        gate.let_one_through();
        assert!(!ends_within_without_kill(&mut child));
        gate.let_one_through();
        assert!(ends_within(&mut child, Duration::from_secs(20)));
        assert_eq!(child.wait().unwrap().code(), Some(7));
        // shut again: what was left open does not count
        gate.open();
        gate.close();
        let mut child = waiting(dir.path(), &gate.wait());
        assert!(!ends_within_without_kill(&mut child));
        // opened before anyone waits
        gate.open();
        assert!(ends_within(&mut child, Duration::from_secs(20)));
        let mut late = waiting(dir.path(), &format!("{0}\n{0}\nexit 7", gate.wait()));
        assert!(ends_within(&mut late, Duration::from_secs(20)));
    }

    fn ends_within_without_kill(child: &mut std::process::Child) -> bool {
        std::thread::sleep(Duration::from_millis(300));
        child.try_wait().unwrap().is_some()
    }

    /// The pipe a test holds closes with its process, killed or not: what waits there ends. A
    /// fake that comes to the gate of a test that is gone does not wait at all.
    #[test]
    fn a_fake_at_a_gate_ends_with_its_test() {
        let dir = tempfile::tempdir().unwrap();
        let gate = Gate::new(dir.path().join("go"));
        let mut child = waiting(dir.path(), &gate.wait());
        assert!(!ends_within_without_kill(&mut child));
        drop(gate); // what the system does to a killed test's descriptors
        assert!(ends_within(&mut child, Duration::from_secs(20)));

        let gate = Gate::new(dir.path().join("again"));
        let mut gone = Command::new("/usr/bin/true").spawn().unwrap();
        gone.wait().unwrap();
        let of_the_dead = gate.wait().replace(
            &format!("kill -0 {}", std::process::id()),
            &format!("kill -0 {}", gone.id()),
        );
        drop(gate); // the pipe is still there with nobody at its other end
        let mut child = waiting(dir.path(), &of_the_dead);
        assert!(ends_within(&mut child, Duration::from_secs(20)));
    }

    /// A loop around `sleep` in a fake starts a program per turn and outlives a killed test (one
    /// was found running after three days). A bounded loop (`for i in ...`) is fine.
    #[test]
    fn no_fake_polls_with_sleep() {
        let mut found = Vec::new();
        for (path, text) in sources() {
            let polls = text.lines().enumerate();
            let polls = polls.filter(|(_, l)| polls_with_sleep(l));
            found.extend(polls.map(|(i, _)| format!("{}:{}", path.display(), i + 1)));
        }
        assert!(found.is_empty(), "wait at a Gate or run HANG: {found:?}");
    }

    /// Every Rust file but this one.
    fn sources() -> Vec<(PathBuf, String)> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut found = Vec::new();
        let mut dirs = vec![
            root.join("src"),
            root.join("tests"),
            root.join("../features"),
        ];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|x| x == "rs")
                    && !path.ends_with("src/test_script.rs")
                {
                    let text = std::fs::read_to_string(&path).unwrap();
                    found.push((path, text));
                }
            }
        }
        found
    }

    /// A program a test writes itself does not always start on Linux: see [`write_executable`].
    /// What is found is the usual shape, a script's text in the write or an executable mode given
    /// right after it.
    #[test]
    fn only_this_file_writes_programs() {
        let mut found = Vec::new();
        for (path, text) in sources() {
            let lines = writes_of_programs(&text);
            found.extend(lines.iter().map(|l| format!("{}:{l}", path.display())));
        }
        assert!(found.is_empty(), "use write_program: {found:?}");
    }

    /// The lines where `text` writes a file that is a program.
    fn writes_of_programs(text: &str) -> Vec<usize> {
        let found = text.match_indices("fs::write(").filter(|(at, call)| {
            let rest = &text[at + call.len()..];
            let Some((write, after)) = rest.split_once(";\n") else {
                return false;
            };
            let after = after.trim_start();
            let after = match after.split_once(";\n") {
                Some((first, next)) if first.starts_with("use ") => next.trim_start(),
                _ => after,
            };
            let next = after.split(";\n").next().unwrap_or_default();
            let executable =
                next.contains("fs::set_permissions(") && next.contains("from_mode(0o7");
            write.contains("\"#!/") || executable
        });
        found
            .map(|(at, _)| text[..at].matches('\n').count() + 1)
            .collect()
    }

    #[test]
    fn a_written_program_is_told_from_another_file() {
        let program = "\nfs::write(&p, \"#!/bin/sh\\n\").unwrap();\n";
        let raw = "fs::write(\n  &p,\n  format!(\n    r#\"#!/bin/sh\nx\"#),\n).unwrap();\n";
        let by_mode = "fs::write(&p, text).unwrap();\n  use x::PermissionsExt;\n  \
            fs::set_permissions(&p, Permissions::from_mode(0o700)).unwrap();\n";
        assert_eq!(writes_of_programs(program), [2]);
        assert_eq!(writes_of_programs(raw), [1]);
        assert_eq!(writes_of_programs(by_mode), [1]);
        for other in [
            "fs::write(&p, \"x\").unwrap();\nlet s = \"#!/bin/sh\";\n",
            &by_mode.replace("0o700", "0o644"),
        ] {
            assert_eq!(writes_of_programs(other), [0usize; 0], "{other}");
        }
    }

    fn polls_with_sleep(line: &str) -> bool {
        ["while ", "until "].iter().any(|word| {
            line.split_once(word)
                .and_then(|(_, rest)| rest.split_once("; do "))
                .is_some_and(|(_, body)| body.trim_start().starts_with("sleep "))
        })
    }

    #[test]
    fn a_poll_is_told_from_a_bounded_loop() {
        assert!(polls_with_sleep("x; while [ ! -e go ]; do sleep 0.1; done"));
        assert!(polls_with_sleep("hang() { while :; do sleep 0.1; done; }"));
        assert!(!polls_with_sleep(
            "for i in $(seq 1 9); do [ -s f ] && break; sleep 0.05; done"
        ));
    }
}
