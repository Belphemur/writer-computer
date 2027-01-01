//! The headless host's health record (`SPECs/server-mode-spec.md` 2.1): the serving process
//! writes `<data-dir>/control/health.json` (0600, atomic) every 5 s while the vault is open with
//! `{ pid, vault, vaultOpen, vaultError?, lastTickMs, addr, startedAt }` (no note content), and
//! `writer serve health` checks it. `vaultOpen: false` without a `vaultError` is a vault that is
//! still opening.
//!
//! The health check probes the control listener's TCP `addr` (a wildcard bind through loopback:
//! `0.0.0.0` → `127.0.0.1`, `::` → `::1`) as a liveness check only, never TLS or a token.

use crate::features::recovery::now_ms;
use crate::features::runtime::Recovery;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How often the serving process refreshes `lastTickMs`.
pub const TICK: Duration = Duration::from_secs(5);
/// How old `lastTickMs` may be for [`check_data_dir`] to accept the record.
pub const FRESH_MS: u64 = 15_000;
pub const FILE: &str = "health.json";
/// What the check answers while the host is up and its vault still opens (the first index scan of
/// a large vault takes minutes). The desktop's setup tells it from a host that is not up yet.
pub const VAULT_OPENING: &str = "the vault is not open yet: it is still being read";
/// What the check answers, before the reason, while the host is up and its vault failed to open.
pub const VAULT_FAILED: &str = "the vault is not open: ";

/// The vault folder is not there (an unmounted disk, a network mount that dropped): the one
/// failure the host ends by itself, by opening the vault again once the folder is back.
pub const VAULT_MISSING: &str = "the vault folder is missing";

/// What the host knows of its vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Vault {
    Opening,
    Open,
    /// One of the fixed reasons of `workspace::bootstrap`, or [`VAULT_MISSING`]: never a path.
    Failed(String),
}

/// `<data-dir>/control/health.json`.
pub fn health_path(data_dir: &Path) -> PathBuf {
    data_dir.join("control").join(FILE)
}

/// The document under `<data-dir>/control/health.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthRecord {
    pub pid: u32,
    /// The vault root (documented field only; no note content).
    pub vault: String,
    pub vault_open: bool,
    /// Why the vault is not open; absent while it is open or still opening.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_error: Option<String>,
    pub last_tick_ms: u64,
    /// The bound control listener address (`server.local_addr()`), used by `probe_listener`.
    pub addr: String,
    pub started_at: u64,
    /// What this start turned off by itself, under the names of `host.info`. The host is up
    /// either way, so the check does not fail for it.
    #[serde(default)]
    pub safe_mode: bool,
    #[serde(default)]
    pub crash_disabled: Vec<String>,
}

impl HealthRecord {
    fn set_vault(&mut self, vault: Vault) {
        self.vault_open = vault == Vault::Open;
        self.vault_error = match vault {
            Vault::Failed(why) => Some(why),
            Vault::Opening | Vault::Open => None,
        };
        if self.vault_open {
            self.last_tick_ms = now_ms();
        }
    }
}

fn ensure_control_dir(data_dir: &Path) -> std::io::Result<PathBuf> {
    let dir = data_dir.join("control");
    crate::plugins::ensure_plain_dir(&dir).map_err(|e| {
        if e.kind() == std::io::ErrorKind::InvalidInput {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the control directory is not a plain directory",
            )
        } else {
            e
        }
    })?;
    // Best effort on filesystems that refuse chmod; the file itself is created 0600.
    if let Err(e) = crate::plugins::make_private_dir(&dir) {
        log::warn!(
            target: "serve",
            "the control directory could not be restricted to its owner ({})",
            e.kind()
        );
    }
    Ok(dir)
}

fn write_record(data_dir: &Path, record: &HealthRecord) -> Result<(), String> {
    let dir = ensure_control_dir(data_dir).map_err(|e| e.to_string())?;
    let bytes = serde_json::to_vec(record).map_err(|e| e.to_string())?;
    crate::plugins::plain_file_present(&dir.join(FILE))
        .map_err(|_| "the health record is not a plain file".to_string())?;
    crate::plugins::write_atomic_private(&dir, FILE, &bytes, 0o600)
}

fn read_record(data_dir: &Path) -> Result<HealthRecord, String> {
    let control = data_dir.join("control");
    if crate::plugins::require_plain_dir(&control).is_err() {
        return Err("the control directory is not a plain directory".into());
    }
    let path = health_path(data_dir);
    match crate::plugins::plain_file_present(&path) {
        Ok(true) => {}
        Ok(false) => return Err("no health record (is the host running?)".into()),
        Err(_) => return Err("the health record is not a plain file".into()),
    }
    let raw =
        std::fs::read(&path).map_err(|_| "no health record (is the host running?)".to_string())?;
    serde_json::from_slice(&raw).map_err(|_| "the health record is unreadable".to_string())
}

/// Checks one record at `now_ms` against the live pid probe. Pure apart from `alive`; the
/// listener probe is a separate step in [`check_data_dir`].
pub fn check_record(
    record: &HealthRecord,
    now_ms: u64,
    alive: impl FnOnce(u32) -> bool,
) -> Result<(), String> {
    if record.pid == 0 || !alive(record.pid) {
        return Err("the host process is not running".into());
    }
    if let Some(why) = &record.vault_error {
        return Err(format!("{VAULT_FAILED}{why}"));
    }
    if !record.vault_open {
        return Err(VAULT_OPENING.into());
    }
    if now_ms.abs_diff(record.last_tick_ms) > FRESH_MS {
        return Err("the health record is stale".into());
    }
    Ok(())
}

/// The listener address to probe for a configured `addr`: a wildcard bind (`0.0.0.0`, `::`) is
/// probed through its loopback address, everything else as written.
pub fn probe_addr(addr: &str) -> Result<std::net::SocketAddr, String> {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
    let parsed: SocketAddr = addr
        .parse()
        .map_err(|_| "the health record has no valid listener address".to_string())?;
    if !parsed.ip().is_unspecified() {
        return Ok(parsed);
    }
    let loopback = match parsed {
        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
    };
    let mut out = parsed;
    out.set_ip(loopback);
    Ok(out)
}

/// Liveness only: a TCP connection to the control listener's address (loopback for a wildcard
/// bind). No TLS, no token, nothing sent.
pub fn probe_listener(addr: &str) -> Result<(), String> {
    let target = probe_addr(addr)?;
    std::net::TcpStream::connect_timeout(&target, Duration::from_millis(500))
        .map(|_| ())
        .map_err(|_| "the control listener is not accepting connections".to_string())
}

/// `writer serve health --data-dir <dir>`: exit 0 iff the record exists, is fresh, its pid is
/// alive, the vault is open and the control listener accepts a TCP connection on `addr`.
pub fn check_data_dir(data_dir: &Path) -> Result<(), String> {
    let record = read_record(data_dir)?;
    let checked = check_record(&record, now_ms(), crate::logging::pid_alive);
    // a closed record can be the one of an earlier run: only a host that is up says "not open"
    if checked.is_ok() || !record.vault_open {
        probe_listener(&record.addr)?;
    }
    checked
}

/// The serving process's health writer: refreshes `lastTickMs` every [`TICK`] while the vault is
/// open ([`HealthHandle::set_vault`] says so), and on [`HealthReporter::close`] writes
/// `vaultOpen: false` and stops advancing `lastTickMs`.
pub struct HealthReporter {
    data_dir: PathBuf,
    record: Arc<Mutex<HealthRecord>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    tick: Duration,
}

/// A cloneable handle to the running health record (the serve bootstrap reports the vault
/// open only after its background bootstrap succeeds).
#[derive(Clone)]
pub struct HealthHandle {
    data_dir: PathBuf,
    record: Arc<Mutex<HealthRecord>>,
    stopped: Arc<AtomicBool>,
}

impl HealthHandle {
    /// Report the vault's state (written now; while it is open the ticker keeps `lastTickMs`
    /// fresh). A late report after [`HealthReporter::close`] never changes the record.
    pub fn set_vault(&self, vault: Vault) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let snapshot = {
            let mut r = self.record.lock();
            r.set_vault(vault);
            r.clone()
        };
        if let Err(e) = write_record(&self.data_dir, &snapshot) {
            log::warn!(target: "serve", "health record could not be written: {e}");
        }
    }

    pub fn vault_open(&self) -> bool {
        self.record.lock().vault_open
    }

    /// Is the vault closed because its folder went away?
    pub fn vault_missing(&self) -> bool {
        self.record.lock().vault_error.as_deref() == Some(VAULT_MISSING)
    }
}

impl HealthReporter {
    pub fn new(data_dir: PathBuf, vault: String, addr: String, recovery: Recovery) -> Self {
        let reporter = Self::with_tick(data_dir, vault, addr, TICK);
        {
            let mut record = reporter.record.lock();
            record.safe_mode = recovery.safe_mode;
            record.crash_disabled = recovery.crash_disabled;
        }
        reporter
    }

    pub fn with_tick(data_dir: PathBuf, vault: String, addr: String, tick: Duration) -> Self {
        let now = now_ms();
        Self {
            data_dir,
            record: Arc::new(Mutex::new(HealthRecord {
                pid: std::process::id(),
                vault,
                vault_open: false,
                vault_error: None,
                last_tick_ms: now,
                addr,
                started_at: now,
                safe_mode: false,
                crash_disabled: Vec::new(),
            })),
            stop: Arc::new(AtomicBool::new(false)),
            thread: None,
            tick,
        }
    }

    /// A handle for another thread to report the vault's state.
    pub fn handle(&self) -> HealthHandle {
        HealthHandle {
            data_dir: self.data_dir.clone(),
            record: Arc::clone(&self.record),
            stopped: Arc::clone(&self.stop),
        }
    }

    /// Start the ticker with the record closed: the caller marks it open once the workspace
    /// bootstrap succeeds, so `vaultOpen` is never "the open was started" (B14). The ticker
    /// also checks the vault root still exists each tick.
    pub fn start(&mut self) {
        let snapshot = self.record.lock().clone();
        if let Err(e) = write_record(&self.data_dir, &snapshot) {
            log::warn!(target: "serve", "health record could not be written: {e}");
        }
        self.spawn_ticker();
    }

    fn spawn_ticker(&mut self) {
        if self.thread.is_some() {
            return;
        }
        let record = Arc::clone(&self.record);
        let stop = Arc::clone(&self.stop);
        let data_dir = self.data_dir.clone();
        let tick = self.tick;
        let step = (tick / 4).clamp(Duration::from_millis(1), Duration::from_millis(50));
        let spawned = std::thread::Builder::new()
            .name("serve-health".into())
            .spawn(move || {
                let mut next = std::time::Instant::now() + tick;
                while !stop.load(Ordering::SeqCst) {
                    if std::time::Instant::now() >= next {
                        let mut write = false;
                        let snapshot = {
                            let mut r = record.lock();
                            if r.vault_open {
                                if Path::new(&r.vault).is_dir() {
                                    r.last_tick_ms = now_ms();
                                } else {
                                    log::error!(target: "serve", "{VAULT_MISSING}");
                                    r.set_vault(Vault::Failed(VAULT_MISSING.into()));
                                }
                                write = true;
                            }
                            r.clone()
                        };
                        if write {
                            if let Err(e) = write_record(&data_dir, &snapshot) {
                                log::warn!(
                                    target: "serve",
                                    "health record could not be written: {e}"
                                );
                            }
                        }
                        next = std::time::Instant::now() + tick;
                    }
                    std::thread::sleep(step);
                }
            });
        match spawned {
            Ok(handle) => self.thread = Some(handle),
            Err(e) => log::warn!(target: "serve", "health ticker did not start: {e}"),
        }
    }

    /// The vault closed: stop the ticker, write `vaultOpen: false` without advancing
    /// `lastTickMs`. Why it was closed before (when it was) stays in the record.
    pub fn close(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
        let snapshot = {
            let mut r = self.record.lock();
            r.vault_open = false;
            r.clone()
        };
        if let Err(e) = write_record(&self.data_dir, &snapshot) {
            log::warn!(target: "serve", "health record could not be written: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(now: u64) -> HealthRecord {
        HealthRecord {
            pid: 42,
            vault: "/vault".into(),
            vault_open: true,
            vault_error: None,
            last_tick_ms: now,
            addr: "127.0.0.1:8443".into(),
            started_at: now - 1000,
            safe_mode: false,
            crash_disabled: Vec::new(),
        }
    }

    #[test]
    fn check_record_requires_open_fresh_and_live() {
        let now = 1_000_000;
        assert!(check_record(&record(now), now, |p| p == 42).is_ok());
        assert!(check_record(&record(now - FRESH_MS), now, |_| true).is_ok());
        assert!(check_record(&record(now - FRESH_MS - 1), now, |_| true)
            .unwrap_err()
            .contains("stale"));
        let mut closed = record(now);
        closed.set_vault(Vault::Opening);
        assert!(check_record(&closed, now, |_| true)
            .unwrap_err()
            .contains("still being read"));
        // a failed open says why, a stopped host that it is not running whatever its vault was
        closed.set_vault(Vault::Failed("the file watcher could not start".into()));
        assert_eq!(
            check_record(&closed, now, |_| true).unwrap_err(),
            "the vault is not open: the file watcher could not start"
        );
        assert!(check_record(&closed, now, |_| false)
            .unwrap_err()
            .contains("not running"));
        assert!(check_record(&record(now), now, |_| false)
            .unwrap_err()
            .contains("not running"));
        // A clock that stepped back (or a hand-edited record) leaves a future tick: stale too.
        assert!(check_record(&record(now + FRESH_MS + 1), now, |_| true)
            .unwrap_err()
            .contains("stale"));
        // pid 0 (a process group on Unix) is never the host; pid 1 may be: a container
        // of somebody's own may start `writer serve` with nothing around it.
        let mut impossible = record(now);
        impossible.pid = 0;
        assert!(check_record(&impossible, now, |_| true)
            .unwrap_err()
            .contains("not running"));
        let mut init = record(now);
        init.pid = 1;
        assert!(check_record(&init, now, |_| true).is_ok());
    }

    #[test]
    fn missing_or_unreadable_record_fails_health() {
        let dir = tempfile::tempdir().unwrap();
        assert!(check_data_dir(dir.path()).is_err());
        let control = dir.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::write(control.join(FILE), b"not json").unwrap();
        assert!(check_data_dir(dir.path()).is_err());
    }

    #[test]
    fn reporter_writes_private_record_ticks_and_stops_advancing_when_closed() {
        assert_eq!(TICK, Duration::from_secs(5));
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let vault_str = vault.to_string_lossy().into_owned();
        let mut reporter = HealthReporter::with_tick(
            dir.path().to_path_buf(),
            vault_str.clone(),
            "127.0.0.1:8443".into(),
            Duration::from_millis(40),
        );
        reporter.start();
        reporter.handle().set_vault(Vault::Open);
        let path = health_path(dir.path());
        let opened: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(opened.vault_open);
        assert_eq!(opened.vault, vault_str);
        assert_eq!(opened.pid, std::process::id());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "{mode:o}");
        }
        // Poll for a strict increase: a ticker that never updates cannot pass this.
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let ticked: HealthRecord = loop {
            let record: HealthRecord =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if record.last_tick_ms > opened.last_tick_ms {
                break record;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the ticker advances lastTickMs"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        reporter.close();
        let closed: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!closed.vault_open);
        assert!(closed.last_tick_ms >= ticked.last_tick_ms);
        std::thread::sleep(Duration::from_millis(120));
        let later: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(later.last_tick_ms, closed.last_tick_ms);
        assert!(!later.vault_open);
        assert!(check_data_dir(dir.path()).is_err());
    }

    #[test]
    fn non_plain_control_or_health_leaf_is_refused_without_touching_outside() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        let data_str = dir.path().to_string_lossy().into_owned();
        // A plain file where the control folder belongs is refused.
        std::fs::write(&control, b"keep").unwrap();
        let err = write_record(dir.path(), &record(now_ms())).unwrap_err();
        assert!(err.contains("not a plain directory"), "{err}");
        assert!(!err.contains(&data_str), "no path in the error: {err}");
        assert!(read_record(dir.path()).is_err());
        assert_eq!(std::fs::read(&control).unwrap(), b"keep");
        std::fs::remove_file(&control).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::{symlink, PermissionsExt};
            let outside = tempfile::tempdir().unwrap();
            std::fs::set_permissions(outside.path(), std::fs::Permissions::from_mode(0o755))
                .unwrap();
            // `control -> outside`: refused, the target is never chmodded or written to.
            symlink(outside.path(), &control).unwrap();
            let err = write_record(dir.path(), &record(now_ms())).unwrap_err();
            assert!(err.contains("not a plain directory"), "{err}");
            assert!(!err.contains(&data_str), "no path in the error: {err}");
            assert!(read_record(dir.path()).is_err());
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
            let mode = std::fs::metadata(outside.path())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o755, "the control target was not chmodded");
            std::fs::remove_file(&control).unwrap();

            // Plain control dir, `health.json` leaf is a symlink: refused both ways.
            std::fs::create_dir(&control).unwrap();
            let target = outside.path().join("target.json");
            std::fs::write(&target, b"{}").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
            symlink(&target, control.join(FILE)).unwrap();
            assert!(read_record(dir.path())
                .unwrap_err()
                .contains("not a plain file"));
            let err = write_record(dir.path(), &record(now_ms())).unwrap_err();
            assert!(err.contains("not a plain file"), "{err}");
            assert_eq!(std::fs::read(&target).unwrap(), b"{}");
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o644, "the target was not rewritten or chmodded");
            assert!(check_data_dir(dir.path()).is_err());
        }
    }

    #[test]
    fn a_start_in_safe_mode_says_so_in_the_record_and_is_healthy() {
        let dir = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let recovery = Recovery {
            safe_mode: true,
            crash_disabled: vec!["gateway".into()],
        };
        let mut reporter = HealthReporter::new(
            dir.path().into(),
            dir.path().to_string_lossy().into_owned(),
            listener.local_addr().unwrap().to_string(),
            recovery,
        );
        reporter.start();
        reporter.handle().set_vault(Vault::Open);
        let raw = std::fs::read(health_path(dir.path())).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(json["safeMode"], true);
        assert_eq!(json["crashDisabled"][0], "gateway");
        assert!(check_data_dir(dir.path()).is_ok());
        reporter.close();
    }

    #[test]
    fn check_data_dir_rejects_a_stale_record_and_accepts_a_fresh_one() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_ms();
        let mut record = HealthRecord {
            pid: std::process::id(),
            vault: "/vault".into(),
            vault_open: true,
            vault_error: None,
            last_tick_ms: now.saturating_sub(FRESH_MS + 1_000),
            addr: "127.0.0.1:8443".into(),
            started_at: now.saturating_sub(10_000),
            safe_mode: false,
            crash_disabled: Vec::new(),
        };
        write_record(dir.path(), &record).unwrap();
        assert!(check_data_dir(dir.path()).unwrap_err().contains("stale"));
        record.last_tick_ms = now;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        record.addr = listener.local_addr().unwrap().to_string();
        write_record(dir.path(), &record).unwrap();
        assert!(check_data_dir(dir.path()).is_ok());
        // a closed listener fails health even when the record is fresh (port 1: a port released
        // by this process could be taken again by another test)
        record.addr = "127.0.0.1:1".into();
        write_record(dir.path(), &record).unwrap();
        let err = check_data_dir(dir.path()).unwrap_err();
        assert!(err.contains("not accepting"), "{err}");
        drop(listener);
        // the record an earlier run left is no host whose vault is opening
        record.vault_open = false;
        write_record(dir.path(), &record).unwrap();
        let err = check_data_dir(dir.path()).unwrap_err();
        assert!(err.contains("not accepting"), "{err}");
        let up = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        record.addr = up.local_addr().unwrap().to_string();
        write_record(dir.path(), &record).unwrap();
        assert_eq!(check_data_dir(dir.path()).unwrap_err(), VAULT_OPENING);
        record.vault_open = true;
        // a wildcard bind is probed through loopback
        let wildcard = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let wildcard_addr = wildcard.local_addr().unwrap();
        assert!(wildcard_addr.ip().is_unspecified());
        let probe = probe_addr(&wildcard_addr.to_string()).unwrap();
        assert!(probe.ip().is_loopback());
        record.addr = wildcard_addr.to_string();
        record.last_tick_ms = now;
        write_record(dir.path(), &record).unwrap();
        assert!(check_data_dir(dir.path()).is_ok());
        drop(wildcard);
    }
    #[test]
    fn start_reports_closed_until_the_bootstrap_opens_and_closes_when_the_root_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let mut reporter = HealthReporter::with_tick(
            dir.path().to_path_buf(),
            vault.to_string_lossy().into_owned(),
            "127.0.0.1:8443".into(),
            Duration::from_millis(30),
        );
        reporter.start();
        let handle = reporter.handle();
        let path = health_path(dir.path());
        let record: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(
            !record.vault_open,
            "start is closed until bootstrap succeeds"
        );
        handle.set_vault(Vault::Open);
        let record: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(record.vault_open);
        std::fs::remove_dir_all(&vault).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            let record: HealthRecord =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            if !record.vault_open {
                assert_eq!(record.vault_error.as_deref(), Some(VAULT_MISSING));
                assert!(handle.vault_missing());
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the ticker notices the vanished vault root"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        // a late report after close never reopens it
        let late = reporter.handle();
        reporter.close();
        late.set_vault(Vault::Open);
        let record: HealthRecord = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(!record.vault_open);
    }
}
