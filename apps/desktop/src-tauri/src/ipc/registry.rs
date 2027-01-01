//! The allowlisted commands the socket accepts: one table, not a `match` per case. The core
//! commands are in [`super::commands`]; a built-in feature adds its own through
//! `Feature::ipc_commands`, and [`Registry`] is the union of the two for the features that are
//! running. A name outside the registry is refused, so no feature (and no request) can reach code
//! that was not put in the table on purpose.
//!
//! Every command is one `Rpc` implementation (`Args` + `Reply` structs and a `call`) wrapped in
//! the one [`Adapted`] adapter, which implements the object-safe [`Endpoint`] the server, the
//! in-app link and the tests dispatch through (ADR 2026-12-20).

use super::host::{BoxFuture, Host};
use super::protocol::{ErrorCode, IpcError, Routing, DEFAULT_COMMAND_TIMEOUT};

use crate::vault_ops::{self, Confined};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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

/// Does the caller of a command still wait for its answer? The dispatch gives up at the deadline and
/// when the caller is gone, and aborts the command; work on the blocking pool goes on after that,
/// so a command that writes there asks right before the write.
#[derive(Clone)]
pub struct Wanted(Arc<AtomicBool>);

impl Default for Wanted {
    fn default() -> Self {
        Wanted(Arc::new(AtomicBool::new(true)))
    }
}

impl Wanted {
    pub fn still(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    pub fn give_up(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

/// What every call shares before its arguments are decoded: the app, the vault, the registered
/// command and who the request says it is for.
pub struct Ctx {
    pub host: Arc<dyn Host>,
    pub vault: Option<Vault>,
    /// The socket command being run (the registry's own entry, never the client's string).
    pub command: &'static dyn Endpoint,
    /// Who the request says it is for (the envelope's `routing`, never an argument).
    pub routing: Routing,
    pub wanted: Wanted,
}

impl Ctx {
    /// The shared context of a control-channel call (SPECs/server-mode-spec.md 2.2): the control
    /// `Rpc`'s own [`Adapted<T>`] endpoint is the required `command`; there is no envelope routing
    /// on control, so [`Routing::default`] is used. The control server then builds the call with
    /// [`Call::from_ctx`] and [`Origin::Control`].
    pub fn for_control(
        host: Arc<dyn Host>,
        vault: Option<Vault>,
        command: &'static dyn Endpoint,
    ) -> Ctx {
        Ctx {
            host,
            vault,
            command,
            routing: Routing::default(),
            wanted: Wanted::default(),
        }
    }
}

/// Everything a handler gets: the shared context, the typed arguments as their wire value (for
/// the call digest) and where the call came from.
pub struct Call {
    pub host: Arc<dyn Host>,
    pub vault: Option<Vault>,
    /// The socket command being run (the registry's own entry, never the client's string).
    pub command: &'static dyn Endpoint,
    /// Who the request says it is for (the envelope's `routing`, never an argument).
    pub routing: Routing,
    /// The raw wire arguments for `Socket`/`InApp`; `rmpv::Value::Nil` for `Origin::Control` (its
    /// decoded `T::Args` stays local to the handler).
    pub args: rmpv::Value,
    /// Who made the call: a process on the socket, or a tool the app serves in-process.
    pub origin: Origin,
    pub wanted: Wanted,
}

impl Call {
    /// Build a call from its context, the raw wire arguments and where it came from. A control
    /// call keeps its decoded `T::Args` local to the handler and stores [`rmpv::Value::Nil`] in
    /// [`Call::args`] (control has no local call digest, and nothing that formats `Call.args` may
    /// print a secret); socket and in-app calls keep the raw value unchanged.
    pub fn from_ctx(ctx: Ctx, args: rmpv::Value, origin: Origin) -> Self {
        let args = if matches!(origin, Origin::Control { .. }) {
            rmpv::Value::Nil
        } else {
            args
        };
        Call {
            host: ctx.host,
            vault: ctx.vault,
            command: ctx.command,
            routing: ctx.routing,
            args,
            origin,
            wanted: ctx.wanted,
        }
    }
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
    /// A paired desktop over the host's control channel: told by the authenticated session, with
    /// its device id (never an argument).
    Control { device_id: String },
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

    /// The live chat whose tool the app runs in-process made this call; `None` on any other way in.
    pub fn in_app_chat(&self) -> Option<Arc<dyn super::host::ChatHandle>> {
        match &self.origin {
            Origin::InApp(caller) => self.host.chat(&caller.chat),
            Origin::Socket(_) | Origin::Control { .. } => None,
        }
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
            // a control call is not a chat-bound process call: it carries no key and no peer
            Origin::Control { .. } => {
                return Err(refused("a control call names no chat process"));
            }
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
            .routing
            .chat_key
            .as_deref()
            .filter(|k| !k.is_empty())
            .ok_or_else(|| refused("no chat key"))?;
        let session = self.routing.session.as_deref().filter(|s| !s.is_empty());
        let chat = match (
            self.routing.chat.as_deref().filter(|c| !c.is_empty()),
            session,
        ) {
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
        // a server's confinement stands between the backend and what it starts; a backend with no
        // process of its own on this route (0) has none there either
        let held = self.host.spawn_identity().map_or(0, |i| i.rule.by.levels());
        let levels = match chat.agent_levels() {
            0 => 0,
            own => own + held,
        };
        if !peer.allowed(chat.backend_pid(), levels).permits(route) {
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
                .routing
                .call
                .as_deref()
                .filter(|c| !c.is_empty())
                .ok_or_else(|| refused("the plugin call is unnamed"))?;
            // what the call IS, recomputed here from the request's own command and arguments (a
            // client's claim decides nothing): the part's tool and input must give the same
            let matched =
                super::call_digest::digest_of_request(self.command.descriptor(), &self.args);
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

    /// The vault-relative path `input`, confined to the vault by `vault_ops::confine` (no `..`,
    /// no absolute path outside, no symlink out, no `.obsidian`/`.git`) and required to exist
    /// (and to be a file when `file_only`). The one confinement every path argument goes through;
    /// it touches the disk, so it runs on the blocking pool.
    pub async fn confine_existing(
        &self,
        input: &str,
        file_only: bool,
    ) -> Result<Confined, IpcError> {
        let root = self.vault()?.root.clone();
        let input = input.to_string();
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

/// The typed contract a command author writes once.
pub trait Rpc: Send + Sync + 'static {
    type Args: Serialize + DeserializeOwned + Send + 'static;
    type Reply: Serialize + Send + 'static;
    fn name(&self) -> &'static str;
    fn call(
        &self,
        ctx: Call,
        args: Self::Args,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>>;
}

/// What a command is beside its handler: its vault rule, deadline, owning feature and the
/// chat-bound tools that end in it. The name lives on [`Rpc::name`] only.
#[derive(Debug)]
pub struct CommandDescriptor {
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
}

/// The ONE object-safe shape every caller (socket, in-app, tool) dispatches through.
pub trait Endpoint: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn descriptor(&self) -> &CommandDescriptor;
    fn call_dyn(
        &self,
        ctx: Ctx,
        raw: rmpv::Value,
        origin: Origin,
    ) -> BoxFuture<'static, Result<rmpv::Value, IpcError>>;

    /// Contract-test seam: prove every binding key is a field of `Args` and that `Args` refuses
    /// unknown fields. Never called in production.
    #[cfg(test)]
    fn check_arg_keys(&self, keys: &[&'static str]) -> Result<(), String>;
}

/// The ONE adapter: decode args once, call the typed handler, encode the reply named.
pub struct Adapted<T: Rpc>(pub T, pub CommandDescriptor);

impl<T: Rpc> Adapted<T> {
    pub const fn new(rpc: T, descriptor: CommandDescriptor) -> Self {
        Self(rpc, descriptor)
    }
}

impl<T: Rpc> Endpoint for Adapted<T> {
    fn name(&self) -> &'static str {
        self.0.name()
    }

    fn descriptor(&self) -> &CommandDescriptor {
        &self.1
    }

    fn call_dyn(
        &self,
        ctx: Ctx,
        raw: rmpv::Value,
        origin: Origin,
    ) -> BoxFuture<'static, Result<rmpv::Value, IpcError>> {
        let args: T::Args = match super::protocol::from_wire(raw.clone()) {
            Ok(a) => a,
            Err(e) => return boxed(async move { Err(IpcError::invalid_args(e)) }),
        };
        // the request's own wire value: what the call digest reads, never re-encoded
        let call = Call::from_ctx(ctx, raw, origin);
        let fut = self.0.call(call, args);
        boxed(async move {
            let reply = fut.await?;
            super::protocol::to_wire(&reply)
        })
    }

    #[cfg(test)]
    fn check_arg_keys(&self, keys: &[&'static str]) -> Result<(), String> {
        for key in keys {
            let raw =
                rmpv::Value::Map(vec![(rmpv::Value::String((*key).into()), rmpv::Value::Nil)]);
            if let Err(message) = super::protocol::from_wire::<T::Args>(raw) {
                if message.contains(&format!("unknown field `{key}`")) {
                    return Err(format!(
                        "{}: ToolBinding key `{key}` is not a field of Args",
                        self.name()
                    ));
                }
            }
        }
        let sentinel = "__not_a_field__";
        let raw = rmpv::Value::Map(vec![(
            rmpv::Value::String(sentinel.into()),
            rmpv::Value::Nil,
        )]);
        match super::protocol::from_wire::<T::Args>(raw) {
            Err(message) if message.contains(&format!("unknown field `{sentinel}`")) => Ok(()),
            _ => Err(format!(
                "{}: Args does not deny unknown fields",
                self.name()
            )),
        }
    }
}

/// How a tool's argument texts canonicalize before digesting (see ToolBinding::canonical).
pub type CanonicalDigest = fn(&std::collections::BTreeMap<String, String>) -> serde_json::Value;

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
    /// list of names), applied once to both sides of the comparison before `canonical` (when set):
    /// `identity` when nothing.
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

/// One entry in a feature's or core's command table: the endpoint plus the descriptor access it
/// carries. `Feature::ipc_commands` keeps returning `&'static [IpcCommand]`.
#[derive(Clone, Copy)]
pub struct IpcCommand {
    pub endpoint: &'static dyn Endpoint,
}

impl IpcCommand {
    pub fn name(&self) -> &'static str {
        self.endpoint.name()
    }

    pub fn descriptor(&self) -> &CommandDescriptor {
        self.endpoint.descriptor()
    }
}

impl std::ops::Deref for IpcCommand {
    type Target = CommandDescriptor;
    fn deref(&self) -> &CommandDescriptor {
        self.endpoint.descriptor()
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
    commands: Vec<&'static dyn Endpoint>,
}

impl Registry {
    /// The core commands followed by `contributed`. A contributed name that is already taken
    /// is dropped and logged: a feature cannot replace a core command or another feature's.
    pub fn new(contributed: impl IntoIterator<Item = &'static IpcCommand>) -> Self {
        let mut commands: Vec<&'static dyn Endpoint> =
            super::commands::CORE.iter().map(|c| c.endpoint).collect();
        for c in contributed {
            if commands.iter().any(|k| k.name() == c.name()) {
                log::error!(
                    "ipc command {} is already taken; the duplicate is ignored",
                    c.name()
                );
            } else {
                commands.push(c.endpoint);
            }
        }
        Self { commands }
    }

    /// Every command endpoint, core first.
    pub fn commands(&self) -> impl Iterator<Item = &'static dyn Endpoint> + '_ {
        self.commands.iter().copied()
    }

    pub fn find(&self, name: &str) -> Option<&'static dyn Endpoint> {
        self.commands.iter().copied().find(|c| c.name() == name)
    }

    pub fn names(&self) -> Vec<&'static str> {
        self.commands.iter().map(|c| c.name()).collect()
    }
}

/// The client's wait for `name`: the command's own timeout when some registered feature or the
/// core knows it, the default otherwise (the app answers `unknown_command` at once).
pub fn client_timeout(name: &str) -> Duration {
    Registry::new(crate::features::ipc_commands())
        .find(name)
        .map_or(DEFAULT_COMMAND_TIMEOUT, |c| c.descriptor().timeout)
}

/// Test-only dispatch of a command with its arguments as a JSON value (the tests' historical
/// shape): the reserved routing keys are moved out into the envelope's routing, the rest
/// becomes the named wire value, and the typed reply comes back as JSON for assertions.
#[cfg(test)]
pub fn call_endpoint_json(
    endpoint: &'static dyn Endpoint,
    host: Arc<dyn Host>,
    vault: Option<Vault>,
    origin: Origin,
    mut args: serde_json::Value,
) -> BoxFuture<'static, Result<serde_json::Value, IpcError>> {
    let routing = take_routing(&mut args);
    let raw = match super::protocol::to_wire(&args) {
        Ok(v) => v,
        Err(e) => return boxed(async move { Err(e) }),
    };
    let ctx = Ctx {
        host,
        vault,
        command: endpoint,
        routing,
        wanted: Wanted::default(),
    };
    boxed(async move {
        endpoint
            .call_dyn(ctx, raw, origin)
            .await
            .map(crate::cli::cmd_app::wire_to_json)
    })
}

#[cfg(test)]
pub fn take_routing(args: &mut serde_json::Value) -> Routing {
    let mut routing = Routing::default();
    if let Some(map) = args.as_object_mut() {
        for (key, slot) in [
            ("chat", &mut routing.chat),
            ("session", &mut routing.session),
            ("call", &mut routing.call),
            ("chat_key", &mut routing.chat_key),
        ] {
            match map.remove(key) {
                None => {}
                Some(serde_json::Value::String(s)) => *slot = Some(s),
                // a wrong-typed routing key is not silently dropped: left in args, the command's
                // `deny_unknown_fields` refuses it (production refuses it decoding `Request`)
                Some(other) => {
                    map.insert(key.to_string(), other);
                }
            }
        }
    }
    routing
}
