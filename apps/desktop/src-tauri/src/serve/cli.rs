//! `writer serve` CLI mode (SPECs/server-mode-spec.md 2.1): parsed before the key=value vault
//! commands and dispatched before `logging::init_cli()` (main.rs), so the host owns its log init
//! (`logging::init_host`) and nothing is created under `$HOME`. One vault per process; the
//! implicit session label is [`SERVE_LABEL`].

use crate::config::Settings;
use crate::control::commands::ControlHost;
use crate::control::identity as control_identity;
use crate::control::pairing as control_pairing;
use crate::control::server::{ControlServer, ServerLimits};
use crate::features::{Features, HostKind};
use crate::plugin_secrets::PluginSecrets;
use crate::serve::health::{self, HealthReporter};
use crate::serve::secrets::FileBackend;
use crate::serve::{ServeHost, SERVE_LABEL};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const EXIT_SUCCESS: u8 = 0;
const EXIT_FAIL: u8 = 1;
const EXIT_USAGE: u8 = 2;

/// The bare-machine default listener; the container entrypoint passes
/// `--listen 0.0.0.0:8443`.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8443";

pub const USAGE: &str = "\
Usage: writer serve --vault <path> --data-dir <dir> [--listen <addr:port>]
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
  -h, --help          Print this help and exit.
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServeOptions {
    pub vault: PathBuf,
    pub data_dir: PathBuf,
    pub listen: SocketAddr,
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
    for (flag, value) in parse_args(args)? {
        match flag.as_str() {
            "vault" => vault = Some(to_absolute(cwd, &value)),
            "data-dir" => data_dir = Some(to_absolute(cwd, &value)),
            "listen" => listen = Some(value),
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
    }))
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

/// The secret names (`features.<id>.<key>`) declared by the built-in features that are live on
/// this host (`SPECs/server-mode-spec.md` §4.3): the allowlist of the control `secrets.*`
/// commands. Delegates to the one manifest walk in `features::secrets`.
pub(crate) fn declared_host_secrets(host: &dyn crate::features::host::Host) -> Vec<String> {
    crate::features::secrets::declared_host_keys(host)
}

/// `writer serve pair --data-dir <dir>`: ensure the data dir, load or generate the host's control
/// identity (idempotent, so `pair` before the first `serve` prints the fingerprint that `serve`
/// will then load), issue a one-time pairing code and return the single stdout line
/// `<hostId> <fingerprint> <XXXXXXXX-XXXXXXXX>`. Nothing is logged and nothing is printed by the
/// caller unless this returns `Ok`.
pub(crate) fn pair_line(data_dir: &Path) -> Result<String, String> {
    match std::fs::symlink_metadata(data_dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => return Err("the data directory is not a plain directory".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            std::fs::create_dir_all(data_dir)
                .map_err(|e| format!("the data directory could not be created ({})", e.kind()))?;
        }
        Err(e) => return Err(format!("the data directory is unreadable ({})", e.kind())),
    }
    let canonical = data_dir
        .canonicalize()
        .map_err(|e| format!("the data directory is unreadable ({})", e.kind()))?;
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

/// Create the host's data dir and confine it against the vault (both paths canonical): neither
/// may contain the other and the path may not pass through the vault, so a synced symlink in
/// the vault cannot redirect the host's private state (SPECs/server-mode-spec.md 2.1). Returns
/// the canonical data dir so every later join uses the resolved path.
pub(crate) fn prepare_data_dir(vault: &Path, data_dir: &Path) -> Result<PathBuf, String> {
    let (resolved, through_vault) = resolve_without_creating(data_dir, vault);
    if through_vault || resolved.starts_with(vault) || vault.starts_with(&resolved) {
        return Err("the data directory must be outside the vault".into());
    }
    std::fs::create_dir_all(&resolved)
        .map_err(|e| format!("cannot create the data directory ({})", e.kind()))?;
    let canonical = resolved
        .canonicalize()
        .map_err(|e| format!("the data directory could not be resolved ({})", e.kind()))?;
    if !canonical.is_dir() {
        return Err("the data directory must be a directory".into());
    }
    if canonical.starts_with(vault) || vault.starts_with(&canonical) {
        return Err("the data directory must be outside the vault".into());
    }
    // The host's private child folders must be plain directories when a prepared data dir
    // already carries them: never followed through a symlink or chmodded/written outside it.
    for child in ["control", "logs"] {
        crate::plugins::require_plain_dir(&canonical.join(child))
            .map_err(|e| format!("the data directory's {child}: {e}"))?;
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
        env!("CARGO_PKG_VERSION"),
        options.listen
    );
    let code = run_host(&options);
    log::info!(target: "serve", "writer serve exited");
    crate::logging::shutdown();
    code
}

/// Tear down a host whose start failed after the vault opened: close it within the shared close
/// budget and exit 1 (the one failure path for bind, runtime and thread start failures).
fn fail_started_host(host: &crate::serve::ServeHost, vault: &Path) -> ExitCode {
    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    crate::workspace::close_host(host, SERVE_LABEL, vault, crate::close::Limit::until(until));
    crate::features::lifecycle::exit_until(host, until);
    ExitCode::from(EXIT_FAIL)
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
    crate::features::apply_settings_host(&settings);
    let boot = crate::features::boot(&options.data_dir, &mut settings);
    // The host has no OS keychain: one file-backed store under the private data dir backs
    // `PluginSecrets` for the agent ports and the control `secrets.*`/`credentials.*` commands.
    let secrets = PluginSecrets::new(Box::new(FileBackend::new(
        options.data_dir.join(crate::serve::secrets::SECRETS_FILE),
    )));
    let host =
        match ServeHost::with_secrets(options.data_dir.clone(), vault.clone(), settings, secrets) {
            Ok(host) => host,
            Err(e) => {
                log::error!(target: "serve", "the host could not be started: {e}");
                eprintln!("writer serve: {e}");
                return ExitCode::from(EXIT_FAIL);
            }
        };
    let features = Arc::new(Features::new(
        boot,
        crate::features::registry().to_vec(),
        HostKind::Host,
    ));
    host.set_features(Arc::clone(&features));
    host.with_settings(|settings| crate::features::install_roots(&host, &features, settings));

    // The control identity (self-signed TLS pair + hostId) exists from first start; a partial or
    // corrupt pair is an error, never a silent rotation.
    let control_identity = match control_identity::load_or_create(&options.data_dir) {
        Ok(identity) => identity,
        Err(why) => {
            log::error!(target: "serve", "the control identity could not be prepared: {why}");
            eprintln!("writer serve: the control identity could not be prepared: {why}");
            let until = Instant::now() + crate::close::CLOSE_TOTAL;
            crate::features::lifecycle::exit_until(&host, until);
            return ExitCode::from(EXIT_FAIL);
        }
    };

    let bootstrap_result = match crate::workspace::open_host_tracked(&host, SERVE_LABEL, vault) {
        Ok((_, rx)) => rx,
        Err(_) => {
            log::error!(target: "serve", "the vault could not be opened");
            eprintln!("writer serve: the vault could not be opened");
            let until = Instant::now() + crate::close::CLOSE_TOTAL;
            crate::features::lifecycle::exit_until(&host, until);
            return ExitCode::from(EXIT_FAIL);
        }
    };
    // The host got far enough: reset the startup counter (`features::recovery`), as the
    // desktop's first finished page load does.
    crate::features::mark_ready_host(&host);

    // The control listener starts after the features and the workspace, before health reports it.
    let declared_secrets = declared_host_secrets(&host);
    let control_host = Arc::new(ControlHost::new(
        Arc::new(host.clone()),
        options.data_dir.clone(),
        vault.clone(),
        declared_secrets,
    ));
    control_host.set_ask_hub(host.ask_hub());
    let server = match ControlServer::bind(
        options.listen,
        control_host,
        ServerLimits::default(),
        &control_identity,
    ) {
        Ok(server) => server,
        Err(why) => {
            log::error!(target: "serve", "{why}");
            eprintln!("writer serve: {why}");
            return fail_started_host(&host, vault);
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            log::error!(
                target: "control",
                "the control runtime did not start ({})",
                e.kind()
            );
            eprintln!("writer serve: the control listener could not start");
            return fail_started_host(&host, vault);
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
            log::error!(target: "serve", "the control thread did not start ({})", e.kind());
            eprintln!("writer serve: the control listener could not start");
            return fail_started_host(&host, vault);
        }
    };
    let mut control_thread = Some(control_thread);

    let mut reporter = HealthReporter::new(
        options.data_dir.clone(),
        vault.to_string_lossy().into_owned(),
        listen_addr.to_string(),
    );
    // vaultOpen means the workspace bootstrap succeeded (watcher, index open/scan and the name
    // mirror), never merely "the open was started" (B14); a slow first scan keeps it false
    // until the result arrives. Start the ticker closed now.
    reporter.start();
    {
        let health = reporter.handle();
        let _ = std::thread::Builder::new()
            .name("serve-health-open".into())
            .spawn(move || {
                if let Ok(Ok(())) = bootstrap_result.recv() {
                    health.set_vault_open(true);
                }
            });
    }
    while !signals::requested() {
        std::thread::sleep(Duration::from_millis(50));
    }

    let until = Instant::now() + crate::close::CLOSE_TOTAL;
    log::info!(target: "serve", "shutdown requested");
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
