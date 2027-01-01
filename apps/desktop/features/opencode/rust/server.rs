//! [`OpencodeServer`]: one `opencode serve` per window and vault, shared by every OpenCode chat of
//! it (spec `SPECs/opencode-backend-spec.md` section 5). It owns the process (spawned through the
//! scope's `Spawner`, alone in its process group), its one-time password and port, the ready
//! check, the version check, the one `GET /api/event` subscription and the fan-out of its events
//! to the chat that owns each session. It never knows what an event means: the mapper does.
//!
//! Flows:
//!
//! - **Start** ([`OpencodeServer::ensure_started`], blocking, once at a time), fail closed: the
//!   config file with the deny-all MCP policies is on disk first, then launch with the isolated
//!   environment ([`isolated_env`]), `GET /api/info` and refuse a version older than
//!   [`MIN_VERSION`], the names step (`GET /api/config`, the keys of the user's MCP servers; a
//!   changed document is written and read again), then open the stream and wait for
//!   `server.connected`. Nothing of the user's config starts before the first location-scoped
//!   call, so the lever is in force before any server can (captures C1, C2).
//! - **Fallback**: a user config that sets an `mcp.use` policy is applied after Writer's and can
//!   start a server once before Writer can stop it, so that start is stopped and the server
//!   runs on Writer's configuration alone ([`GlobalConfig::SkippedMcpPolicy`]).
//! - **Fan-out**: a chat [`register`](OpencodeServer::register)s one sink and
//!   [`own`](OpencodeServer::own)s its session ids; a `session.created` whose parent is owned
//!   makes the new session owned by the same chat (transitively, a grandchild too). An event of a
//!   session nobody owns is dropped and counted ([`OpencodeServer::dropped`]).
//! - **Stream drop** with the process alive: reconnect with a pause, then tell every chat to
//!   resync ([`ChatInput::Resync`]); there is no replay.
//! - **Crash**: the process is gone: every chat is told ([`ChatInput::Down`]) once, and the next
//!   [`ensure_started`](OpencodeServer::ensure_started) starts a new one (new port, new password).
//! - **Stop**: SIGTERM to the group, SIGKILL after 15 s; never by pattern.
//!
//! Logged (target `opencode`, redacted): each step of a start with its elapsed time, the program
//! name and the fixed arguments, the loopback port, an early exit with its code and the tail of what
//! the process printed. Never logged: the password, the environment, paths, any event content.

use super::client::{Client, Endpoint, Io, LONG, SHORT};
use super::config::{self, Overrides};
use super::in_force::Expectation;
use super::opencode_api::{self as api, Info, SseParser, WireEvent, MIN_VERSION};
use super::plugin_tools;
use crate::agent::mcp_menu::Switches;
use crate::agent::mcp_servers::{ReadServer, VAR_PREFIX};
use crate::features::scope::Spawner;
use crate::features::HostKind;
use crate::spawn_identity::ChildFiles;
use crate::version::parse as parse_version;
use parking_lot::Mutex;
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Whether the user's own OpenCode config (its MCP servers, agents, providers) is loaded in a
/// server. One neutral line for the UI, never the config.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum GlobalConfig {
    /// Loaded, with its MCP servers held off unless switched on.
    Loaded,
    /// Not loaded: the user's config sets an `mcp.use` policy, which Writer cannot hold off before
    /// a server may start once, so this server runs on Writer's configuration alone.
    SkippedMcpPolicy,
    /// Not loaded: reading it took longer than [`CONFIG_READ_WAIT`] (a server of the user's that
    /// does not start), so this server runs on Writer's configuration alone.
    SkippedSlow,
    /// Not loaded: on a Writer server the agent writes in its own config folder, and what it puts
    /// there (a plugin, a permission) would count over Writer's rules at the next start.
    SkippedOnServer,
}

impl GlobalConfig {
    /// The user's config is not the server's own (Writer's empty config home stands in).
    pub fn is_skipped(self) -> bool {
        self != GlobalConfig::Loaded
    }
}

/// What a chat is told.
#[derive(Debug, Clone)]
pub enum ChatInput {
    Event(WireEvent),
    /// The server read its config again: whatever it keeps per session may need to be put back.
    Reloaded,
    /// The stream dropped and is back: reconcile from the message list.
    Resync,
    /// The server process is gone (a crash, or it was stopped).
    Down(ExitInfo),
    /// Where a start that is running has got to, for the chats that wait on it.
    Start(StartStatus),
}

/// What a start tells the chats waiting on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartStatus {
    /// The first location call is loading the user's global config (it can take a while).
    LoadingConfig,
    /// That took longer than [`CONFIG_READ_WAIT`]: the server starts without it.
    ConfigSkipped,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<String>,
}

/// Where a chat's events are delivered. Called from the stream task: it must not block.
pub type Sink = Arc<dyn Fn(ChatInput) + Send + Sync>;

/// What the user's switches are, read when the config is rendered: the stored MCP list (the
/// servers switched on) and the providers switched off. Names only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stored {
    pub mcp_on: Vec<String>,
    /// The servers a desktop gave this server that are on ([`Overrides::mcp_given`]).
    pub mcp_given: std::collections::BTreeMap<String, Value>,
    pub providers_off: Vec<String>,
}

/// Where the current switches come from (the settings, for the window of the server).
pub type SwitchSource = Arc<dyn Fn() -> Stored + Send + Sync>;

/// One running server process, as far as the owner needs it.
pub trait Process: Send + Sync {
    fn endpoint(&self) -> &Endpoint;
    /// `Some` once the process is gone.
    fn exited(&self) -> Option<ExitInfo>;
    /// The operating system's id of the process (the root of the tree its tool calls come from).
    fn pid(&self) -> Option<u32> {
        None
    }
    /// SIGTERM to its group, SIGKILL after 15 s. Blocks until it is gone.
    fn stop(&self);
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// The program does not exist.
    NotFound,
    Failed(String),
}

/// What to start: the program and its whole environment (nothing is inherited).
#[derive(Debug, Clone)]
pub struct LaunchSpec {
    pub program: PathBuf,
    pub root: PathBuf,
    pub env: Vec<(String, String)>,
    pub password: String,
}

/// Starts a server process and returns once it said `server listening`. The real one is
/// [`ProcessLauncher`]; tests bring a fake OpenCode server.
pub trait Launcher: Send + Sync {
    fn launch(&self, spec: &LaunchSpec) -> Result<Arc<dyn Process>, LaunchError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerError {
    NotFound,
    /// A version Writer does not support: older than [`MIN_VERSION`] (or not a version), or of a
    /// newer major than the contract.
    Unsupported {
        found: String,
        issue: VersionIssue,
    },
    Failed(String),
    /// The server was stopped (its window closed, the feature went off): it never starts again.
    Closed,
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ServerError::NotFound => write!(f, "The opencode program was not found"),
            ServerError::Unsupported { found, issue } => match issue {
                VersionIssue::TooOld => write!(
                    f,
                    "OpenCode {found} is not supported; update OpenCode to {MIN_VERSION} or newer"
                ),
                VersionIssue::NewerMajor => write!(
                    f,
                    "OpenCode {found} is not supported yet; Writer supports OpenCode {}.x from {MIN_VERSION}",
                    min_major()
                ),
            },
            ServerError::Failed(m) => write!(f, "{m}"),
            ServerError::Closed => write!(f, "OpenCode is stopped"),
        }
    }
}

/// The folder of Writer's OpenCode files, below [`ServerSettings::files`].
pub const FOLDER: &str = "opencode";
/// The folder OpenCode keeps in its config home (its own name for it, not Writer's).
const OPENCODE_CONFIG_FOLDER: &str = "opencode";

/// What a server is started with. The config file is written by [`OpencodeServer::apply_config`]
/// (the policy builds its text); the config home and the shell wrapper are recreated on every
/// start.
#[derive(Debug, Clone)]
pub struct ServerSettings {
    pub program: PathBuf,
    /// The vault root: the server's working directory.
    pub root: PathBuf,
    pub config_file: PathBuf,
    /// Writer's own empty `XDG_CONFIG_HOME`: `<files>/opencode/xdg-config`. Only a start without the
    /// user's config ([`GlobalConfig::is_skipped`]) runs on it (recreated empty for that start); any other
    /// start removes it, which also clears the one the first version kept
    /// (see [`ServerSettings::config_home_is_ours`]).
    pub config_home: PathBuf,
    /// The `SHELL` of the server, so the commands the agent runs do not see the server's own
    /// settings (see [`shell_wrapper`]): `<files>/opencode/writer-shell`.
    pub shell_wrapper: PathBuf,
    /// Where the config, the config home, the wrapper and the plugin must live, and the modes that
    /// let the server read them: the app data directory, or on a Writer server, whose agents
    /// are kept from that one, the folder they only read.
    pub files: ChildFiles,
    /// The app data directory: the switches that say which tools are in force.
    pub app_data: PathBuf,
    /// Whose server this is: the tools of its plugin are the ones that host serves, whichever thread
    /// writes the config.
    pub host: HostKind,
    pub waits: ServerWaits,
}

impl ServerSettings {
    /// The folder about to be deleted is Writer's own and nothing else.
    pub fn config_home_is_ours(&self) -> bool {
        self.is_ours(&self.config_home, CONFIG_HOME_NAME)
    }

    /// The file about to be written is Writer's own wrapper and nothing else.
    pub fn shell_wrapper_is_ours(&self) -> bool {
        self.is_ours(&self.shell_wrapper, SHELL_WRAPPER_NAME)
    }

    /// The file about to be written is Writer's own config: `<files>/opencode/<name>.json`.
    pub fn config_file_is_ours(&self) -> bool {
        self.config_file.extension().is_some_and(|e| e == "json")
            && self.config_file.parent() == Some(&self.folder())
    }

    fn folder(&self) -> PathBuf {
        self.files.dir().join(FOLDER)
    }

    fn is_ours(&self, path: &Path, name: &str) -> bool {
        path == self.folder().join(name)
    }
}

pub const CONFIG_HOME_NAME: &str = "xdg-config";
pub const SHELL_WRAPPER_NAME: &str = "writer-shell";

/// What Writer sets for the server and no command the agent runs has any business seeing: the
/// password, Writer's config, the switches and the config home. [`isolated_env`] sets exactly
/// these (a test says so) and [`shell_wrapper`] unsets exactly these; an MCP server a desktop gave this
/// server gets them empty.
pub(super) const SERVER_VARS: [&str; 5] = [
    "OPENCODE_SERVER_PASSWORD",
    "OPENCODE_CONFIG",
    "OPENCODE_DISABLE_PROJECT_CONFIG",
    "OPENCODE_DISABLE_CLAUDE_CODE",
    "OPENCODE_DISABLE_AUTOUPDATE",
];
/// Also unset by the wrapper: the name OpenCode reads before `OPENCODE_SERVER_PASSWORD`, which
/// Writer never sets.
const EXTRA_PASSWORD_VAR: &str = "OPENCODE_PASSWORD";
/// The key of the plugin's route (ADR 2026-12-02, D1 and D4) is NOT in the server's environment: it
/// is handed to the plugin alone, through a file in the plugin's folder (`plugin_tools::write_key`)
/// the plugin reads when it loads, so neither the server's process nor any command it runs holds it.
/// A key the app inherited is dropped from what the server inherits.
const INHERITED_KEY_VAR: &str = crate::cli::CHAT_KEY_ENV;
/// Where [`isolated_env`] keeps what the wrapper gives back to the shell.
const USER_SHELL_VAR: &str = "WRITER_USER_SHELL";
const USER_XDG_VAR: &str = "WRITER_USER_XDG_CONFIG_HOME";

/// The environment of the server (spec section 8, "Isolation"): the inherited one with every
/// `OPENCODE_*` variable removed first (a stray `OPENCODE_CONFIG_CONTENT` would bring the user's
/// own setup back), then Writer's: the password, Writer's config file, the vault's own
/// `opencode.json` and `.opencode/` switched off, no Claude Code compatibility and no self-update.
/// The real `HOME` and `XDG_CONFIG_HOME` stay: the user's own OpenCode config loads, held off by
/// Writer's file (`config::overrides`), and their logins live in OpenCode's data directory.
/// Where that config is not loaded ([`GlobalConfig::is_skipped`]) the config home is Writer's empty
/// one.
///
/// `SHELL` is Writer's wrapper ([`shell_wrapper`]); the shell the user had goes to the wrapper
/// under `WRITER_USER_SHELL`, which gives it back (and the user's `XDG_CONFIG_HOME` under
/// `WRITER_USER_XDG_CONFIG_HOME` in the fallback, where the server's own is replaced).
pub fn isolated_env(
    inherited: impl IntoIterator<Item = (String, String)>,
    password: &str,
    settings: &ServerSettings,
    global: GlobalConfig,
) -> Vec<(String, String)> {
    let skipped = global.is_skipped();
    let mut user_shell = None;
    let mut user_xdg = None;
    let mut env: Vec<(String, String)> = inherited
        .into_iter()
        .filter(|(k, v)| match k.as_str() {
            // never the wrapper itself (a server started from a shell that is one): it would
            // run itself for ever, so the wrapper falls back to `sh`
            "SHELL" => {
                user_shell = (Path::new(v) != settings.shell_wrapper).then(|| v.clone());
                false
            }
            "XDG_CONFIG_HOME" if skipped => {
                user_xdg = Some(v.clone());
                false
            }
            // one start's key is set by `start_in`; never one the app inherited
            INHERITED_KEY_VAR => false,
            k => !k.starts_with("OPENCODE_") && !k.starts_with("WRITER_USER_"),
        })
        .collect();
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let ours: [(&str, String); SERVER_VARS.len()] = [
        (SERVER_VARS[0], password.to_string()),
        (SERVER_VARS[1], path(&settings.config_file)),
        (SERVER_VARS[2], "1".to_string()),
        (SERVER_VARS[3], "1".to_string()),
        (SERVER_VARS[4], "1".to_string()),
    ];
    env.extend(ours.map(|(k, v)| (k.to_string(), v)));
    env.push(("SHELL".into(), path(&settings.shell_wrapper)));
    env.extend(user_shell.map(|v| (USER_SHELL_VAR.to_string(), v)));
    if skipped {
        env.push(("XDG_CONFIG_HOME".into(), path(&settings.config_home)));
        // set (empty when the user has none) so the wrapper knows to give theirs back or unset it
        env.push((USER_XDG_VAR.to_string(), user_xdg.unwrap_or_default()));
    }
    env
}

/// The script that is the server's `SHELL` (spec 10.9, 12b): OpenCode runs the agent's shell
/// commands with `$SHELL`, so a command would see the password and Writer's settings in its
/// environment. The wrapper unsets them, gives the shell and the `XDG_CONFIG_HOME` the user had
/// back and runs that shell with the arguments it was given. Plain `sh`: it works whatever the
/// user's shell is. Only a shell the gate's scanner reads like the shell does
/// (`bash_rules::posix_shells`) is given back: fish and the others quote differently, so their
/// users' agent commands run in `/bin/sh`, with the environment the server has (the login `PATH`
/// Writer resolved), without their shell's own configuration.
///
/// It does not hide anything from the process table: `ps -E` of the server's pid, by the same user,
/// still shows its environment (12c). The password stays mandatory; there is no socket or file
/// option in 2.4.0 (spec 10.9).
///
/// `also` are more names to unset: the variables of the MCP servers' values, which are for those
/// servers.
pub fn shell_wrapper(also: &[String]) -> String {
    let unset = SERVER_VARS
        .iter()
        .chain([&EXTRA_PASSWORD_VAR])
        .copied()
        .chain(also.iter().map(String::as_str))
        .collect::<Vec<_>>()
        .join(" ");
    let posix = crate::agent::bash_rules::posix_shells().join("|");
    format!(
        "#!/bin/sh\n\
         # Writer: the settings the OpenCode server was started with are not for the commands it runs.\n\
         unset {unset}\n\
         if [ \"${{{USER_XDG_VAR}+x}}\" = x ]; then\n\
         \x20 if [ -n \"${USER_XDG_VAR}\" ]; then XDG_CONFIG_HOME=${USER_XDG_VAR}; export XDG_CONFIG_HOME; else unset XDG_CONFIG_HOME; fi\n\
         fi\n\
         SHELL=${{{USER_SHELL_VAR}-}}\n\
         case \"${{SHELL##*/}}\" in {posix}) ;; *) SHELL=/bin/sh ;; esac\n\
         [ -x \"$SHELL\" ] || SHELL=/bin/sh\n\
         export SHELL\n\
         unset {USER_SHELL_VAR} {USER_XDG_VAR}\n\
         exec \"$SHELL\" \"$@\"\n"
    )
}

/// The wrapper, written fresh at every start (a changed script is never left behind) and made
/// executable.
fn write_shell_wrapper(settings: &ServerSettings, also: &[String]) -> Result<(), ServerError> {
    let failed = || ServerError::Failed("OpenCode's shell wrapper could not be written".into());
    if !settings.shell_wrapper_is_ours() {
        return Err(failed());
    }
    let (Some(dir), Some(name)) = (
        settings.shell_wrapper.parent(),
        settings.shell_wrapper.file_name().and_then(|n| n.to_str()),
    ) else {
        return Err(failed());
    };
    let text = shell_wrapper(also);
    let wrapper_mode = 0o700;
    // already there, the same and executable: nothing to write
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let same = std::fs::read_to_string(&settings.shell_wrapper).is_ok_and(|t| t == text)
            && std::fs::metadata(&settings.shell_wrapper)
                .is_ok_and(|m| m.permissions().mode() & 0o777 == wrapper_mode);
        if same {
            return Ok(());
        }
    }
    settings.files.make_folder(dir).map_err(|_| failed())?;
    // executable from creation, before the rename that puts it in place
    crate::plugins::write_atomic_mode(dir, name, text.as_bytes(), wrapper_mode)
        .map_err(|_| failed())
}

/// What the ready line of `opencode serve` says: `server listening on http://127.0.0.1:<port>`.
#[derive(Debug, PartialEq, Eq)]
pub enum Listening {
    /// Exactly `http://127.0.0.1:<port>`: the only place Writer ever talks to.
    Loopback(String),
    /// A ready line that names anything else (another host, userinfo, a path): refused before a
    /// request carries the password.
    Elsewhere,
}

/// `None` when the line is not a ready line.
pub fn listening_url(line: &str) -> Option<Listening> {
    let rest = line.split("server listening on").nth(1)?.trim();
    let url = rest.split_whitespace().next().unwrap_or("");
    let url = url.strip_suffix('/').unwrap_or(url);
    let port = url.strip_prefix("http://127.0.0.1:");
    Some(match port {
        Some(p)
            if !p.is_empty()
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u16>().is_ok_and(|n| n != 0) =>
        {
            Listening::Loopback(url.to_string())
        }
        _ => Listening::Elsewhere,
    })
}

/// Why a version is refused. The reason is Rust's: the web shows it and compares nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum VersionIssue {
    /// Older than `MIN_VERSION` (a pre-release of exactly the minimum is older), or not a version.
    TooOld,
    /// Of a newer major than the contract: it may have changed it, so it waits for a refresh.
    NewerMajor,
}

impl VersionIssue {
    /// The refusal wording carried by the backend's `VersionPolicy` (one source for the desktop
    /// status and the host's `host.info` rows).
    pub fn wording(self) -> String {
        match self {
            VersionIssue::TooOld => format!("Not supported: update to {MIN_VERSION} or newer"),
            VersionIssue::NewerMajor => "Not supported yet".to_string(),
        }
    }

    /// Classify a `VersionPolicy` refusal wording back to the enum the web renders.
    pub fn from_wording(wording: &str) -> Option<Self> {
        [VersionIssue::TooOld, VersionIssue::NewerMajor]
            .into_iter()
            .find(|issue| issue.wording() == wording)
    }
}

/// The major of the minimum: the line of releases the contract was fetched from (`2` for `2.x`).
pub fn min_major() -> u64 {
    parse_version(MIN_VERSION).map_or(0, |(v, _)| v[0])
}

/// What is wrong with `found` against `MIN_VERSION`, or `None` when it is supported. A pre-release
/// of the minimum itself is older than it; a pre-release of a later version is fine.
pub fn version_issue(found: &str) -> Option<VersionIssue> {
    let (Some((have, _)), Some((min, _))) = (parse_version(found), parse_version(MIN_VERSION))
    else {
        return Some(VersionIssue::TooOld);
    };
    match have[0].cmp(&min[0]) {
        std::cmp::Ordering::Less => Some(VersionIssue::TooOld),
        std::cmp::Ordering::Greater => Some(VersionIssue::NewerMajor),
        std::cmp::Ordering::Equal => {
            match crate::version::compare_without_build(found, MIN_VERSION) {
                Some(std::cmp::Ordering::Less) => Some(VersionIssue::TooOld),
                _ => None,
            }
        }
    }
}

pub fn version_ok(found: &str) -> bool {
    version_issue(found).is_none()
}

// ---------------------------------------------------------------------------------------------

struct Live {
    epoch: u64,
    process: Arc<dyn Process>,
    client: Client,
    info: Info,
}

/// A server that is up: what a transport talks through.
#[derive(Clone)]
pub struct Connection {
    pub client: Client,
    pub epoch: u64,
    pub version: String,
}

#[derive(Default)]
struct Routes {
    next: u64,
    sinks: HashMap<u64, Sink>,
    /// Session id -> the sink that owns it.
    owner: HashMap<String, u64>,
}

struct Inner {
    io: Arc<Io>,
    launcher: Arc<dyn Launcher>,
    settings: ServerSettings,
    /// The environment the server inherits (the login-shell PATH, no secrets).
    inherited: Box<dyn Fn() -> Vec<(String, String)> + Send + Sync>,
    start_lock: Mutex<()>,
    live: Mutex<Option<Live>>,
    /// The key the plugin's tool calls carry (this start's, in memory only): what the socket
    /// compares a chat-bound call of a session of this server against.
    tool_key: Mutex<Option<String>>,
    /// The plugin tool calls the event stream showed running (ADR D6): what a plugin call of a
    /// session is served against, once.
    plugin_calls: super::plugin_calls::PluginCalls,
    routes: Mutex<Routes>,
    epoch: AtomicU64,
    dropped: AtomicU64,
    /// The epoch the dropped events were last logged for (once per server start).
    dropped_logged: AtomicU64,
    starts: AtomicU64,
    closed: AtomicBool,
    /// The text of the config file as last written and (for a live server) loaded.
    written: Mutex<Option<String>>,
    /// The plugin the last config write decided (Writer's chat-bound tools, `plugin_tools`); `None`
    /// while the config has no Writer MCP server to pair it with. What the check right before a
    /// start puts back.
    plugin: Mutex<Option<Plugin>>,
    /// The document the callers built (the config of the adapter and the vault): the overrides
    /// go on top of it at every write, so a switch can be put in force without rebuilding it.
    base: Mutex<Option<Value>>,
    /// The switches, read at every write.
    switches: Mutex<Option<SwitchSource>>,
    /// The skills each live chat was started with, by the chat's key: the config's `skills` paths
    /// are the union of them (one server is shared by the chats of a window), so a chat of
    /// another project never replaces the project skills of the first.
    chat_skills: Mutex<std::collections::BTreeMap<u64, ChatSkills>>,
    /// What the server found of the user's config: server names and the agents that must go.
    learned: Mutex<Learned>,
    /// The text of the config file the process was launched with, then read again at: what it
    /// runs. A switch written between the launch and the end of the start is read again.
    loaded: Mutex<Option<String>>,
    /// What the file written says must hold (the gate checks it).
    expect: Mutex<Expectation>,
    /// A user config with an `mcp.use` policy was found: every start from now runs on Writer's
    /// configuration alone.
    /// Why the user's config is skipped for this server's starts (`None`: it is loaded).
    skip_global: Mutex<Option<GlobalConfig>>,
    /// How the server that is up was started.
    global: Mutex<Option<GlobalConfig>>,
    /// The sessions that are executing a turn, and a reload that waits for the last of them.
    gate: Mutex<Gate>,
    reload_deadline_ms: AtomicU64,
    /// The epoch of the server start whose configuration was found in force (0: none).
    in_force: AtomicU64,
    /// Sessions of Writer's own helper calls (a title): not a chat's turn, so they are not
    /// counted by the gate that holds a reload or by what turning the feature off waits for.
    untracked: Mutex<std::collections::HashSet<String>>,
    /// Told each time a start of the server succeeded (what is owed to the server from before:
    /// the sessions of deleted chats).
    on_up: Mutex<Option<UpHook>>,
    /// Told when the server says its models changed (`model.updated`).
    on_models: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

#[derive(Clone)]
struct Plugin {
    /// The whole of its `server.js`.
    text: String,
    /// It declares tools, so it needs the key of their route.
    has_tools: bool,
}

/// What runs when a start succeeded, with the server's client.
pub type UpHook = Box<dyn Fn(&Client) + Send + Sync>;

#[derive(Default)]
struct Learned {
    mcp: std::collections::BTreeSet<String>,
    agents: std::collections::BTreeSet<String>,
}

#[derive(Default)]
struct Gate {
    running: std::collections::HashSet<String>,
    /// A reload waits for the last running turn; the token names the wait, for its deadline.
    reload_pending: Option<u64>,
    next_token: u64,
}

impl Gate {
    /// A waiting reload is due when nothing runs any more (and is then not waiting).
    fn take_due(&mut self) -> bool {
        let due = self.running.is_empty() && self.reload_pending.is_some();
        if due {
            self.reload_pending = None;
        }
        due
    }
}

/// How long a reload waits for running turns before it is made anyway: an end event that was
/// never seen must not hold the server's configuration for ever.
const RELOAD_DEADLINE: Duration = Duration::from_secs(600);

/// What a write of the config does about a server that is up.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Reload {
    /// Nothing: the caller does it (a start, the gate).
    None,
    /// The server reads the file when no session is executing a turn.
    WhenIdle,
}

/// The `skills` paths one chat was started with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChatSkills {
    /// Its user skills folder (the vault's, the global and its project's skills that are on).
    pub user: Vec<String>,
    /// Writer's bundle, kept last.
    pub bundle: Vec<String>,
}

pub struct OpencodeServer {
    inner: Arc<Inner>,
}

impl OpencodeServer {
    pub fn new(
        io: Arc<Io>,
        launcher: Arc<dyn Launcher>,
        settings: ServerSettings,
        inherited: Box<dyn Fn() -> Vec<(String, String)> + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Arc::new(Inner {
                io,
                launcher,
                settings,
                inherited,
                start_lock: Mutex::new(()),
                live: Mutex::new(None),
                tool_key: Mutex::new(None),
                plugin_calls: Default::default(),
                routes: Mutex::new(Routes::default()),
                epoch: AtomicU64::new(0),
                dropped: AtomicU64::new(0),
                dropped_logged: AtomicU64::new(0),
                starts: AtomicU64::new(0),
                closed: AtomicBool::new(false),
                written: Mutex::new(None),
                plugin: Mutex::new(None),
                base: Mutex::new(None),
                switches: Mutex::new(None),
                chat_skills: Mutex::new(Default::default()),
                learned: Mutex::new(Learned::default()),
                loaded: Mutex::new(None),
                expect: Mutex::new(Expectation::default()),
                skip_global: Mutex::new(None),
                global: Mutex::new(None),
                gate: Mutex::new(Gate::default()),
                reload_deadline_ms: AtomicU64::new(RELOAD_DEADLINE.as_millis() as u64),
                in_force: AtomicU64::new(0),
                untracked: Mutex::new(Default::default()),
                on_up: Mutex::new(None),
                on_models: Mutex::new(None),
            }),
        })
    }

    pub fn io(&self) -> &Arc<Io> {
        &self.inner.io
    }

    /// How many events were dropped because no chat owned their session.
    #[cfg(test)]
    pub fn dropped(&self) -> u64 {
        self.inner.dropped.load(Ordering::SeqCst)
    }

    /// How many times a server process was started (a restart counts).
    #[cfg(test)]
    pub fn starts(&self) -> u64 {
        self.inner.starts.load(Ordering::SeqCst)
    }

    /// The server as it is now, `None` when it is not up.
    pub fn connection(&self) -> Option<Connection> {
        let live = self.inner.live.lock();
        let l = live.as_ref()?;
        l.process.exited().is_none().then(|| Connection {
            client: l.client.clone(),
            epoch: l.epoch,
            version: l.info.version.clone(),
        })
    }

    /// Starts the server unless it is up. Blocks (it runs the process and waits for it); only one
    /// start runs at a time, a second caller gets the first one's server.
    pub fn ensure_started(&self) -> Result<Connection, ServerError> {
        let _one = match self.inner.start_lock.try_lock() {
            Some(one) => one,
            None => {
                log::info!(target: "opencode", "opencode: a start is already running, waiting for it");
                self.inner.start_lock.lock()
            }
        };
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(ServerError::Closed);
        }
        if let Some(c) = self.connection() {
            return Ok(c);
        }
        // a dead one is forgotten (its chats were told when it died)
        if let Some(old) = self.inner.live.lock().take() {
            log::info!(target: "opencode", "opencode: the earlier server process is gone, starting a new one");
            old.process.stop();
        }
        let began = Instant::now();
        log::info!(target: "opencode", "opencode: starting the server");
        let started = self.start();
        match &started {
            Ok(c) => log::info!(
                target: "opencode",
                "opencode: server up in {} ms (version {})",
                began.elapsed().as_millis(),
                c.version
            ),
            Err(e) => log::warn!(
                target: "opencode",
                "opencode: the server did not start after {} ms: {e}",
                began.elapsed().as_millis()
            ),
        }
        started
    }

    fn start(&self) -> Result<Connection, ServerError> {
        let own = match self.inner.settings.files.for_a_servers_agent() {
            true => GlobalConfig::SkippedOnServer,
            false => GlobalConfig::Loaded,
        };
        let mode = (*self.inner.skip_global.lock()).unwrap_or(own);
        self.start_in(mode)
    }

    /// One start, fail closed (see the module doc). `mode` says whether the user's config is the
    /// server's own or Writer's empty home stands in for it.
    fn start_in(&self, mode: GlobalConfig) -> Result<Connection, ServerError> {
        let inner = &self.inner;
        let password = crate::agent::tool_keys::random_key();
        // this start's key goes to the plugin alone, through the file plugin_put_right writes
        // whenever a plugin is declared: a start whose config names no plugin yet still has its
        // key ready for the write that declares one later. In no process's environment.
        *inner.tool_key.lock() = Some(crate::agent::tool_keys::random_key());
        // the config home is Writer's, empty, for a start without the user's config; any other start removes it
        // (the first version kept one for every start). Never a folder that is not Writer's own
        if !inner.settings.config_home_is_ours() {
            return Err(ServerError::Failed(
                "OpenCode's config folder is not Writer's".into(),
            ));
        }
        let _ = std::fs::remove_dir_all(&inner.settings.config_home);
        if mode.is_skipped() {
            let files = &inner.settings.files;
            let home = &inner.settings.config_home;
            files
                .make_folder(&inner.settings.folder())
                .and_then(|()| files.make_folder(home))
                // OpenCode makes its folder in its config home; a server's agent may not write there,
                // and finds it made
                .and_then(|()| match files.for_a_servers_agent() {
                    true => files.make_folder(&home.join(OPENCODE_CONFIG_FOLDER)),
                    false => Ok(()),
                })
                .map_err(|_| {
                    ServerError::Failed("OpenCode's config folder could not be made".into())
                })?;
        }
        let inherited = (inner.inherited)();
        let of_mcp = inherited
            .iter()
            .filter(|(k, _)| k.starts_with(VAR_PREFIX))
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        write_shell_wrapper(&inner.settings, &of_mcp)?;
        // the deny-all policies are on disk before the first call that boots the location, which
        // is what starts the user's servers (capture C1)
        self.write_config(Reload::None)?;
        // and the plugin is checked again: a file the agent's shell changed is put right here
        self.verify_plugin()?;
        *inner.loaded.lock() = inner.written.lock().clone();
        let spec = LaunchSpec {
            program: inner.settings.program.clone(),
            root: inner.settings.root.clone(),
            env: isolated_env(inherited, &password, &inner.settings, mode),
            password,
        };
        let process = inner.launcher.launch(&spec).map_err(|e| match e {
            LaunchError::NotFound => ServerError::NotFound,
            LaunchError::Failed(m) => ServerError::Failed(m),
        })?;
        inner.starts.fetch_add(1, Ordering::SeqCst);
        log::info!(target: "opencode", "opencode: asking the server for its version");
        let client = inner.io.client(process.endpoint().clone());
        let refuse = |why: ServerError, process: &Arc<dyn Process>| {
            process.stop();
            why
        };
        let info = {
            let c = client.clone();
            inner
                .io
                .call(async move { c.get(&api::INFO, &[]).await }, SHORT)
        };
        let info: Info = match info {
            Some(Ok(v)) => serde_json::from_value(v).map_err(|_| {
                refuse(
                    ServerError::Failed("OpenCode's info was unreadable".into()),
                    &process,
                )
            })?,
            Some(Err(e)) => return Err(refuse(ServerError::Failed(e.to_string()), &process)),
            None => {
                return Err(refuse(
                    ServerError::Failed("OpenCode did not answer".into()),
                    &process,
                ))
            }
        };
        if let Some(issue) = version_issue(&info.version) {
            return Err(refuse(
                ServerError::Unsupported {
                    found: info.version,
                    issue,
                },
                &process,
            ));
        }
        // the plugin is read at the first location-scoped call, a moment from now: the folder is
        // looked at once more (a local read), and a start whose plugin changed since the check
        // before the launch is refused. A swap in the instant between this look and the read stays
        // possible for a process of the same user (spec: Plugin tools, residual risk)
        match self.plugin_put_right() {
            Ok(false) => {}
            Ok(true) => {
                return Err(refuse(
                    ServerError::Failed(
                        "the plugin of Writer's tools changed while the server started".into(),
                    ),
                    &process,
                ))
            }
            Err(e) => return Err(refuse(e, &process)),
        }
        log::info!(
            target: "opencode",
            "opencode: version {} is supported (user config {})",
            info.version,
            if mode == GlobalConfig::Loaded { "loaded" } else { "skipped" }
        );
        if mode == GlobalConfig::Loaded {
            // the first location-scoped call: it boots the user's config, so a stall here is the
            // user's servers starting (up to LONG)
            log::info!(target: "opencode", "opencode: reading the server's configuration (waits up to {} ms)", inner.settings.waits.config_read.as_millis());
            // said only when the read is slow: a fast one flashes nothing
            let read = Arc::new(AtomicBool::new(false));
            {
                let (read, weak) = (Arc::clone(&read), Arc::downgrade(inner));
                let loading_after = inner.settings.waits.loading_notice;
                inner.io.spawn(async move {
                    tokio::time::sleep(loading_after).await;
                    if let Some(inner) = weak.upgrade().filter(|_| !read.load(Ordering::SeqCst)) {
                        inner.broadcast(&ChatInput::Start(StartStatus::LoadingConfig));
                    }
                });
            }
            let step = self.names_step(&client);
            read.store(true, Ordering::SeqCst);
            match step {
                Ok(NamesStep::Done) => {}
                // the user's own `mcp.use` policy is applied after Writer's and can have started a
                // server already: that process goes, and the start runs without the user's config
                Ok(NamesStep::ForeignPolicy) => {
                    process.stop();
                    log::info!(target: "opencode", "opencode: the user's config sets an MCP policy, so it is not loaded");
                    *inner.skip_global.lock() = Some(GlobalConfig::SkippedMcpPolicy);
                    return self.start_in(GlobalConfig::SkippedMcpPolicy);
                }
                // decided in auto mode (spec "A slow user config"): the wait ends, the server
                // goes, and the start runs without the user's config, for this server's later
                // starts too
                Ok(NamesStep::TimedOut) => {
                    log::warn!(
                        target: "opencode",
                        "opencode: loading the user's config took more than {} ms, starting without it",
                        inner.settings.waits.config_read.as_millis()
                    );
                    inner.broadcast(&ChatInput::Start(StartStatus::ConfigSkipped));
                    process.stop();
                    *inner.skip_global.lock() = Some(GlobalConfig::SkippedSlow);
                    return self.start_in(GlobalConfig::SkippedSlow);
                }
                Err(e) => return Err(refuse(e, &process)),
            }
        }
        let epoch = inner.epoch.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, rx) = channel();
        let task = stream_task(
            Arc::downgrade(inner),
            client.clone(),
            Arc::clone(&process),
            epoch,
            tx,
        );
        inner.io.spawn(task);
        log::info!(target: "opencode", "opencode: opening the event stream (waits up to {} s)", STREAM_WAIT.as_secs());
        match rx.recv_timeout(STREAM_WAIT) {
            Ok(()) => {}
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => {
                return Err(refuse(
                    ServerError::Failed("OpenCode's event stream did not open".into()),
                    &process,
                ))
            }
        }
        let version = info.version.clone();
        // a switch written while the start ran (the file changed, nothing was up to read it)
        if mode == GlobalConfig::Loaded {
            if let Err(e) = self.sync_loaded(&client) {
                return Err(refuse(e, &process));
            }
        }
        *inner.global.lock() = Some(mode);
        *inner.live.lock() = Some(Live {
            epoch,
            process,
            client: client.clone(),
            info,
        });
        if let Some(hook) = inner.on_up.lock().as_ref() {
            hook(&client);
        }
        Ok(Connection {
            client,
            epoch,
            version,
        })
    }

    /// Has the process read the file as it is now: when what was written differs from what it
    /// loaded (names learned, or a switch written since the launch), it reads it again.
    fn sync_loaded(&self, client: &Client) -> Result<(), ServerError> {
        let now = self.inner.written.lock().clone();
        if now == *self.inner.loaded.lock() {
            return Ok(());
        }
        let c = client.clone();
        let reloaded = self.inner.io.call(
            async move { c.request(&api::RELOAD, &[], &[], None, LONG).await },
            LONG,
        );
        if !matches!(reloaded, Some(Ok(_))) {
            return Err(ServerError::Failed(
                "OpenCode did not read its new configuration".into(),
            ));
        }
        *self.inner.loaded.lock() = now;
        Ok(())
    }

    /// The names step: `GET /api/config` as the first location-scoped call (under the deny-all
    /// policies it starts nothing but Writer's server) gives the names of the user's MCP servers,
    /// keys only. New names change the document (a placeholder for each that is off, an allow for
    /// each that is on), which is written and read again before the stream opens. `true`: a
    /// document of the user's sets an `mcp.use` policy.
    fn names_step(&self, client: &Client) -> Result<NamesStep, ServerError> {
        let c = client.clone();
        let wait = self.inner.settings.waits.config_read;
        let reply = self.inner.io.call(
            async move { c.request(&api::CONFIG, &[], &[], None, wait).await },
            wait,
        );
        let reply = match reply {
            Some(Ok(v)) => v,
            Some(Err(super::client::ApiError::Timeout)) => return Ok(NamesStep::TimedOut),
            Some(Err(e)) => return Err(ServerError::Failed(e.to_string())),
            None => return Ok(NamesStep::TimedOut),
        };
        let names = config::config_names(&reply, &self.inner.settings.config_file);
        if names.foreign_mcp_policy {
            return Ok(NamesStep::ForeignPolicy);
        }
        self.learn_mcp(names.mcp);
        self.write_config(Reload::None)?;
        self.sync_loaded(client)?;
        Ok(NamesStep::Done)
    }

    /// What to do each time the server came up (set once by its owner, before the first start).
    pub fn on_up(&self, hook: UpHook) {
        *self.inner.on_up.lock() = Some(hook);
    }

    /// What to do when the server says its models changed (the settings page reads them again).
    pub fn on_models_changed(&self, hook: Box<dyn Fn() + Send + Sync>) {
        *self.inner.on_models.lock() = Some(hook);
    }

    /// `session` is a helper call's, not a chat's: its turns do not hold a reload and are not
    /// "running turns". Call it before the session first runs.
    pub fn untrack(&self, session: &str) {
        self.inner.untracked.lock().insert(session.to_string());
    }

    /// The skills of chat `key`, before the config is written for its start. The paths of every
    /// live chat are in the file; [`OpencodeServer::release`] takes them out again.
    pub fn set_chat_skills(&self, key: u64, skills: ChatSkills) {
        self.inner.chat_skills.lock().insert(key, skills);
    }

    /// Where the user's switches come from (set once by the owner, before the first write).
    pub fn on_switches(&self, source: SwitchSource) {
        *self.inner.switches.lock() = Some(source);
    }

    /// The one write path of Writer's config file (spec section 8): `base` is the document of
    /// the adapter and the vault, the overrides ([`config::overrides`]) go on top of it, and the
    /// file is written when the result differs from what was written before. A running server
    /// reads it again (`POST /api/location/reload`) at its next idle moment: at once when no
    /// session is executing a turn, else when the last one ends. Call it before
    /// [`OpencodeServer::ensure_started`]: a server that starts reads the file as it is. Blocks.
    pub fn apply_config(&self, base: &str) -> Result<(), ServerError> {
        let doc: Value = serde_json::from_str(base)
            .ok()
            .filter(Value::is_object)
            .ok_or_else(|| ServerError::Failed("OpenCode's config was not a document".into()))?;
        *self.inner.base.lock() = Some(doc);
        self.write_config(Reload::WhenIdle).map(|_| ())
    }

    /// Renders the config again from the document of the last [`apply_config`] and the switches
    /// as they are now (a switch changed), and has a running server read it. Nothing before the
    /// first `apply_config`: the next start renders it. Blocks.
    pub fn reapply(&self) -> Result<(), ServerError> {
        if self.inner.base.lock().is_none() {
            return Ok(());
        }
        self.write_config(Reload::WhenIdle).map(|_| ())
    }

    /// The overrides now: the user's switches over what the server found.
    fn overrides(&self) -> Overrides {
        let stored = self
            .inner
            .switches
            .lock()
            .clone()
            .map(|f| f())
            .unwrap_or_default();
        let sw = Switches::new(&config::MCP_SWITCHES, stored.mcp_on);
        let (mut user_skills, mut bundle_skills) = (Vec::new(), Vec::new());
        for chat in self.inner.chat_skills.lock().values() {
            for (list, paths) in [
                (&mut user_skills, &chat.user),
                (&mut bundle_skills, &chat.bundle),
            ] {
                for p in paths {
                    if !list.contains(p) {
                        list.push(p.clone());
                    }
                }
            }
        }
        let learned = self.inner.learned.lock();
        // a server a desktop gave this one is known by its name too
        let known = learned.mcp.iter().chain(stored.mcp_given.keys());
        let known: std::collections::BTreeSet<String> = known.cloned().collect();
        let known: Vec<String> = known.into_iter().collect();
        // the known servers that are on, and the switched-on keys the server has not named (yet)
        let mut mcp_on: Vec<String> = known.iter().filter(|n| sw.on(n)).cloned().collect();
        mcp_on.extend(sw.switched.iter().cloned());
        Overrides {
            mcp_on,
            mcp_known: known,
            mcp_given: stored.mcp_given,
            foreign_agents: learned.agents.iter().cloned().collect(),
            providers_off: stored.providers_off,
            user_skills,
            bundle_skills,
        }
    }

    /// Renders the document, writes the file when it changed and reloads as `reload` says.
    /// `true`: the file changed.
    fn write_config(&self, reload: Reload) -> Result<bool, ServerError> {
        let inner = &self.inner;
        let mut written = inner.written.lock();
        let base = inner
            .base
            .lock()
            .clone()
            .unwrap_or_else(|| Value::Object(Default::default()));
        let mut doc = config::overrides(base, &self.overrides());
        // a `shell` of the user's own config is run instead of `SHELL`, past the wrapper
        doc["shell"] = json!(inner.settings.shell_wrapper);
        let plugin = self.declare_plugin(&mut doc);
        let text = serde_json::to_string_pretty(&doc).expect("a JSON value is text") + "\n";
        if written.as_deref() == Some(text.as_str()) {
            return Ok(false);
        }
        // the plugin is on disk before the config that names it
        *inner.plugin.lock() = plugin;
        self.verify_plugin()?;
        let settings = &inner.settings;
        let file = &settings.config_file;
        let (true, Some(dir), Some(name)) = (
            settings.config_file_is_ours(),
            file.parent(),
            file.file_name().and_then(|n| n.to_str()),
        ) else {
            return Err(ServerError::Failed(
                "OpenCode's config path is not Writer's".into(),
            ));
        };
        settings.files.make_folder(dir).map_err(|_| {
            ServerError::Failed("OpenCode's config folder could not be made".into())
        })?;
        crate::plugins::write_atomic_mode(dir, name, text.as_bytes(), 0o600)
            .map_err(|_| ServerError::Failed("OpenCode's config could not be written".into()))?;
        *inner.expect.lock() = Expectation::of(&doc);
        // a server that is up has read the old file
        if reload == Reload::WhenIdle && self.connection().is_some() {
            let me = Arc::clone(inner);
            let done = inner
                .io
                .call(async move { reload_when_idle(&me).await }, LONG);
            if !matches!(done, Some(Ok(()))) {
                return Err(ServerError::Failed(
                    "OpenCode did not read its new configuration".into(),
                ));
            }
        }
        *written = Some(text);
        Ok(true)
    }

    /// Serves (and spends) the plugin tool call `call` of `session` when the event stream showed
    /// it running (ADR D6), waiting a moment for a part the stream has not delivered yet.
    pub fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        let served = self.inner.plugin_calls.serve(session, call, tool, digest);
        if served.is_none() {
            // no ids, no names: only that it happened (F2)
            log::warn!(
                target: "opencode",
                "opencode: a plugin call matched no running tool call and was refused"
            );
        }
        served
    }

    /// Waits for the event stream to show the plugin call, without holding a thread.
    pub async fn plugin_call_ready(
        &self,
        session: &str,
        call: &str,
        presented: Option<(&str, &str)>,
    ) {
        self.inner
            .plugin_calls
            .ready(session, call, presented, super::plugin_calls::WAIT)
            .await;
    }

    /// The pid of this server's current process: the tree a plugin tool call must come from.
    pub fn pid(&self) -> Option<u32> {
        self.inner.live.lock().as_ref()?.process.pid()
    }

    /// Does `key` open the tool route of the plugin of this server's current start? Constant time.
    pub fn owns_tool_key(&self, key: &str) -> bool {
        self.inner
            .tool_key
            .lock()
            .as_deref()
            .is_some_and(|k| crate::agent::tool_keys::constant_time_eq(k, key))
    }

    /// Names Writer's plugin in `doc` (`plugins`), with a reload key from its text so a change of the tools
    /// in force changes the config and the server reads it again; returns it. The plugin goes
    /// with Writer's MCP server (it is that server's other half: the chat-bound tools it leaves
    /// out); a config without one has neither. The launcher and the vault are the ones the server
    /// entry starts.
    fn declare_plugin(&self, doc: &mut Value) -> Option<Plugin> {
        let entry = &doc["mcp"]["servers"][crate::cli::mcp::SERVER_NAME];
        let launcher = entry["command"].as_array()?.first()?.as_str()?;
        // the launcher and its `vault=<root>`: what every `writer` command of the plugin starts with
        // (the server entry's own arguments are the same for every vault; its vault is in its
        // environment)
        let root = entry["environment"][crate::cli::vault::VAULT_ENV].as_str()?;
        let prefix = [
            launcher.to_string(),
            crate::agent::mcp_wiring::vault_arg(root),
        ];
        let prefix = &prefix[..];
        let settings = &self.inner.settings;
        let mut env = crate::cli::Env::system();
        env.app_data_dir = Some(settings.app_data.clone());
        env.host = settings.host;
        let _ = env.mcp.set(crate::cli::AgentCall {
            native_chat_bound: true,
            ..Default::default()
        });
        let tools = plugin_tools::entries(&env);
        let key_file = plugin_tools::dir_of(&settings.config_file).join(plugin_tools::KEY_FILE);
        // the tools the hooks are for come from OpenCode's tool table, never a name here
        use crate::agent::tool_table::Role;
        let table = super::adapter::table();
        let names = plugin_tools::ToolNames {
            shell: table.name_of(Role::Shell).unwrap_or("shell"),
            codemode: table.name_of(Role::Codemode).unwrap_or("execute"),
            edit: table.name_of(Role::Replace).unwrap_or("edit"),
        };
        let asks_shell = settings.host == HostKind::Host;
        let text = plugin_tools::render(prefix, &tools, &key_file, &names, asks_shell);
        let entry = json!({
            "package": plugin_tools::dir_of(&settings.config_file),
            "options": {"reloadKey": plugin_tools::reload_key(&text)},
        });
        let list = doc
            .as_object_mut()?
            .entry("plugins")
            .or_insert_with(|| json!([]));
        if let Some(list) = list.as_array_mut() {
            list.push(entry);
        }
        Some(Plugin {
            text,
            has_tools: !tools.is_empty(),
        })
    }

    /// Puts the plugin folder right: its one file is what the last config write decided, and nothing
    /// else is there. Run at every write and again right before a start, because the agent's shell
    /// can write to the app data folder (ADR 2026-12-02).
    fn verify_plugin(&self) -> Result<(), ServerError> {
        if self.plugin_put_right()? {
            log::info!(target: "opencode", "opencode: the plugin of Writer's tools was written");
        }
        Ok(())
    }

    /// [`OpencodeServer::verify_plugin`]'s check: `true` when the folder had to be put right.
    fn plugin_put_right(&self) -> Result<bool, ServerError> {
        let settings = &self.inner.settings;
        let Some(plugin) = self.inner.plugin.lock().clone() else {
            return Ok(false);
        };
        let dir = plugin_tools::dir_of(&settings.config_file);
        let fixed = plugin_tools::ensure(&dir, &settings.files, &plugin.text)
            .map_err(|e| ServerError::Failed(format!("OpenCode's {e}")))?;
        // the key is this start's, not whatever file an earlier start left: a config write can
        // declare the plugin after the process is up (the chat's entry arrives with its session),
        // and then the folder is already right but the old key still names a server that is gone
        let key = self.inner.tool_key.lock().clone();
        if let Some(key) = key.filter(|_| plugin.has_tools) {
            plugin_tools::write_key(&dir, &key)
                .map_err(|e| ServerError::Failed(format!("OpenCode's {e}")))?;
        }
        Ok(fixed)
    }

    /// Server names the config documents or the server's own list gave (raw): placeholders and
    /// allows follow at the next write.
    pub fn learn_mcp(&self, names: impl IntoIterator<Item = String>) {
        self.inner.learned.lock().mcp.extend(
            names
                .into_iter()
                .filter(|n| n != crate::cli::mcp::SERVER_NAME),
        );
    }

    /// Agents that are not Writer's and are enabled: disabled by name at the next write.
    pub fn learn_agents(&self, ids: impl IntoIterator<Item = String>) {
        self.inner.learned.lock().agents.extend(ids);
    }

    /// Every MCP server name known to the server: the user's config and what it listed.
    pub fn mcp_known(&self) -> Vec<String> {
        self.inner.learned.lock().mcp.iter().cloned().collect()
    }

    /// What the file Writer wrote says must hold of the running server.
    pub fn expectation(&self) -> Expectation {
        self.inner.expect.lock().clone()
    }

    /// Writes the file again when what was learned changed it. `true`: it did, and the server
    /// must read it (see [`OpencodeServer::reload_now`]); the gate does that, nothing runs yet.
    pub fn rewrite(&self) -> Result<bool, ServerError> {
        self.write_config(Reload::None)
    }

    /// Has the server read its config again, now (the gate: no turn of this start has begun). A
    /// failure does not stop the process: the gate's caller does, after its card.
    pub async fn reload_now(&self) -> Result<(), super::client::ApiError> {
        reload(&self.inner, false).await
    }

    /// Whether the user's config is loaded in the server that is up.
    pub fn global_config(&self) -> Option<GlobalConfig> {
        self.connection()?;
        *self.inner.global.lock()
    }

    /// Stops the process without closing the server: the next start is a new one. For a server
    /// the gate found running what Writer did not switch on.
    pub fn stop_process(&self) {
        let _one = self.inner.start_lock.lock();
        if let Some(live) = self.inner.live.lock().take() {
            live.process.stop();
        }
    }

    /// Ends the process of a server whose environment is another one now (the values of its MCP
    /// servers): the next use starts a new one. Its chats hear of a clean end, which an idle one
    /// takes without a word. Blocks.
    pub fn end_process(&self) {
        let _one = self.inner.start_lock.lock();
        let live = self.inner.live.lock();
        let process = live.as_ref().map(|l| (l.epoch, Arc::clone(&l.process)));
        drop(live);
        let Some((epoch, process)) = process else {
            return;
        };
        let clean = ExitInfo {
            code: Some(0),
            signal: None,
        };
        self.inner.down(epoch, clean);
        process.stop();
    }

    /// The user's own MCP servers, whole (`mcp_servers::definitions`). Nothing of the answer is
    /// logged: it has their secrets in clear.
    pub fn mcp_definitions(&self) -> Result<Vec<ReadServer>, String> {
        let client = self.connection().ok_or("OpenCode is not running")?.client;
        if self.global_config() != Some(GlobalConfig::Loaded) {
            return Err("your OpenCode config is not loaded".into());
        }
        let wait = self.inner.settings.waits.config_read;
        let reply = self.inner.io.call(
            async move { client.request(&api::CONFIG, &[], &[], None, wait).await },
            wait,
        );
        match reply {
            Some(Ok(reply)) => Ok(super::mcp_servers::definitions(
                &reply,
                &self.inner.settings.config_file,
            )),
            _ => Err("OpenCode did not answer".into()),
        }
    }

    /// Has the server read its config again, now when no session is executing a turn, else when
    /// the last one ends (the stream's events say so).
    pub async fn reload_when_idle(&self) -> Result<(), super::client::ApiError> {
        reload_when_idle(&self.inner).await
    }

    /// Whether this start of the server was found to run the configuration Writer wrote (the
    /// gate of the transport, once per start).
    pub fn in_force(&self, epoch: u64) -> bool {
        self.inner.in_force.load(Ordering::SeqCst) == epoch
    }

    pub fn mark_in_force(&self, epoch: u64) {
        self.inner.in_force.store(epoch, Ordering::SeqCst);
    }

    /// How long a waiting reload waits for running turns (tests shorten it).
    #[cfg(test)]
    pub fn set_reload_deadline(&self, d: Duration) {
        self.inner
            .reload_deadline_ms
            .store(d.as_millis() as u64, Ordering::SeqCst);
    }

    /// A chat's sink. Its sessions are named with [`OpencodeServer::own`].
    pub fn register(&self, sink: Sink) -> u64 {
        let mut r = self.inner.routes.lock();
        r.next += 1;
        let key = r.next;
        r.sinks.insert(key, sink);
        key
    }

    pub fn own(&self, key: u64, session: &str) {
        self.inner
            .routes
            .lock()
            .owner
            .insert(session.to_string(), key);
    }

    /// The chat is gone: its sink and every session it owned (children included).
    pub fn release(&self, key: u64) {
        // its skills leave the config: written now, read at the next reload (the next chat's
        // start or a switch), nothing is reloaded for it
        if self.inner.chat_skills.lock().remove(&key).is_some() {
            if let Err(e) = self.write_config(Reload::None) {
                log::warn!(target: "opencode", "opencode: the skills of an ended chat stayed in the config: {e}");
            }
        }
        let ids: Vec<String> = {
            let mut r = self.inner.routes.lock();
            let ids = r
                .owner
                .iter()
                .filter(|(_, k)| **k == key)
                .map(|(id, _)| id.clone())
                .collect();
            r.sinks.remove(&key);
            r.owner.retain(|_, k| *k != key);
            ids
        };
        // its turns are not running for anyone to wait for
        let due = {
            let mut g = self.inner.gate.lock();
            for id in &ids {
                g.running.remove(id);
            }
            g.take_due()
        };
        if due {
            let me = Arc::clone(&self.inner);
            self.inner.io.spawn(async move {
                let _ = reload_now(&me).await;
            });
        }
    }

    /// The chat owns this session (or a session below it).
    #[cfg(test)]
    pub fn owns(&self, key: u64, session: &str) -> bool {
        self.inner.routes.lock().owner.get(session) == Some(&key)
    }

    /// How many sessions of this server are executing a turn now (children included): what
    /// turning the feature off would cut short.
    pub fn running_turns(&self) -> usize {
        self.inner.gate.lock().running.len()
    }

    /// Stops the process and the runtime: the window or the vault closed.
    ///
    /// The runtime goes first: the event stream we hold open is what keeps a server from ending
    /// on SIGTERM, and a start that is waiting for the process fails at once. Then the process
    /// gets its signal and, a few seconds later, the kill. Blocks for as long as the process
    /// takes to end: call it off the UI thread (`Servers` does).
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::SeqCst);
        self.inner.io.stop();
        let _one = self.inner.start_lock.lock();
        if let Some(live) = self.inner.live.lock().take() {
            live.process.stop();
        }
    }
}

impl Inner {
    fn sink_of(&self, session: &str) -> Option<Sink> {
        let r = self.routes.lock();
        r.owner.get(session).and_then(|k| r.sinks.get(k)).cloned()
    }

    fn broadcast(&self, input: &ChatInput) {
        let sinks: Vec<Sink> = self.routes.lock().sinks.values().cloned().collect();
        for s in sinks {
            s(input.clone());
        }
    }

    /// Counts the turns that are running. `true`: the last one just ended and a reload waits.
    fn track(&self, ev: &WireEvent) -> bool {
        let Some(session) = ev.session_id() else {
            return false;
        };
        if self.untracked.lock().contains(session) {
            return false;
        }
        let mut g = self.gate.lock();
        match ev.kind.as_str() {
            "session.execution.started" => {
                g.running.insert(session.to_string());
            }
            "session.execution.succeeded"
            | "session.execution.failed"
            | "session.execution.interrupted" => {
                g.running.remove(session);
                return g.take_due();
            }
            _ => {}
        }
        false
    }

    /// A permission request nobody would ever answer, as its session and its id: on a server, one of a
    /// session no chat owns (an agent can make one through OpenCode's own API). Its call would wait for
    /// good. On the desktop a chat that was closed shows it when it is opened again.
    fn unanswerable(&self, ev: &WireEvent) -> Option<(String, String)> {
        if self.settings.host != HostKind::Host || ev.kind != "permission.asked" {
            return None;
        }
        let session = ev.session_id().filter(|s| self.sink_of(s).is_none())?;
        Some((session.to_string(), ev.data["id"].as_str()?.to_string()))
    }

    /// One frame of the stream.
    fn dispatch(&self, ev: WireEvent) {
        if ev.kind == "session.created" {
            // a child of an owned session is owned by the same chat, at once, so its first events
            // already find their way
            if let (Some(id), Some(parent)) = (
                ev.data.get("sessionID").and_then(Value::as_str),
                ev.data.get("parentID").and_then(Value::as_str),
            ) {
                let mut r = self.routes.lock();
                if let Some(k) = r.owner.get(parent).copied() {
                    r.owner.insert(id.to_string(), k);
                }
            }
        }
        let session = ev
            .session_id()
            .or_else(|| ev.data["form"]["sessionID"].as_str())
            .or_else(|| ev.data["info"]["sessionID"].as_str());
        let Some(session) = session else {
            // server-wide events name no session; the chats read the models again on this one
            if ev.kind == "model.updated" {
                if let Some(hook) = self.on_models.lock().as_ref() {
                    hook();
                }
                self.broadcast(&ChatInput::Event(ev));
            }
            return;
        };
        match self.sink_of(session) {
            Some(sink) => sink(ChatInput::Event(ev)),
            None => {
                let n = self.dropped.fetch_add(1, Ordering::SeqCst) + 1;
                let epoch = self.epoch.load(Ordering::SeqCst);
                if self.dropped_logged.swap(epoch, Ordering::SeqCst) != epoch {
                    log::info!(
                        target: "opencode",
                        "opencode: dropped an event of a session no chat owns (first since this server start; {n} in all)"
                    );
                }
            }
        }
    }

    /// The process is gone: forget it and tell every chat once.
    fn down(&self, epoch: u64, exit: ExitInfo) {
        {
            let mut live = self.live.lock();
            match live.as_ref() {
                Some(l) if l.epoch == epoch => *live = None,
                // an older stream's end, or already handled
                _ => return,
            }
        }
        // nothing runs in a process that is gone, and the next one reads the file as it is
        *self.gate.lock() = Gate::default();
        self.broadcast(&ChatInput::Down(exit));
    }
}

/// The server's idle-gated reload: now, or recorded for the end of the last running turn.
async fn reload_when_idle(inner: &Arc<Inner>) -> Result<(), super::client::ApiError> {
    {
        let mut g = inner.gate.lock();
        if !g.running.is_empty() {
            if g.reload_pending.is_none() {
                g.next_token += 1;
                let token = g.next_token;
                g.reload_pending = Some(token);
                arm_deadline(inner, token);
            }
            return Ok(());
        }
    }
    reload_now(inner).await
}

/// After the deadline the reload that still waits is made anyway.
fn arm_deadline(inner: &Arc<Inner>, token: u64) {
    let weak = Arc::downgrade(inner);
    let wait = Duration::from_millis(inner.reload_deadline_ms.load(Ordering::SeqCst));
    inner.io.spawn(async move {
        tokio::time::sleep(wait).await;
        let Some(me) = weak.upgrade() else { return };
        let due = {
            let mut g = me.gate.lock();
            let due = g.reload_pending == Some(token);
            if due {
                g.reload_pending = None;
            }
            due
        };
        if due {
            log::warn!("opencode: a turn did not end in time, reading the configuration anyway");
            let _ = reload_now(&me).await;
        }
    });
}

/// The turns that are running as the server says now: after a reconnect the end of a turn may
/// have gone by unseen, so what is counted is replaced by the server's own list (a list that
/// cannot be read counts nothing: a gate that never opens is worse than a reload mid-turn).
async fn rebuild_running(inner: &Arc<Inner>, client: &Client) {
    let active: std::collections::HashSet<String> = client
        .get(&api::SESSIONS_ACTIVE, &[])
        .await
        .ok()
        .and_then(|v| v["data"].as_object().map(|o| o.keys().cloned().collect()))
        .unwrap_or_default();
    let due = {
        let mut g = inner.gate.lock();
        g.running = active;
        g.take_due()
    };
    if due {
        let _ = reload_now(inner).await;
    }
}

/// The server reads its config again. A reload that fails leaves the process on the old file; with
/// `stop_on_failure` it is stopped (only the process that failed, never a newer one) so the next
/// start reads the file. The gate passes `false`: its caller sends the refusal card first and
/// stops after it.
async fn reload_now(inner: &Arc<Inner>) -> Result<(), super::client::ApiError> {
    reload(inner, true).await
}

async fn reload(inner: &Arc<Inner>, stop_on_failure: bool) -> Result<(), super::client::ApiError> {
    let live = inner
        .live
        .lock()
        .as_ref()
        .map(|l| (l.client.clone(), Arc::clone(&l.process)));
    let Some((client, process)) = live else {
        return Ok(());
    };
    if let Err(e) = client.request(&api::RELOAD, &[], &[], None, LONG).await {
        log::warn!(target: "opencode", "opencode: the server did not read its configuration again");
        if stop_on_failure {
            // the file on disk is not what the process runs: the one lever is to stop it
            // (stopping waits for the process: never on the runtime's thread)
            let me = Arc::clone(inner);
            drop(tokio::task::spawn_blocking(move || {
                let mut live = me.live.lock();
                if live
                    .as_ref()
                    .is_some_and(|l| Arc::ptr_eq(&l.process, &process))
                {
                    live.take();
                    drop(live);
                    process.stop();
                }
            }));
        }
        return Err(e);
    }
    inner.broadcast(&ChatInput::Reloaded);
    Ok(())
}

/// Said to the agent of a request [`Inner::unanswerable`] names.
const NO_CHAT: &str = "Writer runs this only in a chat it opened";

async fn refuse(client: Client, session: String, id: String) {
    let body = api::PermissionReplyBody {
        decision: "reject".into(),
        message: Some(NO_CHAT.into()),
    };
    let args = [("sessionID", session.as_str()), ("requestID", id.as_str())];
    let sent = client
        .send(&api::PERMISSION_REPLY, &args, &body, SHORT)
        .await;
    if sent.is_err() {
        log::warn!(target: "opencode", "opencode: a request of a session no chat owns was not refused");
    }
}

/// The one `GET /api/event` subscription of one server process, until the process is gone.
async fn stream_task(
    inner: Weak<Inner>,
    client: Client,
    process: Arc<dyn Process>,
    epoch: u64,
    connected: std::sync::mpsc::Sender<()>,
) {
    let mut connected = Some(connected);
    let mut failures = 0u32;
    let mut reconnected = false;
    loop {
        let Some(inner_arc) = inner.upgrade() else {
            return;
        };
        if inner_arc.io.is_stopped() || inner_arc.closed.load(Ordering::SeqCst) {
            return;
        }
        if let Some(exit) = process.exited() {
            inner_arc.down(epoch, exit);
            return;
        }
        match client.open_events().await {
            Ok(mut resp) => {
                failures = 0;
                let mut parser = SseParser::default();
                if reconnected {
                    rebuild_running(&inner_arc, &client).await;
                    // what the stream missed is read back from the message lists
                    inner_arc.broadcast(&ChatInput::Resync);
                }
                reconnected = true;
                // until the stream ends or breaks
                while let Ok(Some(bytes)) = resp.chunk().await {
                    for payload in parser.push(&bytes) {
                        let Ok(ev) = WireEvent::parse(&payload) else {
                            continue;
                        };
                        if ev.kind == "server.connected" {
                            if let Some(tx) = connected.take() {
                                let _ = tx.send(());
                            }
                        }
                        inner_arc.plugin_calls.observe(&ev.kind, &ev.data);
                        let due = inner_arc.track(&ev);
                        if let Some((session, id)) = inner_arc.unanswerable(&ev) {
                            inner_arc.io.spawn(refuse(client.clone(), session, id));
                        }
                        inner_arc.dispatch(ev);
                        if due {
                            // the last turn ended: the reload that waited for it goes now, off
                            // the stream's own task
                            let me = Arc::clone(&inner_arc);
                            inner_arc.io.spawn(async move {
                                let _ = reload_now(&me).await;
                            });
                        }
                    }
                }
            }
            Err(e) => {
                failures += 1;
                if e.is_unauthorized() || failures > 20 {
                    // the server is not ours to talk to any more: end it, the next send restarts
                    // (stopping waits for the process: never on this runtime's one thread)
                    let p = Arc::clone(&process);
                    drop(tokio::task::spawn_blocking(move || p.stop()));
                }
            }
        }
        drop(inner_arc);
        // a dying process is seen as a closed stream first: give its exit a moment to be known
        for _ in 0..10 {
            if let Some(exit) = process.exited() {
                if let Some(i) = inner.upgrade() {
                    i.down(epoch, exit);
                }
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

// ---------------------------------------------------------------------------------------------
// The real launcher

/// Starts `opencode serve` as a child of the scope.
pub struct ProcessLauncher {
    pub spawner: Spawner,
    /// How long a server may take to print its ready line ([`READY_WAIT`]).
    pub ready_wait: Duration,
}

impl ProcessLauncher {
    pub fn new(spawner: Spawner) -> Self {
        Self {
            spawner,
            ready_wait: READY_WAIT,
        }
    }
}

struct ChildProcess {
    /// Set from the ready line's own URL, before the process is handed out.
    endpoint: std::sync::OnceLock<Endpoint>,
    child: Arc<Mutex<crate::features::scope::ScopedChild>>,
    pid: u32,
    exit: Arc<Mutex<Option<ExitInfo>>>,
}

impl Process for ChildProcess {
    fn pid(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn endpoint(&self) -> &Endpoint {
        self.endpoint
            .get()
            .expect("set before the process is handed out")
    }

    fn exited(&self) -> Option<ExitInfo> {
        self.exit.lock().clone()
    }

    fn stop(&self) {
        if self.exited().is_some() {
            return;
        }
        #[cfg(unix)]
        if let Err(e) = crate::spawn_identity::send_signal(-(self.pid as i32), libc::SIGTERM) {
            log::warn!(
                target: "opencode",
                "opencode: could not send SIGTERM to the server group: {e}"
            );
        }
        for _ in 0..300 {
            if self.exited().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        // a server that ignores SIGTERM (an open stream held one for 10 s in the spike)
        self.child.lock().kill();
    }
}

/// How long the first location call (which loads the user's global config and starts the servers
/// in it) may take before the server is started without that config.
const CONFIG_READ_WAIT: Duration = LONG;
/// How long the config read may run before the chats are told it is loading.
const LOADING_NOTICE_AFTER: Duration = Duration::from_millis(2000);
/// How long a server may take to print its ready line.
const READY_WAIT: Duration = Duration::from_secs(30);

/// The waits of one server owner: production values by default, shorter ones only for a test
/// that needs a wait to run out.
#[derive(Debug, Clone, Copy)]
pub struct ServerWaits {
    /// [`CONFIG_READ_WAIT`].
    pub config_read: Duration,
    /// [`LOADING_NOTICE_AFTER`].
    pub loading_notice: Duration,
}

impl Default for ServerWaits {
    fn default() -> Self {
        Self {
            config_read: CONFIG_READ_WAIT,
            loading_notice: LOADING_NOTICE_AFTER,
        }
    }
}

/// What the names step found.
enum NamesStep {
    Done,
    /// A document of the user's sets an `mcp.use` policy.
    ForeignPolicy,
    /// The server did not answer in [`CONFIG_READ_WAIT`].
    TimedOut,
}

/// How long the event stream may take to say `server.connected`.
const STREAM_WAIT: Duration = Duration::from_secs(15);
/// The arguments of the process: fixed, no secret in them (the password goes by the environment).
const SERVE_ARGS: [&str; 5] = ["serve", "--hostname", "127.0.0.1", "--port", "0"];
/// How long an exit that is being looked for may take to be seen (the waiter polls every 100 ms).
const EXIT_WAIT: Duration = Duration::from_millis(1500);

/// The last lines a server printed, on either stream (bounded), so a start that fails can say why.
/// Kept in memory only; what reaches a message or the log is [`OutputTail::text`], redacted.
struct OutputTail {
    lines: Mutex<VecDeque<String>>,
    /// The server's password, replaced wherever it appears (the pipeline's patterns do not know it).
    secret: String,
}

impl OutputTail {
    const LINES: usize = 12;
    const LINE_BYTES: usize = 240;
    const TEXT_BYTES: usize = 600;

    fn new(secret: &str) -> Self {
        Self {
            lines: Mutex::default(),
            secret: secret.to_string(),
        }
    }

    /// The line with the password replaced and the pipeline's redaction run over all of it: only
    /// then is it cut, so a secret across the cut is never half kept.
    fn clean(&self, line: &str) -> String {
        let mut line = line.trim().to_string();
        if self.secret.len() >= 8 {
            line = line.replace(&self.secret, "[redacted]");
        }
        crate::logging::redact(&line)
    }

    fn push(&self, line: &str) {
        let line = self.clean(line);
        if line.is_empty() {
            return;
        }
        let mut lines = self.lines.lock();
        if lines.len() == Self::LINES {
            lines.pop_front();
        }
        lines.push_back(crate::logging::truncated(&line, Self::LINE_BYTES));
    }

    /// The tail as one line, redacted (the password, home and vault paths, secret shapes) and then
    /// cut to its newest bytes, so a secret is never half shown; empty when nothing was printed.
    fn text(&self) -> String {
        let mut joined = self
            .lines
            .lock()
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ");
        if self.secret.len() >= 8 {
            joined = joined.replace(&self.secret, "[redacted]");
        }
        crate::logging::tail_truncated(&crate::logging::redact(&joined), Self::TEXT_BYTES)
    }
}

/// Why a start that did not reach its ready line failed: the reason, the exit when it is known and
/// the tail of the output. One text for the log and for the message the chat shows.
fn failure(reason: &str, exit: Option<ExitInfo>, tail: &OutputTail) -> String {
    let mut text = reason.to_string();
    match exit {
        Some(ExitInfo {
            code: Some(c),
            signal: _,
        }) => text.push_str(&format!(" (exit code {c})")),
        Some(ExitInfo {
            signal: Some(sig), ..
        }) => text.push_str(&format!(" ({sig})")),
        _ => {}
    }
    let tail = tail.text();
    if !tail.is_empty() {
        text.push_str(&format!(". Last output: {tail}"));
    }
    text
}

impl ChildProcess {
    /// The exit of the process, waiting a moment for the waiter to see it.
    fn exit_soon(&self) -> Option<ExitInfo> {
        let until = Instant::now() + EXIT_WAIT;
        loop {
            if let Some(e) = self.exited() {
                return Some(e);
            }
            if Instant::now() >= until {
                return None;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

impl Launcher for ProcessLauncher {
    fn launch(&self, spec: &LaunchSpec) -> Result<Arc<dyn Process>, LaunchError> {
        // no test starts the OpenCode of the machine it runs on, with its user's login
        #[cfg(test)]
        if !super::server_tests::is_a_tests_own(&spec.program) {
            return Err(LaunchError::NotFound);
        }
        let program_name = spec
            .program
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        log::info!(
            target: "opencode",
            "opencode: launching {program_name} {} ({} environment variables, own process group, working in the vault)",
            SERVE_ARGS.join(" "),
            spec.env.len()
        );
        let began = Instant::now();
        let mut cmd = self.spawner.command(&spec.program);
        cmd.args(SERVE_ARGS)
            .current_dir(&spec.root)
            .env_clear()
            .envs(spec.env.iter().map(|(k, v)| (k, v)))
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = self.spawner.process(&mut cmd).map_err(|e| {
            log::warn!(target: "opencode", "opencode: the process could not be spawned ({:?})", e.kind());
            if e.kind() == std::io::ErrorKind::NotFound {
                LaunchError::NotFound
            } else {
                LaunchError::Failed("OpenCode could not be started".into())
            }
        })?;
        let pid = child.id();
        log::info!(target: "opencode", "opencode: process started (pid {pid}), waiting for its ready line");
        let stdout = child.take_stdout();
        let stderr = child.take_stderr();
        let child = Arc::new(Mutex::new(child));
        let exit = Arc::new(Mutex::new(None));
        let tail = Arc::new(OutputTail::new(&spec.password));
        // the ready line, then drained into the tail: what the server prints is kept in memory
        // only, and reaches the log only when a start fails (redacted, `failure`)
        let (ready_tx, ready_rx) = channel::<Listening>();
        if let Some(out) = stdout {
            let tail = Arc::clone(&tail);
            self.spawner
                .spawn("opencode-stdout", move |_| {
                    use std::io::BufRead;
                    let mut ready = Some(ready_tx);
                    for line in std::io::BufReader::new(out).lines().map_while(Result::ok) {
                        if let Some(said) = listening_url(&line) {
                            if let Some(tx) = ready.take() {
                                let _ = tx.send(said);
                            }
                        } else {
                            tail.push(&line);
                        }
                    }
                })
                .map_err(|_| LaunchError::Failed("OpenCode is stopping".into()))?;
        }
        // dropped when the stderr reader ends: the failure text waits for the last line
        let (err_done, err_ended) = channel::<()>();
        if let Some(err) = stderr {
            let tail = Arc::clone(&tail);
            self.spawner
                .spawn("opencode-stderr", move |_| {
                    use std::io::BufRead;
                    let _done = err_done;
                    for line in std::io::BufReader::new(err).lines().map_while(Result::ok) {
                        tail.push(&line);
                    }
                })
                .map_err(|_| LaunchError::Failed("OpenCode is stopping".into()))?;
        } else {
            drop(err_done);
        }
        {
            let (child, exit) = (Arc::clone(&child), Arc::clone(&exit));
            self.spawner
                .spawn("opencode-wait", move |token| loop {
                    let status = child.lock().try_wait();
                    if let Ok(Some(s)) = status {
                        *exit.lock() = Some(exit_info(&s));
                        return;
                    }
                    if status.is_err() {
                        *exit.lock() = Some(ExitInfo::default());
                        return;
                    }
                    if !token.sleep(Duration::from_millis(100)) {
                        return;
                    }
                })
                .map_err(|_| LaunchError::Failed("OpenCode is stopping".into()))?;
        }
        let process = ChildProcess {
            endpoint: std::sync::OnceLock::new(),
            child,
            pid,
            exit,
        };
        // what a start that failed says, to the log and to the chat (stderr tail redacted)
        let fail = |reason: &str, exit: Option<ExitInfo>| {
            // the reader sees the end of the pipe once the process is gone: its last lines count
            let _ = err_ended.recv_timeout(EXIT_WAIT);
            // logged once, by `ensure_started`, with the elapsed time
            LaunchError::Failed(failure(reason, exit, &tail))
        };
        let deadline = began + self.ready_wait;
        loop {
            match ready_rx.recv_timeout(Duration::from_millis(100)) {
                // the process says where it listens; only loopback is ever talked to
                Ok(Listening::Loopback(url)) => {
                    log::info!(
                        target: "opencode",
                        "opencode: ready on {} after {} ms",
                        url.strip_prefix("http://").unwrap_or(&url),
                        began.elapsed().as_millis()
                    );
                    let _ = process.endpoint.set(Endpoint::new(&url, &spec.password));
                    return Ok(Arc::new(process));
                }
                Ok(Listening::Elsewhere) => {
                    process.stop();
                    return Err(fail("OpenCode listens elsewhere", None));
                }
                Err(RecvTimeoutError::Timeout) => {}
                // stdout closed before the ready line: it exited
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(fail("OpenCode exited while starting", process.exit_soon()));
                }
            }
            if process.exited().is_some() {
                return Err(fail("OpenCode exited while starting", process.exited()));
            }
            if Instant::now() > deadline {
                let reason = format!(
                    "OpenCode did not print its ready line within {} ms",
                    self.ready_wait.as_millis()
                );
                process.stop();
                return Err(fail(&reason, None));
            }
        }
    }
}

#[cfg(unix)]
fn exit_info(s: &std::process::ExitStatus) -> ExitInfo {
    use std::os::unix::process::ExitStatusExt;
    ExitInfo {
        code: s.code(),
        signal: s.signal().map(|n| format!("SIG{n}")),
    }
}

#[cfg(not(unix))]
fn exit_info(s: &std::process::ExitStatus) -> ExitInfo {
    ExitInfo {
        code: s.code(),
        signal: None,
    }
}

#[cfg(test)]
mod tail_tests {
    use super::OutputTail;

    #[test]
    fn the_tail_keeps_the_newest_lines_cuts_long_ones_and_redacts_before_cutting() {
        let t = OutputTail::new("hunter2-hunter2");
        for i in 0..30 {
            t.push(&format!("line {i}"));
        }
        t.push("   ");
        t.push(&"x".repeat(1000));
        let lines = t.lines.lock().clone();
        assert_eq!(lines.len(), OutputTail::LINES);
        assert!(lines.iter().all(|l| l.len() <= OutputTail::LINE_BYTES + 16));
        assert!(!lines.iter().any(|l| l == "line 0"));
        assert!(t.text().len() <= OutputTail::TEXT_BYTES + 4);
        assert!(t.text().ends_with("[truncated]"), "the newest part is kept");
    }

    #[test]
    fn a_secret_across_the_line_cut_is_never_half_kept() {
        let secret = "hunter2-hunter2-hunter2";
        let t = OutputTail::new(secret);
        t.push(&format!("{} {secret} token=abcdefghijkl", "x".repeat(230)));
        let text = t.text();
        for n in 5..=secret.len() {
            assert!(!text.contains(&secret[..n]), "{n}: {text}");
        }
        assert!(!text.contains("token=abc"), "{text}");
    }

    #[test]
    fn the_servers_password_and_a_home_path_never_reach_the_text() {
        let t = OutputTail::new("hunter2-hunter2");
        t.push("auth hunter2-hunter2 at /home/someone/vault token=abc123def");
        let text = t.text();
        assert!(!text.contains("hunter2"), "{text}");
        assert!(!text.contains("/home/someone"), "{text}");
        assert!(!text.contains("abc123def"), "{text}");
        assert_eq!(OutputTail::new("pw").text(), "");
    }
}
