//! The allowlisted commands the socket accepts: one table, not a `match` per case. The core
//! commands are in [`super::commands`]; a built-in feature adds its own through
//! `Feature::ipc_commands`, and [`Registry`] is the union of the two for the features that are
//! running. A name outside the registry is refused, so no feature (and no request) can reach code
//! that was not put in the table on purpose.

use super::host::{BoxFuture, Host};
use super::protocol::{ErrorCode, IpcError, DEFAULT_COMMAND_TIMEOUT};
use crate::vault_ops::{self, Confined};
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

/// What a shell call is told while the agent's MCP server is still connecting (the route is not
/// decided yet; the tool will be there in a moment).
pub const TOOLS_STARTING: &str = "Writer's tools are still starting; try again in a moment.";

/// What a plugin call is told when it matches no running tool call of its session (D6): not a
/// wrong key, so the model can try again.
pub const PLUGIN_CALL_UNMATCHED: &str =
    "Writer could not match this call to a running tool call; try again";

/// How a command relates to the `vault` field of the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VaultRule {
    /// The vault is optional; when given it is resolved and reported as open or not.
    Optional,
    /// The vault is required and must be open in Writer.
    MustBeOpen,
    /// The vault is required; the command opens its window when it is closed.
    OpensIt,
}

/// The vault a request named: canonical root, and whether Writer has it open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vault {
    pub root: PathBuf,
    pub open: bool,
}

/// Everything a handler gets. Arguments are untrusted JSON; the accessors validate.
pub struct Call {
    pub host: Arc<dyn Host>,
    pub vault: Option<Vault>,
    pub args: Map<String, Value>,
    /// The socket command being run (the registry's own entry, never the client's string).
    pub command: &'static IpcCommand,
    /// Who made the call: a process on the socket, or a tool the app serves in-process.
    pub origin: Origin,
}

/// Where a call came from: told by the path it took, never by an argument (a socket client owns
/// its arguments).
#[derive(Clone)]
pub enum Origin {
    /// The process on the other end of the socket (`super::peer`).
    Socket(super::peer::Peer),
    /// A tool the app serves to a chat in-process (ADR 2026-12-15): the call never left the app,
    /// so its chat is the one whose channel carried it, with no key and no peer to prove.
    InApp(InAppCaller),
}

impl From<super::peer::Peer> for Origin {
    fn from(peer: super::peer::Peer) -> Self {
        Origin::Socket(peer)
    }
}

/// The chat an in-process call is for, and the backend's id of the tool call that made it (the
/// pane's row), when the backend said it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InAppCaller {
    pub chat: String,
    pub tool_call: Option<String>,
}

/// What [`Call::chat_routed`] resolved: the chat, the route the call's key opened, and the tool
/// call that makes the request.
pub struct Routed {
    pub chat: Arc<dyn super::host::ChatHandle>,
    pub route: super::ToolRoute,
    /// The id of the pane's row for the call, when the route binds one (OpenCode's plugin tool,
    /// checked against the app's own stream: the synthetic id of a Code Mode inner call, the
    /// part's own otherwise; Claude's in-process tool, the tool-use id the CLI sent with it), so a
    /// card the call raises names its exact row. `None` on the other routes: their card is shown by
    /// what the pane can tell.
    pub tool_call: Option<String>,
}

impl Call {
    /// The vault of a command whose [`VaultRule`] guarantees one.
    pub fn vault(&self) -> Result<&Vault, IpcError> {
        self.vault
            .as_ref()
            .ok_or_else(|| IpcError::new(ErrorCode::InvalidArgs, "this command needs a vault"))
    }

    /// The chat a request is for, or why it cannot be told. The request names the chat (`chat`:
    /// Claude's MCP server and shell) or its backend session (`session`: OpenCode's plugin tool) and
    /// carries the chat's key (`chat_key`): a request with neither, an id that has no live agent, an
    /// id of another vault or a key that is not that chat's is refused the same way, so a chat id
    /// read from the vault's files opens nothing (ADR 2026-12-02, D1). The route is told from the
    /// key, never from a flag of the client: the shell's key opens the chat only while its MCP
    /// server is not connected. The key is also only a second factor (D5): the call must come
    /// from the process tree of the chat's own backend, by the process the route belongs to
    /// (`super::peer`), so a key that was read from a file or an environment is no use elsewhere.
    pub fn chat(&self) -> Result<Arc<dyn super::host::ChatHandle>, IpcError> {
        self.chat_routed().map(|routed| routed.chat)
    }

    /// [`Call::chat`] with the route the call's key opened, for a command whose approval depends on
    /// it (a standing "Always allow" never covers the shell route), and the tool call a card it
    /// raises is shown under ([`Routed`]).
    pub fn chat_routed(&self) -> Result<Routed, IpcError> {
        let vault = self.vault()?.root.clone();
        let refused = |why| IpcError::new(ErrorCode::NotFound, super::no_running_agent(why));
        let peer = match &self.origin {
            Origin::Socket(peer) => peer,
            // the app's own tool for a chat: the chat whose channel carried the call, the agent's
            // route, still of its vault
            Origin::InApp(caller) => {
                let chat = self
                    .host
                    .chat(&caller.chat)
                    .ok_or_else(|| refused("the chat id names no live chat"))?;
                if chat.root() != vault {
                    return Err(IpcError::new(
                        ErrorCode::NotFound,
                        "this chat belongs to another vault",
                    ));
                }
                return Ok(Routed {
                    chat,
                    route: super::ToolRoute::Agent,
                    tool_call: caller.tool_call.clone(),
                });
            }
        };
        let key = self
            .str_arg(super::CHAT_KEY_ARG)?
            .filter(|k| !k.is_empty())
            .ok_or_else(|| refused("no chat key"))?;
        let session = self.str_arg(super::SESSION_ARG)?.filter(|s| !s.is_empty());
        let chat = match (self.str_arg("chat")?.filter(|c| !c.is_empty()), session) {
            (Some(id), None) => self
                .host
                .chat(id)
                .ok_or_else(|| refused("the chat id names no live chat"))?,
            (None, Some(session)) => self
                .host
                .chat_for_session(session)
                .ok_or_else(|| refused("the session names no live chat"))?,
            _ => return Err(refused("the request names no chat")),
        };
        let route = chat
            .route_of_key(key)
            .ok_or_else(|| refused("the key is not that chat's"))?;
        // the process: the same words as a wrong key, so the client learns nothing; the log says
        if !peer
            .allowed(chat.backend_pid(), chat.agent_levels())
            .permits(route)
        {
            return Err(refused("the call is not from the chat's process tree"));
        }
        if chat.root() != vault {
            return Err(IpcError::new(
                ErrorCode::NotFound,
                "this chat belongs to another vault",
            ));
        }
        // one route at a time: a command typed in the shell while the agent has Writer's tools
        if route == super::ToolRoute::Shell && !chat.shell_route_open() {
            if chat.tools_starting() {
                return Err(IpcError::new(ErrorCode::Unavailable, TOOLS_STARTING));
            }
            return Err(IpcError::new(
                ErrorCode::Unavailable,
                "Writer's tools are available to you as tools in this chat: call the tool, not the writer command",
            ));
        }
        // a plugin call (the shared server of a backend: one process runs every chat, and its own
        // shell is a launcher child of it too) is also bound to a tool call the app SAW running
        // for that session, and spent: the last check, so a refused call spends nothing (D6)
        let mut tool_call = None;
        if let Some(session) = session {
            let call = self
                .str_arg(super::CALL_ARG)?
                .filter(|c| !c.is_empty())
                .ok_or_else(|| refused("the plugin call is unnamed"))?;
            // what the call IS, recomputed here from the request's own command and arguments (a
            // client's claim decides nothing): the part's tool and input must give the same
            let matched = super::call_digest::digest_of_request(self.command, &self.args);
            tool_call = matched
                .and_then(|(tool, digest)| chat.serve_plugin_call(session, call, tool, &digest));
            if tool_call.is_none() {
                // its own words: the plugin's tool fails with them and the model may try again
                // (a call the stream did not show, or not yet; the backend logs it)
                return Err(IpcError::new(ErrorCode::Unavailable, PLUGIN_CALL_UNMATCHED));
            }
        }
        Ok(Routed {
            chat,
            route,
            tool_call,
        })
    }

    /// Refuse an argument the command does not take.
    pub fn only_args(&self, allowed: &[&str]) -> Result<(), IpcError> {
        // the reserved arguments belong to every command (`Call::chat` reads them)
        let reserved = [super::CHAT_KEY_ARG, super::SESSION_ARG, super::CALL_ARG];
        match self
            .args
            .keys()
            .find(|k| !allowed.contains(&k.as_str()) && !reserved.contains(&k.as_str()))
        {
            Some(k) => Err(IpcError::invalid_args(format!("unknown argument {k}"))),
            None => Ok(()),
        }
    }

    pub fn str_arg(&self, key: &str) -> Result<Option<&str>, IpcError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s)),
            Some(_) => Err(IpcError::invalid_args(format!("{key} must be a string"))),
        }
    }

    pub fn require_str(&self, key: &str) -> Result<&str, IpcError> {
        self.str_arg(key)?
            .ok_or_else(|| IpcError::invalid_args(format!("{key} is required")))
    }

    pub fn bool_arg(&self, key: &str) -> Result<bool, IpcError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(IpcError::invalid_args(format!(
                "{key} must be true or false"
            ))),
        }
    }

    /// A 1-based line number.
    pub fn line_arg(&self, key: &str) -> Result<Option<u64>, IpcError> {
        match self.args.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => match v.as_u64() {
                Some(n) if n >= 1 => Ok(Some(n)),
                _ => Err(IpcError::invalid_args(format!(
                    "{key} must be a whole number from 1"
                ))),
            },
        }
    }

    /// The vault-relative path in `key`, confined to the vault by `vault_ops::confine` (no `..`,
    /// no absolute path outside, no symlink out, no `.obsidian`/`.git`) and required to exist
    /// (and to be a file when `file_only`). The one confinement every path argument goes through;
    /// it touches the disk, so it runs on the blocking pool.
    pub async fn confine_existing(&self, key: &str, file_only: bool) -> Result<Confined, IpcError> {
        let root = self.vault()?.root.clone();
        let input = self.require_str(key)?.to_string();
        tokio::task::spawn_blocking(move || {
            let c = vault_ops::confine(&root, &input)?;
            let ok = if file_only {
                c.abs.is_file()
            } else {
                c.abs.exists()
            };
            if ok {
                Ok(c)
            } else {
                Err(IpcError::new(
                    ErrorCode::NotFound,
                    format!("not found: {}", c.rel),
                ))
            }
        })
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the check did not finish"))?
    }
}

pub type Handler = fn(Call) -> BoxFuture<'static, Result<Value, IpcError>>;

/// One command of the allowlist.
#[derive(Debug)]
pub struct IpcCommand {
    pub name: &'static str,
    pub vault: VaultRule,
    /// The server's deadline and the client's wait.
    pub timeout: Duration,
    /// The built-in feature that contributes it (`Feature::ipc_commands`); while that feature is
    /// off or failed the command answers `feature_off`. `None` for the core commands.
    pub feature: Option<&'static str>,
    /// The chat-bound tools of the agent that end in this command, each with the arguments it
    /// forwards: what the app recomputes a plugin call's digest from (ADR 2026-12-02 D6, G1). The
    /// feature that declares the command declares this; core only reads it. Empty for any other.
    pub tools: &'static [ToolBinding],
    pub run: Handler,
}

/// How a tool's argument texts canonicalize before digesting (see ToolBinding::canonical).
pub type CanonicalDigest = fn(&std::collections::BTreeMap<String, String>) -> Value;

/// What one chat-bound tool is, as the socket command it ends in sees it.
#[derive(Debug)]
pub struct ToolBinding {
    /// The tool's name without the plugin's namespace.
    pub tool: &'static str,
    /// For a command shared by several tools: the value of the request's `tool` argument.
    pub selector: Option<&'static str>,
    /// The tool's arguments the command forwards, in a fixed order.
    pub keys: &'static [&'static str],
    /// What the command does to an argument's text before using it (trimming a name, ordering a
    /// list of names), applied to both sides of the comparison: `identity` when nothing.
    pub normalize: fn(&str, String) -> String,
    /// How the call arguments canonicalize before digesting, for a tool whose several forms
    /// mean the same call (ask_user_for_secret name form vs secrets list): given the argument
    /// texts present, the value to digest. None: the texts as normalized fields.
    pub canonical: Option<CanonicalDigest>,
}

/// [`ToolBinding::normalize`] for a command that uses its arguments as they are.
pub fn identity(_key: &str, text: String) -> String {
    text
}

impl IpcCommand {
    pub const fn core(name: &'static str, vault: VaultRule, run: Handler) -> Self {
        Self {
            name,
            vault,
            timeout: DEFAULT_COMMAND_TIMEOUT,
            feature: None,
            tools: &[],
            run,
        }
    }
}

/// Box a handler's future (a closure `|c| boxed(open(c))` is a `Handler`).
pub fn boxed<F>(f: F) -> BoxFuture<'static, F::Output>
where
    F: std::future::Future + Send + 'static,
{
    Box::pin(f)
}

/// The commands the server answers: the core table plus what the running features contributed.
pub struct Registry {
    commands: Vec<&'static IpcCommand>,
}

impl Registry {
    /// The core commands followed by `contributed`. A contributed name that is already taken
    /// is dropped and logged: a feature cannot replace a core command or another feature's.
    pub fn new(contributed: impl IntoIterator<Item = &'static IpcCommand>) -> Self {
        let mut commands: Vec<&'static IpcCommand> = super::commands::CORE.iter().collect();
        for c in contributed {
            if commands.iter().any(|k| k.name == c.name) {
                log::error!(
                    "ipc command {} is already taken; the duplicate is ignored",
                    c.name
                );
            } else {
                commands.push(c);
            }
        }
        Self { commands }
    }

    /// Every command, core first.
    pub fn commands(&self) -> impl Iterator<Item = &'static IpcCommand> + '_ {
        self.commands.iter().copied()
    }

    pub fn find(&self, name: &str) -> Option<&'static IpcCommand> {
        self.commands.iter().find(|c| c.name == name).copied()
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.commands.iter().map(|c| c.name).collect()
    }
}

/// The client's wait for `name`: the command's own timeout when some registered feature or the
/// core knows it, the default otherwise (the app answers `unknown_command` at once).
pub fn client_timeout(name: &str) -> Duration {
    Registry::new(crate::features::ipc_commands())
        .find(name)
        .map_or(DEFAULT_COMMAND_TIMEOUT, |c| c.timeout)
}
