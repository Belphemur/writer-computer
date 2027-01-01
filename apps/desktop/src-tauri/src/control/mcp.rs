//! `mcp.list` and `mcp.set` (`SPECs/server-mode-spec.md` §4.3, ADR 2026-12-31 "Give a server the
//! desktop's MCP servers", section 3): a paired desktop gives this server the MCP servers of one of its
//! agents, and reads how they do here.
//!
//! `mcp.set` replaces the list of one backend, with the values of its servers in the same call: each
//! in a [`SecretWire`], named by the server and the name its definition says. Where a value is stored
//! is decided here (`agent::mcp_servers`); a desktop never says it. It is refused while a chat of the
//! backend is in a turn, and, right before the write, when its time is over or the desktop is no longer
//! paired.
//!
//! Neither command answers a value, an argument or what follows the host in an address, and the log has
//! counts only. Only this channel has them: no tool, `writer` command or room sets a server.

use super::commands::{blocking, call_data_dir, call_device_id, store_unavailable};
use super::protocol::SecretWire;
use super::secrets_import::over_after;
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
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct McpListReply {
    pub servers: Vec<McpListedServer>,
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

    fn store(&self) -> Result<Store<'_>, IpcError> {
        let data_dir = self.host.app_data_dir().ok_or_else(store_unavailable)?;
        Ok(Store {
            data_dir,
            secrets: self.secrets,
            identity: self.host.spawn_identity(),
        })
    }

    fn switched(&self) -> Vec<String> {
        host_list(&*self.host, SERVE_LABEL, self.spec.setting)
    }

    /// The states the agent's program says, or its chats saw.
    fn states(&self, refresh: bool) -> Vec<McpServerStatus> {
        let Some(root) = self.host.workspace_root(SERVE_LABEL) else {
            return Vec::new();
        };
        let (cache, ops) = (self.sessions.mcp(), self.backend.ops());
        if !(refresh && ops.mcp_list_has_given()) {
            return cache.snapshot(self.backend.id, &root).servers;
        }
        let read = || {
            let (host, sessions) = (&*self.host, &*self.sessions);
            with_ctx(host, sessions, &self.backend, SERVE_LABEL, &root, |ctx| {
                ops.mcp_list(ctx, &*sessions.probe())
            })
            .unwrap_or_else(|| Err("program not found".into()))
        };
        cache.refresh(self.backend.id, &root, read).servers
    }

    fn list(&self, refresh: bool) -> Result<McpListReply, IpcError> {
        let store = self.store()?;
        let defs = mcp_servers::list(&store.data_dir, self.backend.id).map_err(unreadable)?;
        let states = if defs.is_empty() {
            Vec::new()
        } else {
            self.states(refresh)
        };
        let switches = Switches::new(&self.spec, self.switched());
        let listed = defs.iter().map(|def| {
            let why = store.unavailable(self.backend.id, def);
            let key = server_key(&def.name);
            let state = states.iter().find(|s| server_key(&s.name) == key);
            let state = match state.map(|s| s.status) {
                _ if !switches.on(&def.name) => McpServerState::Off,
                _ if why.is_some() => McpServerState::Unavailable,
                Some(McpState::Connected) => McpServerState::Connected,
                Some(McpState::NeedsAuth) => McpServerState::NeedsAuth,
                Some(McpState::Failed | McpState::Disconnected) => McpServerState::Failed,
                _ => McpServerState::Unknown,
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
        })
    }

    /// The switches of the list, over those of other servers (the vault's own `.mcp.json` ones).
    fn set_switches(&self, had: &[String], now: &[McpServerDef]) -> Result<(), IpcError> {
        let of_lists = had.iter().chain(now.iter().map(|d| &d.name));
        let of_lists: BTreeSet<String> = of_lists.map(|n| server_key(n)).collect();
        let before = self.switched();
        let mut keys: Vec<String> = before
            .iter()
            .filter(|k| !of_lists.contains(&server_key(k)))
            .cloned()
            .collect();
        let listed = now.iter().filter(|d| d.enabled != self.spec.default_on);
        keys.extend(listed.map(|d| server_key(&d.name)));
        if keys == before {
            return Ok(());
        }
        self.host
            .write_global_setting(self.spec.setting, ConfigValue::List(keys))
            .map_err(|_| {
                IpcError::new(
                    ErrorCode::Internal,
                    "the servers were stored, but not which are on",
                )
            })
    }
}

fn unreadable(why: String) -> IpcError {
    IpcError::new(ErrorCode::Internal, why)
}

/// The change itself. `over` is asked right before the write.
pub(crate) fn set(
    host: &dyn Host,
    args: &McpSetArgs,
    over: &dyn Fn() -> Option<IpcError>,
) -> Result<McpListReply, IpcError> {
    let target = Target::of(host, &args.backend)?;
    let id = target.backend.id;
    if target.sessions.working_on(id) > 0 {
        return Err(IpcError::new(
            ErrorCode::Conflict,
            "a chat on the server is working: try again when it is done",
        ));
    }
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
    let wanted = || {
        *why.borrow_mut() = over();
        why.borrow().is_none()
    };
    let had = mcp_servers::replace(
        &target.store()?.data_dir,
        target.secrets,
        id,
        &args.servers,
        &values,
        &|value| target.backend.mcp().takes_value(value),
        &wanted,
    )
    .map_err(|e| match e {
        Refused::Sent(why) => IpcError::invalid_args(why),
        // the store's own sentence of a limit; anything else it says stays here
        Refused::Store(why) if why.starts_with("EINVAL") => IpcError::invalid_args(why),
        Refused::Store(_) => IpcError::new(ErrorCode::Internal, "the servers could not be stored"),
        Refused::GivenUp => why
            .take()
            .unwrap_or_else(|| IpcError::new(ErrorCode::Internal, "the change was given up")),
    })?;
    let switched = target.set_switches(&had, &args.servers);
    // whatever came of the switches: no process keeps what was replaced
    target.backend.ops().mcp_replaced(SERVE_LABEL);
    target.sessions.mcp_switched(id);
    switched?;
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
