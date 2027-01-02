//! `mcp.list` and `mcp.set` (`SPECs/server-mode-spec.md` §4.3, ADR 2026-12-31 "Give a server the
//! desktop's MCP servers", section 3): a paired desktop gives this server the MCP servers of one of its
//! agents, and reads how they do here.
//!
//! `mcp.set` replaces the list of one backend, with the values of its servers in the same call: each
//! in a [`SecretWire`], named by the server and the name its definition says. Where a value is stored
//! is decided here (`agent::mcp_servers`); a desktop never says it. It is refused, right before the
//! write, while a chat of the backend works, when its time is over or when the desktop is no longer
//! paired. A server that is off is switched off before it can be started, and one that is on is switched
//! on after the list is there.
//!
//! `mcp.auth.start`, `mcp.auth.finish` and `mcp.auth.cancel` are a sign-in to one of them, whose page is
//! on the desktop: the address it opens goes one way and the address its browser ends on the other, as
//! they are (`agent::mcp_auth`). Both are [`SecretWire`]s: one has a state in it, the other a code. What
//! comes of it stays with the agent's own program here; no command has a field for a token.
//!
//! No command answers a value, an argument or what follows the host in an address of a server, and the
//! log has counts only. Only this channel has them: no tool, `writer` command or room sets a server.

use super::commands::{
    blocking, call_data_dir, call_device_id, over_after, store_unavailable, EmptyReply,
};
use super::protocol::SecretWire;
use crate::agent::backend::{with_ctx, Backend};
use crate::agent::events::{McpServerStatus, McpState};
use crate::agent::mcp_auth::{may_be_plain, Attempts, Failure, SignInAsk};
use crate::agent::mcp_menu::{SwitchSpec, Switches};
use crate::agent::mcp_servers::{
    self, McpServerDef, McpTransport, Refused, SecretRef, SentValue, Store,
};
use crate::agent::mcp_wiring::server_key;
use crate::agent::session::AgentSessions;
use crate::config::ConfigValue;
use crate::features::{host_list, Host as FeatureHost};
use crate::ipc::host::{BoxFuture, Host};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{Adapted, Call, CommandDescriptor, Rpc, VaultRule};
use crate::serve::SERVE_LABEL;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A refresh can start the agent's own server and every server of its list.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(60);
/// The store can be slow, and the process that has the old values is ended.
pub const SET_TIMEOUT: Duration = Duration::from_secs(30);
/// The agent's program starts, connects to its servers and asks one of them; and the other way round.
pub const AUTH_TIMEOUT: Duration = Duration::from_secs(60);
pub const AUTH_CANCEL_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpListArgs {
    pub backend: String,
    /// Ask the agent's program now, where it can say. Otherwise: as its chats saw them last.
    #[serde(default)]
    pub refresh: bool,
}

/// How a server does. A state this side does not know reads as [`McpServerState::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum McpServerState {
    Connected,
    NeedsAuth,
    Failed,
    Off,
    /// It cannot run here: `reason` says why.
    Unavailable,
    /// No chat started it yet.
    #[serde(other)]
    Unknown,
}

impl From<McpState> for McpServerState {
    fn from(state: McpState) -> Self {
        match state {
            McpState::Connected => Self::Connected,
            McpState::NeedsAuth => Self::NeedsAuth,
            McpState::Failed | McpState::Disconnected => Self::Failed,
            McpState::Disabled => Self::Off,
            McpState::Pending | McpState::Unknown => Self::Unknown,
        }
    }
}

/// A server of the list. What is added later is optional on both sides: the desktop and the server
/// are updated apart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct McpListedServer {
    pub name: String,
    pub transport: McpTransport,
    /// The host of its address, or its command.
    pub target: String,
    pub state: McpServerState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The names of the values it has here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stored: Vec<SecretRef>,
    /// The way into it is a sign-in, which can be made again while it works.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_in: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct McpListReply {
    pub servers: Vec<McpListedServer>,
    /// Can this server ask the agent's program how each does? Otherwise the next chat says it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub can_check: bool,
    /// The list of this server cannot be read: no chat starts with any of it, until it is sent again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub damaged: bool,
    /// Why the states that were asked for are not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// One value, for `server` and the name its definition in the same call says.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpValue {
    pub server: String,
    pub name: SecretRef,
    pub value: SecretWire,
}

/// No value prints.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpSetArgs {
    pub backend: String,
    pub servers: Vec<McpServerDef>,
    #[serde(default)]
    pub values: Vec<McpValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthStartArgs {
    pub backend: String,
    pub server: String,
    /// A free port of the desktop, for an agent that is told where its page comes back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Go on though the server is connected and its sign-in is lost by it ([`ErrorCode::Conflict`]
    /// answers a call that does not say so).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
}

/// Where the page comes back to: an address of the computer the browser is on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRedirect {
    pub host: String,
    pub port: u16,
    pub path: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct McpAuthStartReply {
    pub attempt: String,
    /// To open as it is.
    pub url: SecretWire,
    pub redirect: McpRedirect,
    /// In how many seconds it is over: the two clocks can differ.
    pub expires: u64,
}

/// The address does not print.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthFinishArgs {
    pub attempt: String,
    /// The whole address the browser ended on. [`ErrorCode::InvalidArgs`]: it is of another sign-in, or
    /// an answer is being looked at, and this one waits on.
    pub callback: SecretWire,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAuthFinishReply {
    pub state: McpServerState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpAuthCancelArgs {
    pub attempt: String,
}

/// The backend of a call, and what this server needs to serve it.
struct Target<'a> {
    host: Arc<dyn FeatureHost>,
    sessions: Arc<AgentSessions>,
    backend: Arc<Backend>,
    spec: SwitchSpec,
    secrets: &'a crate::plugin_secrets::PluginSecrets,
}

impl<'a> Target<'a> {
    fn of(host: &'a dyn Host, backend: &str) -> Result<Self, IpcError> {
        let off = || IpcError::new(ErrorCode::Unavailable, "this agent is off on the server");
        let sessions = host.control_chat_sessions().ok_or_else(off)?;
        let backend = sessions.backend_for(Some(backend)).map_err(|_| off())?;
        let spec = backend.ops().mcp_switches().ok_or_else(off)?;
        Ok(Self {
            host: host.feature_host().ok_or_else(off)?,
            sessions,
            backend,
            spec,
            secrets: host.secrets().ok_or_else(store_unavailable)?,
        })
    }

    fn data_dir(&self) -> Result<PathBuf, IpcError> {
        self.host.app_data_dir().ok_or_else(store_unavailable)
    }

    fn store(&self) -> Result<Store<'_>, IpcError> {
        Ok(Store {
            data_dir: self.data_dir()?,
            secrets: self.secrets,
            identity: self.host.spawn_identity(),
        })
    }

    fn switched(&self) -> Vec<String> {
        host_list(&*self.host, SERVE_LABEL, self.spec.setting)
    }

    /// The states the agent's program says, or its chats saw. `Err`: the program did not say them, and
    /// what was known before is no answer to that.
    fn states(&self, refresh: bool) -> Result<Vec<McpServerStatus>, String> {
        let Some(root) = self.host.workspace_root(SERVE_LABEL) else {
            return Ok(Vec::new());
        };
        let (cache, ops) = (self.sessions.mcp(), self.backend.ops());
        if !(refresh && ops.mcp_can_check()) {
            return Ok(cache.snapshot(self.backend.id, &root).servers);
        }
        let read = || {
            let (host, sessions) = (&*self.host, &*self.sessions);
            with_ctx(host, sessions, &self.backend, SERVE_LABEL, &root, |ctx| {
                let given = || sessions.given_servers(SERVE_LABEL, &self.backend);
                ops.mcp_check(ctx, &given, &*sessions.probe())
            })
            .unwrap_or_else(|| Err("program not found".into()))
        };
        let now = cache.refresh(self.backend.id, &root, read);
        now.error.map_or(Ok(now.servers), Err)
    }

    fn list(&self, refresh: bool) -> Result<McpListReply, IpcError> {
        let store = self.store()?;
        let defs = mcp_servers::list(&store.data_dir, self.backend.id).map_err(unreadable)?;
        let (damaged, defs) = (defs.is_none(), defs.unwrap_or_default());
        let states = if defs.is_empty() {
            Ok(Vec::new())
        } else {
            self.states(refresh)
        };
        let (states, error) = match states {
            Ok(states) => (states, None),
            Err(why) => (Vec::new(), Some(why)),
        };
        let switches = Switches::new(&self.spec, self.switched());
        let listed = defs.iter().map(|def| {
            let why = store.unavailable(self.backend.id, def);
            let key = server_key(&def.name);
            let state = states.iter().find(|s| server_key(&s.name) == key);
            let state = match state {
                _ if !switches.on(&def.name) => McpServerState::Off,
                _ if why.is_some() => McpServerState::Unavailable,
                Some(seen) => seen.status.into(),
                None => McpServerState::Unknown,
            };
            Ok(McpListedServer {
                name: def.name.clone(),
                transport: def.transport,
                target: def.target(),
                state,
                reason: why,
                stored: mcp_servers::stored(self.secrets, self.backend.id, def)
                    .map_err(|_| store_unavailable())?,
                sign_in: store.has_sign_in(self.backend.id, def),
            })
        });
        Ok(McpListReply {
            servers: listed.collect::<Result<_, IpcError>>()?,
            can_check: self.backend.ops().mcp_can_check(),
            damaged,
            error,
        })
    }

    /// The switches once `now` is the list, over those of other servers (the vault's own `.mcp.json`
    /// ones). `of_lists`: the keys of the servers it has and had.
    fn switches_for(
        &self,
        of_lists: &BTreeSet<String>,
        now: &[McpServerDef],
    ) -> Result<SwitchPlan, IpcError> {
        let (before, default_on) = (self.switched(), self.spec.default_on);
        let others = before.iter().filter(|k| !of_lists.contains(&server_key(k)));
        let listed = now.iter().filter(|d| d.enabled != default_on);
        let after: Vec<String> = others
            .cloned()
            .chain(listed.map(|d| server_key(&d.name)))
            .collect();
        // a switch can cover a longer name too (`tools` is `tools__files` as well)
        let read = Switches::new(&self.spec, after.clone());
        if let Some(def) = now.iter().find(|d| read.on(&d.name) != d.enabled) {
            return Err(IpcError::invalid_args(format!(
                "{}: the switch of a server with a shorter name turns it off too: leave one of them out",
                def.name
            )));
        }
        let between = if default_on {
            let added = after.iter().filter(|k| !before.contains(k));
            before.iter().chain(added).cloned().collect()
        } else {
            let both = before.iter().filter(|k| after.contains(k));
            both.cloned().collect()
        };
        Ok(SwitchPlan {
            before,
            between,
            after,
        })
    }

    fn write_switches(&self, keys: &[String]) -> Result<(), String> {
        if keys == self.switched() {
            return Ok(());
        }
        let keys = ConfigValue::List(keys.to_vec());
        self.host.write_global_setting(self.spec.setting, keys)
    }
}

/// What the setting of the switches holds around a change of the list: in `between` everything is off
/// that is off before or after it.
struct SwitchPlan {
    before: Vec<String>,
    between: Vec<String>,
    after: Vec<String>,
}

/// One change at a time, of every backend: the list, its values and the switches are one.
static CHANGING: Mutex<()> = Mutex::new(());

fn unreadable(why: String) -> IpcError {
    IpcError::new(ErrorCode::Internal, why)
}

/// The change itself. `over` is asked before anything is written, and again right before the values are.
pub(crate) fn set(
    host: &dyn Host,
    args: &McpSetArgs,
    over: &dyn Fn() -> Option<IpcError>,
) -> Result<McpListReply, IpcError> {
    let _one = CHANGING.lock();
    let target = Target::of(host, &args.backend)?;
    let (id, data_dir) = (target.backend.id, target.data_dir()?);
    let had = mcp_servers::list(&data_dir, id).map_err(unreadable)?;
    let had = had.unwrap_or_default();
    let of_lists = had.iter().chain(&args.servers);
    let of_lists: BTreeSet<String> = of_lists.map(|d| server_key(&d.name)).collect();
    let switches = target.switches_for(&of_lists, &args.servers)?;
    let values: Vec<SentValue<'_>> = args
        .values
        .iter()
        .map(|v| SentValue {
            server: &v.server,
            name: &v.name,
            value: v.value.expose(),
        })
        .collect();
    let why = std::cell::RefCell::new(None);
    let goes_on = |refusal: Option<IpcError>| {
        *why.borrow_mut() = refusal;
        why.borrow().is_none()
    };
    // not under the store's lock: it takes the locks of the chats and of the settings
    let ready = || {
        goes_on(over().or_else(|| {
            if target.sessions.working_on(id) > 0 {
                let text = "a chat on the server is working: try again when it is done";
                return Some(IpcError::new(ErrorCode::Conflict, text));
            }
            let off = target.write_switches(&switches.between);
            off.err().map(|_| {
                let text = "which servers are on could not be written: nothing was changed";
                IpcError::new(ErrorCode::Internal, text)
            })
        }))
    };
    let replaced = mcp_servers::replace(
        &data_dir,
        target.secrets,
        (id, target.backend.mcp()),
        &args.servers,
        &values,
        &ready,
        &|| goes_on(over()),
    );
    if let Err(refused) = replaced {
        // the old list goes on; one that could not be written back leaves servers off, never on
        let _ = target.write_switches(&switches.before);
        return Err(match refused {
            Refused::Sent(why) => IpcError::invalid_args(why),
            // what the store says stays here
            Refused::Store(_) => {
                IpcError::new(ErrorCode::Internal, "the servers could not be stored")
            }
            Refused::GivenUp => why
                .take()
                .unwrap_or_else(|| IpcError::new(ErrorCode::Internal, "the change was given up")),
        });
    }
    let switched = target.write_switches(&switches.after);
    // whatever came of the switches: no process keeps what was replaced
    target.sessions.mcp_auth().clear(Some(id));
    target.backend.ops().mcp_replaced(SERVE_LABEL);
    target.sessions.mcp().forget(id, &of_lists);
    target.sessions.mcp_switched(id);
    switched.map_err(|_| {
        let text = "the servers were stored, but not which are on";
        IpcError::new(ErrorCode::Internal, text)
    })?;
    target.list(false)
}

/// A sign-in that does not go on, for the desktop.
fn no_sign_in(why: Failure) -> IpcError {
    let code = match why {
        // the one a desktop asks the person about
        Failure::Connected => ErrorCode::Conflict,
        Failure::OtherAddress | Failure::Busy => ErrorCode::InvalidArgs,
        Failure::Over | Failure::NotThere => ErrorCode::NotFound,
        Failure::NoAnswer => ErrorCode::Timeout,
        _ => ErrorCode::Unavailable,
    };
    IpcError::new(code, why.text())
}

impl Target<'_> {
    /// The server `name` of the list, if a chat that starts now has it and it can have a sign-in.
    fn to_sign_in(&self, name: &str) -> Result<McpServerDef, Failure> {
        let store = self.store().map_err(|_| Failure::NotThere)?;
        let listed = mcp_servers::list(&store.data_dir, self.backend.id);
        let listed = listed.ok().flatten().unwrap_or_default();
        let def = listed.into_iter().find(|d| d.name == name);
        let on = Switches::new(&self.spec, self.switched()).on(name);
        let runs = |d: &McpServerDef| on && store.unavailable(self.backend.id, d).is_none();
        let def = def.filter(runs).ok_or(Failure::NotThere)?;
        def.takes_sign_in().then_some(def).ok_or(Failure::NoSignIn)
    }
}

/// Starts a sign-in, in place of one that waits for the same server. `over` is asked once it is there:
/// a desktop that is gone answers none.
pub(crate) fn auth_start(
    host: &dyn Host,
    args: &McpAuthStartArgs,
    over: &dyn Fn() -> Option<IpcError>,
) -> Result<McpAuthStartReply, IpcError> {
    let target = Target::of(host, &args.backend)?;
    let (sessions, backend) = (&*target.sessions, &*target.backend);
    let root = target.host.workspace_root(SERVE_LABEL);
    let root = root.ok_or_else(|| no_sign_in(Failure::NotThere))?;
    let given = || sessions.given_servers(SERVE_LABEL, backend);
    let scope = sessions.spawner();
    let of = (backend.id, args.server.as_str());
    // first, so that a start that cannot be ends no other one
    let def = target.to_sign_in(&args.server).map_err(no_sign_in)?;
    let plain = may_be_plain(def.address.as_deref());
    let offer = sessions
        .mcp_auth()
        .start(of, plain, scope.token(), |cancel| {
            // again, once the attempt is there: a list that comes from now on ends it
            let def = target.to_sign_in(&args.server)?;
            let ask = SignInAsk {
                def: &def,
                port: args.port,
                again: args.again,
                given: &given,
                cancel,
            };
            with_ctx(
                &*target.host,
                sessions,
                backend,
                SERVE_LABEL,
                &root,
                |ctx| backend.ops().mcp_auth_start(ctx, &ask),
            )
            .unwrap_or(Err(Failure::NoAnswer.into()))
        });
    let (lost, state) = match &offer {
        Ok(offer) => (offer.lost, McpState::NeedsAuth),
        Err(none) => (none.lost, McpState::Unknown),
    };
    if lost {
        // also when nobody finishes the new one
        sessions.mcp_seen(backend.id, &root, &args.server, state);
    }
    let offer = offer.map_err(|none| no_sign_in(none.why))?;
    if let Some(why) = over() {
        sessions.mcp_auth().cancel(&offer.attempt);
        return Err(why);
    }
    Ok(McpAuthStartReply {
        attempt: offer.attempt,
        url: SecretWire::new(offer.url),
        redirect: McpRedirect {
            host: offer.redirect.host,
            port: offer.redirect.port,
            path: offer.redirect.path,
        },
        expires: offer.lives.as_secs(),
    })
}

/// Hands on the address the browser ended on, once it is known to be of this sign-in and the desktop
/// is still paired. What is known of the server then says so, and its chats connect to it.
pub(crate) fn auth_finish(
    host: &dyn Host,
    args: &McpAuthFinishArgs,
    over: &dyn Fn() -> Option<IpcError>,
) -> Result<McpAuthFinishReply, IpcError> {
    let sessions = sign_ins(host)?;
    if let Some(why) = over() {
        return Err(why);
    }
    let attempts: &Attempts = sessions.mcp_auth();
    let done = attempts.finish(&args.attempt, args.callback.expose());
    let done = done.map_err(no_sign_in)?;
    let root = host
        .feature_host()
        .and_then(|h| h.workspace_root(SERVE_LABEL));
    if let Some(root) = root {
        sessions.mcp_signed_in(&done.backend, &root, &done.server, done.state);
    }
    log::info!(target: "agent", "mcp server signed in");
    Ok(McpAuthFinishReply {
        state: done.state.into(),
    })
}

fn sign_ins(host: &dyn Host) -> Result<Arc<AgentSessions>, IpcError> {
    let sessions = host.control_chat_sessions();
    sessions.ok_or_else(|| no_sign_in(Failure::Over))
}

pub struct McpListCmd;

impl Rpc for McpListCmd {
    type Args = McpListArgs;
    type Reply = McpListReply;

    fn name(&self) -> &'static str {
        "mcp.list"
    }

    fn call(
        &self,
        ctx: Call,
        args: McpListArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(blocking(move || {
            Target::of(&*ctx.host, &args.backend)?.list(args.refresh)
        }))
    }
}

pub struct McpSetCmd;

impl Rpc for McpSetCmd {
    type Args = McpSetArgs;
    type Reply = McpListReply;

    fn name(&self) -> &'static str {
        "mcp.set"
    }

    fn call(
        &self,
        ctx: Call,
        args: McpSetArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let began = Instant::now();
        Box::pin(blocking(move || {
            let (data_dir, device) = (call_data_dir(&ctx)?, call_device_id(&ctx));
            set(&*ctx.host, &args, &|| {
                over_after(began, SET_TIMEOUT, &data_dir, &device)
            })
        }))
    }
}

pub struct McpAuthStartCmd;

impl Rpc for McpAuthStartCmd {
    type Args = McpAuthStartArgs;
    type Reply = McpAuthStartReply;

    fn name(&self) -> &'static str {
        "mcp.auth.start"
    }

    fn call(
        &self,
        ctx: Call,
        args: McpAuthStartArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let began = Instant::now();
        Box::pin(blocking(move || {
            let (data_dir, device) = (call_data_dir(&ctx)?, call_device_id(&ctx));
            auth_start(&*ctx.host, &args, &|| {
                over_after(began, AUTH_TIMEOUT, &data_dir, &device)
            })
        }))
    }
}

pub struct McpAuthFinishCmd;

impl Rpc for McpAuthFinishCmd {
    type Args = McpAuthFinishArgs;
    type Reply = McpAuthFinishReply;

    fn name(&self) -> &'static str {
        "mcp.auth.finish"
    }

    fn call(
        &self,
        ctx: Call,
        args: McpAuthFinishArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let began = Instant::now();
        Box::pin(blocking(move || {
            let (data_dir, device) = (call_data_dir(&ctx)?, call_device_id(&ctx));
            auth_finish(&*ctx.host, &args, &|| {
                over_after(began, AUTH_TIMEOUT, &data_dir, &device)
            })
        }))
    }
}

pub struct McpAuthCancelCmd;

impl Rpc for McpAuthCancelCmd {
    type Args = McpAuthCancelArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "mcp.auth.cancel"
    }

    fn call(
        &self,
        ctx: Call,
        args: McpAuthCancelArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        // never too late and from no desktop too many: it only ends what nobody else can name
        Box::pin(blocking(move || {
            sign_ins(&*ctx.host)?.mcp_auth().cancel(&args.attempt);
            Ok(EmptyReply {})
        }))
    }
}

const fn descriptor(timeout: Duration) -> CommandDescriptor {
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout,
        feature: None,
        tools: &[],
    }
}

pub(super) static MCP_LIST: Adapted<McpListCmd> =
    Adapted::new(McpListCmd, descriptor(LIST_TIMEOUT));
pub(super) static MCP_SET: Adapted<McpSetCmd> = Adapted::new(McpSetCmd, descriptor(SET_TIMEOUT));
pub(super) static MCP_AUTH_START: Adapted<McpAuthStartCmd> =
    Adapted::new(McpAuthStartCmd, descriptor(AUTH_TIMEOUT));
pub(super) static MCP_AUTH_FINISH: Adapted<McpAuthFinishCmd> =
    Adapted::new(McpAuthFinishCmd, descriptor(AUTH_TIMEOUT));
pub(super) static MCP_AUTH_CANCEL: Adapted<McpAuthCancelCmd> =
    Adapted::new(McpAuthCancelCmd, descriptor(AUTH_CANCEL_TIMEOUT));
