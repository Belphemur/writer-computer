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
//! Neither command answers a value, an argument or what follows the host in an address, and the log has
//! counts only. Only this channel has them: no tool, `writer` command or room sets a server.

use super::commands::{blocking, call_data_dir, call_device_id, over_after, store_unavailable};
use super::protocol::SecretWire;
use crate::agent::backend::{with_ctx, Backend};
use crate::agent::events::{McpServerStatus, McpState};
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
        if !(refresh && ops.mcp_list_has_given()) {
            return Ok(cache.snapshot(self.backend.id, &root).servers);
        }
        let read = || {
            let (host, sessions) = (&*self.host, &*self.sessions);
            with_ctx(host, sessions, &self.backend, SERVE_LABEL, &root, |ctx| {
                ops.mcp_list(ctx, &*sessions.probe())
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
            })
        });
        Ok(McpListReply {
            servers: listed.collect::<Result<_, IpcError>>()?,
            can_check: self.backend.ops().mcp_list_has_given(),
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
    target.backend.ops().mcp_replaced(SERVE_LABEL);
    target.sessions.mcp().forget(id, &of_lists);
    target.sessions.mcp_switched(id);
    switched.map_err(|_| {
        let text = "the servers were stored, but not which are on";
        IpcError::new(ErrorCode::Internal, text)
    })?;
    target.list(false)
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
