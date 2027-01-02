//! The network half of the engine: system `git` for `fetch`, `push` and LFS (ADR 2026-11-18 point 2); the local
//! `remote` bookkeeping is gix's, in `config_write.rs` (ADR 2026-11-24), and, through [`Exec::tool`], the one place the forge CLIs (`gh`, `fj`) run too. Every child is
//! started through the feature scope's [`Spawner`] (`process`), so turning the feature off kills
//! it and the escape-hatch scan stays green; nothing here names `std::process::Child`.
//!
//! Environment of every child: a `PATH` that adds Homebrew and the standard install dirs (a GUI
//! app's lacks them), `GIT_TERMINAL_PROMPT=0`, `GCM_INTERACTIVE=never`, `GH_PROMPT_DISABLED=1`,
//! `LC_ALL=C` and `-c core.quotepath=off`, so the output is parsed from exit codes and stable
//! English fragments only. HTTPS credentials come from Writer's own binary registered per call as
//! the ONLY credential helper (`-c credential.helper=` resets the user's list first, so git's
//! `store` after a success never hands Writer's token to the user's helpers), and only when Writer
//! has a credential for the vault (a saved token, or a forge CLI source) and the remote is `https`;
//! otherwise git runs with the user's own helpers untouched. The helper holds no secret and its
//! command line names only the binary: this process vouches for the git child it starts
//! (`vouch.rs`, [`Exec::run_git`]). A helper-carrying call is hardened first (`guard.rs`: the
//! inherited `GIT_*` and proxy/TLS environment removed, `GIT_ALLOW_PROTOCOL=https`, `-c` pins) and
//! not run at all when the repository's configuration runs programs or redirects requests.
//! SSH is the user's agent, untouched; on a headless host it is Writer's own (`ssh.rs`).
//!
//! Errors are classified once ([`classify`]) into a short line and sanitized details: URLs lose
//! their credentials, the vault path is hidden, known secrets are masked.

use super::config_write;
use super::forge::{self, Forge};
use super::guard;
use super::location;
use super::remote_url::{self, RemoteUrl, Scheme};
use super::ssh;
use super::vouch;
use crate::features::scope::Spawner;
use crate::features::secrets::SecretValue;
use crate::features::HostKind;
use crate::process_run::{run as run_bounded, RunOptions};
pub use crate::process_run::{Output, RunError};
use crate::ssh_text;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The remote Writer manages.
pub const REMOTE: &str = "origin";

pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
pub const PUSH_TIMEOUT: Duration = Duration::from_secs(120);
pub const QUICK_TIMEOUT: Duration = Duration::from_secs(15);
/// A large-file transfer may legitimately take long (the app's close-time sync caps every call).
/// How much a probe's output may be: the configuration of a repository is a few KiB.
pub const PROBE_CAP: u64 = 1 << 20;
pub const LFS_TIMEOUT: Duration = Duration::from_secs(1800);
/// Less than this left of a budget is no time for a signer to answer in (a password manager's
/// prompt): none is started, so none is cut and reported as a signing failure.
const MIN_SIGN_BUDGET: Duration = Duration::from_secs(2);

/// Where git and gh run: the scope's process starter and, for tests, directories searched first
/// (a fake `gh` or `fj`, a missing `git`).
#[derive(Clone)]
pub struct Exec {
    spawner: Spawner,
    /// What it runs for: a headless host looks for its programs in fewer places.
    kind: HostKind,
    prefix: Vec<PathBuf>,
    /// Replace the inherited PATH entirely (tests of a missing `git`).
    only_prefix: bool,
    /// Extra environment for every child (tests isolate git's config with it).
    env: Vec<(String, String)>,
    /// No call runs past this instant (the sync on window close has one budget for all its
    /// rounds).
    deadline: Option<Instant>,
    /// The deadline is a cutoff for the commit itself ([`Exec::as_cutoff`]).
    cutoff: bool,
    /// Where `git-lfs` is installed, looked up once (the login shell is not free). Its folder is
    /// on every child's `PATH`, so git's own hooks (`pre-push`) find the tool too.
    lfs_dir: std::sync::Arc<std::sync::OnceLock<Option<PathBuf>>>,
    /// Where a git run's credential vouch reads secrets and the process table
    /// ([`Exec::with_vouch_ports`]); `None`: this runner sends no login.
    vouch_ports: Option<vouch::Ports>,
    /// May this runner vouch at all? The headless CLI never does: it takes the caller's
    /// environment, `PATH` and `git`, so a helper-carrying call there is refused.
    vouch_allowed: bool,
    /// The most a probe's output may be (git's own listing of the configuration): a probe that
    /// reaches it is refused, never read as a prefix.
    probe_cap: u64,
    /// The key a headless host reaches an SSH remote with, instead of the one in use (one that is
    /// being checked).
    ssh_key: Option<ssh::Slot>,
    /// A headless host keeps its agents from what this runner's children hold
    /// ([`Exec::with_agents_confined`]).
    agents_confined: bool,
}

impl Exec {
    /// A runner of the process that makes it: what it is ([`HostKind`]) is asked here, once, and
    /// [`Exec::on`] says it of a given host.
    pub fn new(spawner: Spawner) -> Exec {
        Exec {
            spawner,
            kind: HostKind::running(),
            prefix: Vec::new(),
            only_prefix: false,
            env: Vec::new(),
            deadline: None,
            cutoff: false,
            lfs_dir: Default::default(),
            vouch_ports: None,
            vouch_allowed: true,
            probe_cap: PROBE_CAP,
            ssh_key: None,
            agents_confined: false,
        }
    }

    /// A runner of a host of this kind, whatever thread it is made on.
    pub fn on(mut self, kind: HostKind) -> Exec {
        self.kind = kind;
        self
    }

    /// This runner never vouches: a helper-carrying call is refused ([`LOGIN_NEEDS_APP`]). The
    /// headless `writer git:*` runs with the caller's environment and `git`, which Writer cannot
    /// vouch for.
    pub fn without_vouch(mut self) -> Exec {
        self.vouch_allowed = false;
        self
    }

    /// A headless host reaches its SSH remote with this key.
    pub fn with_ssh_key(mut self, slot: Option<ssh::Slot>) -> Exec {
        self.ssh_key = slot;
        self
    }

    /// The host's agents are confined: without it, a key that the user mounted is not used
    /// ([`ssh::check_mounted`]).
    pub fn with_agents_confined(mut self, confined: bool) -> Exec {
        self.agents_confined = confined;
        self
    }

    pub(super) fn agents_confined(&self) -> bool {
        self.agents_confined
    }

    /// A smaller cap on a probe's output (tests).
    pub fn with_probe_cap(mut self, cap: u64) -> Exec {
        self.probe_cap = cap;
        self
    }

    /// The secrets and process table the credential vouch uses: the running host's
    /// ([`vouch::Ports::of`]); tests give fakes.
    pub fn with_vouch_ports(mut self, ports: vouch::Ports) -> Exec {
        self.vouch_ports = Some(ports);
        self
    }

    /// Every call ends by `deadline` at the latest, whatever its own timeout: one budget for a
    /// whole sync, however many calls and rounds it takes.
    pub fn with_deadline(mut self, deadline: Instant) -> Exec {
        self.deadline = Some(deadline);
        self
    }

    /// Nothing may be committed once the deadline has passed: what a commit reads after it may
    /// already hold someone else's edits (the save before an agent turn, whose message goes out
    /// then).
    pub fn as_cutoff(mut self) -> Exec {
        self.cutoff = true;
        self
    }

    /// The deadline has passed: no child of this runner would start.
    pub fn spent(&self) -> bool {
        self.deadline.is_some_and(|d| Instant::now() >= d)
    }

    /// Not enough of the deadline is left to start a signer ([`MIN_SIGN_BUDGET`]).
    pub fn too_short_to_sign(&self) -> bool {
        self.deadline
            .is_some_and(|d| d.saturating_duration_since(Instant::now()) < MIN_SIGN_BUDGET)
    }

    /// [`Exec::spent`] on a runner whose deadline is a cutoff.
    pub fn past_cutoff(&self) -> bool {
        self.cutoff && self.spent()
    }

    /// Environment added to every child.
    pub fn with_env(mut self, env: Vec<(String, String)>) -> Exec {
        self.env = env;
        self
    }

    /// Directories searched before the usual ones.
    pub fn with_path_prefix(mut self, dirs: Vec<PathBuf>) -> Exec {
        self.prefix = dirs;
        self
    }

    /// The search path is exactly these directories.
    pub fn with_only_path(mut self, dirs: Vec<PathBuf>) -> Exec {
        self.prefix = dirs;
        self.only_prefix = true;
        self
    }

    pub fn spawner(&self) -> &Spawner {
        &self.spawner
    }

    /// The directories searched after a test's own: `plugin_env::search_dirs` (the login shell's
    /// PATH, the app's, Homebrew and the version-manager dirs: the one list the plugin host and
    /// the agent search too), nothing when this runner's path was set by hand.
    fn search_dirs(&self) -> Vec<PathBuf> {
        if self.only_prefix {
            return Vec::new();
        }
        if self.kind == HostKind::Host {
            return self.host_dirs(None);
        }
        crate::plugin_env::search_dirs(
            &crate::plugin_env::login_path(),
            &crate::plugin_env::app_path(),
            crate::plugin_env::home_dir().as_deref(),
        )
    }

    /// Where a headless host looks for `git`, `git-lfs` and OpenSSH's programs: the system's folders,
    /// then those of its own `PATH`, each one root's and written by nobody else. Its agents run as its
    /// own user, so a folder of that user (theirs for programs, the vault at `root`) is one they can put
    /// a `git` in, and is not searched; the image also keeps theirs out of the server's `PATH`
    /// (`packaging/docker/rootfs`). Only a runner that is not a host's takes such a folder, after all the
    /// others: there the user is alone, and Homebrew's folders are theirs.
    fn host_dirs(&self, root: Option<&Path>) -> Vec<PathBuf> {
        let path = self.var("PATH").unwrap_or_default();
        let mut all: Vec<PathBuf> = SYSTEM_DIRS
            .iter()
            .map(PathBuf::from)
            .chain(std::env::split_paths(&path))
            .filter(|d| d.is_absolute() && root.is_none_or(|r| !d.starts_with(r)))
            .collect();
        let mut seen = std::collections::HashSet::new();
        all.retain(|d| seen.insert(d.clone()));
        let (mut dirs, others): (Vec<_>, Vec<_>) =
            all.into_iter().partition(|d| only_written_by(d, ROOT));
        if self.kind == HostKind::Desktop {
            dirs.extend(
                others
                    .into_iter()
                    .filter(|d| only_written_by(d, this_user())),
            );
        }
        dirs
    }

    /// The `PATH` of a child: tests' directories, the folder `git-lfs` was found in (so git's own
    /// hooks find it), then [`Exec::search_dirs`], with `/usr/bin` and `/bin` last (macOS keeps a
    /// `git` stub in `/usr/bin` that only asks to install the Command Line Tools).
    pub(crate) fn path(&self) -> std::ffi::OsString {
        let mut prefix = self.prefix.clone();
        // A `git-lfs` in a system dir (Ubuntu's `/usr/bin`) is already on the path, last: moving
        // that dir to the front would put macOS's `/usr/bin/git` stub before Homebrew's git.
        prefix.extend(
            self.lfs_dir()
                .filter(|d| !SYSTEM_DIRS.iter().any(|s| d == Path::new(s))),
        );
        join_path(&prefix, self.search_dirs(), !self.only_prefix)
    }

    /// The `git` to run: the one the user's login shell finds first (`plugin_env::which`, the
    /// same lookup the plugin host and the agent use), `git` on [`Exec::path`] when it finds none
    /// or when this runner's search path was set by hand.
    fn git_program(&self) -> std::ffi::OsString {
        self.tool_program("git")
    }

    /// `name` as `plugin_env::which` finds it; the bare name when it finds none or when this
    /// runner's search path was set by hand (tests).
    fn tool_program(&self, name: &str) -> std::ffi::OsString {
        if self.prefix.is_empty() && self.kind == HostKind::Desktop {
            if let Ok(Some(p)) = crate::plugin_env::which(name) {
                return p.into_os_string();
            }
        }
        name.into()
    }

    fn command(&self, program: &std::ffi::OsStr, cwd: Option<&Path>) -> Command {
        let mut cmd = Command::new(program);
        crate::host_env::apply(&mut cmd);
        cmd.env("PATH", self.path())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never")
            .env("GH_PROMPT_DISABLED", "1")
            .env("NO_COLOR", "1")
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // git's own tracing would put request headers (credentials included) on stderr, which is
        // logged on a failure
        for (key, _) in crate::host_env::vars() {
            let name = key.to_string_lossy();
            if name.starts_with("GIT_TRACE") || name == "GIT_CURL_VERBOSE" {
                cmd.env_remove(&key);
            }
        }
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)));
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        cmd
    }

    /// `git` in `root`, with `core.quotepath=off` and, when given, Writer's credential helper. A
    /// helper-carrying command is hardened ([`guard`]: the inherited environment scrubbed, the
    /// protocols limited to https, the `-c` pins) and is run only by [`Exec::run_git`], which
    /// checks the configuration and vouches for it.
    pub(super) fn git(&self, root: &Path, helper: Option<&Helper>, args: &[&str]) -> Command {
        if location::hosted(root) {
            return self.host_git(root, helper, args);
        }
        let program = self.git_program();
        let mut cmd = self.command(&program, Some(root));
        if let Some(h) = helper {
            guard::scrub(&mut cmd);
            // what the runner itself was given (a test's isolated HOME) is scrubbed too: only the
            // names `guard::extra_allowed` lets through survive. What Writer pins goes last.
            cmd.envs(
                self.env
                    .iter()
                    .filter(|(k, _)| guard::extra_allowed(k))
                    .map(|(k, v)| (k, v)),
            );
            guard::pin_env(&mut cmd);
            cmd.args(h.config_args());
        }
        cmd.args(["-c", "core.quotepath=off"]);
        cmd.args(args);
        cmd
    }

    /// [`Exec::git`] for a vault a headless host serves, with or without a helper: there is no user
    /// whose setup could count, so nothing but this list reaches git. Its environment starts empty; it
    /// reads one config, the private repository's; it is told where that repository and its work tree
    /// are, so a `.git` in the vault is not looked at; and the pins hold for every call.
    fn host_git(&self, root: &Path, helper: Option<&Helper>, args: &[&str]) -> Command {
        let at = location::of(root);
        let folder = at.private().unwrap_or(Path::new("/"));
        let mut cmd = self.host_tool(root, "git", &[]);
        cmd.env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_DIR", &at.git_dir)
            // no call here needs the vault, and git would open what the agent put in it
            // (`.gitattributes`, git-lfs its `.lfsconfig`)
            .env("GIT_WORK_TREE", folder);
        guard::pin_env(&mut cmd);
        #[cfg(test)]
        if guard::file_remotes(root) {
            cmd.env("GIT_ALLOW_PROTOCOL", "https:file");
        }
        match helper {
            Some(h) => cmd.args(h.config_args()),
            None => cmd
                .args(["-c", "credential.helper="])
                .args(guard::pin_args()),
        };
        cmd.args(guard::HOST_PINS);
        cmd.args(["-c", "core.quotepath=off"]);
        cmd.args(args);
        cmd
    }

    /// The folders a headless host's own programs are searched in, for the vault at `root`.
    fn host_path(&self, root: &Path) -> Vec<PathBuf> {
        let mut dirs = self.prefix.clone();
        if !self.only_prefix {
            dirs.extend(self.host_dirs(Some(root)));
        }
        dirs
    }

    /// Where the program `name` of a headless host is, by the rule of [`Exec::host_dirs`].
    pub(crate) fn host_program(&self, root: &Path, name: &str) -> Option<PathBuf> {
        crate::plugin_env::which_in(name, &self.host_path(root))
            .ok()
            .flatten()
    }

    /// A program of a headless host's own (`git`, `ssh` and its like), for the vault at `root`: found
    /// by the rule of [`Exec::host_dirs`], in the private folder, with an environment that starts
    /// empty.
    pub(super) fn host_tool(&self, root: &Path, name: &str, args: &[&str]) -> Command {
        let at = location::of(root);
        let folder = at.private().unwrap_or(Path::new("/"));
        let program = self
            .host_program(root, name)
            // not found: a name that is not there either, never one the process's own PATH finds
            .unwrap_or_else(|| Path::new("/nonexistent").join(name));
        let path = std::env::join_paths(self.host_path(root)).unwrap_or_default();
        let mut cmd = self.command(program.as_os_str(), Some(folder));
        // cleared after it: nothing a desktop's child gets is left
        cmd.env_clear()
            .env("PATH", path)
            .env("HOME", folder)
            .env("LC_ALL", "C")
            .env("NO_COLOR", "1")
            .args(args);
        cmd
    }

    /// The folder `git-lfs` is installed in, `None` when it is not: found the way `git` is (the
    /// user's login shell first, `plugin_env::which`; this runner's own search path when it was
    /// set by hand, as in tests). Asked once per runner.
    pub fn lfs_dir(&self) -> Option<PathBuf> {
        self.lfs_dir
            .get_or_init(|| {
                let found = if self.prefix.is_empty() && self.kind == HostKind::Desktop {
                    crate::plugin_env::which("git-lfs").ok().flatten()
                } else {
                    let dirs: Vec<PathBuf> = std::env::split_paths(&join_path(
                        &self.prefix,
                        self.search_dirs(),
                        !self.only_prefix,
                    ))
                    .collect();
                    crate::plugin_env::which_in("git-lfs", &dirs).ok().flatten()
                };
                found.and_then(|p| p.parent().map(Path::to_path_buf))
            })
            .clone()
    }

    pub fn lfs_installed(&self) -> bool {
        self.lfs_dir().is_some()
    }

    /// The arguments of `git lfs <args>`: `endpoint` pins the LFS server to the remote's own
    /// (`-c lfs.url`, which outranks the repository's `.lfsconfig`: a vault file must not be able
    /// to send the credentials Writer's helper answers with to another host).
    fn lfs_args(endpoint: Option<&str>, args: &[&str]) -> Vec<String> {
        let mut all: Vec<String> = endpoint
            .map(|e| {
                vec![
                    "-c".into(),
                    format!("lfs.url={e}"),
                    "-c".into(),
                    format!("lfs.pushurl={e}"),
                ]
            })
            .unwrap_or_default();
        all.push("lfs".into());
        all.extend(args.iter().map(|a| a.to_string()));
        all
    }

    /// `git lfs <args>` in `root` ([`Exec::lfs_args`]), unvouched (tests build commands with it).
    #[cfg(test)]
    pub(super) fn git_lfs(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        endpoint: Option<&str>,
        args: &[&str],
    ) -> Command {
        let all = Self::lfs_args(endpoint, args);
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        self.git(root, helper, &all)
    }

    /// [`Exec::run_git`] for `git lfs <args>`.
    pub fn run_git_lfs(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        endpoint: Option<&str>,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Output, TransportError> {
        let all = Self::lfs_args(endpoint, args);
        let all: Vec<&str> = all.iter().map(String::as_str).collect();
        self.run_git(root, helper, &all, timeout)
    }

    /// Any other tool with the same environment (`xcode-select`).
    pub fn program(&self, program: &str, args: &[&str]) -> Command {
        let mut cmd = self.command(std::ffi::OsStr::new(program), None);
        cmd.args(args);
        cmd
    }

    /// [`Exec::program`] for a program path that need not be UTF-8 (the signer).
    pub fn program_os(&self, program: &std::ffi::OsStr) -> Command {
        self.command(program, None)
    }

    /// A forge CLI (`gh`, `fj`), found the way [`Exec::git_program`] finds `git`.
    pub fn tool(&self, binary: &str, args: &[&str]) -> Command {
        let mut cmd = self.command(&self.tool_program(binary), None);
        cmd.args(args);
        cmd
    }

    /// An environment variable as this runner's children see it: its own extra environment first
    /// (tests give it a temporary `HOME`), then the process's.
    pub fn var(&self, name: &str) -> Option<std::ffi::OsString> {
        self.env
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.into())
            .or_else(|| std::env::var_os(name))
    }

    /// Runs a prepared command to its end, to `timeout` (and the [`Exec::with_deadline`]), or
    /// until the scope stops: [`crate::process_run::run`]. Every call leaves one line in the log
    /// ([`log_call`]).
    pub fn run(&self, cmd: Command, timeout: Duration) -> Result<Output, RunError> {
        self.run_with(cmd, timeout, None)
    }

    /// [`Exec::run`] with `stdin` written to the child (exact bytes) and closed: the one place the
    /// budget, the log line and the bounded run meet.
    pub fn run_with(
        &self,
        cmd: Command,
        timeout: Duration,
        stdin: Option<Vec<u8>>,
    ) -> Result<Output, RunError> {
        let what = describe(&cmd);
        self.run_named(&what, cmd, timeout, stdin)
    }

    /// [`Exec::run_with`] with the name the log line carries given by the caller, for a call
    /// whose arguments must not be read for one (a signer's key id).
    pub fn run_named(
        &self,
        what: &str,
        cmd: Command,
        timeout: Duration,
        stdin: Option<Vec<u8>>,
    ) -> Result<Output, RunError> {
        self.run_inner(what, cmd, timeout, stdin, None)
    }

    /// `git <args>` in `root`, run to its end: THE seam for every network call. Without a `helper`
    /// it is an ordinary call. With one, this process builds the hardened command
    /// ([`Exec::git`]), reads the repository's effective configuration and does not run git at all
    /// when it holds a key that runs a program or redirects the request ([`guard::refusal_from`], over git's own listing), and
    /// otherwise vouches for the git child it starts ([`vouch::Vouch`]): the socket and the nonce
    /// reach THAT child's environment only and are gone when the run ends. The helper process
    /// answers nothing without them, and the secrets are read here, never there.
    pub fn run_git(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Output, TransportError> {
        if location::hosted(root) {
            return self.run_host_git(root, helper, args, timeout);
        }
        let Some(helper) = helper else {
            let cmd = self.git(root, None, args);
            let what = describe(&cmd);
            return self.run_named(&what, cmd, timeout, None).map_err(run_error);
        };
        if !self.vouch_allowed {
            return Err(TransportError::new(
                Kind::Other,
                LOGIN_NEEDS_APP,
                String::new(),
            ));
        }
        // git itself decides, through the hardened command the call will use: where the remote
        // really goes, and what the configuration holds
        let https = |args: &[&str]| -> Result<bool, TransportError> {
            let out = self.probe(root, Some(helper), args)?;
            Ok(out.ok() && remote_url::https_host(out.stdout.trim()).is_some())
        };
        if !(https(&["remote", "get-url", REMOTE])?
            && https(&["remote", "get-url", "--push", REMOTE])?)
        {
            // not https as git will use it: no helper, no vouch, the user's own setup
            let cmd = self.git(root, None, args);
            let what = describe(&cmd);
            return self.run_named(&what, cmd, timeout, None).map_err(run_error);
        }
        let watched = self.checked_config(root, Some(helper), args)?;
        let cmd = self.git(root, Some(helper), args);
        let what = describe(&cmd);
        self.run_vouched(cmd, &what, helper, timeout, watched)
    }

    /// The configuration git will use, refused when it runs programs or redirects requests
    /// ([`guard::refusal_from`]); else the files it came from, for the vouch to watch.
    fn checked_config(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        args: &[&str],
    ) -> Result<guard::Watched, TransportError> {
        let (line, watched) = match self.read_config(root, helper)? {
            Ok((listing, watched)) => {
                let host = location::hosted(root);
                (guard::refusal_from(listing.as_bytes(), host), watched)
            }
            Err(line) => (Some(line), guard::Watched::default()),
        };
        match line {
            None => Ok(watched),
            Some(line) => {
                log::warn!(target: "git", "git {}: {line}", args.first().copied().unwrap_or(""));
                Err(TransportError::new(Kind::Other, &line, String::new()))
            }
        }
    }

    /// [`Exec::run_git`] on a headless host: the same checks whether Writer has a login or not, since
    /// nothing there is anybody's own setup. The remote must be one a host talks to
    /// ([`RemoteUrl::for_server`]) as git itself will use it, the one address for both directions (git
    /// pushes to every `pushurl` there is), and the configuration must run nothing. Over SSH the call is
    /// given the key ([`ssh::Session`]) when everything else is ready; the configuration is looked at
    /// again right before `git` starts, since the store may take a while to answer. (What changes after
    /// that is read by `git`, whose `ssh` still knows only the accepted host and has the one
    /// repository's key.)
    fn run_host_git(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        args: &[&str],
        timeout: Duration,
    ) -> Result<Output, TransportError> {
        location::of(root)
            .writable()
            .map_err(|e| config_error(root, &e))?;
        let mut over: Option<RemoteUrl> = None;
        for direction in [
            &["remote", "get-url", "--all", REMOTE][..],
            &["remote", "get-url", "--push", "--all", REMOTE][..],
        ] {
            let out = self.probe(root, helper, direction)?;
            if !out.ok() {
                return Err(TransportError::new(Kind::Other, "No remote", String::new()));
            }
            for line in out.stdout.lines() {
                let url = check_host_url(root, line.trim())?;
                if over.as_ref().is_some_and(|o| *o != url) {
                    return Err(TransportError::line(TWO_ADDRESSES));
                }
                over.get_or_insert(url);
            }
        }
        let url =
            over.ok_or_else(|| TransportError::new(Kind::Other, "No remote", String::new()))?;
        let watched = self.checked_config(root, helper, args)?;
        if url.scheme == Scheme::Ssh {
            let mut cmd = self.git(root, None, args);
            let what = describe(&cmd);
            let _session = self.ssh_session(root, &url, Some(&mut cmd))?;
            if !watched.unchanged() {
                let line = guard::refusal_line("config changed");
                return Err(TransportError::line(&line));
            }
            return self.run_named(&what, cmd, timeout, None).map_err(run_error);
        }
        let cmd = self.git(root, helper, args);
        let what = describe(&cmd);
        match helper {
            Some(helper) => self.run_vouched(cmd, &what, helper, timeout, watched),
            None => self.run_named(&what, cmd, timeout, None).map_err(run_error),
        }
    }

    /// An `ssh` of one call to `url` with the vault's key, for `cmd` when there is one.
    fn ssh_session(
        &self,
        root: &Path,
        url: &RemoteUrl,
        cmd: Option<&mut Command>,
    ) -> Result<ssh::Session, TransportError> {
        let no_key = || TransportError::line("The server has no key for this remote");
        let slot = match self.ssh_key {
            Some(slot) => slot,
            None => ssh::Known::read(root)?.in_use.ok_or_else(no_key)?,
        };
        let open = |key: &SecretValue| ssh::Session::open(self, root, url, key);
        let session = match slot {
            ssh::Slot::Mounted => open(&ssh::known_mounted(self, root)?.secret),
            slot => {
                let ports = self.vouch_ports.as_ref();
                let key = ports.and_then(|p| p.secrets.deploy_key(slot));
                open(&key.ok_or_else(no_key)?)
            }
        }?;
        if let Some(cmd) = cmd {
            session.apply(cmd);
        }
        Ok(session)
    }

    /// How the forge of `url` greets the vault's key ([`ssh::Session::greeting`]).
    pub fn ssh_greeting(&self, root: &Path, url: &RemoteUrl) -> Option<String> {
        self.ssh_session(root, url, None)
            .ok()?
            .greeting(self, root, url)
    }

    /// A read-only question to git through the hardened command of a helper-carrying call. Output
    /// that fills the cap may have more behind it: refused.
    fn probe(
        &self,
        root: &Path,
        helper: Option<&Helper>,
        args: &[&str],
    ) -> Result<Output, TransportError> {
        let cmd = self.git(root, helper, args);
        let what = describe(&cmd);
        let limit = crate::process_run::answer_limit(QUICK_TIMEOUT);
        let timeout = self.budget(limit).map_err(run_error)?;
        let started = Instant::now();
        let result = run_bounded(
            &self.spawner,
            cmd,
            &RunOptions::new(timeout).max_out(self.probe_cap),
        );
        log_call(&what, started.elapsed(), &result);
        let out = result.map_err(run_error)?;
        if out.stdout.len() as u64 >= self.probe_cap {
            let line = guard::refusal_line("config too large");
            return Err(TransportError::new(Kind::Other, &line, String::new()));
        }
        Ok(out)
    }

    /// An environment variable as the hardened git will see it: the runner's own extra (only what
    /// [`guard::extra_allowed`] lets through) or, for a name that is not scrubbed, the process's.
    fn child_var(&self, name: &str) -> Option<std::ffi::OsString> {
        if guard::extra_allowed(name) {
            self.var(name)
        } else {
            None
        }
    }

    /// git's own listing of the configuration the hardened call will read, and the state of every
    /// file it came from. The files are recorded, the listing read, and the files recorded again:
    /// the listing is only believed when they are the same, so what the check decides on is what
    /// the vouch then guards (`Watched`, compared before every answer). `Err(line)` is a refusal.
    pub(super) fn read_config(
        &self,
        root: &Path,
        helper: Option<&Helper>,
    ) -> Result<Result<(String, guard::Watched), String>, TransportError> {
        let unreadable = || Ok(Err(guard::refusal_line("config unreadable")));
        let list = ["config", "--list", "--show-scope", "--show-origin", "-z"];
        let paths = self.probe(
            root,
            helper,
            &[
                "rev-parse",
                "--git-path",
                "config",
                "--git-path",
                "config.worktree",
            ],
        )?;
        if !paths.ok() {
            return unreadable();
        }
        let git_paths: Vec<PathBuf> = paths
            .stdout
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| root.join(l))
            .collect();
        // a host's git reads the repository's own and no other ([`Exec::host_git`])
        let served = location::hosted(root);
        let var = |name| (!served).then(|| self.child_var(name)).flatten();
        let home = var("HOME").map(PathBuf::from);
        let seed = if served {
            git_paths
        } else {
            guard::default_files(
                home.as_deref(),
                var("XDG_CONFIG_HOME").map(PathBuf::from).as_deref(),
                var("GIT_CONFIG_GLOBAL").map(PathBuf::from).as_deref(),
                var("GIT_CONFIG_NOSYSTEM").is_some(),
                &git_paths,
            )
        };
        // a first listing only to learn which files there are
        let first = self.probe(root, helper, &list)?;
        if !first.ok() {
            return unreadable();
        }
        let mut files = guard::config_paths(first.stdout.as_bytes(), root, home.as_deref());
        files.extend(seed);
        files.sort();
        files.dedup();
        let before = guard::Watched::record(&files);
        let listing = self.probe(root, helper, &list)?;
        if !listing.ok() {
            return unreadable();
        }
        // a file the listing names that was not recorded before it was read
        let named = guard::config_paths(listing.stdout.as_bytes(), root, home.as_deref());
        if named.iter().any(|p| !files.contains(p)) {
            return Ok(Err(guard::refusal_line("config changed")));
        }
        let after = guard::Watched::record(&files);
        if before != after {
            return Ok(Err(guard::refusal_line("config changed")));
        }
        Ok(Ok((listing.stdout, after)))
    }

    /// `cmd` run to its end with this process vouching for it ([`vouch::Vouch`]); the checks of
    /// [`Exec::run_git`] are the caller's.
    pub(super) fn run_vouched(
        &self,
        mut cmd: Command,
        what: &str,
        helper: &Helper,
        timeout: Duration,
        watched: guard::Watched,
    ) -> Result<Output, TransportError> {
        // a runner that was given nothing to read has no login to send
        let Some(ports) = self.vouch_ports.clone() else {
            return Err(TransportError::new(
                Kind::Other,
                LOGIN_NEEDS_APP,
                String::new(),
            ));
        };
        let vouch =
            vouch::Vouch::start_watching(&self.spawner, helper, ports, watched).map_err(|e| {
                let line = if e.kind() == std::io::ErrorKind::Unsupported {
                    "Git sync over HTTPS with a login is not supported on this system".to_string()
                } else {
                    "Git failed".to_string()
                };
                TransportError::new(Kind::Other, &line, e.kind().to_string())
            })?;
        vouch.apply(&mut cmd);
        // `vouch` outlives the run: it drops (and removes the socket) when this returns
        self.run_inner(what, cmd, timeout, None, Some(vouch.on_spawn()))
            .map_err(run_error)
    }

    fn run_inner(
        &self,
        what: &str,
        cmd: Command,
        timeout: Duration,
        stdin: Option<Vec<u8>>,
        on_spawn: Option<std::sync::Arc<dyn Fn(u32) + Send + Sync>>,
    ) -> Result<Output, RunError> {
        let timeout = self.budget(timeout)?;
        let started = Instant::now();
        let mut opts = RunOptions::new(timeout);
        if let Some(bytes) = stdin {
            opts = opts.stdin_bytes(bytes);
        }
        if let Some(hook) = on_spawn {
            opts = opts.on_spawn(hook);
        }
        let result = run_bounded(&self.spawner, cmd, &opts);
        log_call(what, started.elapsed(), &result);
        result
    }

    /// `timeout`, cut to what the [`Exec::with_deadline`] has left (`Timeout` when nothing is).
    fn budget(&self, timeout: Duration) -> Result<Duration, RunError> {
        match self.deadline {
            Some(d) => {
                let left = d.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(RunError::Timeout);
                }
                Ok(left.min(timeout))
            }
            None => Ok(timeout),
        }
    }
}

/// The most of a failed call's stderr that reaches the log.
const LOGGED_STDERR: usize = 4096;

/// What a call is named in the log: the program and its subcommand, nothing else (`git fetch`,
/// `git lfs push`, `gh auth`). Never the arguments: they hold URLs and a vault's paths.
pub(super) fn describe(cmd: &Command) -> String {
    let program = Path::new(cmd.get_program())
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    // options (and the value of one that takes a value: git's `-c`/`-C`, a forge CLI's own,
    // declared in its table entry) come before the subcommand
    let value_options: &[&str] = forge::FORGES
        .iter()
        .find(|f| f.binary == program)
        .map_or(&["-c", "-C"], |f| f.value_options);
    let mut words = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if value_options.contains(&a.as_str()) {
            it.next();
        } else if !a.starts_with('-') {
            words.push(a.as_str());
        }
    }
    let word = |w: &str| w.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    let mut name = program;
    if let Some(sub) = words.first().filter(|w| word(w)) {
        name.push(' ');
        name.push_str(sub);
        if *sub == "lfs" {
            if let Some(next) = words.get(1).filter(|w| word(w)) {
                name.push(' ');
                name.push_str(next);
            }
        }
    }
    name
}

/// One line per call on target `git` (the one Settings > Git shows): `info` with the duration on
/// success; on a failure `error` for a refused sign-in and `warn` for the rest, with the exit code
/// and git's stderr (credentials in URLs and the pipeline's patterns gone, then at most
/// [`LOGGED_STDERR`] bytes). stdout is never logged: it holds what a helper or `gh auth token`
/// answered.
fn log_call(what: &str, took: Duration, result: &Result<Output, RunError>) {
    let ms = took.as_millis();
    match result {
        Ok(out) if out.ok() => log::info!(target: "git", "{what} ok in {ms}ms"),
        Ok(out) => {
            let code = out.code.map_or("signal".to_string(), |c| c.to_string());
            // redact, then cut: a token straddling the cut would otherwise lose the tail that
            // the patterns need to recognise it
            let stderr = crate::logging::truncated(
                &crate::logging::redact(&sanitize(&out.stderr, Path::new(""), &[])),
                LOGGED_STDERR,
            );
            let tail = if stderr.is_empty() {
                String::new()
            } else {
                format!(": {stderr}")
            };
            let message = format!("{what} failed (exit {code}) in {ms}ms{tail}");
            if classify(out, Path::new(""), &[]).kind == Kind::Auth {
                log::error!(target: "git", "{message}");
            } else {
                log::warn!(target: "git", "{message}");
            }
        }
        Err(RunError::Timeout) => log::warn!(target: "git", "{what} timed out after {ms}ms"),
        Err(RunError::Io(kind)) => log::warn!(target: "git", "{what} could not run: {kind}"),
        Err(RunError::Absent) => log::info!(target: "git", "{what}: program not found"),
        Err(RunError::Cancelled) => log::info!(target: "git", "{what} stopped after {ms}ms"),
    }
}

/// `prefix`, then `dirs`, de-duplicated; `/usr/bin` and `/bin` last when `system` is set.
/// The system dirs a child's `PATH` keeps last ([`join_path`]).
const SYSTEM_DIRS: [&str; 2] = ["/usr/bin", "/bin"];

const ROOT: u32 = 0;

fn this_user() -> u32 {
    // SAFETY: `geteuid` has no preconditions.
    #[cfg(unix)]
    return unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    ROOT
}

/// Is `dir` a folder of `user` that nobody else (but root) may put a program in?
fn only_written_by(dir: &Path, user: u32) -> bool {
    let Ok(meta) = std::fs::metadata(dir) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.is_dir() && meta.uid() == user && meta.mode() & 0o022 == 0
    }
    #[cfg(not(unix))]
    {
        let _ = user;
        meta.is_dir()
    }
}

fn join_path(prefix: &[PathBuf], dirs: Vec<PathBuf>, system: bool) -> std::ffi::OsString {
    let system_dirs = SYSTEM_DIRS.map(PathBuf::from);
    let mut parts: Vec<PathBuf> = prefix.to_vec();
    parts.extend(
        dirs.into_iter()
            .filter(|d| !(system && system_dirs.contains(d))),
    );
    if system {
        parts.extend(system_dirs);
    }
    let mut seen = std::collections::HashSet::new();
    parts.retain(|p| seen.insert(p.clone()));
    std::env::join_paths(parts).unwrap_or_default()
}

// ---- credential helper -------------------------------------------------------------------------

/// Where the helper finds the HTTPS password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The secret `features.git.token`.
    Token,
    /// A forge CLI's own login (`gh auth token`, `fj`'s saved login), read at the moment of use.
    Cli(&'static Forge),
}

impl Source {
    /// The name in `.writer/git/state.json` (and `writer git:*` output).
    pub fn arg(self) -> &'static str {
        match self {
            Source::Token => "token",
            Source::Cli(f) => f.id,
        }
    }

    pub fn parse(s: &str) -> Option<Source> {
        match s {
            "token" => Some(Source::Token),
            other => forge::by_id(other).map(Source::Cli),
        }
    }
}

/// Writer's binary as a git credential helper: what `-c credential.helper=` is given.
#[derive(Debug, Clone)]
pub struct Helper {
    pub exe: PathBuf,
    pub source: Source,
    /// The host the credential was bound to (the token's, or the forge login's the user chose):
    /// the helper answers no other host for a source that is bound.
    pub host: Option<String>,
}

pub(super) fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

impl Helper {
    /// "Sign in again: fj auth login" for a forge whose saved login expires (git was refused),
    /// `None` for any other source.
    pub fn sign_in_again(&self) -> Option<String> {
        match self.source {
            Source::Cli(f) if f.expires => Some(format!("Sign in again: {}", f.login)),
            _ => None,
        }
    }

    /// The helper of the vault at `root`, `None` when Writer has no credential for it (source
    /// `token` with no token saved) or its remote is not `https`: git then runs with the user's
    /// own helpers alone.
    pub fn for_vault(root: &Path, exe: PathBuf, token_saved: bool) -> Option<Helper> {
        let source = super::state::credential_source(root);
        // the helper only ever answers https: a remote of any other kind runs with the user's own
        // setup (ssh agent), untouched
        let https = https_remote(root);
        (https && (source != Source::Token || token_saved)).then(|| Helper {
            exe,
            source,
            host: super::state::token_host(root),
        })
    }

    /// `-c credential.helper= -c credential.helper=!'<exe>' git-credential` and the [`guard::PINS`]:
    /// the empty value clears the user's helpers for this call (git would otherwise `store` our
    /// token in them), then Writer's is the one helper; git appends the operation (`get`). The
    /// helper holds no secret and reads none: it asks the process that started git
    /// ([`Exec::run_git`], `vouch.rs`), which knows the source and the host, so the command line
    /// names only the binary. Only [`Exec::git`] adds these, for a call that [`Exec::run_git`]
    /// then vouches for.
    pub(super) fn config_args(&self) -> Vec<String> {
        vec![
            "-c".into(),
            "credential.helper=".into(),
            "-c".into(),
            format!(
                "credential.helper=!{} {}",
                shell_quote(&self.exe.to_string_lossy()),
                CREDENTIAL_ARG
            ),
        ]
        .into_iter()
        .chain(guard::pin_args().map(String::from))
        .collect()
    }
}

/// Is the remote reached over `https` as git will use it, `url.<base>.insteadOf` and
/// `pushInsteadOf` applied, for fetch and for push? Only then does the helper get registered and
/// the guard apply: any other effective URL (an ssh rewrite, say) runs with the user's own setup
/// and no vouch, since no token is involved.
pub fn https_remote(root: &Path) -> bool {
    let https = |url: Result<Option<String>, _>| {
        url.ok()
            .flatten()
            .is_some_and(|u| remote_url::https_host(&u).is_some())
    };
    https(config_write::remote_url(root, REMOTE))
        && https(config_write::remote_push_url(root, REMOTE))
}

/// What a helper-carrying call says where it cannot be vouched for (the headless CLI).
pub const LOGIN_NEEDS_APP: &str = "Open Writer to sync with your login";

/// The first argument of Writer's binary in credential-helper mode.
pub const CREDENTIAL_ARG: &str = "git-credential";

// ---- errors -------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// No network or the host did not answer.
    Offline,
    /// The remote refused our credentials.
    Auth,
    /// The remote has moved: a push was not a fast-forward.
    Rejected,
    /// The remote repository does not exist (or is not visible to us).
    NotFound,
    Timeout,
    /// `git` is not installed.
    NoGit,
    /// `git-lfs` is not installed (or not on git's path).
    NoLfs,
    /// The scope stopped while git ran.
    Cancelled,
    /// macOS refused the connection to a host on the local network (Local Network privacy).
    LocalNetwork,
    /// The repository name to create is already used on the host.
    Taken,
    /// The remote only takes signed commits and refused the push (a branch rule: GitHub, GitLab,
    /// Forgejo).
    SignatureRequired,
    /// The host's key is not one that is known or was accepted.
    HostKey,
    /// The remote lets the login read and not write.
    ReadOnly,
    /// A headless host without an SSH client.
    NoSsh,
    /// A mounted key that needs a passphrase, or that does not read.
    Passphrase,
    KeyFile,
    Other,
}

impl Kind {
    /// The word the panel and a later "Show logs" button switch on.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Offline => "offline",
            Kind::Auth => "auth",
            Kind::Rejected => "rejected",
            Kind::NotFound => "not-found",
            Kind::Timeout => "timeout",
            Kind::NoGit => "no-git",
            Kind::NoLfs => "no-lfs",
            Kind::Cancelled => "cancelled",
            Kind::LocalNetwork => "local-network",
            Kind::Taken => "taken",
            Kind::SignatureRequired => "signature-required",
            Kind::HostKey => "host-key",
            Kind::ReadOnly => "read-only",
            Kind::NoSsh => "no-ssh",
            Kind::Passphrase => "passphrase",
            Kind::KeyFile => "key-file",
            Kind::Other => "other",
        }
    }
}

/// A failed network call: a short line for the status and the sanitized output for "Details".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub kind: Kind,
    pub line: String,
    pub details: String,
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.line)
    }
}

impl std::error::Error for TransportError {}

impl TransportError {
    /// A refusal that is its line and nothing more.
    pub fn line(line: &str) -> TransportError {
        TransportError::new(Kind::Other, line, String::new())
    }

    /// Did the remote refuse the login itself, so that no other try with it can work? That is a 401 to a
    /// request that had it, which git puts in these words of its own. [`Kind::Auth`] says less: a 403
    /// is there too, where the remote knows the login and refuses this request (single sign-on or an
    /// approval that is missing, no right on the repository, a limit), and so is a helper that gave
    /// git no login. What the remote adds (`remote: …`) is anybody's text and is not read.
    pub fn login_refused(&self) -> bool {
        const SAID: [&str; 2] = ["authentication failed for", "returned error: 401"];
        let of_git = |line: &str| !line.trim_start().starts_with("remote:");
        self.kind == Kind::Auth
            && self.details.lines().filter(|l| of_git(l)).any(|l| {
                let line = l.to_ascii_lowercase();
                SAID.iter().any(|said| line.contains(said))
            })
    }

    pub(super) fn new(kind: Kind, line: &str, details: String) -> TransportError {
        TransportError {
            kind,
            line: line.to_string(),
            details,
        }
    }
}

/// The text of git's or gh's output with credentials gone: `user:password@` in a URL, the vault
/// path and any of `secrets`.
pub fn sanitize(text: &str, root: &Path, secrets: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("://") {
        let (head, tail) = rest.split_at(i + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| c.is_whitespace() || c == '\'' || c == '"')
            .unwrap_or(tail.len());
        let (url, after) = tail.split_at(end);
        let host_start = url.find('/').unwrap_or(url.len());
        match url[..host_start].rfind('@') {
            Some(at) => out.push_str(&url[at + 1..]),
            None => out.push_str(url),
        }
        rest = after;
    }
    out.push_str(rest);
    let root_text = root.to_string_lossy();
    if !root_text.is_empty() {
        out = out.replace(root_text.as_ref(), "<vault>");
    }
    for s in secrets.iter().filter(|s| s.len() >= 4) {
        out = out.replace(s, "***");
    }
    out.trim().to_string()
}

/// A failed git call in words. `push` makes "rejected" mean the remote moved.
pub fn classify(out: &Output, root: &Path, secrets: &[&str]) -> TransportError {
    let text = format!("{}\n{}", out.stderr, out.stdout);
    let lower = text.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|n| lower.contains(n));
    let (kind, line) = if has(&[
        "'lfs' is not a git command",
        "git-lfs was not found",
        "git-lfs: command not found",
        "git-lfs: not found",
    ]) {
        (Kind::NoLfs, "Install git-lfs to sync large files")
    } else if has(&[
        "verified signature",
        "commits must be signed",
        "requires signed commits",
        "signed commits",
        "unsigned commits",
        "commit is not signed",
        "not all commits are signed",
    ]) {
        (
            Kind::SignatureRequired,
            "The remote only takes signed commits",
        )
    } else if has(ssh_text::HOST_KEY_CHANGED) || has(ssh_text::HOST_KEY_UNKNOWN) {
        // (before what ssh and git add to it: "could not read from remote repository")
        (Kind::HostKey, "The host key is not the accepted one")
    } else if has(&[
        "marked as read only",
        "not authorized to write",
        "does not have write access",
        "write access to repository not granted",
    ]) {
        (Kind::ReadOnly, "No write access")
    } else if has(&[
        "authentication failed",
        "permission denied",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "invalid username or password",
        "bad credentials",
        "http 401",
        "http 403",
        "requested url returned error: 401",
        "requested url returned error: 403",
    ]) {
        (Kind::Auth, "Authentication failed")
    } else if has(&[
        "repository not found",
        "does not appear to be a git repository",
    ]) && !has(&["could not resolve host"])
    {
        (Kind::NotFound, "Remote repository not found")
    } else if cfg!(target_os = "macos") && has(&["no route to host"]) {
        // macOS answers a host on the local network with this until the app is allowed there
        (
            Kind::LocalNetwork,
            "Can't reach the server. On macOS, check Privacy & Security > Local Network.",
        )
    } else if has(&[
        "could not resolve host",
        "connection refused",
        "network is unreachable",
        "connection timed out",
        "operation timed out",
        "unable to access",
        "failed to connect",
        "could not read from remote repository",
        "connection reset",
        "temporary failure in name resolution",
    ]) {
        (Kind::Offline, "Offline")
    } else if has(&[
        "[rejected]",
        "non-fast-forward",
        "fetch first",
        "stale info",
        "incorrect old value",
        "cannot lock ref",
    ]) {
        (Kind::Rejected, "Push rejected: the remote moved")
    } else if has(&["[remote rejected]", "protected branch"]) {
        (Kind::Other, "Push rejected by the remote")
    } else {
        (Kind::Other, "Git failed")
    };
    TransportError::new(kind, line, sanitize(&text, root, secrets))
}

/// A failed edit of the repository's config or refs: not a network failure, a local one.
pub(super) fn config_error(root: &Path, e: &super::repo::Error) -> TransportError {
    TransportError::new(
        Kind::Other,
        "Could not update the repository's settings",
        sanitize(&e.to_string(), root, &[]),
    )
}

pub(super) fn run_error(e: RunError) -> TransportError {
    match e {
        RunError::Absent => TransportError::new(Kind::NoGit, "Git is not installed", String::new()),
        RunError::Timeout => {
            TransportError::new(Kind::Timeout, "Git did not answer in time", String::new())
        }
        RunError::Cancelled => TransportError::new(Kind::Cancelled, "Stopped", String::new()),
        RunError::Io(k) => TransportError::new(Kind::Other, "Git failed", k),
    }
}

// ---- operations ---------------------------------------------------------------------------------

pub struct Transport<'a> {
    pub exec: &'a Exec,
    pub root: &'a Path,
    pub helper: Option<&'a Helper>,
    /// Values to mask in any output we keep (a token read for this call).
    pub secrets: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fetched {
    Updated,
    /// The remote has no such branch yet (an empty repository): the first push creates it.
    BranchMissing,
}

/// The halves of [`Transport::check_access`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
}

/// The line for a remote that is read at one address and written at another, or at several.
pub(super) const TWO_ADDRESSES: &str =
    "This remote has two addresses. Remove it and set it up again.";
/// How long each of them has.
const ACCESS_TIMEOUT: Duration = Duration::from_secs(30);
/// The branch the check says it would push; it never does.
const ACCESS_REF: &str = "refs/heads/writer-access-check";

impl Transport<'_> {
    /// Can this login read the remote, and write to it? Asked before a long download, `told` of each
    /// half as it starts. Nothing is sent: the push is a dry run of an empty commit that nothing
    /// refers to, which opens the writing side of the connection and no more. (A rule for one branch
    /// is only met by the first push.)
    pub fn check_access(&self, told: &dyn Fn(Access)) -> Result<(), TransportError> {
        let failed = |e: super::Error| config_error(self.root, &e);
        let limit = crate::process_run::answer_limit(ACCESS_TIMEOUT);
        told(Access::Read);
        let out = self.run(&["ls-remote", "--symref", REMOTE, "HEAD"], limit)?;
        if !out.ok() {
            return Err(self.fail(&out));
        }
        told(Access::Write);
        let repo = super::Repo::open(self.root)
            .and_then(|r| r.ok_or(super::Error::NotARepo))
            .map_err(failed)?;
        let commit = repo.write_empty_commit().map_err(failed)?;
        let spec = format!("{commit}:{ACCESS_REF}");
        // (forced: a branch of this name that is there says nothing about the key)
        let args = ["push", "--dry-run", "--force", "--porcelain", REMOTE, &spec];
        let out = self.run(&args, limit)?;
        match out.ok() {
            true => Ok(()),
            false => Err(self.fail(&out)),
        }
    }

    fn secrets(&self) -> Vec<&str> {
        self.secrets.iter().map(String::as_str).collect()
    }

    fn run(&self, args: &[&str], timeout: Duration) -> Result<Output, TransportError> {
        self.exec.run_git(self.root, self.helper, args, timeout)
    }

    fn fail(&self, out: &Output) -> TransportError {
        classify(out, self.root, &self.secrets())
    }

    /// The URL of the remote (`insteadOf` applied), credentials removed, `None` when there is none.
    /// An unreadable config or URL is an error, never "no remote": a caller that replaces or
    /// removes the remote must not take a failed read for an empty one.
    pub fn try_remote_url(&self) -> Result<Option<String>, TransportError> {
        let url =
            config_write::remote_url(self.root, REMOTE).map_err(|e| config_error(self.root, &e))?;
        Ok(url
            .map(|u| sanitize(u.trim(), self.root, &[]))
            .filter(|u| !u.is_empty()))
    }

    /// [`Transport::try_remote_url`] for a caller that only looks (the LFS endpoint): a failure is
    /// logged and reads as no URL.
    pub fn remote_url(&self) -> Option<String> {
        self.try_remote_url().unwrap_or_else(|e| {
            log::warn!(target: "git", "reading the remote failed: {}", e.details);
            None
        })
    }

    /// Links `url` as the remote (adds it, or changes the one there), in the repository's own
    /// config through gix. The URL is checked first ([`remote_for`]).
    pub fn set_remote(&self, url: &str) -> Result<(), TransportError> {
        let url = remote_for(self.root, url)?;
        config_write::set_remote(self.root, REMOTE, &url).map_err(|e| config_error(self.root, &e))
    }

    /// The branch tracks `origin/<branch>` (`config_write::set_tracking`).
    pub fn set_tracking(&self, branch: &str) -> Result<(), TransportError> {
        config_write::set_tracking(self.root, branch, REMOTE)
            .map_err(|e| config_error(self.root, &e))
    }

    /// Unlinks the remote and forgets its tracking refs and branches. Nothing to remove is not an
    /// error; a config that cannot be read is.
    pub fn remove_remote(&self) -> Result<(), TransportError> {
        config_write::remove_remote(self.root, REMOTE).map_err(|e| config_error(self.root, &e))
    }

    /// The branch a clone of the remote starts on (`git ls-remote --symref origin HEAD`), `None` for a
    /// remote with nothing in it.
    pub fn default_branch(&self) -> Result<Option<String>, TransportError> {
        let out = self.run(&["ls-remote", "--symref", REMOTE, "HEAD"], FETCH_TIMEOUT)?;
        if !out.ok() {
            return Err(self.fail(&out));
        }
        Ok(out.stdout.lines().find_map(|line| {
            let (target, name) = line.strip_prefix("ref: ")?.split_once('\t')?;
            let branch = target.strip_prefix("refs/heads/")?;
            (name == "HEAD").then(|| branch.to_string())
        }))
    }

    /// `git fetch` of one branch into `refs/remotes/origin/<branch>`.
    pub fn fetch(&self, branch: &str) -> Result<Fetched, TransportError> {
        self.fetch_within(branch, FETCH_TIMEOUT)
    }

    /// [`Transport::fetch`] with its own limit (a clone's).
    pub(super) fn fetch_within(
        &self,
        branch: &str,
        timeout: Duration,
    ) -> Result<Fetched, TransportError> {
        let spec = format!("+refs/heads/{branch}:refs/remotes/{REMOTE}/{branch}");
        let out = self.run(
            &[
                "fetch",
                "--quiet",
                "--no-tags",
                "--no-write-fetch-head",
                REMOTE,
                &spec,
            ],
            timeout,
        )?;
        if out.ok() {
            return Ok(Fetched::Updated);
        }
        if out.stderr.contains("couldn't find remote ref") {
            return Ok(Fetched::BranchMissing);
        }
        Err(self.fail(&out))
    }

    fn lfs_run(&self, args: &[&str]) -> Result<(), TransportError> {
        // (as it is written: an SSH one keeps its user)
        let url = config_write::remote_url(self.root, REMOTE)
            .map_err(|e| config_error(self.root, &e))?
            .and_then(|u| RemoteUrl::read(&u));
        let endpoint = url.and_then(|u| match u.scheme {
            // a server's `.lfsconfig` is as much anybody's file for an SSH remote; on a desktop
            // git-lfs finds its own way there
            Scheme::Ssh if location::hosted(self.root) => Some(u.text().to_string()),
            _ => u.lfs_endpoint(),
        });
        let out = self.exec.run_git_lfs(
            self.root,
            self.helper,
            endpoint.as_deref(),
            args,
            LFS_TIMEOUT,
        )?;
        if out.ok() {
            return Ok(());
        }
        let mut e = self.fail(&out);
        if e.kind == Kind::Other && e.line == "Git failed" {
            e.line = "Large file transfer failed".into();
        }
        Err(e)
    }

    /// `git lfs install --local`: the filters and hooks in this repository's own config only (the
    /// user's global git config is never touched). Idempotent.
    pub fn lfs_install(&self) -> Result<(), TransportError> {
        self.lfs_run(&["install", "--local"])
    }

    /// `git lfs push` of what `branch` holds (objects the remote lacks; the pre-push hook would
    /// do the same, this does not depend on hooks).
    pub fn lfs_push(&self, branch: &str) -> Result<(), TransportError> {
        self.lfs_run(&["push", REMOTE, &format!("refs/heads/{branch}")])
    }

    /// `git lfs fetch` of the objects the remote's `branch` points at into the local store.
    pub fn lfs_fetch(&self, branch: &str) -> Result<(), TransportError> {
        self.lfs_run(&["fetch", REMOTE, &format!("refs/remotes/{REMOTE}/{branch}")])
    }

    /// `git push` of the branch (a fast-forward only: never forced).
    pub fn push(&self, branch: &str) -> Result<(), TransportError> {
        let spec = format!("refs/heads/{branch}:refs/heads/{branch}");
        let out = self.run(
            &["push", "--porcelain", "--quiet", REMOTE, &spec],
            PUSH_TIMEOUT,
        )?;
        if out.ok() {
            Ok(())
        } else {
            Err(self.fail(&out))
        }
    }
}

/// `url` as the vault at `root` may have it for its remote: what a desktop accepts, or on a headless
/// host what a server does ([`check_host_url`]).
pub(super) fn remote_for(root: &Path, url: &str) -> Result<String, TransportError> {
    let url = match location::hosted(root) {
        true => check_host_url(root, url.trim())?,
        false => RemoteUrl::parse(url).map_err(TransportError::line)?,
    };
    Ok(url.text().to_string())
}

/// [`RemoteUrl::for_server`] for the vault at `root` (a test's may have its remote on this disk).
pub fn check_host_url(root: &Path, url: &str) -> Result<RemoteUrl, TransportError> {
    #[cfg(test)]
    if let Some(url) = RemoteUrl::read(url)
        .filter(|u| u.scheme == super::remote_url::Scheme::File && guard::file_remotes(root))
    {
        return Ok(url);
    }
    #[cfg(not(test))]
    let _ = root;
    RemoteUrl::for_server(url).map_err(|line| TransportError::line(&line))
}

#[cfg(test)]
mod path_tests {
    use super::*;

    fn dirs(os: std::ffi::OsString) -> Vec<String> {
        std::env::split_paths(&os)
            .map(|p| p.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn the_child_path_is_the_shared_search_dirs_with_the_system_dirs_last() {
        let home = PathBuf::from("/home/w");
        let shared = crate::plugin_env::search_dirs("/usr/bin:/login/bin", "/app/bin", Some(&home));
        let path = dirs(join_path(
            &[PathBuf::from("/test/bin")],
            shared.clone(),
            true,
        ));
        // tests' dirs, then login, app and the known install dirs in search_dirs order
        assert_eq!(path[0], "/test/bin");
        let pos = |d: &str| path.iter().position(|p| p == d).unwrap();
        assert!(pos("/login/bin") < pos("/app/bin"));
        assert!(pos("/app/bin") < pos("/opt/homebrew/bin"));
        assert!(pos("/home/w/.local/bin") < pos("/opt/homebrew/bin"));
        // `/usr/bin` listed first by the login PATH still comes after Homebrew, once
        assert!(pos("/opt/homebrew/bin") < pos("/usr/bin"));
        assert_eq!(path[path.len() - 2..], ["/usr/bin", "/bin"]);
        assert_eq!(path.iter().filter(|p| *p == "/usr/bin").count(), 1);
        for d in &shared {
            if d != Path::new("/usr/bin") {
                assert!(path.contains(&d.to_string_lossy().into_owned()));
            }
        }
    }

    #[test]
    fn only_prefix_replaces_everything() {
        let path = dirs(join_path(&[PathBuf::from("/only")], Vec::new(), false));
        assert_eq!(path, ["/only"]);
    }
}

#[cfg(test)]
#[path = "host_exec_tests.rs"]
mod host_exec_tests;
