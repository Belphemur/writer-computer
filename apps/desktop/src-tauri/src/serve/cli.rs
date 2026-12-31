//! `writer serve` CLI mode (SPECs/server-mode-spec.md 2.1): parsed before the key=value vault
//! commands and dispatched before `logging::init_cli()` (main.rs), so the host owns its log init
//! (`logging::init_host`) and nothing is created under `$HOME`. One vault per process; the
//! implicit session label is [`SERVE_LABEL`].

use crate::config::Settings;
use crate::control::commands::ControlHost;
use crate::control::identity as control_identity;
use crate::control::pairing as control_pairing;
use crate::control::server::{ControlServer, ServerLimits};
use crate::features::HostKind;
use crate::plugin_secrets::PluginSecrets;
use crate::serve::health::{self, HealthHandle, HealthReporter, Vault, VAULT_MISSING};
use crate::serve::secrets::FileBackend;
use crate::serve::{ServeHost, SERVE_LABEL};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EXIT_SUCCESS: u8 = 0;
const EXIT_FAIL: u8 = 1;
const EXIT_USAGE: u8 = 2;

/// How long the host lives before its start counts as good (`features::mark_ready_host`): a native
/// crash in a feature's thread a few seconds after each start is then a failed start, and safe mode
/// ends the restart loop. Not "once the vault is indexed": a slow first scan is no failed start.
pub(crate) const READY_AFTER: Duration = Duration::from_secs(15);

/// The bare-machine default listener; the container entrypoint passes
/// `--listen 0.0.0.0:8443`.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8443";

pub const USAGE: &str = "\
Usage: writer serve --vault <path> --data-dir <dir> [--listen <addr:port>] [--git-key-fd <n>]
       writer serve health --data-dir <dir>
       writer serve pair --data-dir <dir>

Run Writer as a headless host serving one vault.

Subcommands:
  health            Exit 0 when the health record exists, the vault is open, the host
                    process is alive, its last tick is fresh (at most 15 s old) and the
                    control channel's listener accepts a TCP connection.
  pair              Print the host id, certificate fingerprint and a one-time pairing code
                    (`<hostId> <fingerprint> <XXXXXXXX-XXXXXXXX>`).

Options:
  --vault <path>      The vault folder to serve (canonical; must be an existing directory).
  --data-dir <dir>    The host's Writer app data directory (settings, logs, index, identity).
  --listen <addr:port>  The control channel listener address (default 127.0.0.1:8443; the
                      container image passes 0.0.0.0:8443).
  --git-key-fd <n>    An open descriptor (3 or more) of an SSH deploy key for the vault's Git
                      remote. Read into memory at the start and closed; never written anywhere.
  -h, --help          Print this help and exit.
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeOptions {
    pub vault: PathBuf,
    pub data_dir: PathBuf,
    pub listen: SocketAddr,
    /// The descriptor a mounted SSH key was opened on, by who may read its file.
    pub git_key_fd: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Mode {
    Serve(ServeOptions),
    Health { data_dir: PathBuf },
    Pair { data_dir: PathBuf },
    Help,
}

/// Is this `writer serve ...` (argv0 `writer`, first argument `serve`)?
pub fn handles(argv: &[OsString]) -> bool {
    argv.get(1).and_then(|a| a.to_str()) == Some("serve")
}

fn to_absolute(cwd: &Path, value: &str) -> PathBuf {
    let p = PathBuf::from(value);
    if p.is_absolute() {
        p
    } else {
        cwd.join(p)
    }
}

fn parse_args(args: &[OsString]) -> Result<Vec<(String, String)>, String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let Some(text) = args[i].to_str() else {
            return Err("arguments must be valid UTF-8".into());
        };
        let Some(rest) = text.strip_prefix("--") else {
            return Err(format!("unexpected argument: {text}"));
        };
        let (name, inline) = match rest.split_once('=') {
            Some((n, v)) => (n.to_string(), Some(v.to_string())),
            None => (rest.to_string(), None),
        };
        let value = match inline {
            Some(v) => v,
            None => {
                i += 1;
                let Some(next) = args.get(i).and_then(|a| a.to_str()) else {
                    return Err(format!("--{name} needs a value"));
                };
                next.to_string()
            }
        };
        if value.is_empty() {
            return Err(format!("--{name} needs a value"));
        }
        out.push((name, value));
        i += 1;
    }
    Ok(out)
}

fn has_help(args: &[OsString]) -> bool {
    args.iter()
        .any(|a| a.to_str().is_some_and(|s| s == "-h" || s == "--help"))
}

/// Parse `writer serve`'s arguments after `serve` (`argv[2..]`).
pub(crate) fn parse(args: &[OsString], cwd: &Path) -> Result<Mode, String> {
    if has_help(args) {
        return Ok(Mode::Help);
    }
    let subcommand = args.first().and_then(|a| a.to_str());
    match subcommand {
        Some("health") => parse_data_only(&args[1..], cwd, "health", |data_dir| Mode::Health {
            data_dir,
        }),
        Some("pair") => {
            parse_data_only(&args[1..], cwd, "pair", |data_dir| Mode::Pair { data_dir })
        }
        _ => parse_serve(args, cwd),
    }
}

fn parse_data_only(
    args: &[OsString],
    cwd: &Path,
    name: &str,
    make: impl FnOnce(PathBuf) -> Mode,
) -> Result<Mode, String> {
    let mut data_dir: Option<PathBuf> = None;
    for (flag, value) in parse_args(args)? {
        match flag.as_str() {
            "data-dir" => data_dir = Some(to_absolute(cwd, &value)),
            _ => {
                return Err(format!(
                    "unknown option for `writer serve {name}`: --{flag}"
                ))
            }
        }
    }
    let data_dir = data_dir.ok_or_else(|| format!("`writer serve {name}` needs --data-dir"))?;
    Ok(make(data_dir))
}

fn parse_serve(args: &[OsString], cwd: &Path) -> Result<Mode, String> {
    let mut vault: Option<PathBuf> = None;
    let mut data_dir: Option<PathBuf> = None;
    let mut listen: Option<String> = None;
    let mut git_key_fd: Option<i32> = None;
    for (flag, value) in parse_args(args)? {
        match flag.as_str() {
            "vault" => vault = Some(to_absolute(cwd, &value)),
            "data-dir" => data_dir = Some(to_absolute(cwd, &value)),
            "listen" => listen = Some(value),
            "git-key-fd" => {
                // 0 to 2 are the terminal's
                let fd = value.parse().ok().filter(|n| *n > 2);
                git_key_fd = Some(fd.ok_or("--git-key-fd needs a descriptor of 3 or more")?);
            }
            _ => return Err(format!("unknown option: --{flag}")),
        }
    }
    let vault = vault.ok_or("`writer serve` needs --vault")?;
    let data_dir = data_dir.ok_or("`writer serve` needs --data-dir")?;
    let listen_text = listen.unwrap_or_else(|| DEFAULT_LISTEN.to_string());
    let listen: SocketAddr = listen_text
        .parse()
        .map_err(|_| format!("invalid --listen address: {listen_text}"))?;
    Ok(Mode::Serve(ServeOptions {
        vault,
        data_dir,
        listen,
        git_key_fd,
    }))
}

/// The key on the inherited descriptor `fd`, which is closed then: no child of this process gets it.
#[cfg(unix)]
fn take_git_key(fd: i32) -> crate::git::ssh::Mounted {
    let Some(file) = own_descriptor(fd) else {
        return crate::git::ssh::Mounted::Unreadable;
    };
    let until = std::time::Instant::now() + GIT_KEY_LIMIT;
    crate::git::ssh::read_mounted(Until { file, until })
}

/// The inherited descriptor `fd` as a file of this process alone: the image's start script leaves it
/// open for every child, so that is taken back at once and not only when the file is closed.
#[cfg(unix)]
fn own_descriptor(fd: i32) -> Option<std::fs::File> {
    use std::os::fd::FromRawFd;
    // SAFETY: `fcntl(2)` on a number: it fails for one that is no open descriptor.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return None;
    }
    // SAFETY: open (asked above), handed over by name on the command line, and taken once, before
    // this process opened a file of its own.
    Some(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// How long the key on a descriptor may take: a pipe that nobody closes does not hold the start up.
#[cfg(unix)]
const GIT_KEY_LIMIT: std::time::Duration =
    std::time::Duration::from_secs(if cfg!(test) { 1 } else { 5 });

/// A file or a pipe that is read until a moment.
#[cfg(unix)]
struct Until {
    file: std::fs::File,
    until: std::time::Instant,
}

#[cfg(unix)]
impl std::io::Read for Until {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        use std::os::fd::AsRawFd;
        let left = self
            .until
            .saturating_duration_since(std::time::Instant::now());
        let mut asked = libc::pollfd {
            fd: self.file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one `pollfd` that lives through the call, of a descriptor this struct owns.
        match unsafe { libc::poll(&mut asked, 1, left.as_millis() as libc::c_int) } {
            // (`read_to_end` asks again after an `EINTR`)
            n if n < 0 => Err(std::io::Error::last_os_error()),
            0 => Err(std::io::ErrorKind::TimedOut.into()),
            // there is something, or the end: this read does not wait
            _ => self.file.read(buf),
        }
    }
}

#[cfg(not(unix))]
fn take_git_key(_fd: i32) -> crate::git::ssh::Mounted {
    crate::git::ssh::Mounted::Unreadable
}

/// Entry point for `writer serve ...` (`argv` includes the program name and `serve`).
pub fn run(argv: &[OsString], cwd: &Path) -> ExitCode {
    let tail = argv.get(2..).unwrap_or(&[]);
    let mode = match parse(tail, cwd) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("writer: {message}");
            eprintln!();
            eprint!("{USAGE}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    match mode {
        Mode::Help => {
            print!("{USAGE}");
            ExitCode::from(EXIT_SUCCESS)
        }
        Mode::Health { data_dir } => match health::check_data_dir(&data_dir) {
            Ok(()) => ExitCode::from(EXIT_SUCCESS),
            Err(why) => {
                eprintln!("writer serve health: {why}");
                ExitCode::from(EXIT_FAIL)
            }
        },
        Mode::Pair { data_dir } => match pair_line(&data_dir) {
            Ok(line) => {
                println!("{line}");
                ExitCode::from(EXIT_SUCCESS)
            }
            Err(why) => {
                eprintln!("writer serve pair: {why}");
                ExitCode::from(EXIT_FAIL)
            }
        },
        Mode::Serve(options) => serve(options),
    }
}

/// `writer serve pair --data-dir <dir>`: ensure the data dir, load or generate the host's control
/// identity (idempotent, so `pair` before the first `serve` prints the fingerprint that `serve`
/// will then load), issue a one-time pairing code and return the single stdout line
/// `<hostId> <fingerprint> <XXXXXXXX-XXXXXXXX>`. Nothing is logged and nothing is printed by the
/// caller unless this returns `Ok`.
pub(crate) fn pair_line(data_dir: &Path) -> Result<String, String> {
    let canonical = resolve_data_dir(data_dir)?;
    crate::plugins::make_private_dir(&canonical).map_err(|e| {
        format!(
            "the data directory could not be restricted to its owner ({})",
            e.kind()
        )
    })?;
    // Apply the host settings (workspace.device-name, host identity mode) before the identity
    // can be generated, so a pair-first host stores the configured name, not the OS hostname.
    configure_host_identity(&canonical)?;
    let identity = control_identity::load_or_create(&canonical)?;
    let issued = control_pairing::issue(&canonical, crate::features::recovery::now_ms())?;
    Ok(format!(
        "{} {} {}",
        identity.host_id, identity.pin, issued.code
    ))
}

/// Resolve `path` as the OS would without creating anything: every existing prefix is
/// canonicalized (symlinks followed), missing trailing names stay, and `true` says the walk
/// passed through `vault`.
fn resolve_without_creating(path: &Path, vault: &Path) -> (PathBuf, bool) {
    let mut cur = PathBuf::new();
    let mut through_vault = false;
    for component in path.components() {
        match component {
            Component::RootDir | Component::Prefix(_) => cur.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                cur.pop();
            }
            Component::Normal(name) => {
                cur.push(name);
                if let Ok(canonical) = cur.canonicalize() {
                    cur = canonical;
                }
            }
        }
        through_vault |= cur.starts_with(vault);
    }
    (cur, through_vault)
}

/// The data dir as every `writer serve` command uses it: created when missing, a link to a folder
/// followed (a bigger disk), and refused when its private child folders are not plain directories:
/// those are never followed through a symlink or chmodded/written outside it.
fn resolve_data_dir(data_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(data_dir)
        .map_err(|e| format!("cannot create the data directory ({})", e.kind()))?;
    let canonical = data_dir
        .canonicalize()
        .map_err(|e| format!("the data directory could not be resolved ({})", e.kind()))?;
    if !canonical.is_dir() {
        return Err("the data directory must be a directory".into());
    }
    for child in ["control", "logs"] {
        crate::plugins::require_plain_dir(&canonical.join(child))
            .map_err(|e| format!("the data directory's {child}: {e}"))?;
    }
    Ok(canonical)
}

/// Create the host's data dir and confine it against the vault (both paths canonical): neither
/// may contain the other and the path may not pass through the vault, so a synced symlink in
/// the vault cannot redirect the host's private state (SPECs/server-mode-spec.md 2.1). Returns
/// the canonical data dir so every later join uses the resolved path.
pub(crate) fn prepare_data_dir(vault: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let (resolved, through_vault) = resolve_without_creating(data_dir, vault);
    if through_vault || resolved.starts_with(vault) || vault.starts_with(&resolved) {
        return Err("the data directory must be outside the vault".into());
    }
    let canonical = resolve_data_dir(&resolved)?;
    if canonical.starts_with(vault) || vault.starts_with(&canonical) {
        return Err("the data directory must be outside the vault".into());
    }
    Ok(canonical)
}

/// Apply the host's configured settings to this process's identity state: mark the process as
/// the pinned headless host (every identity entry then keeps `<data-dir>/device-id` across
/// host-name changes, SPECs/server-mode-spec.md 2.1) and feed `device.rs` from the host-kind
/// settings (`workspace.device-name`). The one settings-load path shared by `run_host` and
/// `pair_line`; neither opens the vault nor initializes logging.
pub(crate) fn configure_host_identity(data_dir: &Path) -> Result<Settings, String> {
    crate::device::set_host_mode(true);
    let settings = Settings::new_with_schema(data_dir.to_path_buf(), HostKind::Host)
        .map_err(|e| format!("settings could not be loaded ({})", e.kind()))?;
    crate::device::apply_settings(&settings);
    Ok(settings)
}

/// The exclusive lock file guarding one host per `--data-dir` (`serve.lock`, flock non-blocking).
pub(crate) fn lock_data_dir(data_dir: &Path) -> Result<std::fs::File, String> {
    let path = data_dir.join("serve.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| format!("the host lock file could not be opened ({})", e.kind()))?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        // SAFETY: `flock(2)` on an open file descriptor; no pointers.
        let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                return Err("another writer serve is already using this data directory".into());
            }
            return Err(format!(
                "the host data directory could not be locked ({})",
                err.kind()
            ));
        }
    }
    Ok(file)
}

fn serve(mut options: ServeOptions) -> ExitCode {
    // first: nothing of this process has the number yet, and nothing it starts inherits the key
    let git_key = options.git_key_fd.take().map(take_git_key);
    let vault = match options.vault.canonicalize() {
        Ok(root) if root.is_dir() => root,
        _ => {
            eprintln!("writer serve: --vault must be an existing directory");
            return ExitCode::from(EXIT_FAIL);
        }
    };
    let data_dir = match prepare_data_dir(&vault, &options.data_dir) {
        Ok(dir) => dir,
        Err(why) => {
            eprintln!("writer serve: {why}");
            return ExitCode::from(EXIT_FAIL);
        }
    };
    if let Some(key) = git_key {
        crate::git::ssh::mount(&vault, key);
    }
    options.vault = vault;
    options.data_dir = data_dir;
    // One host per data dir (B13): an exclusive OS lock held for this process's lifetime.
    // `writer serve pair` / `health` never take it, so they still work while the host runs.
    let _data_lock = match lock_data_dir(&options.data_dir) {
        Ok(lock) => lock,
        Err(why) => {
            eprintln!("writer serve: {why}");
            return ExitCode::from(EXIT_FAIL);
        }
    };
    // The data dir is the host's private state (SPECs/server-mode-spec.md 2.1); best effort,
    // warned once the logger is installed.
    let private = crate::plugins::make_private_dir(&options.data_dir);
    if crate::logging::init_host(&options.data_dir, crate::logging::APP_PREFIX, true).is_none() {
        eprintln!("writer serve: the host log directory could not be prepared");
        return ExitCode::from(EXIT_FAIL);
    }
    if let Err(e) = private {
        log::warn!(
            target: "serve",
            "the host data directory could not be restricted to its owner ({})",
            e.kind()
        );
    }
    if let Some(warning) = crate::local_time::zone_warning() {
        log::warn!(target: "serve", "{warning}");
    }
    signals::install();
    log::info!(
        target: "serve",
        "writer serve {} starting on {}",
        crate::version::build_version(),
        options.listen
    );
    let code = run_host(&options);
    log::info!(target: "serve", "writer serve exited");
    crate::logging::shutdown();
    code
}

/// The line of a good start, on stderr (`docker logs`, a terminal) and in the log. The data dir is
/// the word `<dir>`: no path and no pairing code is printed here.
fn listening_line(addr: SocketAddr) -> String {
    format!(
        "writer serve {} listening on {addr} (pair a desktop: writer serve pair --data-dir <dir>)",
        crate::version::build_version()
    )
}

/// The one way a start is refused with a message: a refusal is not a crash, so the startup counter
/// `features::boot` raised goes back to 0 (else two of them put the next good start in safe mode);
/// then the reason is logged and printed, and what already started is closed within the shared
/// close budget. Exit 1.
fn refuse(options: &ServeOptions, host: Option<&ServeHost>, why: &str) -> ExitCode {
    crate::features::recovery::Files::new(&options.data_dir).write_failed_startups(0);
    log::error!(target: "serve", "{why}");
    eprintln!("writer serve: {why}");
    if let Some(host) = host {
        begin_shutdown(host);
        let until = Instant::now() + crate::close::CLOSE_TOTAL;
        let limit = crate::close::Limit::until(until);
        crate::workspace::close_host(host, SERVE_LABEL, &options.vault, limit);
        crate::features::lifecycle::exit_until(host, until);
    }
    ExitCode::from(EXIT_FAIL)
}

/// The host is stopping on purpose: a kill from here on blames no feature.
fn begin_shutdown(host: &dyn crate::features::host::Host) {
    if let Some(features) = host.features() {
        features.containment.begin_shutdown();
    }
}

/// Tells how each open of the vault ended, in the health record, the log and on stderr, and opens
/// it again when its folder went away and is back ([`VAULT_MISSING`]). Vault open means the
/// workspace bootstrap finished (index open/scan and the name mirror), never merely "the open was
/// started" (B14); a watcher that could not start still leaves the vault open (spec §2.2). Runs on
/// its own thread: a look at a network mount that dropped may hang. Ends when `stop` answers true.
fn keep_vault_open(
    mut opening: Receiver<Result<(), String>>,
    root: &Path,
    health: &HealthHandle,
    poll: Duration,
    stop: impl Fn() -> bool,
    reopen: impl Fn() -> Option<Receiver<Result<(), String>>>,
) {
    loop {
        let outcome = loop {
            match opening.recv_timeout(poll) {
                Ok(outcome) => break outcome,
                Err(RecvTimeoutError::Timeout) if !stop() => {}
                Err(RecvTimeoutError::Timeout) => return,
                Err(RecvTimeoutError::Disconnected) => break Err("the open was cut short".into()),
            }
        };
        if stop() {
            return;
        }
        match outcome {
            Ok(()) => {
                health.set_vault(Vault::Open);
                log::info!(target: "serve", "the vault is open");
                eprintln!("writer serve: the vault is open");
            }
            Err(why) => {
                let why = if root.is_dir() {
                    why
                } else {
                    VAULT_MISSING.into()
                };
                log::error!(target: "serve", "the vault could not be opened: {why}");
                eprintln!("writer serve: the vault could not be opened: {why}");
                health.set_vault(Vault::Failed(why));
            }
        }
        while !(health.vault_missing() && root.is_dir()) {
            if stop() {
                return;
            }
            std::thread::sleep(poll);
        }
        log::info!(target: "serve", "the vault folder is back; opening it again");
        health.set_vault(Vault::Opening);
        match reopen() {
            Some(next) => opening = next,
            None => return,
        }
    }
}

fn run_host(options: &ServeOptions) -> ExitCode {
    let vault = &options.vault;
    let mut settings = match configure_host_identity(&options.data_dir) {
        Ok(settings) => settings,
        Err(why) => {
            log::error!(target: "serve", "{why}");
            eprintln!("writer serve: {why}");
            return ExitCode::from(EXIT_FAIL);
        }
    };
    crate::logging::apply_level_setting(crate::logging::level_setting(&settings).as_deref());
    let boot = crate::features::boot(&options.data_dir, &mut settings);
    // The host has no OS keychain: one file-backed store under the private data dir backs
    // `PluginSecrets` for the agent ports and the control `secrets.*`/`credentials.*` commands.
    let secrets = PluginSecrets::new(Box::new(FileBackend::new(
        options.data_dir.join(crate::serve::secrets::SECRETS_FILE),
    )));
    let host =
        match ServeHost::with_secrets(options.data_dir.clone(), vault.clone(), settings, secrets) {
            Ok(host) => host,
            Err(e) => return refuse(options, None, &e.to_string()),
        };
    // before a vault opens; a start that was refused above changes nothing in this process
    crate::agent::vault_identity::use_data_dir(&options.data_dir);
    // the temp folders of chats that an earlier start did not get to close
    crate::pysandbox::chat_tmp::sweep_in_background(&options.data_dir);
    let features = match host.start_features(boot) {
        Ok(features) => features,
        Err(why) => return refuse(options, Some(&host), &why),
    };

    // The control identity (self-signed TLS pair + hostId) exists from first start; a partial or
    // corrupt pair is an error, never a silent rotation.
    let control_identity = match control_identity::load_or_create(&options.data_dir) {
        Ok(identity) => identity,
        Err(why) => {
            let why = format!("the control identity could not be prepared: {why}");
            return refuse(options, Some(&host), &why);
        }
    };

    let opening = match crate::workspace::open_host_tracked(&host, SERVE_LABEL, vault) {
        Ok((_, rx)) => rx,
        Err(_) => return refuse(options, Some(&host), "the vault could not be opened"),
    };
    let ready_at = Instant::now() + READY_AFTER;

    // The control listener starts after the features and the workspace, before health reports it.
    let control_host = Arc::new(ControlHost::over(
        Arc::new(host.clone()),
        options.data_dir.clone(),
        vault.clone(),
    ));
    control_host.set_ask_hub(host.ask_hub());
    let server = match ControlServer::bind(
        options.listen,
        control_host,
        ServerLimits::default(),
        &control_identity,
    ) {
        Ok(server) => server,
        Err(why) => return refuse(options, Some(&host), &why),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            let why = format!("the control listener could not start ({})", e.kind());
            return refuse(options, Some(&host), &why);
        }
    };
    let listen_addr = server.local_addr();
    let stop_control = Arc::new(AtomicBool::new(false));
    let control_stop = Arc::clone(&stop_control);
    let control_thread = match std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            runtime.block_on(async move {
                let wait = async move {
                    while !control_stop.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                };
                if let Err(why) = server.run(wait).await {
                    log::error!(target: "control", "{why}");
                }
            });
            runtime.shutdown_background();
        }) {
        Ok(handle) => handle,
        Err(e) => {
            let why = format!("the control listener could not start ({})", e.kind());
            return refuse(options, Some(&host), &why);
        }
    };
    let mut control_thread = Some(control_thread);

    let mut reporter = HealthReporter::new(
        options.data_dir.clone(),
        vault.to_string_lossy().into_owned(),
        listen_addr.to_string(),
        features.containment.recovery(),
    );
    reporter.start();
    let line = listening_line(listen_addr);
    log::info!(target: "serve", "{line}");
    eprintln!("{line}");
    // held while the vault is opened again, so the close below never runs in the middle of it
    let reopening = Arc::new(parking_lot::Mutex::new(()));
    {
        let health = reporter.handle();
        let host = host.clone();
        let root = vault.clone();
        let reopening = Arc::clone(&reopening);
        let spawned = std::thread::Builder::new()
            .name("serve-vault".into())
            .spawn(move || {
                let reopen = || {
                    let _held = reopening.lock();
                    if signals::requested() {
                        return None;
                    }
                    crate::workspace::reopen_host_tracked(&host, SERVE_LABEL, &root)
                        .map_err(
                            |e| log::error!(target: "serve", "the vault was not reopened: {e}"),
                        )
                        .ok()
                };
                let poll = Duration::from_millis(500);
                keep_vault_open(opening, &root, &health, poll, signals::requested, reopen);
            });
        if let Err(e) = spawned {
            let why = format!("the vault could not be watched ({})", e.kind());
            log::error!(target: "serve", "{why}");
            reporter.handle().set_vault(Vault::Failed(why));
        }
    }
    while !signals::requested() {
        if Instant::now() >= ready_at {
            crate::features::mark_ready_host(&host);
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    log::info!(target: "serve", "shutdown requested");
    // a host that was asked to stop started well, however short it lived
    crate::features::mark_ready_host(&host);
    begin_shutdown(&host);
    let _reopen_done = reopening.try_lock_for(Duration::from_secs(1));
    // Stop accepting control connections and close the open ones, then the ordered close within
    // the existing close.rs budget: feature close hooks, workspace state cleared, index closed.
    stop_control.store(true, Ordering::SeqCst);
    if let Some(handle) = control_thread.take() {
        if handle.join().is_err() {
            log::warn!(target: "serve", "the control thread panicked");
        }
    }
    crate::workspace::close_host(&host, SERVE_LABEL, vault, crate::close::Limit::until(until));
    reporter.close();
    crate::features::lifecycle::exit_until(&host, until);
    ExitCode::from(EXIT_SUCCESS)
}

#[cfg(unix)]
mod signals {
    use std::sync::atomic::{AtomicUsize, Ordering};

    static RECEIVED: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn on_signal(signal: libc::c_int) {
        if RECEIVED.fetch_add(1, Ordering::SeqCst) >= 1 {
            // SAFETY: `_exit` is async-signal-safe. A second signal exits at once.
            unsafe { libc::_exit(128 + signal) }
        }
    }

    pub fn install() {
        // SAFETY: installing a signal disposition with a handler that only touches an atomic
        // and, on a repeat, calls `_exit`.
        unsafe {
            libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
            libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
        }
    }

    pub fn requested() -> bool {
        RECEIVED.load(Ordering::SeqCst) > 0
    }
}

#[cfg(not(unix))]
mod signals {
    pub fn install() {}
    pub fn requested() -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// P12-N3: a refusal with a message is not a crash. Two of them used to start the next good
    /// run in safe mode.
    #[test]
    fn refused_starts_do_not_count_as_crashes() {
        let _g = crate::device::GlobalsGuard::new();
        let root = tempfile::tempdir().unwrap();
        let vault = root.path().join("vault");
        let data = root.path().join("data");
        std::fs::create_dir_all(&vault).unwrap();
        std::fs::create_dir_all(data.join("device-id")).unwrap(); // cannot be read as a file
        for _ in 0..2 {
            let _ = run_host(&ServeOptions {
                vault: vault.canonicalize().unwrap(),
                data_dir: data.canonicalize().unwrap(),
                listen: "127.0.0.1:0".parse().unwrap(),
                git_key_fd: None,
            });
        }
        std::fs::remove_dir(data.join("device-id")).unwrap();
        let mut settings = configure_host_identity(&data).unwrap();
        assert!(!crate::features::boot(&data, &mut settings).safe_mode);
    }

    #[test]
    fn a_mounted_key_comes_on_a_descriptor_of_its_own() {
        let options = |fd: &str| {
            let args = ["--vault", "/v", "--data-dir", "/d", "--git-key-fd", fd];
            let args: Vec<OsString> = args.iter().map(OsString::from).collect();
            parse(&args, Path::new("/"))
        };
        let Ok(Mode::Serve(o)) = options("3") else {
            panic!("not read");
        };
        assert_eq!(o.git_key_fd, Some(3));
        for bad in ["0", "2", "-1", "/run/key", "3x"] {
            let e = options(bad).unwrap_err();
            assert_eq!(e, "--git-key-fd needs a descriptor of 3 or more", "{bad}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_mounted_key_is_read_once_and_its_descriptor_closed() {
        use crate::git::ssh::Mounted;
        use std::os::fd::IntoRawFd;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("key");
        std::fs::write(&file, "a key\n").unwrap();
        // high enough that no other test's file takes the number after it
        let low = std::fs::File::open(&file).unwrap().into_raw_fd();
        // SAFETY: duplicates a descriptor this test owns to a free number, then closes the first.
        let fd = unsafe { libc::fcntl(low, libc::F_DUPFD_CLOEXEC, 200) };
        // SAFETY: as above, `low` is this test's own.
        unsafe { libc::close(low) };
        assert!(fd >= 200);
        assert!(matches!(take_git_key(fd), Mounted::Key(k) if k == "a key\n"));
        assert!(matches!(take_git_key(fd), Mounted::Unreadable));
    }

    /// The image's start script leaves the descriptor open for every child.
    #[cfg(unix)]
    #[test]
    fn no_child_gets_the_descriptor_of_a_mounted_key() {
        use std::os::fd::AsRawFd;
        let file = tempfile::tempfile().unwrap();
        // SAFETY: duplicates a descriptor this test owns to a free high number, open for children.
        let fd = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_DUPFD, 300) };
        assert!(fd >= 300);
        let child_has_it = || {
            let path = format!("/dev/fd/{fd}");
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", "[ -e \"$1\" ]", "sh", &path]);
            cmd.status().unwrap().success()
        };
        assert!(child_has_it(), "as it is handed over");
        let taken = own_descriptor(fd).unwrap();
        assert!(!child_has_it(), "while the key is read");
        drop(taken);
        // SAFETY: only asks whether the number is an open descriptor.
        assert!(unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0, "and after");
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_that_nobody_closes_does_not_hold_the_start_up() {
        use crate::git::ssh::Mounted;
        use std::io::Write;
        use std::os::fd::IntoRawFd;
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"half a key").unwrap();
        let began = std::time::Instant::now();
        assert!(matches!(
            take_git_key(reader.into_raw_fd()),
            Mounted::Unreadable
        ));
        assert!(began.elapsed() < crate::test_script::PATIENCE);
        // one that is closed is read whole
        let (reader, mut writer) = std::io::pipe().unwrap();
        writer.write_all(b"a key\n").unwrap();
        drop(writer);
        let key = take_git_key(reader.into_raw_fd());
        assert!(matches!(key, Mounted::Key(k) if k == "a key\n"));
    }

    #[test]
    fn the_start_line_names_the_address_and_the_next_step() {
        let line = listening_line("0.0.0.0:8443".parse().unwrap());
        assert!(line.contains("listening on 0.0.0.0:8443"), "{line}");
        assert!(
            line.contains("writer serve pair --data-dir <dir>"),
            "{line}"
        );
        assert!(line.contains(crate::version::build_version()), "{line}");
    }

    /// P12-N7: a failed open keeps its reason in the record, and a vault whose folder went away is
    /// opened again (not only called open again) once the folder is back.
    #[test]
    fn a_failed_open_says_why_and_a_vault_that_comes_back_is_opened_again() {
        use std::sync::atomic::AtomicUsize;
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let tick = Duration::from_millis(30);
        let record = |field: &str| -> serde_json::Value {
            let raw = std::fs::read(health::health_path(dir.path())).unwrap();
            serde_json::from_slice::<serde_json::Value>(&raw).unwrap()[field].clone()
        };
        let wait = |what: &str, cond: &dyn Fn() -> bool| {
            let end = Instant::now() + Duration::from_secs(10);
            while !cond() {
                assert!(Instant::now() < end, "timed out: {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        for (first, reopened) in [
            (Err("the vault index scan failed".to_string()), 0),
            (Ok(()), 1),
        ] {
            let mut reporter = HealthReporter::with_tick(
                dir.path().to_path_buf(),
                vault.to_string_lossy().into_owned(),
                "127.0.0.1:8443".into(),
                tick,
            );
            reporter.start();
            let (tx, rx) = std::sync::mpsc::channel();
            tx.send(first.clone()).unwrap();
            let stop = AtomicBool::new(false);
            let opens = AtomicUsize::new(0);
            let health = reporter.handle();
            std::thread::scope(|s| {
                s.spawn(|| {
                    let reopen = || {
                        opens.fetch_add(1, Ordering::SeqCst);
                        let (tx, rx) = std::sync::mpsc::channel();
                        tx.send(Ok(())).unwrap();
                        Some(rx)
                    };
                    let stopped = || stop.load(Ordering::SeqCst);
                    keep_vault_open(rx, &vault, &health, tick, stopped, reopen);
                });
                if let Err(why) = &first {
                    wait("the reason", &|| record("vaultError") == why.as_str());
                    assert_eq!(record("vaultOpen"), false);
                } else {
                    wait("open", &|| record("vaultOpen") == true);
                    std::fs::remove_dir(&vault).unwrap();
                    wait("missing", &|| record("vaultError") == VAULT_MISSING);
                    std::fs::create_dir(&vault).unwrap();
                    wait("open again", &|| record("vaultOpen") == true);
                    assert_eq!(record("vaultError"), serde_json::Value::Null);
                }
                stop.store(true, Ordering::SeqCst);
            });
            assert_eq!(opens.load(Ordering::SeqCst), reopened);
            reporter.close();
        }
    }
    /// A watcher that could not start (e.g. the inotify watch limit) leaves the vault open: the
    /// bootstrap returns `Ok(())` and health reports `vaultOpen: true` without a `vaultError`.
    #[test]
    fn a_watcher_that_cannot_start_leaves_the_vault_open() {
        use crate::features::host::fake_host::TestHost;
        use crate::features::host::Host as _;
        use crate::features::runtime::{Boot, Features};
        use crate::features::HostKind;
        let dir = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).unwrap();
        let root = vault.canonicalize().unwrap();
        let features = Arc::new(Features::new(Boot::none(), Vec::new(), HostKind::Host));
        let host = TestHost::new(features).with_data_dir(data.path().to_path_buf());
        let state = host.ensure_workspace_state("serve").unwrap();
        let (epoch, cancel, old) = state.transition_to_workspace(root.clone());
        crate::workspace::drop_workspace_runtime_off_thread(old);
        let outcome = crate::workspace::bootstrap(&host, "serve", &root, epoch, cancel, || {
            Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch))
        });
        assert_eq!(outcome, Ok(()), "a watcher failure is not a failed vault");
        let tick = Duration::from_millis(30);
        let mut reporter = HealthReporter::with_tick(
            data.path().to_path_buf(),
            root.to_string_lossy().into_owned(),
            "127.0.0.1:8443".into(),
            tick,
        );
        reporter.start();
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(outcome).unwrap();
        let stop = AtomicBool::new(false);
        let health = reporter.handle();
        std::thread::scope(|s| {
            s.spawn(|| {
                keep_vault_open(
                    rx,
                    &root,
                    &health,
                    tick,
                    || stop.load(Ordering::SeqCst),
                    || None,
                )
            });
            let end = Instant::now() + Duration::from_secs(10);
            loop {
                let raw = std::fs::read(health::health_path(data.path())).unwrap();
                let record: serde_json::Value = serde_json::from_slice(&raw).unwrap();
                if record["vaultOpen"] == true {
                    assert!(record["vaultError"].is_null(), "{record}");
                    break;
                }
                assert!(
                    Instant::now() < end,
                    "timed out waiting for the vault to open"
                );
                std::thread::sleep(Duration::from_millis(10));
            }
            stop.store(true, Ordering::SeqCst);
        });
        reporter.close();
    }
}
