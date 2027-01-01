//! Finding a backend's program and its version (spec 7, "Binary discovery"): `claude` for the core,
//! and any other backend's through [`Program`] (its name and its own install folders).
//!
//! Order: the backend's path setting (`agent.binary-path` for Claude; absolute, executable regular
//! file), then the app's PATH, the login-shell PATH (`plugin_env::login_path`, cached), the known
//! install dirs (`plugin_env::search_dirs`: `~/.claude/local`, Homebrew, version-manager bin
//! dirs) and the program's own `extra_dirs`. The version probe is Writer's own fixed
//! `<program> --version` with a 5 s timeout and the filtered environment; it is not a plugin
//! spawn, so it needs no consent and does not count toward the process cap. The sign-in probe is
//! Claude's own `claude auth status --json` (local, prints JSON, exit 1 when signed out, never
//! starts a login or opens a browser), same env and timeout; no other backend has one.

use super::program_file::ProgramFile;
use crate::features::scope::Spawner;
use crate::plugin_env;
use crate::process_run::{self, RunOptions};
use crate::spawn_identity::SpawnIdentity;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The version the CLI behaviour in the spec was verified against.
pub const VERIFIED_VERSION: &str = "2.1.325";
/// The version the shell gate's hook (`initialize` with a `PreToolUse` callback, answered over the
/// control channel) was probed against (`fixtures/claude-hook-pretooluse.json`); the hook is only
/// asked of a CLI that is not older. The same start request names Writer's in-process server
/// (`sdkMcpServers`, probed on 2.1.346, ADR 2026-12-15): a CLI from this version on that does not
/// take it fails closed (review #9): an error answer is a refusal (no hooks, the shell route), a
/// start that waits on the server is "the server did not start" (the hooks kept, the shell route),
/// and a start answered without the server's handshake leaves no handshake (the shell route).
pub const HOOK_VERIFIED_VERSION: &str = "2.1.335";
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum BinarySource {
    Override,
    Path,
    LoginPath,
    KnownDir,
}

/// Where `claude` is and what the CLI says about itself; `searched` holds the directories tried
/// when nothing was found (`[]` when found).
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentBinaryInfo {
    pub found: bool,
    pub path: Option<String>,
    pub version: Option<String>,
    pub source: Option<BinarySource>,
    pub searched: Vec<String>,
    /// `Some(false)` only when the CLI itself says it is signed out; `None` = unknown (probe
    /// failed, timed out, or printed something unrecognised).
    pub authenticated: Option<bool>,
    /// A non-sensitive label (sign-in method and plan, e.g. `claude.ai, enterprise`); never an
    /// email, organisation, id or path.
    pub account: Option<String>,
    /// Whether the version found is one Writer supports: `None` when the backend has no such rule
    /// (Claude) or the version is unknown. Filled by the backend that has a rule.
    pub supported: Option<bool>,
    /// The oldest version Writer supports, for the card that says it does not.
    pub min_version: Option<String>,
}

/// Result of `claude auth status`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthStatus {
    pub authenticated: Option<bool>,
    pub account: Option<String>,
}

fn safe_label(s: &str) -> Option<String> {
    let t = s.trim();
    let ok = !t.is_empty()
        && t.len() <= 32
        && t.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_'));
    ok.then(|| t.to_string())
}

/// Parse the output of `claude auth status --json`. Defensive: anything that is not a JSON
/// object with a boolean `loggedIn` is "unknown". Only `authMethod` and `subscriptionType` are
/// ever read besides `loggedIn`, so an email, organisation or id cannot leak from here.
pub fn parse_auth_status(stdout: &str) -> AuthStatus {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        return AuthStatus::default();
    };
    let Some(logged_in) = v.get("loggedIn").and_then(|b| b.as_bool()) else {
        return AuthStatus::default();
    };
    let account = logged_in
        .then(|| {
            let part = |k: &str| v.get(k).and_then(|x| x.as_str()).and_then(safe_label);
            let parts: Vec<String> = [part("authMethod"), part("subscriptionType")]
                .into_iter()
                .flatten()
                .filter(|p| p != "none")
                .collect();
            (!parts.is_empty()).then(|| parts.join(", "))
        })
        .flatten();
    AuthStatus {
        authenticated: Some(logged_in),
        account,
    }
}

/// Pure lookup of the `claude` program, no probe. `app`/`login` are PATH-style strings.
pub fn locate(
    override_path: Option<&str>,
    app: &str,
    login: &str,
    home: Option<&Path>,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    locate_program(&CLAUDE, override_path, app, login, home)
}

/// A backend's program: its name and the install folders, relative to the home folder, searched
/// besides the ones every program shares (`plugin_env::search_dirs`). Core names none but its own.
#[derive(Debug, Clone, Copy)]
pub struct Program {
    pub name: &'static str,
    pub extra_dirs: &'static [&'static str],
}

/// The program of the core's own backend, the one this module was written for.
pub const CLAUDE: Program = Program {
    name: "claude",
    extra_dirs: &[],
};

/// [`locate`] for any backend's program: the one lookup, so the order (override, app PATH, login
/// PATH, known install folders) is the same for every backend.
pub fn locate_program(
    program: &Program,
    override_path: Option<&str>,
    app: &str,
    login: &str,
    home: Option<&Path>,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    locate_program_as(None, program, override_path, app, login, home)
}

/// [`locate_program`] with the extra directories of `identity` (the host's `/data/agents/bin`, SPECs/server-mode-spec.md §5.3) searched before the known
/// install folders.
fn locate_program_as(
    identity: Option<&SpawnIdentity>,
    program: &Program,
    override_path: Option<&str>,
    app: &str,
    login: &str,
    home: Option<&Path>,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    let extra_dirs: &[PathBuf] = identity.map_or(&[], |i| &i.extra_path);
    if let Some(o) = override_path.map(str::trim).filter(|o| !o.is_empty()) {
        let found = Path::new(o)
            .is_absolute()
            .then(|| plugin_env::which_in(o, &[]).ok().flatten())
            .flatten();
        let searched = if found.is_some() {
            vec![]
        } else {
            vec![o.to_string()]
        };
        return (found.map(|p| (p, BinarySource::Override)), searched);
    }
    let app_dirs: Vec<PathBuf> = std::env::split_paths(app).collect();
    let login_dirs: Vec<PathBuf> = std::env::split_paths(login).collect();
    // host-provided dirs (the server image's /data/agents/bin) win over the user's environment
    let mut dirs: Vec<PathBuf> = extra_dirs.to_vec();
    for d in plugin_env::search_dirs(login, app, home) {
        if !dirs.contains(&d) {
            dirs.push(d);
        }
    }
    if let Some(h) = home {
        for extra in program.extra_dirs {
            let d = h.join(extra);
            if !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    // Test builds never search the developer's real install dirs (B19/S7): only the caller's
    // extra dirs (a host identity's bin_dir) and temp-dir paths are searched, so a test can
    // never start the real claude/opencode found on the machine.
    #[cfg(test)]
    {
        let temp = std::env::temp_dir();
        let home_temp = home.is_some_and(|h| h.starts_with(&temp));
        dirs.retain(|d| {
            if d == Path::new("/usr/local/bin") || d == Path::new("/opt/homebrew/bin") {
                return false;
            }
            extra_dirs.contains(d)
                || d.starts_with(&temp)
                || (home_temp && home.is_some_and(|h| d.starts_with(h)))
                // a path that does not exist cannot start a program and stays listed
                || !d.exists()
        });
    }
    let hit = plugin_env::which_in(program.name, &dirs).ok().flatten();
    let Some(hit) = hit else {
        return (
            None,
            dirs.iter()
                .map(|d| d.to_string_lossy().into_owned())
                .collect(),
        );
    };
    let dir = hit.parent().map(Path::to_path_buf).unwrap_or_default();
    let source = if app_dirs.contains(&dir) {
        BinarySource::Path
    } else if login_dirs.contains(&dir) {
        BinarySource::LoginPath
    } else {
        BinarySource::KnownDir
    };
    (Some((hit, source)), vec![])
}

/// `2.1.325 (Claude Code)` -> `2.1.325`; `othercli v2.4.0` -> `2.4.0` (a leading `v` is dropped);
/// `2.5.1-beta.1` and `2.5.1+build.7` keep their suffix (a backend may refuse a pre-release, and
/// its status says which version it found).
pub fn parse_version(out: &str) -> Option<String> {
    out.split_whitespace()
        .map(|t| t.strip_prefix('v').unwrap_or(t))
        .find(|t| {
            let (core, suffix) = t.split_at(t.find(['-', '+']).unwrap_or(t.len()));
            !core.is_empty()
                && core.split('.').count() >= 2
                && core
                    .split('.')
                    .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                && (suffix.is_empty()
                    || (suffix.len() > 1
                        && suffix[1..]
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))))
        })
        .map(str::to_string)
}

/// `true` only for a known version older than the verified one (releases only: a pre-release of
/// the verified release is not older here).
pub fn is_older_than_verified(version: Option<&str>) -> bool {
    version.is_some_and(|v| {
        crate::version::compare_release(v, VERIFIED_VERSION) == Some(std::cmp::Ordering::Less)
    })
}

/// `true` only for a known version that is not older than [`HOOK_VERIFIED_VERSION`]: the CLI the
/// hook was verified against, or a newer one. An unknown version is not trusted with it.
pub fn can_run_hook(version: Option<&str>) -> bool {
    version.is_some_and(|v| {
        matches!(
            crate::version::compare_release(v, HOOK_VERIFIED_VERSION),
            Some(std::cmp::Ordering::Greater | std::cmp::Ordering::Equal)
        )
    })
}

type ProbeKey = (PathBuf, ProgramFile);

/// What a version probe left: the CLI's answer (kept for good), or a probe that did not finish
/// (kept for [`PROBE_RETRY_AFTER`] only).
#[derive(Clone)]
enum Probed {
    Answered(Option<String>),
    Unfinished(Instant),
}
static PROBES: Mutex<Option<HashMap<ProbeKey, Probed>>> = Mutex::new(None);

/// How long a probe that did not finish stands: a CLI that always hangs does not cost the probe's
/// wait on every chat start, and one that was only slow (under load) is asked again soon.
const PROBE_RETRY_AFTER: Duration = Duration::from_secs(60);

/// `claude --version`, cached per path and file ([`ProgramFile`]). Blocks up to 5 s: blocking thread only.
pub fn probe_version(
    spawner: &Spawner,
    program: &Path,
    injected: &[(String, String)],
) -> Option<String> {
    let timeout = crate::process_run::answer_limit(PROBE_TIMEOUT);
    probe_version_within(spawner, program, timeout, PROBE_RETRY_AFTER, injected)
}

/// [`probe_version`] with its limits. An answer is cached for good; a probe that did not finish
/// (timed out under load, could not start) only for `retry_after`, then it is asked again, never
/// remembered as "no version" for the run (that would keep the shell gate's hook off, since a CLI
/// of unknown version is not asked for it, `can_run_hook`).
fn probe_version_within(
    spawner: &Spawner,
    program: &Path,
    timeout: Duration,
    retry_after: Duration,
    injected: &[(String, String)],
) -> Option<String> {
    let key = ProgramFile::of(program).map(|file| (program.to_path_buf(), file));
    if let Some(k) = &key {
        match PROBES.lock().as_ref().and_then(|m| m.get(k)) {
            Some(Probed::Answered(v)) => return v.clone(),
            Some(Probed::Unfinished(at)) if at.elapsed() < retry_after => return None,
            _ => {}
        }
    }
    let probed = match probe_capture(spawner, program, &["--version"], timeout, injected) {
        Some((ok, out)) => Probed::Answered(ok.then(|| parse_version(&out)).flatten()),
        None => Probed::Unfinished(Instant::now()),
    };
    log::info!(
        target: "agent",
        "agent: version probe {}",
        match &probed {
            Probed::Answered(v) => format!("finished (version known: {})", v.is_some()),
            Probed::Unfinished(_) => "did not finish; asked again later".into(),
        }
    );
    if let Some(k) = key {
        PROBES
            .lock()
            .get_or_insert_with(HashMap::new)
            .insert(k, probed.clone());
    }
    match probed {
        Probed::Answered(v) => v,
        Probed::Unfinished(_) => None,
    }
}

/// Run `program args...` with the filtered environment (`env::current`) in `cwd`, optional
/// stdin text (written, then closed), at most `max_out` bytes of stdout, through the one bounded
/// runner on the agent's scope (`process_run`): the whole group is killed at `timeout` or when the
/// scope stops. Returns whether it exited 0 and its stdout, whatever the exit status, or `None`
/// when it could not start, timed out or was stopped. The one place Writer runs a fixed,
/// short-lived `claude` command outside a chat session (version, sign-in, chat title).
#[allow(clippy::too_many_arguments)]
pub fn run_capture(
    spawner: &Spawner,
    program: &Path,
    args: &[String],
    cwd: &Path,
    stdin_text: Option<&str>,
    timeout: Duration,
    max_out: u64,
    injected: &[(String, String)],
) -> Option<(bool, String)> {
    let (cmd, opts) = capture_command(
        spawner, program, args, cwd, stdin_text, timeout, max_out, injected,
    );
    let out = process_run::run(spawner, cmd, &opts).ok()?;
    Some((out.ok(), out.stdout))
}

/// [`run_capture`] for a program whose answer comes first and which may then fail to end (the
/// model list: it answers, then waits): what it printed is returned even when the timeout ended
/// it, the first and the last bytes when more than `max_out` (the answer is first). `None` only
/// when it could not start or was stopped.
#[allow(clippy::too_many_arguments)]
pub fn run_capture_partial(
    spawner: &Spawner,
    program: &Path,
    args: &[String],
    cwd: &Path,
    stdin_text: Option<&str>,
    timeout: Duration,
    max_out: u64,
    injected: &[(String, String)],
) -> Option<String> {
    let (cmd, opts) = capture_command(
        spawner, program, args, cwd, stdin_text, timeout, max_out, injected,
    );
    // a wrapper that answers, leaves a background process holding the pipe and exits must still
    // give its answer: the group is ended with the program
    let opts = opts.kill_group_on_exit();
    let done = process_run::run_to_end(spawner, cmd, &opts, process_run::Keep::Ends).ok()?;
    Some(done.output.stdout)
}

/// The one command line of a fixed, short-lived `claude` run: the filtered environment, no
/// stderr, the stdin text when there is one.
#[allow(clippy::too_many_arguments)]
fn capture_command(
    spawner: &Spawner,
    program: &Path,
    args: &[String],
    cwd: &Path,
    stdin_text: Option<&str>,
    timeout: Duration,
    max_out: u64,
    injected: &[(String, String)],
) -> (Command, RunOptions) {
    let env = super::env::current_with(spawner.identity().as_deref(), injected, None);
    let cmd = helper_command(spawner, program, args, cwd, env);
    let mut opts = RunOptions::new(timeout).max_out(max_out);
    if let Some(text) = stdin_text {
        opts = opts.stdin(text);
    }
    (cmd, opts)
}

/// A `claude` Writer runs outside a chat, held as an agent's child ([`Spawner::command`]) and with
/// `env` alone, which `agent::env` made. Its stdout is read, its stderr goes nowhere, and it has no
/// stdin unless the caller gives it one.
pub(super) fn helper_command(
    spawner: &Spawner,
    program: &Path,
    args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    cwd: &Path,
    env: Vec<(String, String)>,
) -> Command {
    let mut cmd = spawner.command(program);
    cmd.args(args)
        .env_clear()
        .envs(env)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    cmd
}

/// [`run_capture`] for a probe: no stdin, in the temp dir, the first 16 KiB.
fn probe_capture(
    spawner: &Spawner,
    program: &Path,
    args: &[&str],
    timeout: Duration,
    injected: &[(String, String)],
) -> Option<(bool, String)> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    run_capture(
        spawner,
        program,
        &args,
        &std::env::temp_dir(),
        None,
        timeout,
        16 * 1024,
        injected,
    )
}

const AUTH_TTL: Duration = Duration::from_secs(10);
/// (program, fingerprint of the injected env): a changed credential asks the CLI again at once.
type AuthKey = (PathBuf, u64);
static AUTH_PROBES: Mutex<Option<HashMap<AuthKey, (Instant, AuthStatus)>>> = Mutex::new(None);

fn env_fingerprint(injected: &[(String, String)]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    injected.hash(&mut h);
    h.finish()
}

/// `claude auth status --json`, cached for a few seconds per program so "Re-detect" after
/// signing in is fresh but a burst of calls is one process. Blocking (up to 5 s).
pub fn probe_auth(spawner: &Spawner, program: &Path, injected: &[(String, String)]) -> AuthStatus {
    let timeout = crate::process_run::answer_limit(PROBE_TIMEOUT);
    probe_auth_with(spawner, program, timeout, injected)
}

fn probe_auth_with(
    spawner: &Spawner,
    program: &Path,
    timeout: Duration,
    injected: &[(String, String)],
) -> AuthStatus {
    let key = (program.to_path_buf(), env_fingerprint(injected));
    if let Some((at, st)) = AUTH_PROBES.lock().as_ref().and_then(|m| m.get(&key)) {
        if at.elapsed() < AUTH_TTL {
            return st.clone();
        }
    }
    // exit status is 1 when signed out, so only the printed JSON counts
    let status = probe_capture(
        spawner,
        program,
        &["auth", "status", "--json"],
        timeout,
        injected,
    )
    .map(|(_, out)| parse_auth_status(&out))
    .unwrap_or_default();
    // never the account label, never the output
    log::info!(
        target: "agent",
        "agent: sign-in probe finished (known: {}, signed in: {:?})",
        status.authenticated.is_some(),
        status.authenticated
    );
    AUTH_PROBES
        .lock()
        .get_or_insert_with(HashMap::new)
        .insert(key, (Instant::now(), status.clone()));
    status
}

/// [`locate`] with the real environment. Blocking when it needs the login shell's PATH.
fn locate_here(
    program: &Program,
    override_path: Option<&str>,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    let app = crate::plugin_env::app_path();
    // the login shell is only needed without an override
    let login = if override_path.is_some_and(|o| !o.trim().is_empty()) {
        String::new()
    } else {
        plugin_env::login_path()
    };
    locate_program(
        program,
        override_path,
        &app,
        &login,
        plugin_env::home_dir().as_deref(),
    )
}

/// [`locate_here`] with the host identity's home and extra directories (`/data/agents/bin`). The
/// host has no login shell to ask and never searches the desktop account's home; the process PATH
/// is filtered of any directory under the desktop home.
fn locate_host(
    program: &Program,
    override_path: Option<&str>,
    identity: &SpawnIdentity,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    let desktop_home = plugin_env::home_dir();
    let dirs: Vec<PathBuf> = std::env::split_paths(&crate::plugin_env::app_path())
        .filter(|d| desktop_home.as_deref().is_none_or(|h| !d.starts_with(h)))
        .collect();
    let app = std::env::join_paths(dirs)
        .ok()
        .and_then(|p| p.into_string().ok())
        .unwrap_or_default();
    let home = Some(identity.home.as_path());
    locate_program_as(Some(identity), program, override_path, &app, "", home)
}

/// Program discovery for a spawn: when the spawner carries a host identity, the host's home and
/// extra dirs (`/data/agents/bin`); on the desktop, the user's home and search dirs.
pub fn locate_with(
    spawner: &Spawner,
    program: &Program,
    override_path: Option<&str>,
) -> (Option<(PathBuf, BinarySource)>, Vec<String>) {
    match spawner.identity() {
        Some(identity) => locate_host(program, override_path, &identity),
        None => locate_here(program, override_path),
    }
}

/// [`locate_with`]'s path alone, without any probe. Blocking (login shell on the desktop).
pub fn find_with(
    spawner: &Spawner,
    program: &Program,
    override_path: Option<&str>,
) -> Option<PathBuf> {
    locate_with(spawner, program, override_path)
        .0
        .map(|(path, _)| path)
}

/// The `agent_detect_binary` result. Blocking (login shell, version probe).
pub fn detect(
    spawner: &Spawner,
    override_path: Option<&str>,
    injected: &[(String, String)],
) -> AgentBinaryInfo {
    detect_program(spawner, &CLAUDE, override_path, true, injected)
}

/// [`detect`] for any backend's program. `probe_sign_in` runs `claude auth status`, which only
/// Claude has: another backend reports `authenticated: None` (unknown) and finds out at send time.
pub fn detect_program(
    spawner: &Spawner,
    program: &Program,
    override_path: Option<&str>,
    probe_sign_in: bool,
    injected: &[(String, String)],
) -> AgentBinaryInfo {
    let (found, searched) = locate_with(spawner, program, override_path);
    detect_located(spawner, program, found, searched, probe_sign_in, injected)
}

fn detect_located(
    spawner: &Spawner,
    _program: &Program,
    found: Option<(PathBuf, BinarySource)>,
    searched: Vec<String>,
    probe_sign_in: bool,
    injected: &[(String, String)],
) -> AgentBinaryInfo {
    match found {
        Some((path, source)) => {
            let auth = if probe_sign_in {
                probe_auth(spawner, &path, injected)
            } else {
                AuthStatus::default()
            };
            AgentBinaryInfo {
                found: true,
                version: probe_version(spawner, &path, injected),
                authenticated: auth.authenticated,
                account: auth.account,
                path: Some(path.to_string_lossy().into_owned()),
                source: Some(source),
                searched,
                supported: None,
                min_version: None,
            }
        }
        None => AgentBinaryInfo {
            authenticated: None,
            account: None,
            found: false,
            path: None,
            version: None,
            source: None,
            searched,
            supported: None,
            min_version: None,
        },
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn exe(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        crate::test_script::write_program(path, body);
    }

    #[test]
    fn version_parsing_and_comparison() {
        assert_eq!(
            parse_version("2.1.325 (Claude Code)\n").as_deref(),
            Some("2.1.325")
        );
        assert_eq!(parse_version("othercli v2.4.0\n").as_deref(), Some("2.4.0"));
        // a valid pre-release or build suffix is kept (a backend that refuses a pre-release says so);
        // the comparisons below use the numbers only
        assert_eq!(
            parse_version("othercli 2.5.1-beta.1\n").as_deref(),
            Some("2.5.1-beta.1")
        );
        assert_eq!(
            parse_version("v2.5.1+build.7").as_deref(),
            Some("2.5.1+build.7")
        );
        assert_eq!(
            parse_version("2.1.325 (Claude Code)").as_deref(),
            Some("2.1.325")
        );
        assert_eq!(parse_version("2.5.1-"), None);
        assert_eq!(parse_version("2.5.x"), None);
        assert!(is_older_than_verified(Some("2.1.324-beta.1")));
        assert!(!is_older_than_verified(Some("2.1.325-beta.1")));
        assert!(can_run_hook(Some("2.1.335-rc.1")));
        assert_eq!(parse_version("v"), None);
        assert_eq!(parse_version("nonsense"), None);
        assert!(is_older_than_verified(Some("2.1.324")));
        assert!(is_older_than_verified(Some("1.9.999")));
        assert!(!is_older_than_verified(Some("2.1.325")));
        assert!(!is_older_than_verified(Some("2.10.0")));
        assert!(!is_older_than_verified(None), "unknown is not old");
        // the hook is asked only of a version it was probed on, never of an unknown one
        assert!(!can_run_hook(None));
        assert!(!can_run_hook(Some("2.1.334")));
        assert!(can_run_hook(Some(HOOK_VERIFIED_VERSION)));
        assert!(can_run_hook(Some("2.10.0")));
    }

    #[test]
    fn locate_orders_override_path_login_known() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        let app_bin = p.join("app");
        let login_bin = p.join("login");
        let home = p.join("home");
        exe(&app_bin.join("claude"), "#!/bin/sh\n");
        exe(&login_bin.join("claude"), "#!/bin/sh\n");
        exe(&home.join(".claude/local/claude"), "#!/bin/sh\n");
        let app = app_bin.to_string_lossy().into_owned();
        let login = login_bin.to_string_lossy().into_owned();

        let (f, _) = locate(None, &app, "", Some(&home));
        assert_eq!(f.unwrap().1, BinarySource::Path);
        // the login PATH is searched before the app's (existing plugin_env order)
        let (f, _) = locate(None, &app, &login, Some(&home));
        assert_eq!(f.unwrap().1, BinarySource::LoginPath);
        let (f, _) = locate(None, "", &login, Some(&home));
        assert_eq!(f.unwrap().1, BinarySource::LoginPath);
        let (f, _) = locate(None, "", "", Some(&home));
        let (path, source) = f.unwrap();
        assert_eq!(source, BinarySource::KnownDir);
        assert!(path.ends_with(".claude/local/claude"));

        let custom = p.join("custom/my-claude");
        exe(&custom, "#!/bin/sh\n");
        let (f, _) = locate(Some(custom.to_str().unwrap()), &app, &login, Some(&home));
        assert_eq!(f.unwrap(), (custom.clone(), BinarySource::Override));

        // invalid overrides are reported, never silently replaced by a PATH hit
        for bad in ["relative/claude", p.join("nope").to_str().unwrap()] {
            let (f, searched) = locate(Some(bad), &app, &login, Some(&home));
            assert!(f.is_none());
            assert_eq!(searched, vec![bad.to_string()]);
        }
    }

    #[test]
    fn auth_status_parsing() {
        // signed in: only the method and plan become the label, never email/org/ids
        let signed_in = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty",
            "email":"someone@example.com","orgId":"org-123","orgName":"Example Org",
            "subscriptionType":"enterprise"}"#;
        let st = parse_auth_status(signed_in);
        assert_eq!(st.authenticated, Some(true));
        assert_eq!(st.account.as_deref(), Some("claude.ai, enterprise"));
        let label = st.account.unwrap();
        assert!(!label.contains('@') && !label.contains("Example") && !label.contains("org-"));
        // signed out
        let out =
            parse_auth_status(r#"{"loggedIn":false,"authMethod":"none","loginExpiresAt":null}"#);
        assert_eq!(
            out,
            AuthStatus {
                authenticated: Some(false),
                account: None
            }
        );
        // a hostile or odd label is dropped, the sign-in state is kept
        let odd = parse_auth_status(
            r#"{"loggedIn":true,"authMethod":"me@x.com","subscriptionType":"a/b"}"#,
        );
        assert_eq!(
            odd,
            AuthStatus {
                authenticated: Some(true),
                account: None
            }
        );
        // anything else is unknown, never "signed out"
        for garbage in [
            "",
            "Not logged in.",
            "{",
            "[]",
            r#"{"loggedIn":"no"}"#,
            r#"{"status":"ok"}"#,
        ] {
            assert_eq!(
                parse_auth_status(garbage),
                AuthStatus::default(),
                "{garbage:?}"
            );
        }
    }

    #[test]
    fn auth_probe_reads_exit_1_stdout_and_treats_failures_as_unknown() {
        let d = tempfile::tempdir().unwrap();
        let signed_out = d.path().join("out/claude");
        exe(
            &signed_out,
            "#!/bin/sh\n[ \"$1 $2 $3\" = \"auth status --json\" ] && echo '{\"loggedIn\":false}' && exit 1\nexit 2\n",
        );
        assert_eq!(
            probe_auth_with(
                &Spawner::detached(),
                &signed_out,
                crate::test_script::PATIENCE,
                &[],
            )
            .authenticated,
            Some(false)
        );
        let signed_in = d.path().join("in/claude");
        exe(
            &signed_in,
            "#!/bin/sh\necho '{\"loggedIn\":true,\"authMethod\":\"apiKey\"}'\n",
        );
        let st = probe_auth_with(
            &Spawner::detached(),
            &signed_in,
            crate::test_script::PATIENCE,
            &[],
        );
        assert_eq!(
            (st.authenticated, st.account.as_deref()),
            (Some(true), Some("apiKey"))
        );
        let garbage = d.path().join("garbage/claude");
        exe(&garbage, "#!/bin/sh\necho 'what'\n");
        assert_eq!(
            probe_auth_with(
                &Spawner::detached(),
                &garbage,
                crate::test_script::PATIENCE,
                &[],
            ),
            AuthStatus::default()
        );
        // a hang is killed at the timeout and is unknown
        let hang = d.path().join("hang/claude");
        exe(&hang, &format!("#!/bin/sh\n{}\n", crate::test_script::HANG));
        let t = Instant::now();
        assert_eq!(
            probe_auth_with(&Spawner::detached(), &hang, Duration::from_millis(300), &[],),
            AuthStatus::default()
        );
        assert!(t.elapsed() < crate::test_script::PATIENCE);
        // cannot start at all
        assert_eq!(
            probe_auth_with(
                &Spawner::detached(),
                &d.path().join("missing"),
                Duration::from_secs(1),
                &[],
            ),
            AuthStatus::default()
        );
    }

    #[test]
    fn not_found_lists_searched_dirs() {
        let d = tempfile::tempdir().unwrap();
        let (f, searched) = locate(
            None,
            "/nonexistent-dir-a",
            "/nonexistent-dir-b",
            Some(d.path()),
        );
        // a machine with a real `claude` in /usr/local/bin or /opt/homebrew/bin would find it
        if f.is_none() {
            assert!(searched.iter().any(|s| s == "/nonexistent-dir-a"));
            assert!(searched.iter().any(|s| s == "/nonexistent-dir-b"));
        }
    }

    #[test]
    fn probe_reads_the_fake_version_and_caches() {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("claude");
        exe(
            &fake,
            "#!/bin/sh\n[ \"$1\" = \"--version\" ] && echo '2.1.325 (Claude Code)'\n",
        );
        assert_eq!(
            probe_version(&Spawner::detached(), &fake, &[]).as_deref(),
            Some("2.1.325")
        );
        let broken = d.path().join("broken");
        exe(&broken, "#!/bin/sh\nexit 1\n");
        assert_eq!(probe_version(&Spawner::detached(), &broken, &[]), None);
    }

    /// A probe that did not finish in time is not remembered as "no version" for the run: it
    /// stands for its retry window (a CLI that always hangs costs one wait, not one per chat), then
    /// the next probe asks again. Wide margins: a 3 s sleep against a 1 s limit, a 30 s limit for
    /// the answer.
    #[test]
    fn a_probe_that_timed_out_stands_for_its_window_then_is_asked_again() {
        let d = tempfile::tempdir().unwrap();
        let fake = d.path().join("claude");
        let slow = d.path().join("slow");
        std::fs::write(&slow, "").unwrap();
        exe(
            &fake,
            &format!(
                "#!/bin/sh\n[ -e '{}' ] && sleep 3\n[ \"$1\" = \"--version\" ] && echo '2.1.335 (Claude Code)'\n",
                slow.display()
            ),
        );
        let sp = Spawner::detached();
        let (short, long) = (Duration::from_secs(1), Duration::from_secs(30));
        assert_eq!(
            probe_version_within(&sp, &fake, short, Duration::from_secs(600), &[]),
            None
        );
        std::fs::remove_file(&slow).unwrap();
        // inside the window: not asked again, even though it would answer now
        assert_eq!(
            probe_version_within(&sp, &fake, long, Duration::from_secs(600), &[]),
            None
        );
        // past it: asked again, and the answer is kept
        assert_eq!(
            probe_version_within(&sp, &fake, long, Duration::ZERO, &[]).as_deref(),
            Some("2.1.335")
        );
        assert_eq!(
            probe_version_within(&sp, &fake, long, Duration::from_secs(600), &[]).as_deref(),
            Some("2.1.335")
        );
    }

    #[test]
    fn a_program_searches_its_own_folders_and_no_other_programs() {
        let home = tempfile::tempdir().unwrap();
        let bin = home.path().join(".other-agent/bin");
        std::fs::create_dir_all(&bin).unwrap();
        let prog = bin.join("other-agent-cli");
        crate::test_script::write_program(&prog, "#!/bin/sh\n");
        let other = Program {
            name: "other-agent-cli",
            extra_dirs: &[".other-agent/bin"],
        };
        // its own folder is searched for it
        let (found, _) = locate_program(&other, None, "", "", Some(home.path()));
        assert_eq!(found.unwrap().0, prog);
        // and for Claude, the core, there is no other backend's folder: not in the folders it searches,
        // and its own name is not found there
        let (found, searched) = locate_program(&CLAUDE, None, "", "", Some(home.path()));
        assert!(found.is_none_or(|(p, _)| !p.starts_with(home.path())));
        assert!(
            !searched.iter().any(|d| d.contains(".other-agent")),
            "{searched:?}"
        );
        let shared = crate::plugin_env::search_dirs("", "", Some(home.path()));
        assert!(!shared
            .iter()
            .any(|d| d.to_string_lossy().contains(".other-agent")));
    }
    #[test]
    fn test_discovery_never_searches_the_developers_real_install_dirs() {
        let home = tempfile::tempdir().unwrap();
        let id =
            crate::spawn_identity::SpawnIdentity::for_host_data_dir(&home.path().join("writer"));
        crate::spawn_identity::tests_support::host_identity_dirs(&id).unwrap();
        let spawner = Spawner::for_host(std::sync::Arc::new(id));
        let (found, searched) = locate_with(&spawner, &CLAUDE, None);
        let searched_all: Vec<String> = searched.clone();
        assert!(
            found.is_none(),
            "no claude in the temp host identity: {found:?}"
        );
        for d in searched_all {
            assert!(
                !d.starts_with("/usr/local/bin") && !d.starts_with("/opt/homebrew/bin"),
                "a test build searched a real developer install dir: {d}"
            );
        }
    }
}
