//! The host spawn identity (SPECs/server-mode-spec.md §5.3–5.4): agent children on the headless
//! host run as `writer-agent` (uid 1000, gid 1000) with every capability set cleared before
//! `exec`, while the host process itself runs as `writer-host` (uid 1001) holding only
//! `CAP_SETUID` + `CAP_SETGID`. On the desktop no identity is supplied and children run as the
//! user, unchanged.
//!
//! One seam: [`SpawnIdentity::apply`] is called by the scope's process spawner, the detached
//! spawner, `ProcManager::spawn` and every host runner through the shared [`crate::features::scope::Spawner`].
//! A uid change from 1001 to 1000 does not clear Linux capabilities (only a transition away from
//! uid 0 does), so the child explicitly clears its ambient, inheritable, permitted and effective
//! sets before `exec`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Where the host keeps its agent-owned folders and the identity its agent children run as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnIdentity {
    pub uid: u32,
    pub gid: u32,
    /// The agent child's `HOME` (`/data/agents/home` on the image).
    pub home: PathBuf,
    /// `CLAUDE_CONFIG_DIR` (`/data/agents/claude`).
    pub claude_dir: PathBuf,
    /// The OpenCode data/config tree (`/data/agents/opencode`).
    pub opencode_dir: PathBuf,
    pub tmp_dir: PathBuf,
    /// `/data/agents/bin`, first extra directory on the child's PATH and program discovery.
    pub bin_dir: PathBuf,
    /// `/data/agents/skills`, Writer's skill bundle readable by writer-agent.
    pub skills_dir: PathBuf,
    /// `/data/agents/shared` (0750, the host's, the agent's group): what the host writes for a
    /// child to read and never to change, such as the rules a program is started with. Asked for
    /// through [`child_readable_dir`], never joined by hand.
    pub shared_dir: PathBuf,
    /// The host's private data dir (`/data/writer`), protected by the shell gate on the host.
    pub data_dir: PathBuf,
    /// Environment variables the host identity pins for every agent child.
    pub env: Vec<(String, String)>,
    /// Directories placed on the child's PATH after the launcher directory.
    pub extra_path: Vec<PathBuf>,
    /// The shell the host's own short helpers run in as the agent ([`run_as_agent`]).
    pub helper_shell: PathBuf,
}

/// The explicit container-mode signal `packaging/docker/entrypoint.sh` exports for `writer serve`.
pub const CONTAINER_IDENTITY_ENV: &str = "WRITER_SERVER_CONTAINER_IDENTITY";
/// The image's host uid and primary gid (`writer-host`/`writer-agent`); agent children run 1000.
const HOST_UID: u32 = 1001;
const HOST_GID: u32 = 1000;
const CAP_SETGID: u64 = 1 << 6;
const CAP_SETUID: u64 = 1 << 7;

/// The inputs the one host identity resolver decides on (injected in tests).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HostIdentityInputs {
    pub linux: bool,
    pub container_requested: bool,
    pub euid: u32,
    pub egid: u32,
    pub effective_caps: u64,
}

impl HostIdentityInputs {
    /// The running process's real inputs: Linux, the entrypoint signal (when set) and the
    /// effective uid/gid plus `CapEff` from `/proc/self/status`.
    pub fn current() -> Self {
        let container_requested = std::env::var(CONTAINER_IDENTITY_ENV)
            .is_ok_and(|v| !v.trim().is_empty() && v.trim() != "0");
        #[cfg(target_os = "linux")]
        {
            // SAFETY: geteuid/getegid are always-safe libc calls.
            let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
            let effective_caps = std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|status| {
                    status.lines().find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        (name.trim() == "CapEff")
                            .then(|| u64::from_str_radix(value.trim(), 16).ok())
                            .flatten()
                    })
                })
                .unwrap_or(0);
            Self {
                linux: true,
                container_requested,
                euid,
                egid,
                effective_caps,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            Self {
                linux: false,
                container_requested,
                euid: 0,
                egid: 0,
                effective_caps: 0,
            }
        }
    }
}

/// The one resolver decision (pure): `Ok(true)` selects the container identity (children uid/gid
/// 1000 with cleared caps), `Ok(false)` leaves children as the caller (a bare-machine
/// `writer serve`), `Err` refuses startup when container mode is requested but the process lacks
/// the image's uid/gid/capabilities (never silently run children with the caller's groups).
pub fn decide_host_identity(inputs: HostIdentityInputs) -> Result<bool, String> {
    if !inputs.linux {
        if inputs.container_requested {
            return Err(format!(
                "container host identity requested ({CONTAINER_IDENTITY_ENV}) but the spawn identity is Linux-only"
            ));
        }
        return Ok(false);
    }
    let has_ids = inputs.euid == HOST_UID && inputs.egid == HOST_GID;
    let has_caps = inputs.effective_caps & (CAP_SETUID | CAP_SETGID) == (CAP_SETUID | CAP_SETGID);
    if inputs.container_requested {
        if !(has_ids && has_caps) {
            return Err(format!(
                "container host identity requested ({CONTAINER_IDENTITY_ENV}) but the process is uid {} gid {} with effective caps {:#x}; it must be writer-host uid {HOST_UID} gid {HOST_GID} with CAP_SETUID+CAP_SETGID",
                inputs.euid, inputs.egid, inputs.effective_caps
            ));
        }
        return Ok(true);
    }
    Ok(has_ids && has_caps)
}

/// The one resolver shared by `ServeHost` and every control command: `Some(identity)` only in
/// container mode (the image's writer-host uid with CAP_SETUID+CAP_SETGID, or the explicit
/// entrypoint signal), `None` on a bare machine (children run as the caller), an error when
/// container mode is requested without the ids/caps.
pub fn resolve_host_identity(data_dir: &Path) -> Result<Option<SpawnIdentity>, String> {
    match decide_host_identity(HostIdentityInputs::current())? {
        true => Ok(Some(SpawnIdentity::for_host_data_dir(data_dir))),
        false => Ok(None),
    }
}

fn data_home(opencode_dir: &Path) -> PathBuf {
    opencode_dir.join("data")
}

impl SpawnIdentity {
    /// `XDG_DATA_HOME` of every agent child; each program has its own folder in it.
    pub fn agents_data_home(&self) -> PathBuf {
        data_home(&self.opencode_dir)
    }

    /// The host identity for a host `--data-dir` (`/data/writer` → agents under `/data/agents`).
    pub fn for_host_data_dir(data_dir: &Path) -> Self {
        let base = data_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/data"));
        let root = base.join("agents");
        let home = root.join("home");
        let claude_dir = root.join("claude");
        let opencode_dir = root.join("opencode");
        let tmp_dir = root.join("tmp");
        let bin_dir = root.join("bin");
        let skills_dir = root.join("skills");
        let shared_dir = root.join("shared");
        let env = vec![
            ("HOME".to_string(), path(&home)),
            ("XDG_DATA_HOME".to_string(), path(&data_home(&opencode_dir))),
            (
                "XDG_CONFIG_HOME".to_string(),
                path(&opencode_dir.join("config")),
            ),
            ("CLAUDE_CONFIG_DIR".to_string(), path(&claude_dir)),
            ("TMPDIR".to_string(), path(&tmp_dir)),
            // the vault root belongs to the host, or to whoever owns the mounted folder, never to
            // the agent, so Git refuses it ("dubious ownership") unless it is named: this one
            // folder, for the agent's children only
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            ("GIT_CONFIG_KEY_0".to_string(), "safe.directory".to_string()),
            ("GIT_CONFIG_VALUE_0".to_string(), path(&base.join("vault"))),
        ];
        Self {
            uid: 1000,
            gid: 1000,
            home,
            claude_dir,
            opencode_dir,
            tmp_dir,
            bin_dir: bin_dir.clone(),
            skills_dir,
            shared_dir,
            data_dir: data_dir.to_path_buf(),
            env,
            extra_path: vec![bin_dir],
            helper_shell: PathBuf::from("/bin/sh"),
        }
    }

    /// Apply the identity to a child `Command` before it is spawned. On the desktop no identity
    /// is attached to a command, so this is only called on the host (or by host tests). The
    /// uid/gid/capability transition exists only on Linux; on other OSes this is a no-op (the
    /// host identity resolver never selects container mode there).
    pub fn apply(&self, cmd: &mut Command) {
        #[cfg(target_os = "linux")]
        {
            use std::io;
            use std::os::unix::process::CommandExt;
            let uid = self.uid;
            let gid = self.gid;
            // SAFETY: the closure runs in the forked child before exec; it only makes the
            // setgroups/setresgid/setresuid/prctl/capset syscalls and returns an io::Error on
            // failure (no allocation, no locks, no logging).
            unsafe {
                cmd.pre_exec(move || {
                    let same_ids = libc::geteuid() == uid && libc::getegid() == gid;
                    if !same_ids {
                        if libc::setgroups(0, std::ptr::null()) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if libc::setresgid(gid, gid, gid) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                        if libc::setresuid(uid, uid, uid) != 0 {
                            return Err(io::Error::last_os_error());
                        }
                    }
                    // a setuid program or one with file capabilities gives the agent nothing back;
                    // inherited by everything it starts, and set whatever Docker was told
                    let (on, off): (libc::c_ulong, libc::c_ulong) = (1, 0);
                    if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, on, off, off, off) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    clear_capabilities()
                });
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = cmd;
        }
    }
}

/// Where [`child_readable_dir`] is, made or not.
pub fn child_readable_root<'a>(
    identity: Option<&'a SpawnIdentity>,
    data_dir: &'a Path,
) -> &'a Path {
    identity.map_or(data_dir, |i| &i.shared_dir)
}

/// The folder for the files Writer writes and a child it starts only reads. With an identity it is
/// its `shared_dir`, made when missing and always left 0750 with the agent's group: a file in it is
/// 0640, a program 0750, whatever the umask. The desktop and a bare host have no identity: their
/// children run as the user, who can read `data_dir` itself.
pub fn child_readable_dir(
    identity: Option<&SpawnIdentity>,
    data_dir: &Path,
) -> Result<PathBuf, String> {
    let dir = child_readable_root(identity, data_dir);
    if let Some(identity) = identity {
        own_folder(dir, identity.gid)?;
    }
    Ok(dir.to_path_buf())
}

/// Makes `dir` when it is missing and leaves it the host's own: 0750 with the group `gid`, so the
/// agent enters it and changes nothing in it.
fn own_folder(dir: &Path, gid: u32) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("the agents' shared folder ({})", e.kind());
    match std::fs::symlink_metadata(dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the agents' shared folder is not a plain folder".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                std::fs::create_dir_all(parent).map_err(failed)?;
            }
            let mut builder = std::fs::DirBuilder::new();
            // never open to the group's writes, not even for a moment
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o750);
            builder.create(dir).map_err(failed)?;
        }
        Err(e) => return Err(failed(e)),
    }
    // refused to a process that does not own the folder, so one the agent made is never used
    #[cfg(unix)]
    {
        use std::os::unix::fs::{chown, PermissionsExt};
        chown(dir, None, Some(gid)).map_err(failed)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o750)).map_err(failed)?;
    }
    #[cfg(not(unix))]
    let _ = gid;
    Ok(())
}

/// The files one program of Writer's is started with, in [`child_readable_dir`]: where they go and
/// the modes that let the child read them. With an identity the child is another user, so a file is
/// open to its group and a folder made here is never left to the umask; without one the child is the
/// user, and nobody else reads them.
#[derive(Debug, Clone)]
pub struct ChildFiles {
    dir: PathBuf,
    /// The agent's group, when the child runs as another user.
    gid: Option<u32>,
}

impl ChildFiles {
    pub fn new(identity: Option<&SpawnIdentity>, data_dir: &Path) -> Result<Self, String> {
        Ok(Self {
            dir: child_readable_dir(identity, data_dir)?,
            gid: identity.map(|i| i.gid),
        })
    }

    /// Below `dir`, for a child that runs as the user (tests of what reads them).
    #[cfg(test)]
    pub fn of_the_user(dir: &Path) -> Self {
        Self {
            dir: dir.to_path_buf(),
            gid: None,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Does the child run as another user, who can write none of them?
    pub fn for_another_user(&self) -> bool {
        self.gid.is_some()
    }

    pub fn file_mode(&self) -> u32 {
        if self.for_another_user() {
            0o640
        } else {
            0o600
        }
    }

    pub fn program_mode(&self) -> u32 {
        if self.for_another_user() {
            0o750
        } else {
            0o700
        }
    }

    /// Makes `folder` (below [`ChildFiles::dir`]) when it is missing.
    pub fn make_folder(&self, folder: &Path) -> Result<(), String> {
        match self.gid {
            Some(gid) => own_folder(folder, gid),
            None => std::fs::create_dir_all(folder)
                .map_err(|e| format!("a folder of Writer's could not be made ({})", e.kind())),
        }
    }
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Runs a short fixed `script` (its arguments are `$1`…) as the agent, for what the host uid may
/// not do or see itself, and waits at most `limit`. The host holds no `CAP_KILL`, so a helper that
/// outlives the limit is not killed: the thread that started it stays to reap it, and the caller
/// gets an error in time.
pub fn run_as_agent(
    identity: &SpawnIdentity,
    script: &str,
    args: &[&std::ffi::OsStr],
    limit: Duration,
) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(&identity.helper_shell);
    crate::host_env::apply(&mut cmd);
    cmd.arg("-c")
        .arg(script)
        .arg("sh")
        .args(args)
        .stdin(std::process::Stdio::null());
    identity.apply(&mut cmd);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("agent-helper".into())
        .spawn(move || {
            let _ = tx.send(cmd.output());
        })
        .map_err(|e| format!("the helper could not start ({})", e.kind()))?;
    match rx.recv_timeout(limit) {
        Ok(out) => out.map_err(|e| format!("the helper could not start ({})", e.kind())),
        Err(_) => Err(format!("the helper did not finish within {limit:?}")),
    }
}

/// How long a signal's helper may take: a stop waits on it. (Test builds wait longer: a loaded
/// machine starts a process late, and the limit itself has its own test.)
#[cfg(unix)]
const SIGNAL_WAIT: Duration = Duration::from_secs(if cfg!(test) { 30 } else { 1 });

/// Sends `signal` to `target` (a pid, or the process group `-pid` when negative). The host uid
/// holds no `CAP_KILL` and its children run as the agent uid (1000), so on the host the signal
/// is sent from a short-lived helper that takes the same agent identity through
/// [`SpawnIdentity::apply`] (the existing seam, no new capability). Without an identity (the
/// desktop / a bare host) the signal is sent directly. Returns the refusal (e.g. EPERM) so the
/// caller can log it; never panics.
#[cfg(unix)]
pub fn send_signal(
    identity: Option<&SpawnIdentity>,
    target: i32,
    signal: i32,
) -> Result<(), String> {
    let Some(identity) = identity else {
        // SAFETY: kill(2) takes two integers and never dereferences memory.
        let rc = unsafe { libc::kill(target, signal) };
        return if rc == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        };
    };
    let name = match signal {
        libc::SIGKILL => "KILL",
        libc::SIGTERM => "TERM",
        libc::SIGINT => "INT",
        libc::SIGHUP => "HUP",
        other => return Err(format!("unsupported signal {other}")),
    };
    let out = run_as_agent(
        identity,
        "kill -s \"$1\" -- \"$2\"",
        &[name.as_ref(), target.to_string().as_ref()],
        SIGNAL_WAIT,
    )?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    Err(if stderr.is_empty() {
        format!("the {name} signal was refused ({})", out.status)
    } else {
        stderr
    })
}

#[cfg(not(unix))]
pub fn send_signal(
    _identity: Option<&SpawnIdentity>,
    _target: i32,
    _signal: i32,
) -> Result<(), String> {
    Err("signals are not supported on this system".into())
}

/// Clear the child's ambient, inheritable, permitted and effective capability sets before exec.
#[cfg(target_os = "linux")]
fn clear_capabilities() -> std::io::Result<()> {
    use std::io;
    #[repr(C)]
    struct CapHeader {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CapData {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const LINUX_CAPABILITY_VERSION_3: u32 = 0x2008_0522;
    let header = CapHeader {
        version: LINUX_CAPABILITY_VERSION_3,
        pid: 0,
    };
    let data = [CapData {
        effective: 0,
        permitted: 0,
        inheritable: 0,
    }; 2];

    // Ambient caps first (clearing ambient once inheritable is zeroed is harmless, and on an
    // already-empty process it is a no-op).
    let rc = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL,
            0,
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let rc = unsafe { libc::syscall(libc::SYS_capset, &header as *const CapHeader, data.as_ptr()) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The capability sets every agent child must have cleared. Shared by the spawn-identity tests so
/// each named set is compared by its exact 16-hex value, never by a substring of the whole file.
#[cfg(all(test, target_os = "linux"))]
pub(crate) const CLEARED_CAPABILITY_SETS: [&str; 4] = ["CapEff", "CapPrm", "CapInh", "CapAmb"];

/// The value of one `Cap*:` line from a `/proc/self/status` dump, `None` when the line is absent.
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn capability_value(proc_status: &str, cap: &str) -> Option<String> {
    proc_status.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        (name.trim() == cap).then(|| value.trim().to_string())
    })
}

/// Helpers shared by the tests that spawn an identity-applying child: one reachability decision
/// (with its pure table so a uid-1001 CI runner is covered without being uid 1001) and one
/// visibly-skipping guard, plus traversable temp folders for a root-run suite (its children are
/// uid 1000).
#[cfg(test)]
pub(crate) mod tests_support {
    use super::*;

    pub(crate) const CAP_SETGID_BIT: u64 = 1 << 6;
    pub(crate) const CAP_SETUID_BIT: u64 = 1 << 7;

    /// Tests whose subject IS the uid/gid-1000 transition (they assert `uid=1000 gid=1000` or
    /// cleared capability sets). The guard may skip only these, and the scan test below keeps
    /// this list equal to every `skip_unless_host_ids` call in the source.
    pub(crate) const TRANSITION_TESTS: &[&str] = &[
        "apply_sets_the_uid_gid_and_clears_every_capability_set",
        "host_spawn_seams_run_as_writer_agent_with_cleared_capabilities",
        "claude_install_finds_the_host_program_and_runs_as_the_agent_uid",
        "the_agent_reads_the_shared_folder_and_changes_nothing_in_it",
        "the_agent_reads_opencodes_files_and_changes_none_of_them",
    ];

    /// A host identity that runs the test child as the current uid/gid (only the capability
    /// clearing still applies). Tests whose subject is not the uid transition use this so they
    /// run on any uid (a uid-1001 CI runner included).
    pub(crate) fn identity_for_current_user(data_dir: &Path) -> SpawnIdentity {
        let mut identity = SpawnIdentity::for_host_data_dir(data_dir);
        #[cfg(unix)]
        {
            // SAFETY: geteuid/getegid are always-safe libc calls.
            identity.uid = unsafe { libc::geteuid() };
            identity.gid = unsafe { libc::getegid() };
        }
        identity
    }

    /// Write a line straight to stderr, bypassing libtest's per-test capture so it shows in a
    /// normal `cargo test` run.
    fn visible_stderr(line: &str) {
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), "{line}");
    }

    /// Can this process make the uid/gid-1000 transition (or is it already at the target ids)?
    /// Root can; uid/gid 1000 skips the transition and only clears capabilities; the image's
    /// writer-host (uid 1001, gid 1000) can only with CAP_SETUID+CAP_SETGID in its effective set.
    pub(crate) fn host_ids_reachable_for(euid: u32, egid: u32, effective_caps: u64) -> bool {
        euid == 0
            || (euid == 1000 && egid == 1000)
            || (euid == 1001
                && egid == 1000
                && effective_caps & (CAP_SETUID_BIT | CAP_SETGID_BIT)
                    == (CAP_SETUID_BIT | CAP_SETGID_BIT))
    }

    #[cfg(target_os = "linux")]
    fn current_effective_caps() -> u64 {
        let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
            return 0;
        };
        status
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                (name.trim() == "CapEff")
                    .then(|| u64::from_str_radix(value.trim(), 16).ok())
                    .flatten()
            })
            .unwrap_or(0)
    }

    /// Whether this process can spawn an identity-applying child in a unit test.
    pub(crate) fn host_ids_reachable() -> bool {
        #[cfg(target_os = "linux")]
        {
            let euid = unsafe { libc::geteuid() };
            let egid = unsafe { libc::getegid() };
            host_ids_reachable_for(euid, egid, current_effective_caps())
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Guard reserved for the uid/gid-1000 transition tests (listed in [`TRANSITION_TESTS`]):
    /// returns `true` when the test may run, else prints a visible SKIP line (straight to stderr,
    /// so a normal `cargo test` run shows it, never a silent pass).
    pub(crate) fn skip_unless_host_ids(test: &str) -> bool {
        assert!(
            TRANSITION_TESTS.contains(&test),
            "{test} is guarded by skip_unless_host_ids but not in TRANSITION_TESTS; only tests \
             asserting the uid=1000/caps transition may skip, others use identity_for_current_user"
        );
        if host_ids_reachable() {
            return true;
        }
        #[cfg(target_os = "linux")]
        {
            let euid = unsafe { libc::geteuid() };
            let egid = unsafe { libc::getegid() };
            visible_stderr(&format!(
                "SKIP {test}: needs root, uid/gid 1000, or writer-host uid 1001 gid 1000 \
                 with CAP_SETUID+CAP_SETGID to transition (running as uid {euid} gid {egid})"
            ));
        }
        #[cfg(not(target_os = "linux"))]
        {
            visible_stderr(&format!(
                "SKIP {test}: the host spawn identity is Linux-only"
            ));
        }
        false
    }

    /// A temp root traversable and writable by an identity-applying test child (uid 1000) when
    /// the suite runs as root (a 0700 root-owned tempdir would hide every fixture).
    pub(crate) fn host_test_tempdir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777));
        }
        dir
    }

    /// Create the host identity's standard agent directories, traversable by the test child when
    /// the test runs as root.
    pub(crate) fn host_identity_dirs(identity: &SpawnIdentity) -> std::io::Result<()> {
        for d in [
            &identity.home,
            &identity.claude_dir,
            &identity.opencode_dir,
            &identity.tmp_dir,
            &identity.bin_dir,
            &identity.skills_dir,
        ] {
            std::fs::create_dir_all(d)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o777))?;
            }
        }
        Ok(())
    }

    #[test]
    fn host_ids_reachable_decision_covers_runner_uids_and_caps() {
        assert!(host_ids_reachable_for(0, 0, 0));
        assert!(host_ids_reachable_for(0, 127, 0));
        assert!(host_ids_reachable_for(1000, 1000, 0));
        assert!(!host_ids_reachable_for(1000, 127, 0));
        assert!(host_ids_reachable_for(
            1001,
            1000,
            CAP_SETUID_BIT | CAP_SETGID_BIT
        ));
        assert!(!host_ids_reachable_for(1001, 1000, CAP_SETUID_BIT));
        assert!(!host_ids_reachable_for(1001, 1000, CAP_SETGID_BIT));
        assert!(!host_ids_reachable_for(1001, 1000, 0));
        assert!(!host_ids_reachable_for(
            1001,
            127,
            CAP_SETUID_BIT | CAP_SETGID_BIT
        ));
        assert!(!host_ids_reachable_for(
            1002,
            1000,
            CAP_SETUID_BIT | CAP_SETGID_BIT
        ));
        // a standard GitHub runner is 1001:1001 with no caps: still unreachable
        assert!(!host_ids_reachable_for(1001, 1001, 0));
    }

    fn guarded_names(source: &str) -> Vec<String> {
        let needle = concat!("skip_unless_host_ids", "(");
        let mut names = Vec::new();
        let mut rest = source;
        while let Some(pos) = rest.find(needle) {
            rest = &rest[pos + needle.len()..];
            let trimmed = rest.trim_start();
            let Some(after_quote) = trimmed.strip_prefix('"') else {
                continue;
            };
            let Some(end) = after_quote.find('"') else {
                continue;
            };
            names.push(after_quote[..end].to_string());
        }
        names
    }

    /// The guarded-test allowlist must equal every guarded test name passed to the guard in the
    /// source, so a newly guarded (silently skipping) test fails CI until it is either listed as
    /// a real transition test or switched to `identity_for_current_user`. The message is printed
    /// straight to stderr so a normal `cargo test` run shows which tests skip, and why.
    #[test]
    fn host_identity_guarded_tests_match_the_transition_allowlist() {
        let sources = [
            ("spawn_identity.rs", include_str!("spawn_identity.rs")),
            ("serve/tests.rs", include_str!("serve/tests.rs")),
            ("serve/agents.rs", include_str!("serve/agents.rs")),
            (
                "features/opencode/rust/server_tests.rs",
                include_str!("../../features/opencode/rust/server_tests.rs"),
            ),
            ("control/tests.rs", include_str!("control/tests.rs")),
        ];
        let mut found: Vec<String> = Vec::new();
        for (_, source) in sources {
            found.extend(guarded_names(source));
        }
        found.sort();
        found.dedup();
        let mut allowed: Vec<String> = TRANSITION_TESTS.iter().map(|s| s.to_string()).collect();
        allowed.sort();
        assert_eq!(
            found, allowed,
            "every skip_unless_host_ids call must be a listed transition test"
        );
        #[cfg(target_os = "linux")]
        let (euid, egid) = unsafe { (libc::geteuid(), libc::getegid()) };
        #[cfg(not(target_os = "linux"))]
        let (euid, egid) = (0, 0);
        if host_ids_reachable() {
            visible_stderr(&format!(
                "host-identity transition tests: running {} (process uid {euid} gid {egid})",
                allowed.join(", ")
            ));
        } else {
            visible_stderr(&format!(
                "SKIP host-identity transition tests (needs root, uid/gid 1000, or writer-host \
                 1001:1000 with CAP_SETUID+CAP_SETGID; running uid {euid} gid {egid}): {}",
                allowed.join(", ")
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_identity_derives_the_image_layout_from_the_data_dir() {
        let id = SpawnIdentity::for_host_data_dir(Path::new("/data/writer"));
        assert_eq!((id.uid, id.gid), (1000, 1000));
        assert_eq!(id.home, Path::new("/data/agents/home"));
        assert_eq!(id.claude_dir, Path::new("/data/agents/claude"));
        assert_eq!(id.opencode_dir, Path::new("/data/agents/opencode"));
        assert_eq!(id.tmp_dir, Path::new("/data/agents/tmp"));
        assert_eq!(id.bin_dir, Path::new("/data/agents/bin"));
        assert_eq!(id.skills_dir, Path::new("/data/agents/skills"));
        assert_eq!(id.shared_dir, Path::new("/data/agents/shared"));
        assert_eq!(id.data_dir, Path::new("/data/writer"));
        assert_eq!(id.extra_path, [PathBuf::from("/data/agents/bin")]);
        let env: std::collections::HashMap<_, _> = id.env.iter().cloned().collect();
        assert_eq!(env["HOME"], "/data/agents/home");
        assert_eq!(env["XDG_DATA_HOME"], "/data/agents/opencode/data");
        assert_eq!(env["XDG_CONFIG_HOME"], "/data/agents/opencode/config");
        assert_eq!(env["CLAUDE_CONFIG_DIR"], "/data/agents/claude");
        assert_eq!(env["TMPDIR"], "/data/agents/tmp");
        // Git takes the vault, and only the vault, whoever owns its root
        assert_eq!(env["GIT_CONFIG_COUNT"], "1");
        assert_eq!(env["GIT_CONFIG_KEY_0"], "safe.directory");
        assert_eq!(env["GIT_CONFIG_VALUE_0"], "/data/vault");
        // a temp data dir in tests gets its sibling agents root, never /data
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("writer");
        let id = SpawnIdentity::for_host_data_dir(&data);
        assert_eq!(id.skills_dir, tmp.path().join("agents/skills"));
    }

    #[test]
    fn host_identity_resolver_decides_by_explicit_mode_ids_and_caps() {
        let inputs = |linux, container_requested, euid, egid, effective_caps| HostIdentityInputs {
            linux,
            container_requested,
            euid,
            egid,
            effective_caps,
        };
        // bare machine: not uid 1001 or no caps -> children as the caller
        assert_eq!(
            decide_host_identity(inputs(true, false, 1000, 1000, 0)),
            Ok(false)
        );
        assert_eq!(
            decide_host_identity(inputs(true, false, 1001, 1000, 0)),
            Ok(false)
        );
        // the image's writer-host uid with both caps: container identity (auto or explicit)
        assert_eq!(
            decide_host_identity(inputs(true, false, 1001, 1000, 0xc0)),
            Ok(true)
        );
        assert_eq!(
            decide_host_identity(inputs(true, true, 1001, 1000, 0xc0)),
            Ok(true)
        );
        // requested but ids/caps missing: fail at startup
        for bad in [
            (0, 0, 0),
            (1001, 1000, 0x80),
            (1001, 1000, 0x40),
            (1001, 127, 0xc0),
            (1000, 1000, 0xc0),
        ] {
            let err = decide_host_identity(inputs(true, true, bad.0, bad.1, bad.2)).unwrap_err();
            assert!(err.contains("WRITER_SERVER_CONTAINER_IDENTITY"), "{err}");
            assert!(err.contains("CAP_SETUID+CAP_SETGID"), "{err}");
        }
        // other OSes never select container mode
        assert_eq!(
            decide_host_identity(inputs(false, false, 1001, 1000, 0xc0)),
            Ok(false)
        );
        assert!(decide_host_identity(inputs(false, true, 1001, 1000, 0xc0)).is_err());
    }

    /// Without an identity a child is the user, so what it reads stays in the data folder.
    #[test]
    fn with_no_identity_a_child_reads_the_data_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let data = tmp.path().join("writer");
        assert_eq!(child_readable_dir(None, &data).unwrap(), data);
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn the_shared_folder_is_made_and_kept_0750_with_the_agents_group() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
        let tmp = tempfile::tempdir().unwrap();
        let id = tests_support::identity_for_current_user(&tmp.path().join("writer"));
        let rule = || {
            let m = std::fs::symlink_metadata(&id.shared_dir).unwrap();
            (m.is_dir(), m.mode() & 0o7777, m.uid(), m.gid())
        };
        let made = child_readable_dir(Some(&id), &id.data_dir).unwrap();
        assert_eq!(made, id.shared_dir);
        assert_eq!(rule(), (true, 0o750, id.uid, id.gid));
        // a mode someone widened goes back, and what the folder holds stays
        std::fs::write(made.join("rules.json"), "{}").unwrap();
        std::fs::set_permissions(&made, std::fs::Permissions::from_mode(0o777)).unwrap();
        child_readable_dir(Some(&id), &id.data_dir).unwrap();
        assert_eq!(rule(), (true, 0o750, id.uid, id.gid));
        assert!(made.join("rules.json").is_file());
        // a link in its place is refused, not followed
        std::fs::remove_dir_all(&made).unwrap();
        let elsewhere = tmp.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o700)).unwrap();
        symlink(&elsewhere, &made).unwrap();
        assert!(child_readable_dir(Some(&id), &id.data_dir).is_err());
        assert_eq!(std::fs::metadata(&elsewhere).unwrap().mode() & 0o777, 0o700);
    }

    #[cfg(unix)]
    #[test]
    fn the_agent_reads_the_shared_folder_and_changes_nothing_in_it() {
        use std::os::unix::fs::{chown, PermissionsExt};
        if !tests_support::skip_unless_host_ids(
            "the_agent_reads_the_shared_folder_and_changes_nothing_in_it",
        ) {
            return;
        }
        let tmp = tests_support::host_test_tempdir();
        let id = SpawnIdentity::for_host_data_dir(&tmp.path().join("writer"));
        let dir = child_readable_dir(Some(&id), &id.data_dir).unwrap();
        let file = dir.join("rules.json");
        std::fs::write(&file, "rules").unwrap();
        chown(&file, None, Some(id.gid)).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        let agent = |script: &str| {
            let args = [file.as_os_str(), dir.as_os_str()];
            run_as_agent(&id, script, &args, Duration::from_secs(30)).unwrap()
        };
        assert_eq!(agent("cat \"$1\"").stdout, b"rules");
        // SAFETY: geteuid is an always-safe libc call.
        if unsafe { libc::geteuid() } == id.uid {
            return; // the agent itself runs the test: it owns the folder
        }
        for script in [
            "echo x >> \"$1\"",
            "rm -f \"$1\"",
            "echo x > \"$2/new\"",
            "chmod 0777 \"$2\"",
        ] {
            assert!(!agent(script).status.success(), "{script}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "rules");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn capability_value_compares_the_named_line_only() {
        let status = "Name:\tprobe\nCapInh:\t0000000000000000\nCapPrm:\t00000000000000c0\nCapEff:\t00000000000000c0\nCapAmb:\t0000000000000000\n";
        assert_eq!(
            capability_value(status, "CapInh").as_deref(),
            Some("0000000000000000")
        );
        assert_eq!(
            capability_value(status, "CapPrm").as_deref(),
            Some("00000000000000c0")
        );
        assert_eq!(capability_value(status, "CapBnd"), None);
    }

    #[cfg(unix)]
    #[test]
    fn send_signal_kills_a_child_through_the_identity_seam_and_reports_a_bad_target() {
        let id = tests_support::identity_for_current_user(Path::new("/tmp/writer-test/writer"));
        for identity in [None, Some(&id)] {
            let mut child = Command::new("/bin/sh")
                .arg("-c")
                .arg("sleep 60")
                .spawn()
                .unwrap();
            let pid = child.id() as i32;
            send_signal(identity, pid, libc::SIGKILL).unwrap();
            let status = child.wait().unwrap();
            assert!(!status.success(), "{pid} was not killed through the helper");
        }
        let err = send_signal(None, i32::MAX, libc::SIGKILL).unwrap_err();
        assert!(
            err.contains("No such process") || err.contains("os error"),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn send_signal_kills_a_process_group_through_the_identity_seam() {
        use std::os::unix::process::CommandExt;
        let id = tests_support::identity_for_current_user(Path::new("/tmp/writer-test/writer"));
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c").arg("sleep 60 & echo $!; wait");
        cmd.stdout(std::process::Stdio::piped());
        cmd.process_group(0);
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        {
            use std::io::BufRead;
            let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
            out.read_line(&mut line).unwrap();
        }
        let grandchild: i32 = line.trim().parse().unwrap();
        send_signal(Some(&id), -(child.id() as i32), libc::SIGKILL).unwrap();
        let _ = child.wait();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            // SAFETY: signal 0 only checks existence.
            let alive = unsafe { libc::kill(grandchild, 0) } == 0;
            if !alive || std::time::Instant::now() >= deadline {
                assert!(!alive, "the grandchild outlived the group signal");
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    /// A helper that hangs gives its caller an error in time (`send_signal` and the program lookup
    /// both go through it).
    #[cfg(unix)]
    #[test]
    fn a_helper_that_hangs_is_an_error_within_its_limit() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("sh");
        std::fs::write(&shell, "#!/bin/sh\nexec sleep 20\n").unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut id = tests_support::identity_for_current_user(&dir.path().join("writer"));
        id.helper_shell = shell;
        let at = std::time::Instant::now();
        let err = run_as_agent(&id, "exit 0", &[], Duration::from_millis(300)).unwrap_err();
        assert!(err.contains("did not finish"), "{err}");
        assert!(at.elapsed() < Duration::from_secs(10), "{:?}", at.elapsed());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn apply_is_a_no_op_off_linux() {
        let id = tests_support::identity_for_current_user(Path::new("/data/writer"));
        let mut cmd = Command::new("sh");
        cmd.arg("-c").arg("printf ok");
        id.apply(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"ok");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn apply_sets_the_uid_gid_and_clears_every_capability_set() {
        use std::os::unix::fs::PermissionsExt;
        if !tests_support::skip_unless_host_ids(
            "apply_sets_the_uid_gid_and_clears_every_capability_set",
        ) {
            return;
        }
        let dir = tests_support::host_test_tempdir();
        let script = dir.path().join("probe.sh");
        std::fs::write(
            &script,
            "#!/bin/sh\necho uid=$(id -u) gid=$(id -g)\ngrep -E '^(Cap(Eff|Prm|Inh|Amb)|NoNewPrivs):' /proc/self/status\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let id = SpawnIdentity::for_host_data_dir(Path::new("/data/writer"));
        let mut cmd = Command::new(&script);
        id.apply(&mut cmd);
        let out = cmd.output().unwrap();
        assert!(out.status.success(), "{:?}", out);
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains("uid=1000 gid=1000"), "{text}");
        for cap in CLEARED_CAPABILITY_SETS {
            assert_eq!(
                capability_value(&text, cap).as_deref(),
                Some("0000000000000000"),
                "{cap} not cleared: {text}"
            );
        }
        assert_eq!(
            capability_value(&text, "NoNewPrivs").as_deref(),
            Some("1"),
            "{text}"
        );
    }
}
