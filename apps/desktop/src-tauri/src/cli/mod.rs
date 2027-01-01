//! The `writer` CLI's key=value commands (spec: `SPECs/writer-cli-spec.md`,
//! "The `writer` command surface"). `writer_cli.rs` stays the launcher and hands argv
//! here when the first argument is `vault=...` or a command name.
//!
//! * `args.rs` — the key=value grammar and validation against a command spec
//! * `registry.rs` — one entry per command (name, params, flags, formats,
//!   handler) plus `help`; adding a command is one entry and one handler
//! * `format.rs` — the shared table formatter (json/csv/tsv/md)
//! * `vault.rs` — `vault=` and working-directory vault resolution
//! * `cmd_*.rs` — handlers; `relocate/` (crate level) — link updates for move/rename
//!
//! Handlers return the text for stdout; nothing here prints except [`run_main`].
//! Exit codes: 0 ok, 1 failure/validation, 2 usage, 4 Writer is not running (the launcher keeps
//! its own).

pub mod args;
mod clipboard;
pub(crate) mod cmd_app;
pub(crate) mod cmd_bases;
pub(crate) mod cmd_dql;
mod cmd_files;
mod cmd_graph;
pub(crate) mod cmd_icons;
mod cmd_notes;
pub(crate) mod cmd_project;
mod cmd_query;
pub(crate) mod cmd_render;
mod cmd_skills;
mod cmd_stamps;
pub(crate) mod cmd_tasks;
pub mod format;
pub mod mcp;
pub mod registry;
mod shell_gate;
#[cfg(test)]
mod skill_doc;
pub mod vault;
pub mod versions;
pub mod writer_commands;

#[cfg(test)]
mod route_tests;
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;

pub use clipboard::{Clipboard, SystemClipboard};
pub use cmd_app::{AppLink, SocketLink};

use crate::features::HostKind;
use crate::index::{Index, IndexError};
use crate::vault_ops::{self, Confined, Seen, VaultOpError};
use crate::writer_cli::Launcher;
use std::cell::{OnceCell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub const EXIT_OK: u8 = 0;
pub const EXIT_FAIL: u8 = 1;
pub const EXIT_USAGE: u8 = 2;
/// A command that needs the running app and found none (`status`, `open`, `reveal`, `active`).
pub const EXIT_NOT_RUNNING: u8 = 4;

#[derive(Debug, Clone, PartialEq)]
pub enum CliError {
    /// Bad invocation (exit 2).
    Usage(String),
    /// The command ran and failed or the input was invalid (exit 1).
    Fail(String),
    /// The command needs the running app and there is none (exit 4).
    NotRunning,
}

impl CliError {
    pub fn fail(msg: impl Into<String>) -> CliError {
        CliError::Fail(msg.into())
    }

    /// The message, as printed after `writer: `.
    pub fn text(&self) -> &str {
        match self {
            CliError::Usage(m) | CliError::Fail(m) => m,
            CliError::NotRunning => NOT_RUNNING,
        }
    }
}

/// The one message for a list of problems a command found (a single one stays a plain line):
/// `3 problems:` and each on its own indented line. Every command that validates a whole input
/// (the drawing and chart specs) lists them this way.
pub fn problems_message(problems: &[String]) -> String {
    match problems {
        [one] => one.clone(),
        many => format!(
            "{} problems:\n{}",
            many.len(),
            many.iter()
                .map(|p| format!("  {p}"))
                .collect::<Vec<_>>()
                .join("\n")
        ),
    }
}

/// `1 box`, `2 boxes`.
pub fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Commits a command's rewrite of the file at `rel`, worked out from its text as `seen`: a failure
/// when another program saved it since, whose text stays. For a file that is no note (a chart, a
/// drawing): a note goes through `vault_ops::write_note`.
pub fn write_back(rel: &str, abs: &Path, text: &str, seen: &Seen) -> Result<(), CliError> {
    if vault_ops::write_bytes_if_unchanged(abs, text.as_bytes(), seen)? {
        return Ok(());
    }
    Err(CliError::fail(format!(
        "{rel} changed on disk while the command ran; run it again"
    )))
}

/// Creates a note at `first` (`vault_ops::create_note`), its path in the answer. `None` when
/// something is there, also when it appeared while the command ran.
pub fn create_note(ctx: &Ctx, first: &Confined, text: &str) -> Result<Option<String>, CliError> {
    let made = vault_ops::create_note(ctx.root()?, &first.rel, &first.abs, text)?;
    Ok(made.map(|_| first.rel.clone()))
}

/// [`create_note`] for a command that picks the name itself: the first free one of `first`. Numbered
/// from one, unlike the app's new notes: these are the names Obsidian's CLI gives, and a script
/// written for it finds them here (`SPECs/writer-cli-spec.md`, `create`).
pub fn create_note_numbered(ctx: &Ctx, first: &Confined, text: &str) -> Result<String, CliError> {
    let base = first.rel.strip_suffix(".md").unwrap_or(&first.rel);
    vault_ops::first_free(base, vault_ops::Numbering::FromOne, |name| {
        create_note(ctx, &ctx.confine(&format!("{name}.md"))?, text)
    })
}

/// What `writer` says when a command needs the app and none is running.
pub const NOT_RUNNING: &str = "Writer is not running";

impl From<VaultOpError> for CliError {
    fn from(e: VaultOpError) -> Self {
        CliError::Fail(e.to_string())
    }
}

impl From<IndexError> for CliError {
    fn from(e: IndexError) -> Self {
        if let IndexError::Sqlite(rusqlite::Error::SqliteFailure(f, _)) = &e {
            if matches!(
                f.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            ) {
                return CliError::Fail(
                    "the vault index is busy (the Writer app may be scanning this vault); try again in a moment".into(),
                );
            }
        }
        CliError::Fail(e.to_string())
    }
}

impl From<std::io::Error> for CliError {
    fn from(e: std::io::Error) -> Self {
        CliError::Fail(e.to_string())
    }
}

/// What the CLI needs from the outside world (injectable for tests).
pub struct Env {
    /// App data directory (index databases, recent workspaces); `None` uses
    /// `WRITER_INDEX_DIR` or the platform default.
    pub app_data_dir: Option<PathBuf>,
    pub clipboard: Box<dyn Clipboard>,
    /// The local time zone (the operating system's) for `now()` and every date in bases; an error
    /// when the system cannot tell it, which fails the commands that need it.
    pub zone: Result<crate::local_time::Zone, crate::local_time::ZoneError>,
    /// Starts the app for `open --launch`.
    pub launcher: Box<dyn Launcher>,
    /// How long `open --launch` waits for the app it started to open its socket.
    pub launch_wait: std::time::Duration,
    /// Standard input as text, for a verbatim parameter written `-`.
    pub read_stdin: fn() -> std::io::Result<String>,
    /// Is a person at a terminal (standard input and output both)? What a command meant for the
    /// vault's owner asks besides the environment's chat variables (`timestamps:migrate apply`).
    pub interactive: fn() -> bool,
    /// Who a call on behalf of an agent comes from, set once per process: by `writer mcp` for the
    /// life of the server, by [`run_main`] for a shell Writer started for a chat, by `writer tool`
    /// for a call of OpenCode's plugin. What an agent-only command (`CommandSpec::agent_only`) needs;
    /// empty in any other shell.
    pub mcp: std::sync::OnceLock<AgentCall>,
    /// How a handler asks the running app (`cmd_app::send`): the socket in the `writer` binary, a
    /// direct dispatcher in the app for the tools it serves in-process (ADR 2026-12-15).
    pub app: std::sync::Arc<dyn AppLink>,
    /// Where the handlers run: their own process, or inside the app ([`Runs`]).
    pub runs: Runs,
    /// Whose tools these are, the desktop's or a headless host's: a feature the host does not run
    /// serves no command and no tool there ([`feature_off`]).
    pub host: HostKind,
}

/// Where the CLI's handlers run (ADR 2026-12-15). The one fact a handler asks before it does
/// anything that is only right in a short-lived `writer` process of its own.
#[derive(Clone, Default)]
pub enum Runs {
    /// The `writer` binary's own process: processes start with no feature scope, the process may be
    /// hardened, and what the app would do when it is not running is done here.
    #[default]
    Process,
    /// Inside the running app, for one chat's in-process tool: processes start on `spawner` (the
    /// chat's scope, stopped with it), nothing changes the app's process as a whole, and what needs
    /// the app is asked of it and never done here instead.
    App {
        spawner: crate::features::scope::Spawner,
    },
}

/// The agent a call is made for (ADR 2026-12-02): which chat, and the key that proves it.
#[derive(Clone, Default)]
pub struct AgentCall {
    /// The Writer chat the process was started for (`WRITER_CHAT`); `None` for a call tied to a
    /// backend session instead.
    pub chat: Option<String>,
    /// The backend's own session id of a call of OpenCode's plugin (`writer tool session=<id>`):
    /// the app maps it to the chat. Never both this and `chat`.
    pub session: Option<String>,
    /// The id of the plugin tool call this process was started for (`writer tool call=<id>`, ADR
    /// 2026-12-02 D6): the app serves a session's call only while its own event stream shows that
    /// call running, once. `None` for every other caller.
    pub call: Option<String>,
    /// The key of the chat's capability (`WRITER_CHAT_KEY`, ADR 2026-12-02 D1): sent with the chat
    /// or session; the app refuses a chat-bound call whose key is not the chat's. `None` for a call
    /// the app serves in-process: it never leaves the app, its chat is where it arrived.
    pub key: Option<String>,
    /// The server is OpenCode's: the chat-bound commands are the plugin's tools, not served here.
    pub native_chat_bound: bool,
}

// the key is a secret: never printed
impl std::fmt::Debug for AgentCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentCall")
            .field("chat", &self.chat)
            .field("session", &self.session)
            .field("call", &self.call)
            .field("key", &self.key.as_ref().map(|_| "<set>"))
            .field("native_chat_bound", &self.native_chat_bound)
            .finish()
    }
}

/// The launcher of a tool that runs inside the app ([`Env::for_chat`]): the app is running, so a
/// command that would start it (`open launch=true`) is told so instead of starting a second one.
struct InsideTheApp;

impl Launcher for InsideTheApp {
    fn launch(&self, _: Option<&Path>) -> Result<(), crate::writer_cli::LaunchError> {
        Err(crate::writer_cli::LaunchError::AppNotFound(
            "the tool runs inside Writer, which cannot reach its own window here".into(),
        ))
    }
}

/// The variable Writer sets in the environment of the agent it starts (Claude) and of its MCP
/// server, with the chat's id: the agent's shell inherits it, so `writer` there reads it as the
/// call's chat. With [`CHAT_KEY_ENV`] it is the chat's capability.
pub const CHAT_ENV: &str = "WRITER_CHAT";
/// The key of the chat's capability (never logged, written to disk or put in the vault): one key
/// for the MCP server, another for the agent's shell, so the app tells the route from the key.
pub const CHAT_KEY_ENV: &str = "WRITER_CHAT_KEY";

/// Is `id` a chat id as Writer makes them (a UUID)? The one check: the server's wiring, the
/// environment and the CLI's own reading of `WRITER_CHAT` all use it.
pub fn is_chat_id(id: &str) -> bool {
    !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
}

impl AgentCall {
    /// The call a process makes from the variables it was given: the chat and its key (both, or no
    /// chat) and, for `writer mcp`, whether the backend serves the chat-bound tools itself. `vars`
    /// is the environment (`std::env::var` outside tests).
    pub fn from_vars(vars: impl Fn(&str) -> Option<String>, session: Option<String>) -> AgentCall {
        let key = vars(CHAT_KEY_ENV).filter(|k| !k.is_empty());
        let chat = vars(CHAT_ENV).filter(|c| is_chat_id(c));
        AgentCall {
            chat: chat.filter(|_| key.is_some() && session.is_none()),
            session: session.filter(|s| !s.is_empty()),
            call: None,
            key,
            native_chat_bound: vars(mcp::NATIVE_ENV).as_deref() == Some(mcp::NATIVE_CHAT_BOUND),
        }
    }

    /// This call, made for the plugin tool call `call` (an empty id is none).
    pub fn with_call(mut self, call: &str) -> AgentCall {
        self.call = Some(call.to_string()).filter(|c| !c.is_empty());
        self
    }

    /// [`AgentCall::from_vars`] over the process's environment.
    pub fn from_process(session: Option<String>) -> AgentCall {
        Self::from_vars(|k| std::env::var(k).ok(), session)
    }
}

fn system_interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

fn system_stdin() -> std::io::Result<String> {
    use std::io::Read;
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text)?;
    Ok(text)
}

/// Serialises tests that set `WRITER_INDEX_DIR` (process-global): the CLI device tests and
/// the index test share it.
#[cfg(test)]
pub(crate) static ENV_LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

impl Env {
    pub fn system() -> Env {
        Env {
            app_data_dir: None,
            clipboard: Box::new(SystemClipboard),
            zone: crate::local_time::Zone::system(),
            launcher: Box::new(crate::writer_cli::SystemLauncher),
            launch_wait: std::time::Duration::from_secs(20),
            read_stdin: system_stdin,
            interactive: system_interactive,
            mcp: std::sync::OnceLock::new(),
            app: std::sync::Arc::new(SocketLink),
            runs: Runs::Process,
            host: HostKind::running(),
        }
    }

    /// The environment of a `writer` process with these variables: a test's stand-in for a real child
    /// of the app or of a host. The settings are the child's while the guard lives.
    #[cfg(test)]
    pub(crate) fn for_child(
        vars: &[(String, String)],
    ) -> (Env, crate::settings_snapshot::ChildGuard) {
        let var = |k: &str| {
            let (_, v) = vars.iter().find(|(name, _)| name == k)?;
            Some(std::ffi::OsString::from(v))
        };
        let env = Env {
            host: match HostKind::is_child(var(crate::features::HOST_ENV).as_deref()) {
                true => HostKind::Host,
                false => HostKind::Desktop,
            },
            ..Env::for_tests(crate::index::cli_app_data_dir_from(&var).ok())
        };
        env.set_shell_call(AgentCall::from_vars(|k| var(k)?.into_string().ok(), None));
        (env, crate::settings_snapshot::ChildGuard::new(vars))
    }

    /// The environment of a test: no app data folder unless given, UTC, the system clipboard and
    /// launcher, no wait, empty standard input, the socket link, its own process. A test changes
    /// what it needs with `..Env::for_tests(..)`.
    #[cfg(test)]
    pub fn for_tests(app_data: Option<PathBuf>) -> Env {
        Env {
            app_data_dir: app_data,
            zone: Ok(crate::local_time::Zone::UTC),
            launch_wait: std::time::Duration::ZERO,
            read_stdin: || Ok(String::new()),
            interactive: || true,
            ..Env::system()
        }
    }

    /// The local time zone, or the failure to read it.
    pub fn zone(&self) -> Result<crate::local_time::Zone, CliError> {
        self.zone.clone().map_err(|e| CliError::fail(e.to_string()))
    }

    /// The wall clock in the local time zone.
    pub fn clock(&self) -> Result<crate::bases::context::SystemClock, CliError> {
        Ok(crate::bases::context::SystemClock { zone: self.zone()? })
    }

    /// The call every command of an agent's shell is made for, from what the shell was given: a
    /// chat Writer started it for, or a backend that serves the chat-bound tools itself. Nothing in
    /// any other shell.
    fn set_shell_call(&self, call: AgentCall) {
        if call.chat.is_some() || call.native_chat_bound {
            let _ = self.mcp.set(call);
        }
    }

    /// Do the handlers run inside the app ([`Runs::App`])?
    pub fn in_app(&self) -> bool {
        matches!(self.runs, Runs::App { .. })
    }

    /// Is this an agent's process on a server, which does not see the host's own folder?
    fn outside_the_host(&self) -> bool {
        self.host == HostKind::Host && !self.in_app()
    }

    /// Is this the `writer mcp` Writer gave a backend, rather than a shell?
    fn is_backends_server(&self) -> bool {
        self.mcp.get().is_some_and(|m| m.native_chat_bound)
    }

    /// What a handler starts its threads and processes on: the chat's scope inside the app, none in
    /// the `writer` process.
    pub fn spawner(&self) -> crate::features::scope::Spawner {
        match &self.runs {
            Runs::Process => crate::features::scope::Spawner::detached(),
            Runs::App { spawner } => spawner.clone(),
        }
    }

    /// The environment of one in-process tool call of the chat `chat` (ADR 2026-12-15): built from
    /// values, never from the process environment (the app serves every vault and chat). `app_data`
    /// is Writer's app data folder, `spawner` the chat's scope, `app` the app's direct dispatcher
    /// for this chat. Standard input is not offered (a tool's arguments are its input), and the app
    /// is never started again from inside it.
    pub fn for_chat(
        app_data: PathBuf,
        chat: &str,
        spawner: crate::features::scope::Spawner,
        app: std::sync::Arc<dyn AppLink>,
    ) -> Env {
        let env = Env::in_the_app(app_data, spawner, app);
        let _ = env.mcp.set(AgentCall {
            chat: Some(chat.to_string()),
            ..AgentCall::default()
        });
        env
    }

    /// [`Env::for_chat`] for a call that is of no chat.
    pub fn in_the_app(
        app_data: PathBuf,
        spawner: crate::features::scope::Spawner,
        app: std::sync::Arc<dyn AppLink>,
    ) -> Env {
        Env {
            app_data_dir: Some(app_data),
            runs: Runs::App { spawner },
            launcher: Box::new(InsideTheApp),
            read_stdin: || {
                Err(std::io::Error::other(
                    "standard input is not available here",
                ))
            },
            app,
            ..Env::system()
        }
    }

    pub fn data_dir(&self) -> Result<PathBuf, CliError> {
        match &self.app_data_dir {
            Some(d) => Ok(d.clone()),
            None => crate::index::cli_app_data_dir().map_err(CliError::Fail),
        }
    }

    /// This process's device id, read from the app data folder ([`Self::data_dir`], so
    /// `WRITER_INDEX_DIR` or the platform default when no folder was injected): what `writer
    /// move`/`rename`, `writer title` and `writer project:archive` act as. Reading never mints
    /// an id.
    pub fn device_id(&self) -> Option<String> {
        self.data_dir()
            .ok()
            .and_then(|d| crate::device::existing_id(&d))
    }
}

/// A resolved `file=` / `path=` target.
#[derive(Debug, Clone)]
pub struct Target {
    pub rel: String,
    pub abs: PathBuf,
}

/// Per-invocation context: the vault (resolved lazily, so `help`, `version`
/// and `vaults` need none) and the index (opened and refreshed on first use).
pub struct Ctx<'a> {
    pub env: &'a Env,
    cwd: PathBuf,
    vault_spec: Option<String>,
    root: OnceCell<PathBuf>,
    index: OnceCell<Arc<Index>>,
    warnings: RefCell<Vec<String>>,
    media: RefCell<Vec<Media>>,
    failure_output: RefCell<String>,
}

impl<'a> Ctx<'a> {
    pub fn new(env: &'a Env, cwd: &Path, vault_spec: Option<String>) -> Ctx<'a> {
        Ctx {
            env,
            cwd: cwd.to_path_buf(),
            vault_spec,
            root: OnceCell::new(),
            index: OnceCell::new(),
            warnings: RefCell::new(Vec::new()),
            media: RefCell::new(Vec::new()),
            failure_output: RefCell::new(String::new()),
        }
    }

    /// The working directory the vault is resolved from when no `vault=` was given.
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    pub fn root(&self) -> Result<&Path, CliError> {
        if let Some(r) = self.root.get() {
            return Ok(r);
        }
        let dir = match &self.env.app_data_dir {
            Some(d) => Some(d.clone()),
            None if self.vault_spec.is_some() => crate::index::cli_app_data_dir().ok(),
            None => None,
        };
        let r = match self.vault_spec.as_deref() {
            Some(spec) => vault::resolve_vault(Some(spec), &self.cwd, dir.as_deref()),
            None => vault::default_vault(std::env::var_os(vault::VAULT_ENV).as_deref(), &self.cwd),
        }
        .map_err(CliError::Fail)?;
        Ok(self.root.get_or_init(|| r))
    }

    pub fn index(&self) -> Result<&Arc<Index>, CliError> {
        if let Some(i) = self.index.get() {
            return Ok(i);
        }
        let root = self.root()?;
        let dir = self.env.app_data_dir.clone();
        let index = Index::open_for_cli(root, dir.as_deref()).map_err(CliError::from)?;
        Ok(self.index.get_or_init(|| Arc::new(index)))
    }

    /// The folder a search or listing leaves out (`crate::archive`; the core
    /// setting `files.archive-folder`, `archive::cli_setting`), unless the call passed `archived` or its explicit
    /// `scope` folder (`path=`, `folder=`) is inside it.
    pub fn exclude_folder(
        &self,
        args: &args::Args,
        scope: Option<&str>,
    ) -> Result<Option<String>, CliError> {
        if args.flag("archived") {
            return Ok(None);
        }
        Ok(crate::archive::scoped(
            crate::archive::folder(
                self.root()?,
                crate::archive::cli_setting(self.env.data_dir().ok().as_deref()).as_deref(),
            ),
            scope,
        ))
    }

    /// A note for stderr (never stdout).
    pub fn warn(&self, msg: impl Into<String>) {
        self.warnings.borrow_mut().push(msg.into());
    }

    /// A part of the result that is not text (an image, a file's bytes): carried beside the
    /// handler's text where the route can ([`Outcome::media`]), never part of stdout.
    pub fn push_media(&self, media: Media) {
        self.media.borrow_mut().push(media);
    }

    pub fn take_media(&self) -> Vec<Media> {
        std::mem::take(&mut self.media.borrow_mut())
    }

    /// What a command that fails still prints on stdout (a list of paths the failure message must
    /// not carry: the message reaches the log file, stdout does not).
    pub fn set_failure_output(&self, text: String) {
        *self.failure_output.borrow_mut() = text;
    }

    pub fn take_failure_output(&self) -> String {
        std::mem::take(&mut self.failure_output.borrow_mut())
    }

    pub fn take_warnings(&self) -> Vec<String> {
        std::mem::take(&mut self.warnings.borrow_mut())
    }

    pub fn confine(&self, input: &str) -> Result<Confined, CliError> {
        Ok(vault_ops::confine(self.root()?, input)?)
    }

    /// `path=` (exact) or `file=` (wikilink-style) -> an existing file.
    /// `None` when neither is given.
    pub fn target_opt(&self, args: &args::Args) -> Result<Option<Target>, CliError> {
        if args.flag("active") {
            return Err(CliError::Usage(
                "the active flag is not available in the Writer CLI (it has no active file); use file= or path=".into(),
            ));
        }
        match (args.get("file"), args.get("path")) {
            (Some(_), Some(_)) => Err(CliError::Usage(
                "give either file=<name> or path=<path>, not both".into(),
            )),
            (None, None) => Ok(None),
            (None, Some(p)) => {
                let c = self.confine(p)?;
                if !c.abs.is_file() {
                    return Err(CliError::fail(format!("file not found: {}", c.rel)));
                }
                Ok(Some(Target {
                    rel: c.rel,
                    abs: c.abs,
                }))
            }
            (Some(name), None) => {
                let rel = self
                    .index()?
                    .resolve_link("", name)?
                    .ok_or_else(|| CliError::fail(format!("file not found: {name}")))?;
                let c = self.confine(&rel)?;
                if !c.abs.is_file() {
                    return Err(CliError::fail(format!("file not found: {rel}")));
                }
                Ok(Some(Target {
                    rel: c.rel,
                    abs: c.abs,
                }))
            }
        }
    }

    pub fn target(&self, args: &args::Args) -> Result<Target, CliError> {
        self.target_opt(args)?.ok_or_else(|| {
            CliError::Usage(
                "specify file=<name> or path=<path> (the Writer CLI has no active file)".into(),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub code: u8,
    pub stdout: String,
    pub stderr: String,
    /// The parts of the result that are not text, after the text (`Ctx::push_media`): the MCP
    /// server carries them as `image` and embedded `resource` content (`cli::mcp`); a terminal or a
    /// route that can only carry text (OpenCode's plugin tool) shows the handler's text alone,
    /// which says what the part was.
    pub media: Vec<Media>,
}

/// A part of a tool's result that is not text, as MCP carries it (spec 2025-06-18, tool results).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Media {
    /// An image the model sees (`type: "image"`).
    Image { mime: String, base64: String },
    /// A file's bytes as an embedded resource (`type: "resource"`, a `blob`), its `uri` a name for
    /// it, never a real path.
    Resource {
        uri: String,
        mime: String,
        base64: String,
    },
}

fn usage_outcome(msg: &str, hint: Option<&str>) -> Outcome {
    let mut stderr = format!("writer: {msg}\n");
    if let Some(h) = hint {
        stderr.push_str(&format!("Run `writer help {h}` for usage.\n"));
    }
    Outcome {
        code: EXIT_USAGE,
        stdout: String::new(),
        stderr,
        media: Vec::new(),
    }
}

/// Should the launcher hand this argv (without the program name) to the
/// parity CLI? `vault=` first, or a known command name.
pub fn is_parity_invocation(args: &[String]) -> bool {
    let Some(first) = args.first() else {
        return false;
    };
    first.starts_with("vault=")
        || registry::find(first).is_some()
        || registry::removed(first).is_some()
        || registry::app_control(first)
}

/// Why a command of a built-in feature cannot run: this host does not run the feature (spec 2.2),
/// or the feature's switch (`features.<id>.enabled` in the app's global settings) is off. `None`
/// for core commands and for a feature that is on. The one gate for every feature's CLI commands
/// (`CommandSpec::feature`) on every route (a shell, the MCP server, the tools served in the app),
/// then the command's own extra condition (`CommandSpec::gate`).
pub(crate) fn feature_off(spec: &registry::CommandSpec, env: &Env) -> Option<String> {
    // an agent child of a host that cannot read the host's settings runs nothing, a core command
    // included: they are not the defaults
    if let Some(why) = crate::settings_snapshot::unreadable() {
        return Some(format!("{}: {why}", spec.name));
    }
    if let Some(id) = spec.feature {
        match crate::features::cli_off(env.data_dir().ok().as_deref(), id, env.host) {
            Some(crate::features::Off::NotHere(host)) => {
                return Some(format!(
                    "{}: the {id} feature {}",
                    spec.name,
                    match host {
                        HostKind::Host => "does not run on a Writer server",
                        HostKind::Desktop => "runs only on a Writer server",
                    }
                ));
            }
            Some(crate::features::Off::Itself) => {
                return Some(format!(
                    "{}: the {id} feature is turned off (features.{id}.enabled); {}",
                    spec.name,
                    env.host.turn_on("it", "Features")
                ));
            }
            // a nested feature (ADR 2026-12-02) lives only while its parent does
            Some(crate::features::Off::WithParent(parent)) => {
                return Some(format!(
                    "{}: the {id} feature is turned off with {parent}; {}",
                    spec.name,
                    env.host.turn_on(&parent, "Features")
                ));
            }
            None => {}
        }
    }
    // the `writer mcp` of a backend offers them: it has the server run them (`mcp::call_result`)
    if !env.is_backends_server() {
        if let Some(why) = only_in_the_host(spec, env) {
            return Some(why);
        }
    }
    spec.gate.and_then(|gate| gate(env))
}

/// Why this process cannot run `spec` itself, whatever it says it is: what the command works on is
/// in the server's own folder (`CommandSpec::in_host`).
fn only_in_the_host(spec: &registry::CommandSpec, env: &Env) -> Option<String> {
    (spec.in_host.is_some() && env.outside_the_host()).then(|| {
        format!(
            "{}: only the server can run it; use Writer's tools for this",
            spec.name
        )
    })
}

/// Run one invocation. `argv` excludes the program name.
pub fn execute(argv: &[String], cwd: &Path, env: &Env) -> Outcome {
    match args::parse(argv) {
        Ok(inv) => execute_invocation(&inv, cwd, env),
        Err(e) => usage_outcome(e.text(), None),
    }
}

/// Run one parsed invocation: the part of [`execute`] after the grammar, so a caller that already
/// holds the command, parameters and flags (the MCP server, `mcp.rs`) reaches the same
/// validation, feature gate and handler without writing them as text first.
pub fn execute_invocation(inv: &args::Invocation, cwd: &Path, env: &Env) -> Outcome {
    if registry::app_control(&inv.command) {
        return Outcome {
            code: EXIT_USAGE,
            stdout: String::new(),
            stderr: format!("Not available in the Writer CLI: {}\n", inv.command),
            media: Vec::new(),
        };
    }
    if let Some(f) = inv.flags.iter().find(|f| *f == "active" || *f == "daily") {
        return Outcome {
            code: EXIT_USAGE,
            stdout: String::new(),
            stderr: format!(
                "Not available in the Writer CLI: the {f} flag (it has no active file or daily note); use file= or path=\n"
            ),
            media: Vec::new(),
        };
    }
    let Some(spec) = registry::find(&inv.command) else {
        if let Some(replacement) = registry::removed(&inv.command) {
            return usage_outcome(&registry::removed_message(&inv.command, replacement), None);
        }
        return usage_outcome(&format!("unknown command \"{}\"", inv.command), Some(""));
    };
    if inv.help {
        return Outcome {
            code: EXIT_OK,
            stdout: registry::help_for(spec, env),
            stderr: String::new(),
            media: Vec::new(),
        };
    }
    if spec.agent_only && env.mcp.get().is_none() {
        return usage_outcome(
            &format!(
                "{} is a tool of Writer's agent, not a command for a person: it works in the shell of a Writer chat, where WRITER_CHAT and WRITER_CHAT_KEY are set",
                spec.name
            ),
            None,
        );
    }
    let parsed = match args::validate(inv, spec) {
        Ok(a) => a,
        Err(e) => return usage_outcome(e.text(), Some(spec.name)),
    };
    if let Some(message) = feature_off(spec, env).or_else(|| only_in_the_host(spec, env)) {
        return Outcome {
            code: EXIT_FAIL,
            stdout: String::new(),
            stderr: format!("writer: {message}\n"),
            media: Vec::new(),
        };
    }
    let ctx = Ctx::new(env, cwd, inv.vault.clone());
    let result = resolve_verbatim_inputs(&ctx, inv.stdin_allowed, spec, parsed)
        .and_then(|parsed| (spec.run)(&ctx, &parsed, spec));
    let mut stderr: String = ctx
        .take_warnings()
        .into_iter()
        .map(|w| format!("writer: {w}\n"))
        .collect();
    match result {
        Ok(stdout) => {
            if inv.copy {
                if let Err(e) = env.clipboard.copy(&stdout) {
                    stderr.push_str(&format!("writer: {e}\n"));
                    return Outcome {
                        code: EXIT_FAIL,
                        stdout,
                        stderr,
                        media: Vec::new(),
                    };
                }
            }
            Outcome {
                code: EXIT_OK,
                stdout,
                stderr,
                media: ctx.take_media(),
            }
        }
        Err(CliError::Usage(m)) => {
            let mut o = usage_outcome(&m, Some(spec.name));
            o.stderr = format!("{stderr}{}", o.stderr);
            o
        }
        Err(e @ (CliError::Fail(_) | CliError::NotRunning)) => {
            stderr.push_str(&format!("writer: {}\n", e.text()));
            Outcome {
                code: if e == CliError::NotRunning {
                    EXIT_NOT_RUNNING
                } else {
                    EXIT_FAIL
                },
                stdout: ctx.take_failure_output(),
                stderr,
                media: Vec::new(),
            }
        }
    }
}

/// What a verbatim parameter's value stands for instead of itself.
#[derive(Debug, PartialEq, Eq)]
pub enum Reference<'a> {
    /// `-`: standard input.
    Stdin,
    /// `@<vault file>`: that file's text (one line only).
    File(&'a str),
}

/// Does the value stand for standard input or a file (`code=-`, `code=@a.py`)? The one reading,
/// used by [`resolve_verbatim_inputs`] and by the shell gate, which must never hand a script's text
/// to the CLI in a shape that would be read as one.
pub fn verbatim_reference(value: &str) -> Option<Reference<'_>> {
    if value == "-" {
        return Some(Reference::Stdin);
    }
    value
        .strip_prefix('@')
        .filter(|p| !p.trim_end().contains('\n'))
        .map(Reference::File)
}

/// The verbatim parameters (JSON, scripts) of `spec` given as `@<vault file>` (read through the vault confinement:
/// never outside the vault, never `.obsidian`) or `-` (standard input, command line only) become
/// the text they name. A JSON document never starts with `@` or is a lone `-`, and neither does a
/// script a model writes (a decorator on a first line has more lines after it, so it is never read as a file name).
fn resolve_verbatim_inputs(
    ctx: &Ctx,
    stdin_allowed: bool,
    spec: &registry::CommandSpec,
    mut args: args::Args,
) -> Result<args::Args, CliError> {
    // standard input is read once: two parameters given as `-` would get it and nothing
    let from_stdin: Vec<&str> = spec
        .params
        .iter()
        .filter(|p| p.verbatim)
        .filter(|p| {
            matches!(
                args.get(p.name).and_then(verbatim_reference),
                Some(Reference::Stdin)
            )
        })
        .map(|p| p.name)
        .collect();
    if from_stdin.len() > 1 {
        return Err(CliError::Usage(format!(
            "only one parameter can be read from standard input, not {}: give the others inline or as =@<file>",
            from_stdin
                .iter()
                .map(|n| format!("{n}=-"))
                .collect::<Vec<_>>()
                .join(" and ")
        )));
    }
    for param in spec.params.iter().filter(|p| p.verbatim) {
        let Some(value) = args.get(param.name) else {
            continue;
        };
        let text = match verbatim_reference(value) {
            Some(Reference::Stdin) => {
                if !stdin_allowed {
                    return Err(CliError::Usage(format!(
                        "{}=- (standard input) is not available here; give the text itself or {}=@<file>",
                        param.name, param.name
                    )));
                }
                (ctx.env.read_stdin)()?
            }
            Some(Reference::File(path)) => {
                let c = ctx.confine(path.trim())?;
                if !c.abs.is_file() {
                    return Err(CliError::fail(format!("{}: no such file", c.rel)));
                }
                vault_ops::read_text(&c.abs)?
            }
            None => continue,
        };
        args.set(param.name, text);
    }
    Ok(args)
}

/// What a failed run logs: the command name and the exit code, and for any other command the first
/// of its error text. One rule: a command whose error line can quote what the agent passed (a
/// script, a secret's name, a reason) logs no text: `tool`, `mcp`, every chat-bound command and
/// every command with a verbatim parameter (program text or JSON, like `run_python`).
fn failure_line(command: Option<&str>, out: &Outcome) -> String {
    let command = command.unwrap_or("");
    let quiet = matches!(command, "tool" | "mcp")
        || registry::find(command).is_some_and(|spec| {
            spec.chat_bound() || spec.params.iter().any(|p| p.verbatim || p.literal)
        });
    if quiet {
        format!("writer {command} failed (exit {})", out.code)
    } else {
        format!(
            "writer {command} failed: {}",
            crate::logging::truncated(out.stderr.trim(), 500)
        )
    }
}

/// Binary entry: run, write stdout/stderr, return the exit code.
pub fn run_main(argv: &[String], cwd: &Path) -> u8 {
    use std::io::Write;
    let env = Env::system();
    // A shell Writer started for a chat names it, with its key: the agent-only commands reach that
    // chat (`writer mcp` and `writer tool` read the same variables themselves, in `cli::mcp`)
    let command_name = argv.iter().find(|a| !a.contains('=')).map(String::as_str);
    if command_name != Some("mcp") && command_name != Some("tool") {
        env.set_shell_call(AgentCall::from_process(None));
    }
    // This process is the CLI: it has no stamper and leaves the index's stamp policy to the app.
    crate::note_stamp::set_headless();
    // The CLI process has no settings layer: the code-files switch comes from the config file.
    if let Ok(dir) = env.data_dir() {
        crate::features::apply_for_cli(&dir);
    }
    let out = execute(argv, cwd, &env);
    if out.code != 0 {
        tracing::error!(
            target: "cli",
            command = command_name.unwrap_or(""),
            exit_code = out.code,
            "{}",
            failure_line(command_name, &out)
        );
    }
    let _ = std::io::stdout().write_all(out.stdout.as_bytes());
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().write_all(out.stderr.as_bytes());
    out.code
}
