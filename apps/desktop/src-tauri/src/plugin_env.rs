//! Native environment helpers for plugins that drive CLIs (Copilot Agent
//! Mode, Claude Code): executable lookup, the login-shell PATH, an allow-listed
//! environment snapshot and a read-only metadata probe. None of these spawns a
//! plugin-chosen process, so none needs the consent dialog. The command layer
//! restricts all of them to trusted vaults.

use parking_lot::Mutex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const START: &str = "__WRITER_PATH_START__";
const END: &str = "__WRITER_PATH_END__";
const LOGIN_SCRIPT: &str =
    "printf '%s' __WRITER_PATH_START__; printenv PATH; printf '%s' __WRITER_PATH_END__";
const LOGIN_TIMEOUT: Duration = Duration::from_secs(10);
pub const PROBE_MAX_PATHS: usize = 256;

/* ------------------------------------------------------------- login PATH */

/// Run `shell args...` and pull PATH out from between the markers, ignoring
/// whatever banner or rc-file noise surrounds it. SIGKILLs the group on timeout.
pub fn run_login_shell(shell: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut cmd = Command::new(shell);
    crate::host_env::apply(&mut cmd);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn().ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = out.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(10)),
            _ => {
                #[cfg(unix)]
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.kill();
                let _ = child.wait();
                log::debug!("plugin login shell timed out");
                return None;
            }
        }
    }
    let buf = rx.recv_timeout(Duration::from_secs(2)).ok()?;
    parse_marked_path(&String::from_utf8_lossy(&buf))
}

pub fn parse_marked_path(s: &str) -> Option<String> {
    let from = s.find(START)? + START.len();
    let len = s[from..].find(END)?;
    let p = s[from..from + len].trim();
    (!p.is_empty() && !p.contains('\0')).then(|| p.to_string())
}

/// Computed once per app run (single flight): later callers get the cached
/// value, including a cached fallback so a broken shell is not retried.
pub struct LoginPathCache(Mutex<Option<String>>);

impl LoginPathCache {
    pub const fn new() -> Self {
        Self(Mutex::new(None))
    }

    pub fn get_with(
        &self,
        run: impl FnOnce() -> Option<String>,
        fallback: impl FnOnce() -> String,
    ) -> String {
        let mut g = self.0.lock();
        if let Some(p) = g.as_ref() {
            return p.clone();
        }
        let p = match run() {
            Some(p) => p,
            None => {
                log::debug!("plugin login PATH unavailable, using the app PATH");
                fallback()
            }
        };
        log::debug!("plugin login PATH resolved (len {})", p.len());
        *g = Some(p.clone());
        p
    }
}

impl Default for LoginPathCache {
    fn default() -> Self {
        Self::new()
    }
}

static LOGIN_PATH: LoginPathCache = LoginPathCache::new();

pub(crate) fn app_path() -> String {
    crate::host_env::var("PATH")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg_attr(all(test, unix), allow(dead_code))]
fn ask_login_shell() -> Option<String> {
    let shell = login_shell()?;
    run_login_shell(&shell, &["-ilc", LOGIN_SCRIPT], LOGIN_TIMEOUT)
}

/// The unit tests never start the developer's login shell: it is slow, it may fail, and what it
/// answers is no part of what they prove. [`run_login_shell`] is tested on its own.
#[cfg(all(test, unix))]
fn test_login_path() -> Option<String> {
    crate::test_script::git_dir().map(|dir| dir.to_string_lossy().into_owned())
}

/// The user's login-shell PATH (cached). Blocks up to 10 s the first time.
///
/// Only when compiled with the `e2e` cargo feature, the directories listed in
/// `WRITER_E2E_EXTRA_PATH` (a PATH-style list) are prepended, so an end-to-end
/// test can make `plugin_which("claude")` find a fake CLI without touching the
/// user's shell rc files. Release builds do not contain this code.
pub fn login_path() -> String {
    #[cfg(not(all(test, unix)))]
    let read = ask_login_shell;
    #[cfg(all(test, unix))]
    let read = test_login_path;
    let base = LOGIN_PATH.get_with(read, app_path);
    #[cfg(feature = "e2e")]
    let base = prepend_extra_path(
        &base,
        std::env::var("WRITER_E2E_EXTRA_PATH").ok().as_deref(),
    );
    base
}

/// `extra` (absolute entries only) in front of `base`.
#[cfg_attr(not(feature = "e2e"), allow(dead_code))]
pub fn prepend_extra_path(base: &str, extra: Option<&str>) -> String {
    let Some(extra) = extra.filter(|e| !e.is_empty()) else {
        return base.to_string();
    };
    let mut dirs: Vec<PathBuf> = std::env::split_paths(extra)
        .filter(|d| d.is_absolute())
        .collect();
    dirs.extend(std::env::split_paths(base));
    std::env::join_paths(dirs)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| base.to_string())
}

/* ------------------------------------------------------------------ which */

#[cfg(test)]
thread_local! {
    static TEST_HOME: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

/// `f` with `home` as the user's home, on this thread only.
#[cfg(test)]
pub(crate) fn with_home<T>(home: &Path, f: impl FnOnce() -> T) -> T {
    let before = TEST_HOME.replace(Some(home.to_path_buf()));
    let out = f();
    TEST_HOME.set(before);
    out
}

/// Set by a server whose agents have folders of their own: its own home is its data folder. In the
/// image the account's home is the agents', and a program or a setting looked for there would be one
/// an agent put there.
static SERVER_HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Makes `home` what [`home_dir`] answers in this process, once.
pub fn use_home(home: &Path) {
    let _ = SERVER_HOME.set(home.to_path_buf());
}

/// The user's home: the account database's (`getpwuid`), never `$HOME` of the process, which a
/// caller that starts Writer (`HOME=/tmp/x writer`) chooses. Tests honour `$HOME` (they point it
/// at a temporary folder); `USERPROFILE` is the fallback where there is no account database.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(test)]
    if let Some(home) = TEST_HOME.with_borrow(Clone::clone) {
        return Some(home);
    }
    if let Some(home) = SERVER_HOME.get() {
        return Some(home.clone());
    }
    #[cfg(unix)]
    let account = account().map(|a| a.home);
    #[cfg(not(unix))]
    let account: Option<PathBuf> = None;
    let env = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    pick(cfg!(test) || cfg!(not(unix)), account, env).filter(|p| p.is_absolute())
}

/// The user's login shell: the account database's, never `$SHELL` of the process (a caller that
/// starts Writer chooses that one, and the shell is run to read the login `PATH`: a planted one
/// would run and so would the `git` it finds).
pub fn login_shell() -> Option<String> {
    #[cfg(unix)]
    let account = account().map(|a| a.shell);
    #[cfg(not(unix))]
    let account: Option<String> = None;
    let env = std::env::var("SHELL").ok();
    pick(cfg!(not(unix)), account, env).filter(|s| !s.is_empty())
}

/// `env` when it is trusted and set, else the account's value.
fn pick<T>(trust_env: bool, account: Option<T>, env: Option<T>) -> Option<T> {
    if trust_env {
        env.or(account)
    } else {
        account
    }
}

/// The current user's entry in the account database.
#[cfg(unix)]
struct Account {
    shell: String,
    home: PathBuf,
}

#[cfg(unix)]
fn account() -> Option<Account> {
    use std::ffi::CStr;
    let mut buf = vec![0u8; 4096];
    loop {
        // SAFETY: `pwd` and `buf` live through the call; `result` points into them when set.
        let (rc, entry) = unsafe {
            let mut pwd: libc::passwd = std::mem::zeroed();
            let mut result: *mut libc::passwd = std::ptr::null_mut();
            let rc = libc::getpwuid_r(
                libc::geteuid(),
                &mut pwd,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            );
            let entry = (!result.is_null() && !pwd.pw_shell.is_null() && !pwd.pw_dir.is_null())
                .then(|| {
                    (
                        CStr::from_ptr(pwd.pw_shell).to_string_lossy().into_owned(),
                        CStr::from_ptr(pwd.pw_dir).to_string_lossy().into_owned(),
                    )
                });
            (rc, entry)
        };
        if rc == libc::ERANGE && buf.len() < (1 << 20) {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        return entry.map(|(shell, home)| Account {
            shell,
            home: PathBuf::from(home),
        });
    }
}

#[cfg(unix)]
pub(crate) fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
pub(crate) fn is_executable(p: &Path) -> bool {
    p.is_file()
}

fn bin_dirs_under(base: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path().join(suffix))
        .filter(|p| p.is_dir())
        .collect();
    v.sort();
    v.reverse(); // newest-looking version first
    v
}

/// Login PATH, app PATH, then well-known install dirs; absolute and unique.
pub fn search_dirs(login: &str, app: &str, home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::split_paths(login)
        .chain(std::env::split_paths(app))
        .collect();
    if let Some(h) = home {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".claude/local"));
    }
    dirs.push("/opt/homebrew/bin".into());
    dirs.push("/usr/local/bin".into());
    if let Some(h) = home {
        dirs.push(h.join(".volta/bin"));
        dirs.push(h.join(".bun/bin"));
        dirs.push(h.join(".npm-global/bin"));
        dirs.extend(bin_dirs_under(&h.join(".nvm/versions/node"), "bin"));
        dirs.extend(bin_dirs_under(
            &h.join(".local/share/fnm/node-versions"),
            "installation/bin",
        ));
        dirs.extend(bin_dirs_under(
            &h.join("Library/Application Support/fnm/node-versions"),
            "installation/bin",
        ));
    }
    let mut seen = HashSet::new();
    dirs.retain(|d| d.is_absolute() && seen.insert(d.clone()));
    dirs
}

/// The paths `name` may be found at, in order. A name with a separator or
/// `..` is refused, except an absolute path, which is its only candidate.
pub fn candidates(name: &str, dirs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    if name.is_empty() || name.contains('\0') {
        return Err("EINVAL: bad executable name".into());
    }
    let p = Path::new(name);
    if p.is_absolute() {
        if p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err("EINVAL: bad executable name".into());
        }
        return Ok(vec![p.to_path_buf()]);
    }
    if name.contains(['/', '\\']) || name.contains("..") {
        return Err("EINVAL: name must be a bare executable name".into());
    }
    Ok(dirs.iter().map(|d| d.join(name)).collect())
}

/// First of the [`candidates`] that is an executable regular file.
pub fn which_in(name: &str, dirs: &[PathBuf]) -> Result<Option<PathBuf>, String> {
    Ok(candidates(name, dirs)?
        .into_iter()
        .find(|c| is_executable(c)))
}

pub fn which(name: &str) -> Result<Option<PathBuf>, String> {
    // validate first: do not run the login shell for a bad name
    which_in(name, &[])?;
    let dirs = search_dirs(&login_path(), &app_path(), home_dir().as_deref());
    which_in(name, &dirs)
}

/// Programs `plugin_which` returned, per window label: `plugin_fs_probe` may
/// stat exactly these.
#[derive(Default)]
pub struct PluginEnv {
    which_seen: Mutex<HashMap<String, HashSet<PathBuf>>>,
}

impl PluginEnv {
    pub fn remember(&self, label: &str, p: &Path) {
        self.which_seen
            .lock()
            .entry(label.to_string())
            .or_default()
            .insert(p.to_path_buf());
    }

    pub fn seen(&self, label: &str) -> HashSet<PathBuf> {
        self.which_seen
            .lock()
            .get(label)
            .cloned()
            .unwrap_or_default()
    }

    pub fn forget_window(&self, label: &str) {
        self.which_seen.lock().remove(label);
    }
}

/* ---------------------------------------------------------------- os info */

#[derive(Debug, Serialize)]
pub struct OsInfo {
    pub platform: &'static str,
    pub arch: String,
    pub homedir: String,
    pub username: String,
    pub shell: String,
    pub tmpdir: String,
    pub env: BTreeMap<String, String>,
}

/// Env var names that look like secrets; shared with `agent::env`, which allows a short list of
/// exceptions the claude CLI needs.
pub fn secret_looking(name: &str) -> bool {
    let u = name.to_ascii_uppercase();
    ["KEY", "TOKEN", "SECRET", "PASSWORD", "CREDENTIAL"]
        .iter()
        .any(|w| u.contains(w))
}

fn env_allowed(name: &str) -> bool {
    if secret_looking(name) {
        return false;
    }
    matches!(
        name,
        "HOME"
            | "USER"
            | "LOGNAME"
            | "SHELL"
            | "TMPDIR"
            | "LANG"
            | "TERM"
            | "CLAUDE_CONFIG_DIR"
            | "EDITOR"
    ) || name.starts_with("LC_")
        || name.starts_with("XDG_")
}

pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    }
}

pub fn arch() -> String {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    }
    .to_string()
}

/// Build the snapshot from explicit inputs (testable without touching the
/// real environment).
pub fn os_info_from(vars: impl Iterator<Item = (String, String)>, login_path: &str) -> OsInfo {
    let all: BTreeMap<String, String> = vars.collect();
    let mut env: BTreeMap<String, String> = all
        .iter()
        .filter(|(k, _)| env_allowed(k))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    env.insert("PATH".into(), login_path.to_string());
    let get = |k: &str| all.get(k).cloned();
    let homedir = get("HOME")
        .or_else(|| get("USERPROFILE"))
        .unwrap_or_default();
    let username = get("USER")
        .or_else(|| get("LOGNAME"))
        .or_else(|| get("USERNAME"))
        .or_else(|| {
            Path::new(&homedir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    OsInfo {
        platform: platform(),
        arch: arch(),
        homedir,
        username,
        shell: get("SHELL").unwrap_or_else(|| "/bin/sh".into()),
        tmpdir: std::env::temp_dir().to_string_lossy().into_owned(),
        env,
    }
}

pub fn os_info() -> OsInfo {
    os_info_from(crate::host_env::vars_utf8().into_iter(), &login_path())
}

/* ----------------------------------------------------------------- probe */

#[derive(Debug, Serialize, PartialEq)]
pub struct ProbeResult {
    pub path: String,
    pub exists: bool,
    pub is_file: bool,
    pub is_dir: bool,
    pub size: Option<u64>,
    /// Modification / creation time in unix milliseconds (`None` when the platform has none).
    /// The vault's `stat` is built on this, so one probe answers it without a directory listing.
    pub modified_ms: Option<u64>,
    pub created_ms: Option<u64>,
    /// Entry names, only for the few "version root" directories of `ProbeScope::listable`
    /// (nvm / fnm node installs): agent CLIs installed with npm live under those, and the
    /// plugin's synchronous detection enumerates them. `None` for every other path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entries: Option<Vec<String>>,
    /// Canonical path (symlinks resolved) of an existing entry. Sync `realpathSync` needs it: an
    /// npm-installed `bin/codex-acp` is a symlink into its package, whose layout the plugin checks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub real: Option<String>,
    /// UTF-8 content (at most `COMPANION_MAX_BYTES`) of a "companion" metadata file, see
    /// `COMPANION_FILES`. `None` for everything else.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Package metadata a plugin reads (synchronously) to validate an agent CLI it was pointed at:
/// `provenance.json` next to a native bundle, `package.json` of an npm package.
pub const COMPANION_FILES: &[&str] = &["provenance.json", "package.json"];
pub const COMPANION_MAX_BYTES: u64 = 64 * 1024;

pub struct ProbeScope<'a> {
    /// Canonical workspace root.
    pub vault: &'a Path,
    /// Agent config/install homes (`~/.claude`, `CLAUDE_CONFIG_DIR`, `~/.codex`, ...): anything
    /// below them can be stat-ed.
    pub claude_dirs: Vec<PathBuf>,
    /// Directories agent CLIs are installed in (login PATH, well-known and node-tool bin dirs):
    /// a path whose PARENT is one of them can be stat-ed. See `search_dirs`.
    pub bin_dirs: Vec<PathBuf>,
    /// Directories whose entry names may be returned (see `ProbeResult::entries`).
    pub listable: Vec<PathBuf>,
    /// Paths `plugin_which` returned for this window.
    pub which: &'a HashSet<PathBuf>,
}

/// Agent config and install homes under `$HOME` that detection stats (metadata only).
pub const AGENT_HOME_DIRS: &[&str] = &[
    ".claude",
    ".codex",
    ".codex-acp",
    ".opencode",
    ".obsidian-copilot",
    ".config/opencode",
    ".local/share/opencode",
];

/// The node-tool "version roots" whose entry names `probe` may return.
pub fn listable_dirs() -> Vec<PathBuf> {
    let Some(h) = home_dir() else {
        return Vec::new();
    };
    let mut v = vec![
        h.join(".nvm/versions/node"),
        h.join(".local/share/fnm/node-versions"),
        h.join("Library/Application Support/fnm/node-versions"),
    ];
    for (var, suffix) in [("NVM_DIR", "versions/node"), ("FNM_DIR", "node-versions")] {
        if let Some(d) = std::env::var_os(var).map(PathBuf::from) {
            if d.is_absolute() {
                v.push(d.join(suffix));
            }
        }
    }
    v
}

/// Directories agent CLIs are looked for in (see `ProbeScope::bin_dirs`).
pub fn bin_dirs() -> Vec<PathBuf> {
    search_dirs(&login_path(), &app_path(), home_dir().as_deref())
}

pub fn claude_dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = home_dir()
        .map(|h| AGENT_HOME_DIRS.iter().map(|d| h.join(d)).collect())
        .unwrap_or_default();
    if let Some(c) = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from) {
        if c.is_absolute() {
            v.push(c);
        }
    }
    v
}

fn lexically_clean(p: &Path) -> bool {
    p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
}

fn stat(path: &Path) -> Option<std::fs::Metadata> {
    std::fs::metadata(path).ok()
}

/// Is `p` a companion file (`COMPANION_FILES`) of a program `plugin_which` returned: next to its
/// canonical file, or one directory up (the npm package root of `<root>/dist/index.js`)?
fn is_companion_of_which(p: &Path, scope: &ProbeScope) -> bool {
    let named = p
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| COMPANION_FILES.contains(&n));
    if !named {
        return false;
    }
    let Some(dir) = p.parent() else {
        return false;
    };
    scope.which.iter().any(|w| {
        w.canonicalize().ok().is_some_and(|c| {
            let d = c.parent();
            d == Some(dir) || d.and_then(Path::parent) == Some(dir)
        })
    })
}

fn allowed_metadata(p: &Path, scope: &ProbeScope) -> Option<std::fs::Metadata> {
    if scope.which.contains(p) {
        return stat(p);
    }
    if !lexically_clean(p) {
        return None;
    }
    // the canonical file of a program `plugin_which` returned (a symlink target) and its companions
    if scope
        .which
        .iter()
        .any(|w| w.canonicalize().ok().as_deref() == Some(p))
        || is_companion_of_which(p, scope)
    {
        return stat(p);
    }
    // vault: canonical containment, so a symlink out of the vault is refused
    if let Ok(canon) = p.canonicalize() {
        if canon.starts_with(scope.vault) {
            return stat(&canon);
        }
    }
    // a file directly inside a directory agent CLIs are installed in (PATH, well-known dirs)
    if p.parent()
        .is_some_and(|d| scope.bin_dirs.iter().any(|b| b == d))
    {
        return stat(p);
    }
    // ~/.claude & co: lexical containment (users symlink skills/ etc. elsewhere)
    // or canonical containment of a canonical config dir
    for d in &scope.claude_dirs {
        if p.starts_with(d) {
            return stat(p);
        }
        if let (Ok(c), Ok(cd)) = (p.canonicalize(), d.canonicalize()) {
            if c.starts_with(&cd) {
                return stat(&c);
            }
        }
    }
    None
}

/// Content of a small companion file of a `which` program (see `is_companion_of_which`).
fn companion_text(p: &Path, m: &std::fs::Metadata, scope: &ProbeScope) -> Option<String> {
    if !m.is_file() || m.len() > COMPANION_MAX_BYTES || !is_companion_of_which(p, scope) {
        return None;
    }
    std::fs::read_to_string(p).ok()
}

/// Entry names of a `listable` directory (exact path match, lexical), sorted.
fn listed_entries(p: &Path, scope: &ProbeScope) -> Option<Vec<String>> {
    if !scope.listable.iter().any(|d| d == p) {
        return None;
    }
    let mut names: Vec<String> = std::fs::read_dir(p)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    Some(names)
}

fn unix_ms(t: std::time::SystemTime) -> Option<u64> {
    t.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
}

/// Metadata only, never content. Anything out of scope looks like a miss.
pub fn probe(paths: &[String], scope: &ProbeScope) -> Result<Vec<ProbeResult>, String> {
    if paths.len() > PROBE_MAX_PATHS {
        return Err(format!("E2BIG: at most {PROBE_MAX_PATHS} paths per call"));
    }
    Ok(paths
        .iter()
        .map(|s| {
            let md = if s.contains('\0') {
                None
            } else {
                allowed_metadata(Path::new(s), scope)
            };
            match md {
                Some(m) => ProbeResult {
                    path: s.clone(),
                    exists: true,
                    is_file: m.is_file(),
                    is_dir: m.is_dir(),
                    size: m.is_file().then_some(m.len()),
                    modified_ms: m.modified().ok().and_then(unix_ms),
                    created_ms: m.created().ok().and_then(unix_ms),
                    entries: if m.is_dir() {
                        listed_entries(Path::new(s), scope)
                    } else {
                        None
                    },
                    real: Path::new(s)
                        .canonicalize()
                        .ok()
                        .map(|c| c.to_string_lossy().into_owned()),
                    text: companion_text(Path::new(s), &m, scope),
                },
                None => ProbeResult {
                    path: s.clone(),
                    exists: false,
                    is_file: false,
                    is_dir: false,
                    size: None,
                    modified_ms: None,
                    created_ms: None,
                    entries: None,
                    real: None,
                    text: None,
                },
            }
        })
        .collect())
}

/* ------------------------------------------------------------ open / reveal */

/// One entry of the shared list: `authority` schemes must be followed by `//`.
#[derive(serde::Deserialize, Debug, PartialEq)]
pub struct ExternalScheme {
    pub scheme: String,
    pub authority: bool,
}

/// The schemes Writer hands to the system browser: `shared/external-protocols.json`, the one
/// list (`src/lib/external-url.ts` imports the same file).
pub fn external_schemes() -> &'static [ExternalScheme] {
    static SCHEMES: std::sync::OnceLock<Vec<ExternalScheme>> = std::sync::OnceLock::new();
    SCHEMES.get_or_init(|| {
        #[derive(serde::Deserialize)]
        struct File {
            schemes: Vec<ExternalScheme>,
        }
        serde_json::from_str::<File>(include_str!("../../shared/external-protocols.json"))
            .expect("external-protocols.json is malformed")
            .schemes
    })
}

/// Schemes `shell.openExternal` may hand to the system (the shared list; the plugin path's
/// extra checks below stay here).
pub fn openable_url(url: &str) -> Result<&str, String> {
    let u = url.trim();
    let lower = u.to_ascii_lowercase();
    let ok = external_schemes().iter().any(|s| {
        let prefix = format!("{}:{}", s.scheme, if s.authority { "//" } else { "" });
        lower.starts_with(&prefix)
    });
    if !ok || u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("EPERM: only http, https and mailto links can be opened".into());
    }
    Ok(u)
}

/// End-to-end tests only (the `e2e` cargo feature): when `WRITER_E2E_OPEN_LOG` names a file,
/// open/reveal requests are appended to it as `url\t<url>` / `path\t<open|reveal>\t<path>`
/// instead of reaching the system, so a test can observe them without a browser or Finder.
/// Release builds do not contain this code.
#[cfg(feature = "e2e")]
pub fn e2e_open_log(line: &str) -> bool {
    use std::io::Write;
    let Some(file) = std::env::var_os("WRITER_E2E_OPEN_LOG") else {
        return false;
    };
    let ok = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| writeln!(f, "{line}"))
        .is_ok();
    ok
}
#[cfg(not(feature = "e2e"))]
pub fn e2e_open_log(_line: &str) -> bool {
    false
}

/// File kinds the system would LAUNCH rather than show (apps, scripts, installers).
const LAUNCHABLE_EXTENSIONS: &[&str] = &[
    "app",
    "command",
    "tool",
    "sh",
    "bash",
    "zsh",
    "fish",
    "terminal",
    "workflow",
    "action",
    "scpt",
    "scptd",
    "applescript",
    "pkg",
    "mpkg",
    "dmg",
    "jar",
    "bat",
    "cmd",
    "exe",
    "msi",
    "ps1",
    "vbs",
    "lnk",
    "desktop",
    "webloc",
    "url",
    "inetloc",
    "fileloc",
    "py",
    "rb",
    "pl",
    "js",
    "mjs",
    "cjs",
];

/// Resolve the path a plugin asked the system to open or reveal (`shell.openPath`,
/// `shell.showItemInFolder`). Only existing entries INSIDE the vault or an agent home
/// (`~/.claude`, `~/.codex`, ...), canonically, and never something the system would run: a
/// launchable extension, an `.app` bundle, or a file with an executable bit.
pub fn openable_target(
    path: &str,
    vault: &Path,
    agent_homes: &[PathBuf],
) -> Result<PathBuf, String> {
    let p = Path::new(path);
    if path.contains('\0') || !lexically_clean(p) {
        return Err("EINVAL: an absolute path without `..` is required".into());
    }
    let canon = p
        .canonicalize()
        .map_err(|_| "ENOENT: no such file or directory".to_string())?;
    let inside = canon.starts_with(vault)
        || agent_homes
            .iter()
            .filter_map(|d| d.canonicalize().ok())
            .any(|d| canon.starts_with(d));
    if !inside {
        return Err("EACCES: only the vault and agent config folders can be opened".into());
    }
    refuse_launchable(&canon)?;
    Ok(canon)
}

/// Refuse what the system would run rather than show: a launchable extension, an `.app` bundle,
/// or a file with an executable bit. Fail closed: exFAT, FAT, NTFS and SMB mounts and macOS
/// report `0777` for every file, and `open` hands an extension-less executable to Terminal, so
/// the bit counts everywhere (`0777` included) unless the extension is a known document type
/// (`is_known_type`: the render and document types of `shared/attachments.json`, notes, the code
/// extensions of the setting), which the system shows (so a `0755` `.png` opens too), or the file
/// is on a Linux mount that cannot execute anything (`noexec`) and has some other extension.
/// An extension-less file with the bit is always refused. The one check for a plugin's
/// `shell.openPath` and for a link's file (`open_file_in_default_app`).
pub fn refuse_launchable(path: &Path) -> Result<(), String> {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    if LAUNCHABLE_EXTENSIONS.contains(&ext.as_str()) {
        return Err(format!("EPERM: .{ext} items are never opened"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = path.metadata() {
            if m.is_file()
                && exec_bit_refuses(
                    m.permissions().mode(),
                    &ext,
                    || is_known_type(&path.file_name().unwrap_or_default().to_string_lossy()),
                    || on_noexec_mount(path),
                )
            {
                return Err("EPERM: executable files are never opened".into());
            }
        }
    }
    Ok(())
}

/// Whether the file called `name` is a type the system shows rather than runs: an image or a
/// document (`attachments`), or any kind of the file-kind registry except code (notes, bases,
/// drawings...). A code file with an executable bit is refused: there the bit is exactly where
/// "show" and "run" get confused.
fn is_known_type(name: &str) -> bool {
    crate::attachments::is_render_name(name)
        || crate::attachments::is_document_name(name)
        || !matches!(crate::code_files::kind_id_of_name(name), "" | "code")
}

/// The pure rule of [`refuse_launchable`] for a file's `mode`; `noexec` is asked only when it
/// can decide (an extension that is neither empty nor a known type).
fn exec_bit_refuses(
    mode: u32,
    ext: &str,
    known: impl FnOnce() -> bool,
    noexec: impl FnOnce() -> bool,
) -> bool {
    if mode & 0o111 == 0 || ext.is_empty() {
        return mode & 0o111 != 0;
    }
    !known() && !noexec()
}

/// Linux: the file's mount ignores executable bits (`ST_NOEXEC`). Anywhere else, or when the
/// mount cannot be read, `false`: the bit counts.
#[cfg(target_os = "linux")]
fn on_noexec_mount(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` is a NUL-terminated path and `st` a zeroed statvfs the call fills in.
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut st) };
    rc == 0 && (st.f_flag & libc::ST_NOEXEC) != 0
}

#[cfg(all(unix, not(target_os = "linux")))]
fn on_noexec_mount(_path: &Path) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_exec_bit_fails_closed_unless_the_type_is_known_or_the_mount_is_noexec() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, mode: u32| {
            let p = dir.path().join(name);
            std::fs::write(&p, "x").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).unwrap();
            p
        };
        // an extension-less file with the bit is refused, 0777 (an exFAT/SMB/macOS mount) included
        assert!(refuse_launchable(&file("tool", 0o777)).is_err());
        assert!(refuse_launchable(&file("tool2", 0o755)).is_err());
        // a known document or attachment type opens whatever the bit says
        assert!(refuse_launchable(&file("a.png", 0o777)).is_ok());
        assert!(refuse_launchable(&file("b.png", 0o755)).is_ok());
        assert!(refuse_launchable(&file("n.md", 0o755)).is_ok());
        assert!(refuse_launchable(&file("d.pdf", 0o777)).is_ok());
        // notes, bases and drawings are shown; a code file with the bit is refused, without it opens
        assert!(refuse_launchable(&file("x.base", 0o755)).is_ok());
        assert!(refuse_launchable(&file("x.excalidraw.md", 0o755)).is_ok());
        assert!(refuse_launchable(&file("x.rs", 0o755)).is_err());
        assert!(refuse_launchable(&file("x.lua", 0o755)).is_err());
        assert!(refuse_launchable(&file("y.lua", 0o644)).is_ok());
        for ext in ["js", "mjs", "cjs"] {
            assert!(
                refuse_launchable(&file(&format!("s.{ext}"), 0o644)).is_err(),
                "{ext}"
            );
        }
        // an unknown type with the bit is refused on a normal mount, never without the bit
        assert!(refuse_launchable(&file("x.bin", 0o755)).is_err());
        assert!(refuse_launchable(&file("y.bin", 0o644)).is_ok());
        // a launchable extension is refused without any bit
        assert!(refuse_launchable(&file("z.desktop", 0o644)).is_err());
    }

    #[test]
    fn a_noexec_mount_relaxes_only_unknown_extensions() {
        assert!(!exec_bit_refuses(0o777, "bin", || false, || true));
        assert!(exec_bit_refuses(0o777, "bin", || false, || false));
        // extension-less stays refused even there
        assert!(exec_bit_refuses(0o777, "", || true, || true));
        assert!(!exec_bit_refuses(0o644, "", || false, || false));
    }

    #[test]
    fn extra_path_is_prepended_and_relative_entries_dropped() {
        assert_eq!(prepend_extra_path("/a:/b", None), "/a:/b");
        assert_eq!(prepend_extra_path("/a:/b", Some("")), "/a:/b");
        assert_eq!(
            prepend_extra_path("/a:/b", Some("/x:rel:/y")),
            "/x:/y:/a:/b"
        );
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn marked_path_ignores_noise() {
        let s = format!("motd!\n{START}/a:/b\n{END}trailing\n");
        assert_eq!(parse_marked_path(&s).as_deref(), Some("/a:/b"));
        assert_eq!(parse_marked_path("no markers"), None);
        assert_eq!(parse_marked_path(&format!("{START}{END}")), None);
    }

    #[test]
    fn login_shell_parses_and_times_out() {
        let ok = run_login_shell(
            "/bin/sh",
            &[
                "-c",
                "echo noise; printf %s __WRITER_PATH_START__/x:/y; printf %s __WRITER_PATH_END__; echo more",
            ],
            Duration::from_secs(5),
        );
        assert_eq!(ok.as_deref(), Some("/x:/y"));
        let t = Instant::now();
        let slow = run_login_shell(
            "/bin/sh",
            &[
                "-c",
                "sleep 30; echo __WRITER_PATH_START__/z__WRITER_PATH_END__",
            ],
            Duration::from_millis(300),
        );
        assert_eq!(slow, None);
        assert!(t.elapsed() < Duration::from_secs(5), "SIGKILL on timeout");
    }

    /// The script the app gives the login shell prints the `PATH` that shell has.
    #[test]
    fn the_login_script_prints_the_path_of_its_shell() {
        let read = run_login_shell(
            "/bin/sh",
            &["-c", LOGIN_SCRIPT],
            crate::test_script::PATIENCE,
        );
        assert_eq!(read, Some(app_path()));
    }

    /// A `SHELL` or `HOME` a caller planted (`SHELL=/tmp/x writer`) is not what Writer resolves: the
    /// account database's is, whatever the process environment says.
    #[test]
    fn a_planted_shell_or_home_does_not_change_what_writer_resolves() {
        assert_eq!(
            pick(false, Some("/bin/zsh"), Some("/tmp/evil")),
            Some("/bin/zsh")
        );
        assert_eq!(pick(false, None::<&str>, Some("/tmp/evil")), None);
        // tests honour the environment for the home only (they plant their own)
        assert_eq!(
            pick(true, Some("/bin/zsh"), Some("/tmp/test")),
            Some("/tmp/test")
        );
        #[cfg(unix)]
        {
            let a = account().expect("this user has an account");
            assert!(a.home.is_absolute() && !a.shell.is_empty());
        }
    }

    #[test]
    fn login_path_is_cached_and_falls_back() {
        let cache = LoginPathCache::new();
        let runs = AtomicUsize::new(0);
        let a = cache.get_with(
            || {
                runs.fetch_add(1, Ordering::SeqCst);
                None
            },
            || "/fallback".into(),
        );
        let b = cache.get_with(
            || {
                runs.fetch_add(1, Ordering::SeqCst);
                Some("/other".into())
            },
            || "/never".into(),
        );
        assert_eq!((a.as_str(), b.as_str()), ("/fallback", "/fallback"));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        let c = LoginPathCache::new();
        assert_eq!(c.get_with(|| Some("/p".into()), || "/f".into()), "/p");
    }

    #[test]
    fn which_finds_sh_and_rejects_traversal() {
        let dirs = search_dirs("/bin:/usr/bin", "", None);
        let sh = which_in("sh", &dirs).unwrap().unwrap();
        assert!(sh.is_absolute() && sh.ends_with("sh"));
        assert_eq!(which_in("definitely-not-a-program-xyz", &dirs), Ok(None));
        for bad in ["../bin/sh", "bin/sh", "..", "a/../sh", ""] {
            assert!(which_in(bad, &dirs).is_err(), "{bad:?}");
        }
        assert_eq!(
            which_in("/bin/sh", &[]).unwrap(),
            Some(PathBuf::from("/bin/sh"))
        );
        assert_eq!(which_in("/etc/hosts", &[]), Ok(None), "not executable");
        assert!(which_in("/bin/../bin/sh", &[]).is_err());
    }

    #[test]
    fn which_skips_non_executable_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tool"), "x").unwrap();
        let dirs = vec![dir.path().to_path_buf()];
        assert_eq!(which_in("tool", &dirs), Ok(None));
    }

    #[test]
    fn os_info_allow_list_excludes_secrets() {
        let vars = [
            ("HOME", "/Users/u"),
            ("USER", "u"),
            ("SHELL", "/bin/zsh"),
            ("LANG", "en_US.UTF-8"),
            ("LC_ALL", "C"),
            ("XDG_CONFIG_HOME", "/Users/u/.config"),
            ("CLAUDE_CONFIG_DIR", "/Users/u/.claude"),
            ("PATH", "/app/path"),
            ("ANTHROPIC_API_KEY", "sk-secret"),
            ("GITHUB_TOKEN", "t"),
            ("my_Password", "p"),
            ("AWS_SECRET_ACCESS_KEY", "s"),
            ("DB_CREDENTIALS", "c"),
            ("XDG_SECRET_THING", "x"),
            ("RANDOM_VAR", "r"),
            ("PWD", "/tmp"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v.to_string()));
        let info = os_info_from(vars, "/login/path");
        assert_eq!(
            info.env.get("PATH").map(String::as_str),
            Some("/login/path")
        );
        assert_eq!(info.env.get("HOME").map(String::as_str), Some("/Users/u"));
        assert!(info.env.contains_key("LC_ALL") && info.env.contains_key("XDG_CONFIG_HOME"));
        assert!(info.env.contains_key("CLAUDE_CONFIG_DIR"));
        for k in [
            "ANTHROPIC_API_KEY",
            "GITHUB_TOKEN",
            "my_Password",
            "AWS_SECRET_ACCESS_KEY",
            "DB_CREDENTIALS",
            "XDG_SECRET_THING",
            "RANDOM_VAR",
            "PWD",
        ] {
            assert!(!info.env.contains_key(k), "{k} leaked");
        }
        assert!(!info.env.values().any(|v| v.contains("secret")));
        assert_eq!(info.homedir, "/Users/u");
        assert_eq!(info.username, "u");
        assert!(["darwin", "linux"].contains(&info.platform));
    }

    #[test]
    fn probe_allows_vault_claude_and_which_only() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let vault = base.join("vault");
        let claude = base.join("home/.claude");
        let outside = base.join("outside");
        for d in [&vault, &claude, &outside] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(vault.join("a.md"), "12345").unwrap();
        std::fs::write(claude.join("settings.json"), "{}").unwrap();
        std::fs::write(outside.join("secret.txt"), "s").unwrap();
        std::fs::write(outside.join("tool"), "t").unwrap();
        std::os::unix::fs::symlink(&outside, vault.join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), vault.join("link.txt")).unwrap();
        let tool = outside.join("tool");
        let which: HashSet<PathBuf> = [tool.clone()].into();
        let scope = ProbeScope {
            vault: &vault,
            claude_dirs: vec![claude.clone()],
            bin_dirs: vec![],
            listable: vec![],
            which: &which,
        };
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let paths = vec![
            s(&vault.join("a.md")),
            s(&vault),
            s(&vault.join("missing")),
            s(&vault.join("escape/secret.txt")),
            s(&vault.join("link.txt")),
            s(&vault.join("../outside/secret.txt")),
            s(&claude.join("settings.json")),
            s(&claude.join("../../outside/secret.txt")),
            s(&outside.join("secret.txt")),
            s(&tool),
            "relative/path".into(),
            "/etc/hosts".into(),
        ];
        let r = probe(&paths, &scope).unwrap();
        let ex: Vec<bool> = r.iter().map(|x| x.exists).collect();
        assert_eq!(
            ex,
            [true, true, false, false, false, false, true, false, false, true, false, false]
        );
        assert_eq!(r[0].size, Some(5));
        assert!(r[0].is_file && !r[0].is_dir);
        assert!(r[1].is_dir && r[1].size.is_none());
        assert_eq!(r[4].size, None, "denied entries reveal nothing");
        assert!(probe(&vec!["/x".to_string(); PROBE_MAX_PATHS + 1], &scope).is_err());
        assert_eq!(
            probe(&vec!["/x".to_string(); PROBE_MAX_PATHS], &scope)
                .unwrap()
                .len(),
            PROBE_MAX_PATHS
        );
    }

    #[test]
    fn probe_covers_bin_dirs_agent_homes_and_listable_roots_only() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let vault = base.join("vault");
        let bin = base.join("bin");
        let nested = bin.join("sub");
        let codex = base.join("home/.codex");
        let nvm = base.join("home/.nvm/versions/node");
        let other = base.join("other");
        for d in [&vault, &nested, &codex, &nvm.join("v20.1.0/bin"), &other] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(bin.join("codex"), "x").unwrap();
        std::fs::write(nested.join("deep"), "x").unwrap();
        std::fs::write(codex.join("auth.json"), "{}").unwrap();
        std::fs::write(other.join("codex"), "x").unwrap();
        let which = HashSet::new();
        let scope = ProbeScope {
            vault: &vault,
            claude_dirs: vec![codex.clone()],
            bin_dirs: vec![bin.clone()],
            listable: vec![nvm.clone()],
            which: &which,
        };
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let r = probe(
            &[
                s(&bin.join("codex")),
                s(&bin.join("missing")),
                s(&nested.join("deep")),
                s(&codex.join("auth.json")),
                s(&other.join("codex")),
                s(&nvm),
                s(&nvm.join("v20.1.0")),
                s(&bin),
            ],
            &scope,
        )
        .unwrap();
        let ex: Vec<bool> = r.iter().map(|x| x.exists).collect();
        // bin dir file yes, missing no, one level deeper NO, agent home yes, other dir no,
        // the nvm root is not reachable by the other rules (only listable), so no.
        assert_eq!(ex, [true, false, false, true, false, false, false, false]);
        // a listable root that is also reachable lists its entries; unlisted dirs do not
        let scope2 = ProbeScope {
            vault: &vault,
            claude_dirs: vec![base.join("home/.nvm")],
            bin_dirs: vec![bin.clone()],
            listable: vec![nvm.clone()],
            which: &which,
        };
        let r = probe(&[s(&nvm), s(&nvm.join("v20.1.0")), s(&bin)], &scope2).unwrap();
        assert_eq!(r[0].entries.as_deref(), Some(&["v20.1.0".to_string()][..]));
        assert_eq!(r[1].entries, None);
        assert!(
            !r[2].exists,
            "a bin dir itself is not stat-able, only its files"
        );
    }

    #[test]
    fn the_shared_scheme_list_is_the_one_the_gate_reads() {
        let names: Vec<_> = external_schemes()
            .iter()
            .map(|s| s.scheme.as_str())
            .collect();
        assert_eq!(names, ["http", "https", "mailto"]);
        assert!(openable_url("tel:+1555").is_err());
        assert!(openable_url("mailto:a@b").is_ok());
        for bad in ["http:foo", "https:/x", "https:x"] {
            assert!(openable_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn open_url_allows_web_and_mail_only() {
        assert!(openable_url("https://example.com/a?b=1").is_ok());
        assert!(openable_url(" HTTP://example.com").is_ok());
        assert!(openable_url("mailto:a@b.c").is_ok());
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ssh://h",
            "x-apple.systempreferences:",
            "https://a b",
            "https://a\nb",
            "",
        ] {
            assert!(openable_url(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn open_target_is_confined_and_never_launches() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let vault = base.join("vault");
        let home = base.join("home/.claude");
        let outside = base.join("outside");
        for d in [&vault.join("notes"), &home, &outside, &vault.join("X.app")] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(vault.join("AGENTS.md"), "x").unwrap();
        std::fs::write(vault.join("run.sh"), "x").unwrap();
        std::fs::write(vault.join("bin"), "x").unwrap();
        std::fs::set_permissions(vault.join("bin"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::fs::write(outside.join("a.md"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, vault.join("escape")).unwrap();
        let homes = vec![home.clone()];
        let ok = |p: PathBuf| openable_target(&p.to_string_lossy(), &vault, &homes);
        assert!(ok(vault.join("AGENTS.md")).is_ok());
        assert!(ok(vault.join("notes")).is_ok());
        assert!(ok(home.clone()).is_ok());
        for bad in [
            vault.join("run.sh"),
            vault.join("bin"),
            vault.join("X.app"),
            vault.join("missing.md"),
            outside.join("a.md"),
            vault.join("escape/a.md"),
            vault.join("../outside/a.md"),
        ] {
            assert!(ok(bad.clone()).is_err(), "{bad:?}");
        }
        assert!(openable_target("relative.md", &vault, &homes).is_err());
    }

    #[test]
    fn probe_reveals_real_path_and_companion_metadata_of_which_programs_only() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let vault = base.join("vault");
        let pkg = base.join("lib/node_modules/@acme/codex-acp");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(pkg.join("dist")).unwrap();
        std::fs::create_dir_all(base.join("bin")).unwrap();
        std::fs::create_dir_all(base.join("elsewhere")).unwrap();
        std::fs::write(pkg.join("dist/index.js"), "x").unwrap();
        std::fs::write(pkg.join("package.json"), "{\"name\":\"@acme/codex-acp\"}").unwrap();
        std::fs::write(base.join("elsewhere/package.json"), "{\"secret\":1}").unwrap();
        std::fs::write(base.join("elsewhere/other.json"), "{}").unwrap();
        std::fs::write(pkg.join("dist/other.json"), "{}").unwrap();
        std::os::unix::fs::symlink(pkg.join("dist/index.js"), base.join("bin/codex-acp")).unwrap();
        let link = base.join("bin/codex-acp");
        let which: HashSet<PathBuf> = [link.clone()].into();
        let scope = ProbeScope {
            vault: &vault,
            claude_dirs: vec![],
            bin_dirs: vec![],
            listable: vec![],
            which: &which,
        };
        let s = |p: &Path| p.to_string_lossy().into_owned();
        let r = probe(
            &[
                s(&link),
                s(&pkg.join("dist/index.js")),
                s(&pkg.join("package.json")),
                s(&pkg.join("dist/other.json")),
                s(&base.join("elsewhere/package.json")),
            ],
            &scope,
        )
        .unwrap();
        assert!(r[0].exists);
        assert_eq!(
            r[0].real.as_deref(),
            Some(pkg.join("dist/index.js").to_str().unwrap())
        );
        assert!(
            r[0].text.is_none(),
            "a program's own content is never returned"
        );
        assert!(r[1].exists, "the canonical target of a which program");
        assert!(r[2].exists && r[2].text.as_deref().unwrap().contains("codex-acp"));
        assert!(
            !r[3].exists,
            "only named companions, not any file next to it"
        );
        assert!(
            !r[4].exists && r[4].text.is_none(),
            "unrelated package.json stays hidden"
        );
    }
}
