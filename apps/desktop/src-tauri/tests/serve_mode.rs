//! `writer serve` process-level check (SPECs/server-mode-spec.md 2.1): a real `writer serve`
//! process under a temp HOME creates nothing there, logs under `<data-dir>/logs/`, writes
//! `<data-dir>/control/health.json` (0600), answers `writer serve health`, and exits cleanly on
//! SIGTERM. Unix only (the `writer` launcher is a symlink).
#![cfg(unix)]

use serde_json::Value;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

struct Fixture {
    root: tempfile::TempDir,
    vault: PathBuf,
    data: PathBuf,
    home: PathBuf,
    tmp: PathBuf,
    writer: PathBuf,
}

fn fixture() -> Fixture {
    let root = tempfile::tempdir().unwrap();
    let base = root.path();
    let vault = base.join("vault");
    let data = base.join("data");
    let home = base.join("home");
    let tmp = base.join("tmp");
    let bin = base.join("bin");
    for dir in [&vault, &home, &tmp, &bin] {
        std::fs::create_dir_all(dir).unwrap();
    }
    // the launcher is the app binary under the name `writer` (main.rs multi-call dispatch)
    let writer = bin.join("writer");
    symlink(env!("CARGO_BIN_EXE_desktop"), &writer).unwrap();
    std::fs::write(vault.join("note.md"), "# Note\n\nSome text.\n").unwrap();
    Fixture {
        root,
        vault,
        data,
        home,
        tmp,
        writer,
    }
}

impl Fixture {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(&self.writer);
        cmd.args(args)
            .current_dir(self.root.path())
            .env("HOME", &self.home)
            .env("XDG_DATA_HOME", self.home.join(".local/share"))
            .env("XDG_CONFIG_HOME", self.home.join(".config"))
            .env("XDG_CACHE_HOME", self.home.join(".cache"))
            .env("TMPDIR", &self.tmp)
            .env_remove("WRITER_LOG")
            .env_remove("WRITER_VAULT")
            .env_remove("WRITER_INDEX_DIR")
            .env_remove("WRITER_APP_PATH")
            .env_remove("WRITER_LAUNCH_APP")
            .env_remove("APPIMAGE")
            .env_remove("ARGV0");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .unwrap()
    }

    fn home_entries(&self) -> Vec<String> {
        std::fs::read_dir(&self.home)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect()
    }
}

fn wait_for(timeout: Duration, what: &str, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_child(child: &mut Child, timeout: Duration) -> ExitStatus {
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            panic!("the host process did not exit");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn log_text(data: &Path) -> String {
    let mut files: Vec<PathBuf> = std::fs::read_dir(data.join("logs"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("writer.") && n.ends_with(".log"))
        })
        .collect();
    files.sort();
    assert!(
        !files.is_empty(),
        "the host log file exists under data-dir/logs"
    );
    files
        .iter()
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A skill of the current bundle in the data dir of a bare host: the pointer is written last.
fn bundled_skill(data: &Path) -> Option<PathBuf> {
    let parent = data.join("agent-skills");
    let pointer = std::fs::read(parent.join("writer-current.json")).ok()?;
    let pointer: Value = serde_json::from_slice(&pointer).ok()?;
    let folder = parent.join(pointer["folder"].as_str()?);
    Some(folder.join("skills/writer-cli/SKILL.md"))
}

/// The mounted key's descriptor as the image's start script hands it over: open for every child. The
/// file is locked by what is opened here, so the lock is free once no process has it any more, neither
/// the host nor one it started.
#[test]
fn a_running_server_and_its_children_do_not_have_the_mounted_keys_descriptor() {
    let fx = fixture();
    let key = fx.root.path().join("key");
    std::fs::write(&key, "a key\n").unwrap();
    let handed = std::fs::File::open(&key).unwrap();
    handed.lock().unwrap();
    let free = || std::fs::File::open(&key).unwrap().try_lock().is_ok();
    assert!(!free());
    let script = "exec 4<&0 </dev/null; exec \"$@\"";
    let mut cmd = fx.command(&[]);
    let mut sh = Command::new("/bin/sh");
    for (name, value) in cmd.get_envs() {
        match value {
            Some(value) => sh.env(name, value),
            None => sh.env_remove(name),
        };
    }
    cmd = sh;
    let mut child = cmd
        .current_dir(fx.root.path())
        .args(["-c", script, "sh"])
        .arg(&fx.writer)
        .args(["serve", "--listen", "127.0.0.1:0", "--git-key-fd", "4"])
        .arg("--vault")
        .arg(&fx.vault)
        .arg("--data-dir")
        .arg(&fx.data)
        .stdin(handed)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    drop(cmd); // it holds the file for another start
    let health = fx.data.join("control/health.json");
    wait_for(Duration::from_secs(60), "the host's health", || {
        assert!(child.try_wait().unwrap().is_none(), "the host runs");
        health.is_file()
    });
    let released = free();
    // SAFETY: a signal to the child this test started and has not waited for.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    wait_child(&mut child, Duration::from_secs(60));
    assert!(released, "somebody still has the key's descriptor");
}

#[test]
fn writer_serve_runs_health_logs_under_data_dir_and_stops_on_sigterm() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let canonical_vault = fx.vault.canonicalize().unwrap();
    let canonical_vault_str = canonical_vault.to_string_lossy().into_owned();

    // Before start: health fails, nothing is written under HOME.
    let before = fx.run(&["serve", "health", "--data-dir", &data_str]);
    assert!(!before.status.success());
    assert!(fx.home_entries().is_empty(), "{:?}", fx.home_entries());

    // `writer serve --help` documents the mode, its flags and honest phase status.
    let help = fx.run(&["serve", "--help"]);
    assert!(help.status.success());
    let text = String::from_utf8_lossy(&help.stdout);
    for needle in [
        "--vault",
        "--data-dir",
        "--listen",
        "health",
        "pair",
        "control channel",
    ] {
        assert!(text.contains(needle), "help lacks {needle}: {text}");
    }
    assert!(fx.home_entries().is_empty());

    // `writer serve pair` prints `<hostId> <fingerprint> <code>` and stores only the code hash.
    let pair = fx.run(&["serve", "pair", "--data-dir", &data_str]);
    assert!(pair.status.success(), "{pair:?}");
    let pair_line = String::from_utf8_lossy(&pair.stdout).trim().to_string();
    let fields: Vec<&str> = pair_line.split(' ').collect();
    assert_eq!(fields.len(), 3, "{pair_line}");
    assert_eq!(fields[0].len(), 32, "{pair_line}");
    assert_eq!(fields[1].len(), 64, "{pair_line}");
    assert_eq!(fields[2].len(), 17, "{pair_line}");
    let pairing_code = fields[2].to_string();
    let pairing_path = fx.data.join("control").join("pairing.json");
    assert!(pairing_path.is_file());
    let pairing_mode = std::fs::metadata(&pairing_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(pairing_mode, 0o600, "pairing.json is 0600");
    let pairing_doc: Value =
        serde_json::from_slice(&std::fs::read(&pairing_path).unwrap()).unwrap();
    assert_eq!(pairing_doc.as_object().unwrap().len(), 2, "{pairing_doc}");
    assert!(fx.home_entries().is_empty());

    let mut child = fx
        .command(&[
            "serve",
            "--vault",
            &vault_str,
            "--data-dir",
            &data_str,
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(fx.root.path().join("stderr")).unwrap())
        .spawn()
        .unwrap();
    let health_path = fx.data.join("control").join("health.json");
    wait_for(Duration::from_secs(20), "the health record", || {
        if health_path.exists() {
            return true;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("writer serve exited before writing health: {status:?}");
        }
        false
    });
    wait_for(Duration::from_secs(10), "health to accept", || {
        fx.run(&["serve", "health", "--data-dir", &data_str])
            .status
            .success()
    });

    let record: Value = serde_json::from_slice(&std::fs::read(&health_path).unwrap()).unwrap();
    assert_eq!(record["pid"], child.id());
    assert_eq!(record["vault"], canonical_vault_str);
    assert_eq!(record["vaultOpen"], true);
    let bound: std::net::SocketAddr = record["addr"]
        .as_str()
        .expect("the health record carries the bound address")
        .parse()
        .expect("the health record address parses");
    assert_eq!(bound.ip().to_string(), "127.0.0.1");
    assert_ne!(bound.port(), 0);
    // stderr says where it listens, what to do next and that the vault opened, and names no path
    let stderr_of = || std::fs::read_to_string(fx.root.path().join("stderr")).unwrap();
    wait_for(Duration::from_secs(5), "the vault line", || {
        stderr_of().contains("the vault is open")
    });
    let stderr = stderr_of();
    assert!(
        stderr.contains(&format!("listening on {bound} (pair a desktop:")),
        "{stderr}"
    );
    assert!(!stderr.contains(&canonical_vault_str), "{stderr}");
    assert!(!stderr.contains(&data_str), "{stderr}");
    assert!(!stderr.contains(&pairing_code), "{stderr}");
    assert!(record["lastTickMs"].as_u64().unwrap() > 0);
    assert!(record["startedAt"].as_u64().unwrap() > 0);
    let mode = std::fs::metadata(&health_path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "health.json is 0600");
    let control_mode = std::fs::metadata(fx.data.join("control"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(control_mode, 0o700, "control dir is 0700");
    let data_mode = std::fs::metadata(&fx.data).unwrap().permissions().mode() & 0o777;
    assert_eq!(data_mode, 0o700, "the host data dir is 0700");
    let logs_dir = fx.data.join("logs");
    let logs_mode = std::fs::metadata(&logs_dir).unwrap().permissions().mode() & 0o777;
    assert_eq!(logs_mode, 0o700, "the host logs dir is 0700");
    let log_file = std::fs::read_dir(&logs_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("writer.") && n.ends_with(".log"))
        })
        .expect("the host log file");
    let log_mode = std::fs::metadata(&log_file).unwrap().permissions().mode() & 0o777;
    assert_eq!(log_mode, 0o600, "the host log file is 0600");
    // a bare host's agents run as its own user: Writer's skills are in its data dir, as on the desktop
    wait_for(Duration::from_secs(10), "the skills bundle", || {
        bundled_skill(&fx.data).is_some_and(|f| f.is_file())
    });

    wait_for(Duration::from_secs(5), "the serve log line", || {
        log_text(&fx.data).contains("writer serve")
    });
    let logs = log_text(&fx.data);
    assert!(logs.contains("\"target\":\"serve\""), "{logs}");
    assert!(logs.contains("writer serve"), "{logs}");
    assert!(
        !logs.contains(&canonical_vault_str),
        "the host log never carries the vault path"
    );
    assert!(
        !logs.contains(&pairing_code),
        "the serving log never carries the pairing code"
    );
    assert!(logs.contains("\"target\":\"control\""), "{logs}");
    assert!(
        fx.home_entries().is_empty(),
        "nothing under HOME: {:?}",
        fx.home_entries()
    );

    // SIGTERM closes cleanly (exit 0) and the record says the vault is no longer open.
    // SAFETY: `child.id()` is a live child process we spawned.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    let status = wait_child(&mut child, Duration::from_secs(20));
    assert!(status.success(), "{status:?}");

    let closed: Value = serde_json::from_slice(&std::fs::read(&health_path).unwrap()).unwrap();
    assert_eq!(closed["vaultOpen"], false);
    assert_eq!(closed["pid"], child.id());
    assert_eq!(closed["startedAt"], record["startedAt"]);
    assert!(!fx
        .run(&["serve", "health", "--data-dir", &data_str])
        .status
        .success());

    let logs = log_text(&fx.data);
    assert!(logs.contains("writer serve exited"), "{logs}");
    assert!(
        bundled_skill(&fx.data).is_some_and(|f| f.is_file()),
        "the bundle is whole after the stop"
    );
    assert!(
        fx.home_entries().is_empty(),
        "nothing under HOME after the whole cycle: {:?}",
        fx.home_entries()
    );
}

fn wait_health_open(fx: &Fixture, child: &mut Child) -> Value {
    let health_path = fx.data.join("control").join("health.json");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(20) {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("writer serve exited before opening health: {status:?}");
        }
        if let Ok(raw) = std::fs::read(&health_path) {
            if let Ok(record) = serde_json::from_slice::<Value>(&raw) {
                if record["pid"] == child.id() && record["vaultOpen"] == true {
                    return record;
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for this host's open health record");
}

#[test]
fn writer_serve_resets_the_startup_counter_so_restarts_never_hit_safe_mode() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let startup_path = fx.data.join("features").join("startup.json");
    for round in 0..3 {
        let mut child = fx
            .command(&[
                "serve",
                "--vault",
                &vault_str,
                "--data-dir",
                &data_str,
                "--listen",
                "127.0.0.1:0",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_health_open(&fx, &mut child);
        // SAFETY: `child.id()` is a live child process we spawned.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        let status = wait_child(&mut child, Duration::from_secs(20));
        assert!(status.success(), "round {round}: {status:?}");
        // a start that was asked to stop is a good one, however short it lived
        let startup: Value =
            serde_json::from_slice(&std::fs::read(&startup_path).unwrap()).unwrap();
        assert_eq!(
            startup["failed"], 0,
            "round {round}: the requested stop reset the startup counter"
        );
    }
    let logs = log_text(&fx.data);
    assert!(
        !logs.contains("safe mode") && !logs.contains("did not finish starting"),
        "three starts with a ready between never enter safe mode: {logs}"
    );
    assert!(fx.home_entries().is_empty());
}

/// P12-N4: a host that dies right after each start (native code in a feature's thread) reaches
/// safe mode instead of restarting for ever.
#[test]
fn writer_serve_killed_right_after_two_starts_runs_the_third_in_safe_mode() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    for round in 0..3 {
        let mut child = fx
            .command(&[
                "serve",
                "--vault",
                &vault_str,
                "--data-dir",
                &data_str,
                "--listen",
                "127.0.0.1:0",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_health_open(&fx, &mut child);
        assert_eq!(log_text(&fx.data).contains("safe mode"), round == 2);
        let record = std::fs::read(fx.data.join("control/health.json")).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        assert_eq!(record["safeMode"], round == 2);
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn writer_serve_redacts_vault_paths_in_debug_logs() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let canonical_vault_str = fx
        .vault
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let mut child = fx
        .command(&[
            "serve",
            "--vault",
            &vault_str,
            "--data-dir",
            &data_str,
            "--listen",
            "127.0.0.1:0",
        ])
        .env("WRITER_LOG", "debug")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_health_open(&fx, &mut child);
    // A watcher debug line names the changed note's absolute path; written repeatedly until the
    // watcher is installed so the test does not depend on the bootstrap timing. (Another file's event
    // may come first: macOS tells of the ones made just before the watch.)
    let probe = fx.vault.join("redaction-probe.md");
    let start = Instant::now();
    while !log_text(&fx.data).contains("redaction-probe.md") {
        assert!(
            start.elapsed() < Duration::from_secs(20),
            "timed out waiting for the watcher debug log"
        );
        std::fs::write(&probe, format!("# Probe {}\n", start.elapsed().as_millis())).unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }
    let logs = log_text(&fx.data);
    assert!(logs.contains("\"target\":\"watcher\""), "{logs}");
    assert!(logs.contains("<vault>/redaction-probe.md"), "{logs}");
    assert!(
        !logs.contains(&canonical_vault_str),
        "the debug log never carries the vault path: {logs}"
    );
    // SAFETY: `child.id()` is a live child process we spawned.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
    assert!(wait_child(&mut child, Duration::from_secs(20)).success());
    assert!(fx.home_entries().is_empty());
}

#[test]
fn writer_serve_rejects_empty_flag_values() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let mut before: Vec<String> = std::fs::read_dir(fx.root.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    before.sort();

    let out = fx.run(&["serve", "--vault", "", "--data-dir", &data_str]);
    assert_eq!(out.status.code(), Some(2), "a usage error: {out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--vault needs a value"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(!fx.data.exists(), "nothing was created for the data dir");
    let mut after: Vec<String> = std::fs::read_dir(fx.root.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    after.sort();
    assert_eq!(before, after, "nothing was created under the cwd");
}

#[test]
fn writer_serve_usage_and_bad_vault_exit_codes() {
    let fx = fixture();
    let bogus = fx.run(&["serve", "--bogus"]);
    assert_eq!(bogus.status.code(), Some(2), "{bogus:?}");

    let data_str = fx.data.to_string_lossy().into_owned();
    let missing = fx.root.path().join("missing-vault");
    let missing_str = missing.to_string_lossy().into_owned();
    let out = fx.run(&["serve", "--vault", &missing_str, "--data-dir", &data_str]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--vault must be an existing directory"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !fx.data.exists(),
        "the vault is validated before the data dir"
    );
    assert!(fx.home_entries().is_empty());
}

#[test]
fn writer_serve_refuses_a_data_dir_inside_the_vault() {
    let fx = fixture();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let names = |dir: &Path| -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let before = names(&fx.vault);
    for data in [fx.vault.clone(), fx.vault.join("data")] {
        let data_str = data.to_string_lossy().into_owned();
        let out = fx.run(&["serve", "--vault", &vault_str, "--data-dir", &data_str]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(stderr.contains("outside the vault"), "{stderr}");
        assert!(
            !stderr.contains(&data_str),
            "no path in the error: {stderr}"
        );
        assert!(!fx.vault.join("data").exists());
        assert!(!fx.vault.join("device-id").exists());
        assert!(!fx.vault.join("logs").exists());
        assert!(!fx.vault.join("control").exists());
        assert_eq!(names(&fx.vault), before, "the vault is untouched");
        assert!(fx.home_entries().is_empty());
    }
    assert!(!fx.data.exists(), "nothing was created for the data dir");
}

#[test]
fn writer_serve_refuses_to_start_when_the_host_identity_cannot_be_stored() {
    let fx = fixture();
    // A directory where `<data-dir>/device-id` must be written: the identity cannot be stored
    // even when the data dir itself is writable (works for root too, unlike a mode-only check).
    std::fs::create_dir_all(fx.data.join("device-id")).unwrap();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let out = fx.run(&["serve", "--vault", &vault_str, "--data-dir", &data_str]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("host identity could not be stored"),
        "{stderr}"
    );
    assert!(
        !stderr.contains(&data_str),
        "no path in the error line: {stderr}"
    );
    assert!(stderr.contains("device-id:"), "the cause is kept: {stderr}");
    assert!(!stderr.contains("(other)"), "{stderr}");
    assert!(
        stderr.to_ascii_lowercase().contains("directory"),
        "the OS cause is kept (not just the kind): {stderr}"
    );
    assert!(fx.home_entries().is_empty());
}

#[test]
fn writer_serve_refuses_a_data_dir_with_a_symlinked_child() {
    for child in ["control", "logs"] {
        let fx = fixture();
        let data_str = fx.data.to_string_lossy().into_owned();
        let vault_str = fx.vault.to_string_lossy().into_owned();
        let outside = fx.root.path().join(format!("outside-{child}"));
        std::fs::create_dir_all(&fx.data).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o755)).unwrap();
        symlink(&outside, fx.data.join(child)).unwrap();
        let out = fx.run(&["serve", "--vault", &vault_str, "--data-dir", &data_str]);
        assert_eq!(out.status.code(), Some(1), "{child}: {out:?}");
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains("not a plain directory"),
            "{child}: {stderr}"
        );
        assert!(
            !stderr.contains(&data_str),
            "{child}: no path in the error: {stderr}"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755, "{child}: the symlink target was not chmodded");
        assert!(fx.home_entries().is_empty());
    }
}

#[test]
fn writer_serve_second_signal_exits_immediately() {
    for attempt in 0..5 {
        let fx = fixture();
        let data_str = fx.data.to_string_lossy().into_owned();
        let vault_str = fx.vault.to_string_lossy().into_owned();
        let mut child = fx
            .command(&[
                "serve",
                "--vault",
                &vault_str,
                "--data-dir",
                &data_str,
                "--listen",
                "127.0.0.1:0",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        wait_health_open(&fx, &mut child);
        // SAFETY: `child.id()` is a live child process we spawned.
        assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGTERM) }, 0);
        std::thread::sleep(Duration::from_millis(2));
        // SAFETY: same live child; a process that already exited answers ESRCH, ignored.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        let status = wait_child(&mut child, Duration::from_secs(20));
        if status.code() == Some(128 + libc::SIGTERM) {
            return;
        }
        assert!(status.success(), "attempt {attempt}: {status:?}");
    }
    panic!("the second signal never took the immediate _exit(128 + sig) path");
}

#[test]
fn writer_serve_stops_on_sigint() {
    let fx = fixture();
    let data_str = fx.data.to_string_lossy().into_owned();
    let vault_str = fx.vault.to_string_lossy().into_owned();
    let mut child = fx
        .command(&[
            "serve",
            "--vault",
            &vault_str,
            "--data-dir",
            &data_str,
            "--listen",
            "127.0.0.1:0",
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let health_path = fx.data.join("control").join("health.json");
    wait_for(Duration::from_secs(20), "the health record", || {
        if health_path.exists() {
            return true;
        }
        if let Some(status) = child.try_wait().unwrap() {
            panic!("writer serve exited before writing health: {status:?}");
        }
        false
    });
    // SAFETY: `child.id()` is a live child process we spawned.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGINT) }, 0);
    let status = wait_child(&mut child, Duration::from_secs(20));
    assert!(status.success(), "{status:?}");
    let record: Value = serde_json::from_slice(&std::fs::read(&health_path).unwrap()).unwrap();
    assert_eq!(record["vaultOpen"], false);
    assert!(fx.home_entries().is_empty());
}
