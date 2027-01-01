//! The control channel's small command table (`SPECs/server-mode-spec.md` §4.3): typed `Rpc`
//! commands adapted by `ipc::registry::Adapted<T>` over the one `Call`/`Ctx` context, never the
//! local IPC/CLI registry.
//!
//! Rows implemented here: `host.info`, `host.accept`, `vault.info`, `logs.tail`, `devices.list` /
//! `devices.revoke`, `secrets.list` / `secrets.put` / `secrets.delete`,
//! `secrets.import` (`secrets_import.rs`), `credentials.put` /
//! `credentials.status` / `credentials.delete` (the Claude and OpenCode login rows: `CREDENTIAL_CLAUDE_KEY`,
//! `CREDENTIAL_OPENCODE_KEY`, and the OpenCode import marker recorded by `serve::agents`),
//! `agents.install` / `agents.update`, and the gateway rows (`gateway.config.get` /
//! `gateway.config.set`, `gateway.login`, `gateway.pairing.code`, `gateway.status`,
//! `gateway.verification.accept` / `.reject`) and the version history's (`git.status`, `git.setup`,
//! `git.sync`, `git.remote.remove`), the chat rows (`follow.*`, `chat.*`, `ownership.*`; a message
//! with its files is `chat.file.put`, `chat.file.drop`, `chat.send` and `chat.file.get`). Anything else is refused as
//! `unknown_command`. The reply
//! shapes shared with the desktop `server` feature are `HostInfo`, `GatewayStatus`, `HostAgent`,
//! `CredentialsStatusReply` and `AgentsInstallReply` (no second copy).

use super::devices;
use super::identity;
use super::protocol::{
    ChatActionArgs, ChatActionReply, ChatCardAnswerArgs, ChatCardAnswerReply, ChatCardArgs,
    ChatCardReply, ChatReadArgs, ChatReadReply, ConfigSet, ConfigView, ControlArgs, FollowSnapshot,
    FollowSubscribeArgs, FollowUnsubscribeArgs, GatewayFlowArgs, GitSetupArgs, GitSshPrepareArgs,
    HostGitStatus, OwnershipGiveArgs, OwnershipGiveReply, OwnershipTakeArgs,
    OwnershipTakeCancelArgs, OwnershipTakeCancelReply, OwnershipTakeReply,
};
use super::protocol::{
    ChatFileDropArgs, ChatFileGetArgs, ChatFileGetReply, ChatFilePutArgs, ChatFilePutReply,
    ChatSendArgs, ChatSendReply, ChatTakes,
};
use super::uploads::{self, Budget, Uploads};
use crate::agent::files::FileKind;
use crate::agent::host_chats::{HostChat, HostChats, HostMessage, Look};
use crate::agent::session::SessionOrigin;
use crate::ipc::host::{BoxFuture, Host as IpcHost};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{
    Adapted, Call, CommandDescriptor, Endpoint, Origin, Rpc, Vault, VaultRule,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The default deadline of a control call (SPECs/server-mode-spec.md §4.2).
pub const DEFAULT_CALL_TIMEOUT: Duration = Duration::from_secs(10);

const DEFAULT_DESCRIPTOR: CommandDescriptor = CommandDescriptor {
    vault: VaultRule::Optional,
    timeout: DEFAULT_CALL_TIMEOUT,
    feature: None,
    tools: &[],
};

/// The headless host as the control commands see it: the `ipc::Host` port (server, tools, vault,
/// data dir, secrets) plus the vault root the control server puts in every call's `Ctx`. It is
/// itself the `Arc<dyn ipc::Host>` handed to `Ctx::for_control`, so the port stays the one seam.
#[derive(Clone)]
pub struct ControlHost {
    inner: Arc<dyn IpcHost>,
    data_dir: PathBuf,
    vault: PathBuf,
    ask_hub: Arc<std::sync::OnceLock<Arc<crate::control::server::AskHub>>>,
    /// What this server does when a desktop says that it keeps it (`host.accept`).
    on_accepted: Arc<std::sync::OnceLock<OnAccepted>>,
    /// The files a desktop brings for a message: one store for each connection.
    uploads: Arc<Uploads>,
    /// What the stores of all connections hold together.
    budget: Arc<Budget>,
    /// Every store made, so a test sees what its connection left in it.
    #[cfg(test)]
    pub(crate) stores: Arc<parking_lot::Mutex<Vec<Arc<Uploads>>>>,
}

type OnAccepted = Box<dyn Fn() + Send + Sync>;

impl ControlHost {
    /// [`ControlHost::over`] for the tests of the gateway and the server feature, which pass no names.
    #[cfg(test)]
    pub fn new(
        inner: Arc<dyn IpcHost>,
        data_dir: PathBuf,
        vault: PathBuf,
        _no_names: Vec<String>,
    ) -> Self {
        Self::over(inner, data_dir, vault)
    }

    pub fn over(inner: Arc<dyn IpcHost>, data_dir: PathBuf, vault: PathBuf) -> Self {
        Self {
            inner,
            data_dir,
            vault,
            ask_hub: Arc::new(std::sync::OnceLock::new()),
            on_accepted: Arc::default(),
            uploads: Arc::default(),
            budget: Arc::default(),
            #[cfg(test)]
            stores: Arc::default(),
        }
    }

    /// This host as one connection has it: everything is shared but what the connection brings.
    pub fn for_session(&self, file_idle: Duration) -> Self {
        let uploads = Arc::new(Uploads::new(file_idle, Arc::clone(&self.budget)));
        #[cfg(test)]
        self.stores.lock().push(Arc::clone(&uploads));
        Self {
            uploads,
            ..self.clone()
        }
    }

    pub fn session_uploads(&self) -> Arc<Uploads> {
        Arc::clone(&self.uploads)
    }

    /// The host→desktop `Ask` hub this control listener serves (one per host process).
    pub fn ask_hub(&self) -> Arc<crate::control::server::AskHub> {
        self.ask_hub
            .get_or_init(|| Arc::new(crate::control::server::AskHub::default()))
            .clone()
    }

    pub fn set_ask_hub(&self, hub: Arc<crate::control::server::AskHub>) {
        let _ = self.ask_hub.set(hub);
    }

    /// `then` runs at each `host.accept`, never because a desktop connected.
    pub fn when_accepted(&self, then: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_accepted.set(Box::new(then));
    }

    pub fn data_dir_path(&self) -> &Path {
        &self.data_dir
    }

    pub fn vault_root(&self) -> &Path {
        &self.vault
    }

    fn as_ipc(self: &Arc<Self>) -> Arc<dyn IpcHost> {
        Arc::clone(self) as Arc<dyn IpcHost>
    }
}

impl std::fmt::Debug for ControlHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlHost")
            .field("data_dir", &"<data>")
            .field("vault", &"<vault>")
            .finish_non_exhaustive()
    }
}

impl IpcHost for ControlHost {
    fn app_version(&self) -> String {
        self.inner.app_version()
    }

    fn open_vaults(&self) -> Vec<PathBuf> {
        self.inner.open_vaults()
    }

    fn feature_live(&self, id: &str) -> bool {
        self.inner.feature_live(id)
    }

    fn feature_recovery(&self) -> crate::features::runtime::Recovery {
        self.inner.feature_recovery()
    }

    fn warnings(&self) -> Vec<String> {
        self.inner.warnings()
    }

    fn command_panicked(&self, feature: Option<&'static str>) {
        self.inner.command_panicked(feature);
    }

    fn open_vault_window<'a>(
        &'a self,
        root: &'a Path,
        focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        self.inner.open_vault_window(root, focus)
    }

    fn ask_window<'a>(
        &'a self,
        root: &'a Path,
        topic: &'a str,
        payload: serde_json::Value,
    ) -> BoxFuture<'a, Result<serde_json::Value, IpcError>> {
        self.inner.ask_window(root, topic, payload)
    }

    fn secrets(&self) -> Option<&crate::plugin_secrets::PluginSecrets> {
        self.inner.secrets()
    }

    fn declared_host_secrets(&self) -> Vec<String> {
        self.inner.declared_host_secrets()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.data_dir.clone())
    }

    fn uploads(&self) -> Option<Arc<Uploads>> {
        Some(self.session_uploads())
    }

    fn accepted(&self) {
        if let Some(then) = self.on_accepted.get() {
            then();
        }
    }

    fn spawn_identity(&self) -> Option<crate::spawn_identity::SpawnIdentity> {
        self.inner.spawn_identity()
    }

    fn python_engine(&self) -> Option<Arc<crate::pysandbox::Engine>> {
        self.inner.python_engine()
    }

    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        self.inner.python_spawner()
    }

    fn points(&self) -> Option<crate::features::points::Points> {
        self.inner.points()
    }

    fn chat(&self, chat_id: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        self.inner.chat(chat_id)
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        self.inner.chat_for_session(session)
    }

    fn control_call(
        &self,
        command: &str,
        args: &ControlArgs,
    ) -> Option<Result<serde_json::Value, IpcError>> {
        self.inner.control_call(command, args)
    }

    fn pending_secret_names(&self) -> Vec<String> {
        self.inner.pending_secret_names()
    }

    fn pending_secret_targets(&self, name: &str) -> Vec<(String, String, Option<String>)> {
        self.inner.pending_secret_targets(name)
    }

    fn answer_agent_secret(&self, name: &str) -> bool {
        self.inner.answer_agent_secret(name)
    }

    fn control_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        self.inner.control_chat_sessions()
    }

    fn existing_chat_sessions(
        &self,
    ) -> Option<std::sync::Arc<crate::agent::session::AgentSessions>> {
        self.inner.existing_chat_sessions()
    }

    fn host_workspace_state(
        &self,
        label: &str,
    ) -> Option<std::sync::Arc<crate::state::WorkspaceState>> {
        self.inner.host_workspace_state(label)
    }

    fn feature_host(&self) -> Option<std::sync::Arc<dyn crate::features::host::Host>> {
        self.inner.feature_host()
    }
}

pub(super) fn call_data_dir(call: &Call) -> Result<PathBuf, IpcError> {
    call.host
        .data_dir()
        .ok_or_else(|| IpcError::new(ErrorCode::Internal, "the host has no data directory"))
}

pub(super) fn call_device_id(call: &Call) -> String {
    match &call.origin {
        Origin::Control { device_id } => device_id.clone(),
        _ => String::new(),
    }
}

/// Why a command that `device` began at `began`, and that has `limit`, must not go on, if it must not.
/// Its session ends with a timeout or a revoke, but not the work it began.
pub(super) fn over_after(
    began: Instant,
    limit: Duration,
    data_dir: &Path,
    device: &str,
) -> Option<IpcError> {
    if began.elapsed() >= limit {
        return Some(IpcError::new(ErrorCode::Timeout, "the command timed out"));
    }
    match devices::is_paired(data_dir, device) {
        Ok(true) => None,
        Ok(false) => Some(IpcError::new(ErrorCode::Unauthorized, "unauthorized")),
        Err(why) => Some(IpcError::new(ErrorCode::Internal, why)),
    }
}

fn call_vault_root(call: &Call) -> Result<PathBuf, IpcError> {
    call.vault()
        .map(|v: &Vault| v.root.clone())
        .map_err(|_| IpcError::new(ErrorCode::InvalidArgs, "this command needs a vault"))
}

fn vault_name(root: &Path) -> String {
    root.file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("vault")
        .to_string()
}

pub(super) async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
    #[cfg(test)]
    let f = crate::features::host::HostGuard::carried(f);
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| IpcError::new(ErrorCode::Internal, "the command did not finish"))?
}

/// No arguments: refuses any field.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

/// An empty reply: `{}`.
#[derive(Debug, Clone, Default, Serialize)]
pub struct EmptyReply {}

/// The command table, one place every control command is listed.
static TABLE: [&'static dyn Endpoint; 45] = [
    &HOST_INFO,
    &HOST_ACCEPT,
    &VAULT_INFO,
    &LOGS_TAIL,
    &DEVICES_LIST,
    &DEVICES_REVOKE,
    &SECRETS_LIST,
    &SECRETS_PUT,
    &SECRETS_DELETE,
    &super::secrets_import::SECRETS_IMPORT,
    &super::mcp::MCP_LIST,
    &super::mcp::MCP_SET,
    &super::mcp::MCP_AUTH_START,
    &super::mcp::MCP_AUTH_FINISH,
    &super::mcp::MCP_AUTH_CANCEL,
    &CREDENTIALS_PUT,
    &CREDENTIALS_STATUS,
    &CREDENTIALS_DELETE,
    &AGENTS_INSTALL,
    &AGENTS_UPDATE,
    &GATEWAY_CONFIG_GET,
    &GATEWAY_CONFIG_SET,
    &GATEWAY_LOGIN,
    &GATEWAY_PAIRING_CODE,
    &GATEWAY_STATUS,
    &GATEWAY_VERIFICATION_ACCEPT,
    &GATEWAY_VERIFICATION_REJECT,
    &GIT_STATUS,
    &GIT_SETUP,
    &GIT_SSH_PREPARE,
    &GIT_SYNC,
    &GIT_REMOTE_REMOVE,
    &FOLLOW_SUBSCRIBE,
    &FOLLOW_UNSUBSCRIBE,
    &CHAT_READ,
    &CHAT_ACTION,
    &CHAT_CARD_VIEW,
    &CHAT_CARD_ANSWER,
    &CHAT_FILE_PUT,
    &CHAT_FILE_DROP,
    &CHAT_SEND,
    &CHAT_FILE_GET,
    &OWNERSHIP_TAKE,
    &OWNERSHIP_TAKE_CANCEL,
    &OWNERSHIP_GIVE,
];

pub fn table() -> &'static [&'static dyn Endpoint] {
    &TABLE
}

pub fn find(name: &str) -> Option<&'static dyn Endpoint> {
    table().iter().copied().find(|e| e.name() == name)
}

// ----- host.info -----

/// The one `host.info` reply shape: the host serializes it and the desktop `server` feature
/// deserializes the same type (`features/server/rust/control.rs`), never a hand-kept copy.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostInfo {
    pub version: String,
    pub host_id: String,
    pub host_name: String,
    pub device_id: String,
    /// The vault's base name only (never the full path).
    pub vault: String,
    /// The enabled host features (ids of live features with `host: true`).
    #[serde(default)]
    pub features: Vec<String>,
    /// The last starts did not finish, so every feature is off for this run.
    #[serde(default)]
    pub safe_mode: bool,
    /// The features this start turned off because the last run died in them.
    #[serde(default)]
    pub crash_disabled: Vec<String>,
    /// Agent install/version/login status with the host directories and stored credentials.
    #[serde(default)]
    pub agents: Vec<super::super::serve::agents::HostAgent>,
    #[serde(default)]
    pub gateway: GatewayStatus,
    #[serde(default)]
    pub paired_devices: usize,
    /// How the agents here are kept from the secrets, in words to show
    /// (`agent_confinement::Confinement::label`). `None`: a host of before there was such a thing.
    #[serde(default)]
    pub confinement: Option<String>,
    /// What the agents' Python scripts can do here, and why not more, in words to show
    /// (`pysandbox::Mode::label`). `None`: a host of before there was such a thing.
    #[serde(default)]
    pub python: Option<String>,
    /// Something the user should know about this host, in words to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
    /// A chat here is in the middle of a turn, which stopping this host would cut short. `None`:
    /// the host is too old to say, which is not a no.
    #[serde(default)]
    pub turn_running: Option<bool>,
}

/// The one `gateway.status` reply shape: the neutral `GatewayStatusData` (never a hand-kept copy).
pub use super::protocol::GatewayStatusData as GatewayStatus;

pub struct HostInfoCmd;

impl Rpc for HostInfoCmd {
    type Args = NoArgs;
    type Reply = HostInfo;

    fn name(&self) -> &'static str {
        "host.info"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let host = ctx.host.clone();
            let version = ctx.host.app_version();
            let mut features = Vec::new();
            for feature in crate::features::registry() {
                if let Ok(manifest) = feature.manifest() {
                    if manifest.host && ctx.host.feature_live(&manifest.id) {
                        features.push(manifest.id);
                    }
                }
            }
            let recovery = ctx.host.feature_recovery();
            blocking(move || {
                let identity = identity::load_public(&data_dir).map_err(|e| {
                    IpcError::new(
                        ErrorCode::Internal,
                        format!("the control identity is unavailable ({e})"),
                    )
                })?;
                let device_id = crate::device::existing_id(&data_dir).ok_or_else(|| {
                    IpcError::new(ErrorCode::Internal, "the host identity is missing")
                })?;
                let paired = devices::list(&data_dir).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the paired devices could not be read")
                })?;
                let agent_status = {
                    let identity = host.spawn_identity();
                    let points = host.points();
                    crate::serve::agents::statuses(
                        identity.as_ref(),
                        host.secrets(),
                        points.as_ref(),
                    )
                };
                let gateway = gateway_call(
                    &*host,
                    "gateway.status",
                    &ControlArgs::Json(serde_json::json!({})),
                )
                .ok()
                .and_then(|v| serde_json::from_value::<GatewayStatus>(v).ok())
                .unwrap_or_else(|| GatewayStatus {
                    state: "off".to_string(),
                    ..GatewayStatus::default()
                });
                let mut warnings = host.warnings();
                warnings.extend(crate::local_time::zone_warning());
                Ok(HostInfo {
                    version,
                    host_id: identity.host_id,
                    host_name: identity.name,
                    device_id,
                    vault: vault_name(&root),
                    features,
                    safe_mode: recovery.safe_mode,
                    crash_disabled: recovery.crash_disabled,
                    agents: agent_status,
                    confinement: Some(host.spawn_identity().map_or_else(
                        || crate::agent_confinement::Confinement::None.label(None),
                        |identity| identity.rule.label(),
                    )),
                    python: Some(crate::pysandbox::mode_of_host(&data_dir).label()),
                    gateway,
                    paired_devices: paired.len(),
                    warning: Some(warnings.join(" ")).filter(|w| !w.is_empty()),
                    turn_running: Some(
                        host.existing_chat_sessions()
                            .is_some_and(|sessions| sessions.working_total() > 0),
                    ),
                })
            })
            .await
        })
    }
}

static HOST_INFO: Adapted<HostInfoCmd> = Adapted::new(
    HostInfoCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: crate::serve::agents::STATUS_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

// ----- host.accept -----

/// The last word of an update: the desktop has checked the new server and will not go back to the old
/// one. The server may then remove what only the old one needs (`serve/secret_move.rs`, `Removal`).
pub struct HostAcceptCmd;

impl Rpc for HostAcceptCmd {
    type Args = NoArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "host.accept"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            ctx.host.accepted();
            Ok(EmptyReply {})
        })
    }
}

static HOST_ACCEPT: Adapted<HostAcceptCmd> = Adapted::new(HostAcceptCmd, DEFAULT_DESCRIPTOR);

// ----- vault.info -----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VaultInfoReply {
    pub name: String,
    pub branch: Option<String>,
    pub remote_configured: bool,
    pub dirty: bool,
}

pub struct VaultInfoCmd;

impl Rpc for VaultInfoCmd {
    type Args = NoArgs;
    type Reply = VaultInfoReply;

    fn name(&self) -> &'static str {
        "vault.info"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let root = call_vault_root(&ctx)?;
            let name = vault_name(&root);
            blocking(move || {
                let status = crate::git::status(
                    &root,
                    &crate::git::IdentityCache::default(),
                    false,
                    crate::git::Lfs::OFF,
                )
                .map_err(|_| {
                    IpcError::new(
                        ErrorCode::Internal,
                        "the vault's git status could not be read",
                    )
                })?;
                if !status.has_repo {
                    return Ok(VaultInfoReply {
                        name,
                        branch: None,
                        remote_configured: false,
                        dirty: false,
                    });
                }
                Ok(VaultInfoReply {
                    name,
                    branch: status.remote.branch,
                    remote_configured: status.remote.url.is_some(),
                    dirty: !status.changes.is_empty(),
                })
            })
            .await
        })
    }
}

static VAULT_INFO: Adapted<VaultInfoCmd> = Adapted::new(VaultInfoCmd, DEFAULT_DESCRIPTOR);

// ----- logs.tail -----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogsTailArgs {
    /// One of `logging::tail::WATCHABLE_TARGETS`; absent, every line of this host's log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

pub struct LogsTailCmd;

impl Rpc for LogsTailCmd {
    type Args = LogsTailArgs;
    type Reply = Vec<crate::logging::tail::LogLine>;

    fn name(&self) -> &'static str {
        "logs.tail"
    }

    fn call(
        &self,
        ctx: Call,
        args: LogsTailArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            use crate::logging::tail;
            if args.target.as_deref().is_some_and(|t| !tail::watchable(t)) {
                return Err(IpcError::invalid_args("unknown log target"));
            }
            let data_dir = call_data_dir(&ctx)?;
            let target = args.target;
            let limit = args.limit.unwrap_or(200);
            blocking(move || {
                let dir = data_dir.join("logs");
                Ok(match target {
                    Some(target) => tail::tail(&dir, &target, limit),
                    None => tail::tail_all(&dir, limit),
                })
            })
            .await
        })
    }
}

static LOGS_TAIL: Adapted<LogsTailCmd> = Adapted::new(LogsTailCmd, DEFAULT_DESCRIPTOR);

// ----- devices.list / devices.revoke -----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceView {
    pub device_id: String,
    pub name: String,
    pub created_at: u64,
    pub this_device: bool,
}

pub struct DevicesListCmd;

impl Rpc for DevicesListCmd {
    type Args = NoArgs;
    type Reply = Vec<DeviceView>;

    fn name(&self) -> &'static str {
        "devices.list"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let this_device = call_device_id(&ctx);
            blocking(move || {
                let records = devices::list(&data_dir).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the paired devices could not be read")
                })?;
                Ok(records
                    .into_iter()
                    .map(|r| DeviceView {
                        this_device: r.device_id == this_device,
                        device_id: r.device_id,
                        name: r.name,
                        created_at: r.created_at,
                    })
                    .collect())
            })
            .await
        })
    }
}

static DEVICES_LIST: Adapted<DevicesListCmd> = Adapted::new(DevicesListCmd, DEFAULT_DESCRIPTOR);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DevicesRevokeArgs {
    pub device_id: String,
}

pub struct DevicesRevokeCmd;

impl Rpc for DevicesRevokeCmd {
    type Args = DevicesRevokeArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "devices.revoke"
    }

    fn call(
        &self,
        ctx: Call,
        args: DevicesRevokeArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let device_id = args.device_id;
            blocking(move || {
                devices::revoke(&data_dir, &device_id).map_err(|_| {
                    IpcError::new(
                        ErrorCode::Internal,
                        "the paired devices could not be written",
                    )
                })?;
                Ok(EmptyReply {})
            })
            .await
        })
    }
}

static DEVICES_REVOKE: Adapted<DevicesRevokeCmd> =
    Adapted::new(DevicesRevokeCmd, DEFAULT_DESCRIPTOR);

// ----- secrets.list / secrets.put / secrets.delete -----

pub(super) fn store_unavailable() -> IpcError {
    IpcError::new(
        ErrorCode::Unavailable,
        "the host secret store is unavailable",
    )
}

fn secret_store_error() -> IpcError {
    IpcError::new(ErrorCode::Internal, "the host secret store is unavailable")
}

/// Which store paths a secret name has: a host feature's declared secret
/// (`features.<id>.<key>`), an agent-asked name its chat is waiting for, or a non-feature secret
/// already granted to the agent consumer (still listed and manageable after its request resolved).
struct SecretNameKinds {
    declared: bool,
    pending: bool,
    granted: bool,
}

fn secret_name_kinds(host: &dyn IpcHost, name: &str) -> Result<SecretNameKinds, IpcError> {
    let declared = host.declared_host_secrets().iter().any(|k| k == name);
    let pending = host.pending_secret_names().iter().any(|k| k == name);
    if declared || pending {
        return Ok(SecretNameKinds {
            declared,
            pending,
            granted: false,
        });
    }
    let Some(secrets) = host.secrets() else {
        return Err(IpcError::invalid_args("unknown secret name"));
    };
    let granted = secrets
        .agent_granted_keys()
        .map_err(|_| secret_store_error())?
        .iter()
        .any(|k| k == name);
    if !granted {
        return Err(IpcError::invalid_args("unknown secret name"));
    }
    Ok(SecretNameKinds {
        declared: false,
        pending: false,
        granted: true,
    })
}

/// A refused secret write: the agent consumer's `EINVAL` rule is the caller's arguments; any
/// other store failure stays a masked `internal` (never a value or path).
pub(super) fn secret_write_error(error: String) -> IpcError {
    if error.starts_with("EINVAL") {
        IpcError::invalid_args(error)
    } else {
        IpcError::new(ErrorCode::Internal, "the secret could not be stored")
    }
}

/// One entry of `secrets.list`: a name and its state, never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ListedSecret {
    pub name: String,
    /// The host has a value for it.
    pub set: bool,
    /// A chat on the host asked for it and waits.
    pub waiting: bool,
}

pub struct SecretsListCmd;

impl Rpc for SecretsListCmd {
    type Args = NoArgs;
    type Reply = Vec<ListedSecret>;

    fn name(&self) -> &'static str {
        "secrets.list"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let declared = ctx.host.declared_host_secrets();
            let pending = ctx.host.pending_secret_names();
            let host = ctx.host.clone();
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                let mut names = secrets
                    .feature_keys_set(&declared)
                    .map_err(|_| secret_store_error())?;
                names.extend(
                    secrets
                        .agent_granted_keys()
                        .map_err(|_| secret_store_error())?,
                );
                // an asked name can hold a value that no project of the agent has yet
                let stored = secrets.list_ids().map_err(|_| secret_store_error())?;
                names.extend(pending.iter().filter(|n| stored.contains(n)).cloned());
                let set: std::collections::BTreeSet<String> = names.into_iter().collect();
                let waiting: std::collections::BTreeSet<String> = pending.into_iter().collect();
                Ok(set
                    .union(&waiting)
                    .map(|name| ListedSecret {
                        name: name.clone(),
                        set: set.contains(name),
                        waiting: waiting.contains(name),
                    })
                    .collect())
            })
            .await
        })
    }
}

static SECRETS_LIST: Adapted<SecretsListCmd> = Adapted::new(SecretsListCmd, DEFAULT_DESCRIPTOR);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsPutArgs {
    pub name: String,
    pub value: super::protocol::SecretWire,
}

impl std::fmt::Debug for SecretsPutArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretsPutArgs")
            .field("name", &self.name)
            .field("value", &self.value)
            .finish()
    }
}

/// Answers every chat that waits for the agent's secret `name`, which is stored by now, once each may
/// use it in its project: one that began to wait during the write has no access yet. `false`: none
/// waits.
pub(super) fn answer_waiting(
    host: &dyn IpcHost,
    secrets: &crate::plugin_secrets::PluginSecrets,
    name: &str,
) -> Result<bool, IpcError> {
    let consumer = &crate::pysandbox::secrets::CONSUMER;
    for (.., project) in host.pending_secret_targets(name) {
        if project.is_some() {
            secrets
                .grant_existing(name, consumer, project.as_deref())
                .map_err(secret_write_error)?;
        }
    }
    Ok(host.answer_agent_secret(name))
}

pub struct SecretsPutCmd;

impl Rpc for SecretsPutCmd {
    type Args = SecretsPutArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "secrets.put"
    }

    fn call(
        &self,
        ctx: Call,
        args: SecretsPutArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            let name = args.name;
            let value = args.value;
            blocking(move || {
                let kinds = secret_name_kinds(&*host, &name)?;
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                if kinds.declared {
                    secrets.feature_set(&name, value.expose()).map_err(|_| {
                        IpcError::new(ErrorCode::Internal, "the secret could not be stored")
                    })?;
                }
                if kinds.pending {
                    let targets = host.pending_secret_targets(&name);
                    if targets.is_empty() {
                        return Err(IpcError::new(
                            ErrorCode::Internal,
                            "the request is no longer pending",
                        ));
                    }
                    // grant every waiting chat's project scope for the one stored value
                    for (_chat_id, _request_id, project) in &targets {
                        secrets
                            .host_agent_set(&name, value.expose(), project.as_deref())
                            .map_err(secret_write_error)?;
                    }
                    if !answer_waiting(&*host, secrets, &name)? {
                        return Err(IpcError::new(
                            ErrorCode::Internal,
                            "the request is no longer pending",
                        ));
                    }
                }
                if kinds.granted {
                    secrets
                        .agent_granted_set(&name, value.expose())
                        .map_err(secret_write_error)?;
                }
                Ok(EmptyReply {})
            })
            .await
        })
    }
}

static SECRETS_PUT: Adapted<SecretsPutCmd> = Adapted::new(SecretsPutCmd, DEFAULT_DESCRIPTOR);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecretsDeleteArgs {
    pub name: String,
}

pub struct SecretsDeleteCmd;

impl Rpc for SecretsDeleteCmd {
    type Args = SecretsDeleteArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "secrets.delete"
    }

    fn call(
        &self,
        ctx: Call,
        args: SecretsDeleteArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            let name = args.name;
            blocking(move || {
                let kinds = secret_name_kinds(&*host, &name)?;
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                if kinds.declared {
                    secrets
                        .feature_delete(&name)
                        .map_err(|_| secret_store_error())?;
                }
                if kinds.pending || kinds.granted {
                    secrets
                        .user_delete(&name)
                        .map_err(|_| secret_store_error())?;
                }
                Ok(EmptyReply {})
            })
            .await
        })
    }
}

static SECRETS_DELETE: Adapted<SecretsDeleteCmd> =
    Adapted::new(SecretsDeleteCmd, DEFAULT_DESCRIPTOR);

// ----- credentials.put / credentials.status / credentials.delete -----

/// The host secret-store account of the Claude Code login (the OAuth token forwarded by the
/// desktop, `CLAUDE_CODE_OAUTH_TOKEN`).
pub const CREDENTIAL_CLAUDE_KEY: &str = "features.credentials.claude.oauth-token";
/// The host secret-store account of the OpenCode auth export (JSON from `opencode auth export`).
pub const CREDENTIAL_OPENCODE_KEY: &str = "features.credentials.opencode.auth-export";

/// The one mapping of a credential backend: its fixed host secret-store account and the one
/// accepted `kind`.
pub(crate) fn backend_credential(backend: &str) -> Option<(&'static str, &'static str)> {
    match backend {
        "claude" => Some((CREDENTIAL_CLAUDE_KEY, "oauth-token")),
        "opencode" => Some((CREDENTIAL_OPENCODE_KEY, "auth-export")),
        _ => None,
    }
}

fn backend_key(backend: &str) -> Option<&'static str> {
    backend_credential(backend).map(|(key, _)| key)
}

fn credential_key(backend: &str, kind: &str) -> Option<&'static str> {
    let (key, expected) = backend_credential(backend)?;
    (expected == kind).then_some(key)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialsPutArgs {
    pub backend: String,
    pub kind: String,
    pub value: super::protocol::SecretWire,
}

impl std::fmt::Debug for CredentialsPutArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CredentialsPutArgs")
            .field("backend", &self.backend)
            .field("kind", &self.kind)
            .field("value", &self.value)
            .finish()
    }
}

/// What `backend` can run changed (its login, its program): its list is asked again at the next use.
fn forget_models(host: &dyn IpcHost, backend: &str) {
    if let Some(dir) = host.data_dir() {
        crate::agent::model_cache::forget(&dir, backend);
    }
}

pub struct CredentialsPutCmd;

impl Rpc for CredentialsPutCmd {
    type Args = CredentialsPutArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "credentials.put"
    }

    fn call(
        &self,
        ctx: Call,
        args: CredentialsPutArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let Some(key) = credential_key(&args.backend, &args.kind) else {
                return Err(IpcError::invalid_args("unknown credential"));
            };
            let value = crate::serve::agents::normalize_credential(&args.kind, args.value.expose())
                .map_err(IpcError::invalid_args)?;
            let host = ctx.host.clone();
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                secrets.feature_set(key, &value).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the credential could not be stored")
                })?;
                if key == CREDENTIAL_OPENCODE_KEY {
                    // Import the stored export on stdin when OpenCode is already installed; an
                    // export stored before the install is imported on agents.install/update. A
                    // failed import is reported (the stored export stays for a later retry) and
                    // `credentials.status` stays unconfigured until an import succeeds.
                    let identity = host.spawn_identity();
                    if let Err(e) = crate::serve::agents::import_opencode_auth(
                        identity.as_ref(),
                        secrets,
                        &value,
                    ) {
                        return Err(IpcError::new(
                            ErrorCode::Internal,
                            format!("{e}; the stored export is kept for retry"),
                        ));
                    }
                }
                forget_models(&*host, &args.backend);
                Ok(EmptyReply {})
            })
            .await
        })
    }
}

static CREDENTIALS_PUT: Adapted<CredentialsPutCmd> = Adapted::new(
    CredentialsPutCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: crate::serve::agents::CREDENTIALS_PUT_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The argument of `credentials.status` and `credentials.delete`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialsBackendArgs {
    pub backend: String,
}

/// The one `credentials.status` reply shape shared by the host and the desktop `server` feature.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsStatusReply {
    pub configured: bool,
}

pub struct CredentialsStatusCmd;

impl Rpc for CredentialsStatusCmd {
    type Args = CredentialsBackendArgs;
    type Reply = CredentialsStatusReply;

    fn name(&self) -> &'static str {
        "credentials.status"
    }

    fn call(
        &self,
        ctx: Call,
        args: CredentialsBackendArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let Some(key) = backend_key(&args.backend) else {
                return Err(IpcError::invalid_args("unknown backend"));
            };
            let host = ctx.host.clone();
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                let configured = if key == CREDENTIAL_OPENCODE_KEY {
                    crate::serve::agents::opencode_configured(secrets)
                        .map_err(|_| secret_store_error())?
                } else {
                    secrets
                        .feature_get(key)
                        .map_err(|_| secret_store_error())?
                        .is_some_and(|v| !v.is_empty())
                };
                Ok(CredentialsStatusReply { configured })
            })
            .await
        })
    }
}

static CREDENTIALS_STATUS: Adapted<CredentialsStatusCmd> =
    Adapted::new(CredentialsStatusCmd, DEFAULT_DESCRIPTOR);

/// The `credentials.delete` reply: the stored login is gone. `note` is what is left for the user
/// to do on the server itself.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CredentialsDeleteReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

pub struct CredentialsDeleteCmd;

impl Rpc for CredentialsDeleteCmd {
    type Args = CredentialsBackendArgs;
    type Reply = CredentialsDeleteReply;

    fn name(&self) -> &'static str {
        "credentials.delete"
    }

    fn call(
        &self,
        ctx: Call,
        args: CredentialsBackendArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            if backend_key(&args.backend).is_none() {
                return Err(IpcError::invalid_args("unknown backend"));
            }
            let host = ctx.host.clone();
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                let note = crate::serve::agents::forget_login(
                    host.spawn_identity().as_ref(),
                    secrets,
                    &args.backend,
                );
                // even when it failed part way
                forget_models(&*host, &args.backend);
                let note = note.map_err(|why| IpcError::new(ErrorCode::Internal, why))?;
                Ok(CredentialsDeleteReply {
                    note: note.map(str::to_string),
                })
            })
            .await
        })
    }
}

static CREDENTIALS_DELETE: Adapted<CredentialsDeleteCmd> = Adapted::new(
    CredentialsDeleteCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: crate::serve::agents::CREDENTIALS_PUT_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

// ----- agents.install / agents.update -----

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentsInstallArgs {
    pub backend: String,
}

/// The one `agents.install`/`agents.update` reply shape shared by the host and the desktop
/// `server` feature.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentsInstallReply {
    pub version: String,
}

pub struct AgentsInstallCmd {
    name: &'static str,
    update: bool,
}

impl Rpc for AgentsInstallCmd {
    type Args = AgentsInstallArgs;
    type Reply = AgentsInstallReply;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(
        &self,
        ctx: Call,
        args: AgentsInstallArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let update = self.update;
        Box::pin(async move {
            if args.backend != crate::serve::agents::BACKEND_CLAUDE
                && args.backend != crate::serve::agents::BACKEND_OPENCODE
            {
                return Err(IpcError::invalid_args("unknown backend"));
            }
            let host = ctx.host.clone();
            let backend = args.backend;
            let guard = crate::serve::agents::try_begin_install(&backend).ok_or_else(|| {
                IpcError::new(
                    ErrorCode::Unavailable,
                    "an agent install is already running for this backend",
                )
            })?;
            blocking(move || {
                let _guard = guard;
                let identity = host.spawn_identity();
                let version = crate::serve::agents::install_or_update(
                    identity.as_ref(),
                    host.secrets(),
                    &backend,
                    update,
                );
                // even when it failed part way
                forget_models(&*host, &backend);
                let version = version.map_err(|m| IpcError::new(ErrorCode::Internal, m))?;
                Ok(AgentsInstallReply { version })
            })
            .await
        })
    }
}

static AGENTS_INSTALL: Adapted<AgentsInstallCmd> = Adapted::new(
    AgentsInstallCmd {
        name: "agents.install",
        update: false,
    },
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: crate::serve::agents::INSTALL_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

static AGENTS_UPDATE: Adapted<AgentsInstallCmd> = Adapted::new(
    AgentsInstallCmd {
        name: "agents.update",
        update: true,
    },
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: crate::serve::agents::INSTALL_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

// ----- gateway.* (SPECs/server-mode-spec.md §4.3, §6) -----

fn gateway_call(
    host: &dyn crate::ipc::host::Host,
    command: &str,
    args: &ControlArgs,
) -> Result<serde_json::Value, IpcError> {
    feature_call(host, "gateway", command, args)
}

/// `command` answered by the feature that handles it (`Feature::control_call`), `feature` naming the
/// one that is missing when none does.
fn feature_call(
    host: &dyn crate::ipc::host::Host,
    feature: &str,
    command: &str,
    args: &ControlArgs,
) -> Result<serde_json::Value, IpcError> {
    host.control_call(command, args).unwrap_or_else(|| {
        Err(IpcError::new(
            ErrorCode::Unavailable,
            format!("the {feature} feature is not available"),
        ))
    })
}

pub struct GatewayConfigGetCmd;

impl Rpc for GatewayConfigGetCmd {
    type Args = NoArgs;
    type Reply = ConfigView;

    fn name(&self) -> &'static str {
        "gateway.config.get"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(
                    &*host,
                    "gateway.config.get",
                    &ControlArgs::Json(serde_json::json!({})),
                )?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the gateway config reply was invalid")
                })
            })
            .await
        })
    }
}

static GATEWAY_CONFIG_GET: Adapted<GatewayConfigGetCmd> = Adapted::new(
    GatewayConfigGetCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct GatewayConfigSetCmd;

impl Rpc for GatewayConfigSetCmd {
    type Args = ConfigSet;
    type Reply = ConfigView;

    fn name(&self) -> &'static str {
        "gateway.config.set"
    }

    fn call(
        &self,
        ctx: Call,
        args: ConfigSet,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(&*host, "gateway.config.set", &ControlArgs::Config(args))?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the gateway config reply was invalid")
                })
            })
            .await
        })
    }
}

static GATEWAY_CONFIG_SET: Adapted<GatewayConfigSetCmd> = Adapted::new(
    GatewayConfigSetCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The typed login arguments: the core `LoginArgs` with `SecretWire` fields (redacted `Debug`,
/// no `Clone`).
pub use super::protocol::LoginArgs as GatewayLoginArgs;

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayLoginReply {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub device_id: String,
    /// The login replaced the device the user had verified: the bot must be verified again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub verify_again: bool,
}

pub struct GatewayLoginCmd;

impl Rpc for GatewayLoginCmd {
    type Args = GatewayLoginArgs;
    type Reply = GatewayLoginReply;

    fn name(&self) -> &'static str {
        "gateway.login"
    }

    fn call(
        &self,
        ctx: Call,
        args: GatewayLoginArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            let args = ControlArgs::Login(args);
            blocking(move || {
                let v = gateway_call(&*host, "gateway.login", &args)?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the gateway login reply was invalid")
                })
            })
            .await
        })
    }
}

static GATEWAY_LOGIN: Adapted<GatewayLoginCmd> = Adapted::new(
    GatewayLoginCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: Duration::from_secs(40),
        feature: None,
        tools: &[],
    },
);

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayPairingReply {
    pub code: String,
    pub expires_at: u64,
}

pub struct GatewayPairingCodeCmd;

impl Rpc for GatewayPairingCodeCmd {
    type Args = NoArgs;
    type Reply = GatewayPairingReply;

    fn name(&self) -> &'static str {
        "gateway.pairing.code"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(
                    &*host,
                    "gateway.pairing.code",
                    &ControlArgs::Json(serde_json::json!({})),
                )?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the gateway pairing reply was invalid")
                })
            })
            .await
        })
    }
}

static GATEWAY_PAIRING_CODE: Adapted<GatewayPairingCodeCmd> = Adapted::new(
    GatewayPairingCodeCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct GatewayStatusCmd;

impl Rpc for GatewayStatusCmd {
    type Args = NoArgs;
    type Reply = GatewayStatus;

    fn name(&self) -> &'static str {
        "gateway.status"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(
                    &*host,
                    "gateway.status",
                    &ControlArgs::Json(serde_json::json!({})),
                )?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the gateway status reply was invalid")
                })
            })
            .await
        })
    }
}

static GATEWAY_STATUS: Adapted<GatewayStatusCmd> = Adapted::new(
    GatewayStatusCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

// ----- git.* (SPECs/server-mode-spec.md §4.3, SPECs/git-sync-spec.md "On a server") -----

/// The commands of the version history. Each answers with the status there is when it returns: a
/// clone, a sync and the making of a key go on in the feature's scope, and `git.status` says how they
/// do.
async fn git_call(
    ctx: Call,
    command: &'static str,
    args: ControlArgs,
) -> Result<HostGitStatus, IpcError> {
    let host = ctx.host.clone();
    blocking(move || {
        let v = feature_call(&*host, "git", command, &args)?;
        serde_json::from_value(v)
            .map_err(|_| IpcError::new(ErrorCode::Internal, "the git status reply was invalid"))
    })
    .await
}

/// `git.status`, `git.sync` and `git.remote.remove`: no arguments.
pub struct GitCmd {
    name: &'static str,
}

impl Rpc for GitCmd {
    type Args = NoArgs;
    type Reply = HostGitStatus;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let none = ControlArgs::Json(serde_json::json!({}));
        Box::pin(git_call(ctx, self.name, none))
    }
}

/// `git.setup` and `git.ssh.prepare`, which bring `A`.
pub struct GitArgsCmd<A> {
    name: &'static str,
    args: std::marker::PhantomData<fn(A)>,
}

impl<A> GitArgsCmd<A> {
    const fn new(name: &'static str) -> Self {
        let args = std::marker::PhantomData;
        GitArgsCmd { name, args }
    }
}

impl<A: Serialize + serde::de::DeserializeOwned + Send + 'static> Rpc for GitArgsCmd<A> {
    type Args = A;
    type Reply = HostGitStatus;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(&self, ctx: Call, args: A) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let name = self.name;
        Box::pin(async move {
            let args = serde_json::to_value(args)
                .map_err(|_| IpcError::invalid_args("the setup could not be read"))?;
            git_call(ctx, name, ControlArgs::Json(args)).await
        })
    }
}

static GIT_STATUS: Adapted<GitCmd> =
    Adapted::new(GitCmd { name: "git.status" }, DEFAULT_DESCRIPTOR);
static GIT_SETUP: Adapted<GitArgsCmd<GitSetupArgs>> =
    Adapted::new(GitArgsCmd::new("git.setup"), DEFAULT_DESCRIPTOR);
static GIT_SSH_PREPARE: Adapted<GitArgsCmd<GitSshPrepareArgs>> =
    Adapted::new(GitArgsCmd::new("git.ssh.prepare"), DEFAULT_DESCRIPTOR);
static GIT_SYNC: Adapted<GitCmd> = Adapted::new(GitCmd { name: "git.sync" }, DEFAULT_DESCRIPTOR);
static GIT_REMOTE_REMOVE: Adapted<GitCmd> = Adapted::new(
    GitCmd {
        name: "git.remote.remove",
    },
    DEFAULT_DESCRIPTOR,
);

#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayOkReply {
    pub ok: bool,
}

pub struct GatewayVerificationCmd {
    pub name: &'static str,
}

impl Rpc for GatewayVerificationCmd {
    type Args = GatewayFlowArgs;
    type Reply = GatewayOkReply;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(
        &self,
        ctx: Call,
        args: GatewayFlowArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let command = self.name;
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(&*host, command, &ControlArgs::Flow(args))?;
                serde_json::from_value(v).map_err(|_| {
                    IpcError::new(
                        ErrorCode::Internal,
                        "the gateway verification reply was invalid",
                    )
                })
            })
            .await
        })
    }
}

static GATEWAY_VERIFICATION_ACCEPT: Adapted<GatewayVerificationCmd> = Adapted::new(
    GatewayVerificationCmd {
        name: "gateway.verification.accept",
    },
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

static GATEWAY_VERIFICATION_REJECT: Adapted<GatewayVerificationCmd> = Adapted::new(
    GatewayVerificationCmd {
        name: "gateway.verification.reject",
    },
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

// ----- follow.* / chat.* / ownership.* (SPECs/server-mode-spec.md §4.3–§4.5) -----

fn host_device_id(data_dir: &Path) -> Result<String, IpcError> {
    crate::device::existing_id(data_dir)
        .ok_or_else(|| IpcError::new(ErrorCode::Internal, "the host identity is missing"))
}

fn map_chat_error(error: crate::agent::chat_store::ChatStoreError) -> IpcError {
    use crate::agent::chat_store::ChatStoreError;
    match &error {
        ChatStoreError::NotFound(_) => {
            IpcError::new(ErrorCode::NotFound, "the chat note was not found")
        }
        ChatStoreError::OwnershipChanged { .. } => {
            IpcError::new(ErrorCode::BadRequest, "the chat is not owned by this host")
        }
        ChatStoreError::Invalid(message) => IpcError::invalid_args(message.clone()),
        ChatStoreError::Io(_) => IpcError::new(ErrorCode::Internal, error.save_reason()),
    }
}

/// [`map_chat_error`] for a chat that exists: `not_found` only when its note is gone, so a client
/// never takes a vault that is away for a deleted chat.
fn map_existing_chat<'a>(
    root: &'a Path,
    chat_id: &'a str,
) -> impl Fn(crate::agent::chat_store::ChatStoreError) -> IpcError + 'a {
    move |e| map_chat_error(crate::agent::chat_store::confirm_gone(root, chat_id, e))
}

/// Load a chat note the host must own: a missing note is `not_found`, a note whose owner is
/// another device (or legacy/unowned) is `bad_request` — the one read-only ownership check.
fn load_host_owned_chat(
    root: &Path,
    chat_id: &str,
    host_device: &str,
) -> Result<(crate::agent::events::ChatSummary, String), IpcError> {
    let (summary, markdown) =
        crate::agent::chat_store::load(root, chat_id).map_err(map_existing_chat(root, chat_id))?;
    if summary.owner.as_deref() != Some(host_device) {
        return Err(IpcError::new(
            ErrorCode::BadRequest,
            "the chat is not owned by this host",
        ));
    }
    Ok((summary, markdown))
}

fn chat_meta(markdown: &str) -> Result<crate::agent::chat_store::ChatMeta, IpcError> {
    crate::agent::chat_store::meta_from_text(markdown)
        .ok()
        .flatten()
        .ok_or_else(|| IpcError::new(ErrorCode::Internal, "the chat note could not be read"))
}

fn host_writes(call: &Call) -> crate::agent::chat_store::WindowWrites {
    let state = call.host.host_workspace_state(crate::serve::SERVE_LABEL);
    crate::agent::chat_store::WindowWrites::for_state(crate::serve::SERVE_LABEL, state)
}

/// Keep a `FollowSnapshot`'s encoded `Subscribed` frame under the control frame cap with room
/// for the frame envelope: drop the oldest events until it fits, and mark `resync` with
/// `after_seq` at the last included event so the follower reads the note instead of the session
/// write failing `too_large` and looping on reconnect.
fn bound_follow_snapshot(mut snapshot: FollowSnapshot) -> Result<FollowSnapshot, IpcError> {
    const ENVELOPE_MARGIN: usize = 16 * 1024;
    let limit = super::MAX_CONTROL_FRAME_BYTES.saturating_sub(ENVELOPE_MARGIN);
    let fits = |snap: &FollowSnapshot| -> bool {
        let Ok(value) = crate::ipc::protocol::to_wire(snap) else {
            return false;
        };
        let frame = super::protocol::ControlFrame::Subscribed(super::protocol::Subscribed {
            id: 0,
            snapshot: value,
        });
        super::protocol::encode_frame_with(&frame, limit).is_ok()
    };
    if fits(&snapshot) {
        return Ok(snapshot);
    }
    let total = snapshot.events.len();
    let mut lo = 0usize;
    let mut hi = total;
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let start = total - mid;
        let mut candidate = snapshot.clone();
        candidate.events = snapshot.events[start..].to_vec();
        if fits(&candidate) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    if lo == 0 {
        snapshot.events.clear();
        if !fits(&snapshot) {
            // only questions beyond any use are this long; the stream cannot wait for them
            snapshot.open_cards = None;
        }
        if !fits(&snapshot) {
            return Err(IpcError::new(
                ErrorCode::TooLarge,
                "the follow snapshot is too large",
            ));
        }
        snapshot.resync = true;
        return Ok(snapshot);
    }
    let start = total - lo;
    snapshot.events = snapshot.events[start..].to_vec();
    snapshot.after_seq = snapshot
        .events
        .last()
        .map(|e| e.seq)
        .unwrap_or(snapshot.after_seq);
    snapshot.resync = true;
    Ok(snapshot)
}

pub struct FollowSubscribeCmd;

impl Rpc for FollowSubscribeCmd {
    type Args = FollowSubscribeArgs;
    type Reply = FollowSnapshot;

    fn name(&self) -> &'static str {
        "follow.subscribe"
    }

    fn call(
        &self,
        ctx: Call,
        args: FollowSubscribeArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let host = ctx.host.clone();
            let from_head = args.after_seq.is_none();
            let after = args.after_seq.unwrap_or(0);
            let chat_id = args.chat_id;
            let asked_stream = args.stream;
            blocking(move || {
                let host_device = host_device_id(&data_dir)?;
                let (summary, markdown) = load_host_owned_chat(&root, &chat_id, &host_device)?;
                let meta = chat_meta(&markdown)?;
                let takes = host_chats_of(host.as_ref())
                    .map(|chats| chat_takes(&chats, &host_chat(&root, &meta)))
                    .unwrap_or_else(|| ChatTakes::nothing(AGENTS_OFF));
                let sessions = host.control_chat_sessions();
                let crate::agent::session::FollowTail {
                    state,
                    events,
                    gap,
                    head,
                    stream,
                } = match &sessions {
                    Some(sessions) => sessions.follow_snapshot(
                        crate::serve::SERVE_LABEL,
                        &chat_id,
                        after,
                        asked_stream.as_deref(),
                    ),
                    None => crate::agent::session::FollowTail::none(after),
                };
                // a from-now subscribe pins the shape events [], afterSeq head, resync false
                let resync = !from_head && gap;
                // a resync reports the host's head (0 on a fresh/absent log), never the
                // client's stale `after`, so a follower restarts at the host's sequence. An
                // absent `after_seq` means "subscribe from now on": the note on disk is the
                // base, so the ring behind the head is never replayed onto it.
                let (events, after_seq) = if from_head {
                    (Vec::new(), head)
                } else if resync {
                    (events, head)
                } else {
                    let last = events.last().map(|e| e.seq).unwrap_or(after);
                    (events, last)
                };
                let open_cards = sessions
                    .map(|s| {
                        s.open_cards(crate::serve::SERVE_LABEL, &chat_id)
                            .into_iter()
                            .map(|(event, _)| crate::agent::cards::listed_opening(event))
                            .collect()
                    })
                    .unwrap_or_default();
                bound_follow_snapshot(FollowSnapshot {
                    chat_id,
                    owner_device_id: host_device,
                    owner_epoch: meta.owner_epoch.unwrap_or(0),
                    summary: Some(summary),
                    state,
                    session_id: meta.session_id,
                    after_seq,
                    events,
                    resync,
                    stream,
                    open_cards: Some(open_cards),
                    takes: Some(takes),
                })
            })
            .await
        })
    }
}

static FOLLOW_SUBSCRIBE: Adapted<FollowSubscribeCmd> = Adapted::new(
    FollowSubscribeCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct FollowUnsubscribeCmd;

impl Rpc for FollowUnsubscribeCmd {
    type Args = FollowUnsubscribeArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "follow.unsubscribe"
    }

    fn call(
        &self,
        _ctx: Call,
        _args: FollowUnsubscribeArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        // The connection owns the subscription table; the server removes the subscription on
        // the `Unsubscribe` frame (or on a successful call to this command).
        Box::pin(async { Ok(EmptyReply {}) })
    }
}

static FOLLOW_UNSUBSCRIBE: Adapted<FollowUnsubscribeCmd> = Adapted::new(
    FollowUnsubscribeCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The host holds text of the chat it cannot write: its note is older than the chat.
fn chat_not_saved() -> IpcError {
    IpcError::new(
        ErrorCode::Internal,
        "the chat could not be saved on the server",
    )
}

pub struct ChatReadCmd;

impl Rpc for ChatReadCmd {
    type Args = ChatReadArgs;
    type Reply = ChatReadReply;

    fn name(&self) -> &'static str {
        "chat.read"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatReadArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let host = ctx.host.clone();
            let chat_id = args.chat_id;
            blocking(move || {
                // a resync read must observe the host's note writer even inside its debounce
                if let Some(feature_host) = host.feature_host() {
                    crate::features::flush_host_chat(feature_host.as_ref(), &chat_id)
                        .map_err(|_| chat_not_saved())?;
                }
                let host_device = host_device_id(&data_dir)?;
                let (summary, markdown) = load_host_owned_chat(&root, &chat_id, &host_device)?;
                Ok(ChatReadReply { markdown, summary })
            })
            .await
        })
    }
}

static CHAT_READ: Adapted<ChatReadCmd> = Adapted::new(
    ChatReadCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct ChatActionCmd;

impl Rpc for ChatActionCmd {
    type Args = ChatActionArgs;
    type Reply = ChatActionReply;

    fn name(&self) -> &'static str {
        "chat.action"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatActionArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            use crate::agent::chat_store::ChatAction;
            if args.action == "stop" {
                return stop_chat(&ctx, args.chat_id).await;
            }
            let action = match args.action.as_str() {
                "rename" => ChatAction::Rename,
                "pin" => ChatAction::Pin,
                "unpin" => ChatAction::Unpin,
                "archive" => ChatAction::Archive,
                "unarchive" => ChatAction::Unarchive,
                "delete" => ChatAction::Delete,
                _ => return Err(IpcError::invalid_args("unknown chat action")),
            };
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let chat_id = args.chat_id;
            let title = args.title;
            let writes = host_writes(&ctx);
            let feature_host = ctx.host.feature_host();
            blocking(move || {
                // archive/delete take the note as the final record: flush the host writer first
                if matches!(action, ChatAction::Archive | ChatAction::Delete) {
                    if let Some(feature_host) = feature_host.as_deref() {
                        // a save that fails does not hold them back: the note goes away
                        let _ = crate::features::flush_host_chat(feature_host, &chat_id);
                    }
                }
                let host_device = host_device_id(&data_dir)?;
                let (_summary, markdown) = load_host_owned_chat(&root, &chat_id, &host_device)?;
                let meta = chat_meta(&markdown)?;
                let expected = crate::agent::chat_store::ExpectedWriter::from_meta(&meta);
                let summary = crate::agent::chat_store::action_with(
                    &root,
                    &chat_id,
                    action,
                    title.as_deref(),
                    // to the trash of the vault, like every delete on a host
                    false,
                    &expected,
                    Some(&host_device),
                    &writes,
                )
                .map_err(map_existing_chat(&root, &chat_id))?;
                // archive/delete marks its own write, so the watcher observer skips it; tell the
                // owning feature directly so the Matrix mirror and leave do not wait for the tick
                if matches!(action, ChatAction::Archive | ChatAction::Delete) {
                    if let Some(feature_host) = feature_host.as_deref() {
                        crate::features::host_chat_changed(feature_host, &chat_id);
                    }
                }
                Ok(ChatActionReply { summary })
            })
            .await
        })
    }
}

/// `chat.action` "stop": the chat's running turn ends, and every card it waits on closes. A chat
/// with nothing to stop is left as it is.
async fn stop_chat(ctx: &Call, chat_id: String) -> Result<ChatActionReply, IpcError> {
    let data_dir = call_data_dir(ctx)?;
    let root = call_vault_root(ctx)?;
    let host = ctx.host.clone();
    blocking(move || {
        let host_device = host_device_id(&data_dir)?;
        let (summary, _) = load_host_owned_chat(&root, &chat_id, &host_device)?;
        if let Some(chats) = host_chats_of(host.as_ref()) {
            chats
                .stop_turn(crate::serve::SERVE_LABEL, &chat_id)
                .map_err(|_| {
                    IpcError::new(ErrorCode::Unavailable, "The turn could not be stopped.")
                })?;
        }
        Ok(ChatActionReply {
            summary: Some(summary),
        })
    })
    .await
}

static CHAT_ACTION: Adapted<ChatActionCmd> = Adapted::new(
    ChatActionCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The chats of this host, for a command about one of their cards.
fn card_sessions(
    ctx: &Call,
) -> Result<std::sync::Arc<crate::agent::session::AgentSessions>, IpcError> {
    ctx.host.control_chat_sessions().ok_or_else(card_answered)
}

fn card_answered() -> IpcError {
    IpcError::new(ErrorCode::Conflict, crate::agent::cards::ALREADY_ANSWERED)
}

pub struct ChatCardViewCmd;

impl Rpc for ChatCardViewCmd {
    type Args = ChatCardArgs;
    type Reply = ChatCardReply;

    fn name(&self) -> &'static str {
        "chat.card.view"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatCardArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let sessions = card_sessions(&ctx)?;
            blocking(move || {
                let view =
                    sessions.card_view(crate::serve::SERVE_LABEL, &args.chat_id, &args.card_id);
                Ok(ChatCardReply { view })
            })
            .await
        })
    }
}

static CHAT_CARD_VIEW: Adapted<ChatCardViewCmd> = Adapted::new(
    ChatCardViewCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct ChatCardAnswerCmd;

impl Rpc for ChatCardAnswerCmd {
    type Args = ChatCardAnswerArgs;
    type Reply = ChatCardAnswerReply;

    fn name(&self) -> &'static str {
        "chat.card.answer"
    }

    /// The desktop is told what became of its answer by the chat's events, like every other place:
    /// one whose connection is lost here loses nothing.
    fn call(
        &self,
        ctx: Call,
        args: ChatCardAnswerArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let device = call_device_id(&ctx);
            let sessions = card_sessions(&ctx)?;
            blocking(move || {
                if sessions.by_chat(&args.chat_id).is_none() {
                    return Err(card_answered());
                }
                let place = crate::agent::cards::CardPlace::Device {
                    name: super::devices::name_of(&data_dir, &device),
                };
                sessions
                    .answer_card(
                        crate::serve::SERVE_LABEL,
                        &args.chat_id,
                        &args.card_id,
                        &args.reply,
                        place,
                    )
                    .map(|end| ChatCardAnswerReply { end })
                    .map_err(|e| {
                        if e.0 == crate::agent::cards::ALREADY_ANSWERED {
                            return card_answered();
                        }
                        // why is the host's to know: it can name a file
                        log::warn!(target: "control", "control: a card's answer could not be carried out");
                        IpcError::new(ErrorCode::Unavailable, "That could not be done. Try again.")
                    })
            })
            .await
        })
    }
}

static CHAT_CARD_ANSWER: Adapted<ChatCardAnswerCmd> = Adapted::new(
    ChatCardAnswerCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

const AGENTS_OFF: &str = "The agents of this server are off.";

/// The chats this host runs itself; `None` while its agents are off.
fn host_chats_of(host: &dyn IpcHost) -> Option<Arc<HostChats>> {
    let features = host.feature_host()?.features()?;
    crate::features::host_chats(&features)
}

fn host_chat(root: &Path, meta: &crate::agent::chat_store::ChatMeta) -> HostChat {
    HostChat::of_note(root, crate::serve::SERVE_LABEL, meta)
}

fn chat_takes(chats: &HostChats, chat: &HostChat) -> ChatTakes {
    let refused = |kind| chats.takes_files(chat, &[kind]).err();
    ChatTakes {
        no_images: refused(FileKind::Image).map(String::from),
        no_pdfs: refused(FileKind::Document).map(String::from),
        no_messages: None,
    }
}

fn running_chats(host: &dyn IpcHost) -> Result<Arc<HostChats>, IpcError> {
    host_chats_of(host).ok_or_else(|| IpcError::new(ErrorCode::Unavailable, AGENTS_OFF))
}

/// The chat a paired desktop writes to: this host owns it, and it is not put away.
fn writable_chat(data_dir: &Path, root: &Path, chat_id: &str) -> Result<HostChat, IpcError> {
    let host_device = host_device_id(data_dir)?;
    let (_, markdown) = load_host_owned_chat(root, chat_id, &host_device)?;
    let meta = chat_meta(&markdown)?;
    if meta.archived_at.is_some() {
        return Err(IpcError::new(ErrorCode::BadRequest, "the chat is archived"));
    }
    Ok(host_chat(root, &meta))
}

/// The chat's note has the message, and the agent took it: also one from before this host started,
/// and whatever became of the chat since.
fn note_has_sent(root: &Path, chat_id: &str, message_id: &str) -> Result<bool, IpcError> {
    let (_, markdown) =
        crate::agent::chat_store::load(root, chat_id).map_err(map_existing_chat(root, chat_id))?;
    let (_, body) = crate::agent::chat_store::parse_note(&markdown).map_err(map_chat_error)?;
    Ok(body
        .turns
        .iter()
        .any(|turn| turn.id == message_id && !turn.unsent))
}

fn session_uploads(ctx: &Call) -> Result<Arc<Uploads>, IpcError> {
    ctx.host
        .uploads()
        .ok_or_else(|| IpcError::new(ErrorCode::Unavailable, "files need a connection"))
}

pub struct ChatFilePutCmd;

impl Rpc for ChatFilePutCmd {
    type Args = ChatFilePutArgs;
    type Reply = ChatFilePutReply;

    fn name(&self) -> &'static str {
        "chat.file.put"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatFilePutArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let store = session_uploads(&ctx)?;
            let host = ctx.host.clone();
            blocking(move || {
                // asked at the start of each file: a chat handed over meanwhile refuses the message
                let chat = match args.offset {
                    0 => Some((
                        running_chats(host.as_ref())?,
                        writable_chat(&data_dir, &root, &args.chat_id)?,
                    )),
                    _ => None,
                };
                let takes = |kind| match &chat {
                    Some((chats, chat)) => chats.takes_files(chat, &[kind]),
                    None => Ok(()),
                };
                let file_id = args.upload_id.clone();
                let piece = uploads::Piece {
                    chat_id: args.chat_id,
                    message_id: args.message_id,
                    upload_id: args.upload_id,
                    name: args.name,
                    size: args.size,
                    offset: args.offset,
                    bytes: args.bytes,
                };
                match store.put(piece, takes) {
                    Ok(uploads::Put::More) => Ok(ChatFilePutReply::More),
                    Ok(uploads::Put::Whole) => Ok(ChatFilePutReply::Whole { file_id }),
                    Err(uploads::PutRefused::File(why)) => {
                        log::info!(target: "control", "control: a file of a desktop was refused ({})", why.class());
                        Ok(ChatFilePutReply::Refused {
                            message: why.to_string(),
                        })
                    }
                    Err(uploads::PutRefused::Busy(why)) => {
                        log::info!(target: "control", "control: no room for a file of a desktop now");
                        Ok(ChatFilePutReply::Refused {
                            message: why.into(),
                        })
                    }
                    Err(uploads::PutRefused::Gone) => Err(files_gone()),
                    Err(uploads::PutRefused::Call(why)) => {
                        Err(IpcError::new(ErrorCode::BadRequest, why))
                    }
                }
            })
            .await
        })
    }
}

static CHAT_FILE_PUT: Adapted<ChatFilePutCmd> = Adapted::new(
    ChatFilePutCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// What a desktop brought is not here (any more): it brings it again.
fn files_gone() -> IpcError {
    IpcError::new(
        ErrorCode::Conflict,
        "the files of the message are not here any more",
    )
}

pub struct ChatFileDropCmd;

impl Rpc for ChatFileDropCmd {
    type Args = ChatFileDropArgs;
    type Reply = EmptyReply;

    fn name(&self) -> &'static str {
        "chat.file.drop"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatFileDropArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            session_uploads(&ctx)?.forget(&args.chat_id, &args.message_id);
            Ok(EmptyReply {})
        })
    }
}

static CHAT_FILE_DROP: Adapted<ChatFileDropCmd> = Adapted::new(
    ChatFileDropCmd,
    CommandDescriptor {
        vault: VaultRule::Optional,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The deadline of `chat.send`: the chat's agent may have to start, and a large picture is made
/// smaller first. Past it the message goes on, and its id says later what it came to.
pub const CHAT_SEND_TIMEOUT: Duration = Duration::from_secs(120);

pub struct ChatSendCmd;

impl Rpc for ChatSendCmd {
    type Args = ChatSendArgs;
    type Reply = ChatSendReply;

    fn name(&self) -> &'static str {
        "chat.send"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatSendArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let store = session_uploads(&ctx)?;
            let host = ctx.host.clone();
            blocking(move || {
                let chats = running_chats(host.as_ref())?;
                let (chat_id, message_id) = (args.chat_id.clone(), args.message_id.clone());
                // looked at only by the first call of this message, and after it is known to be on
                // its way: a repeat gets that one's answer, whatever the chat is by then
                let look = || {
                    if note_has_sent(&root, &args.chat_id, &args.message_id)? {
                        return Ok(Look::Delivered);
                    }
                    let chat = writable_chat(&data_dir, &root, &args.chat_id)?;
                    let files = store
                        .take(&args.chat_id, &args.message_id, &args.files)
                        .ok_or_else(files_gone)?;
                    let message = HostMessage {
                        id: args.message_id,
                        text: args.text,
                        prompt: args.prompt,
                        context: args.context,
                        files,
                    };
                    Ok::<_, IpcError>(Look::Send(Box::new((chat, message))))
                };
                // who listens to the chat already (its room) goes on
                let sent = chats.send_once(
                    &chat_id,
                    &message_id,
                    SessionOrigin::HostControl,
                    None,
                    look,
                )?;
                Ok(match sent {
                    Ok(_) => ChatSendReply::Taken,
                    Err(why) => ChatSendReply::Refused {
                        message: why.to_string(),
                    },
                })
            })
            .await
        })
    }
}

static CHAT_SEND: Adapted<ChatSendCmd> = Adapted::new(
    ChatSendCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: CHAT_SEND_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct ChatFileGetCmd;

impl Rpc for ChatFileGetCmd {
    type Args = ChatFileGetArgs;
    type Reply = ChatFileGetReply;

    fn name(&self) -> &'static str {
        "chat.file.get"
    }

    fn call(
        &self,
        ctx: Call,
        args: ChatFileGetArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let root = call_vault_root(&ctx)?;
            let host = ctx.host.clone();
            blocking(move || {
                if let Some(feature_host) = host.feature_host() {
                    crate::features::flush_host_chat(feature_host.as_ref(), &args.chat_id)
                        .map_err(|_| chat_not_saved())?;
                }
                read_named_file(&root, &args)
            })
            .await
        })
    }
}

/// A piece of a picture or PDF a message of the chat names: no other path, whoever owns the chat now
/// (a desktop that took it over shows what the server still has).
fn read_named_file(root: &Path, args: &ChatFileGetArgs) -> Result<ChatFileGetReply, IpcError> {
    use std::io::{Read, Seek, SeekFrom};
    let none = || IpcError::new(ErrorCode::NotFound, "the chat has no such file");
    let (_, markdown) = crate::agent::chat_store::load(root, &args.chat_id)
        .map_err(map_existing_chat(root, &args.chat_id))?;
    let (_, body) = crate::agent::chat_store::parse_note(&markdown).map_err(map_chat_error)?;
    let named = body
        .turns
        .iter()
        .flat_map(|turn| turn.images.iter().flatten())
        .any(|path| *path == args.path);
    let (kind, _) = crate::agent::files::native_type(&args.path)
        .filter(|_| named)
        .ok_or_else(none)?;
    crate::vault_ops::confine(root, &args.path).map_err(|_| none())?;
    // as the note says it, not where a link there leads: none is followed
    let mut file = crate::open_folder::open(&root.join(&args.path)).map_err(|_| none())?;
    let size = file.metadata().map_err(|_| none())?.len();
    if size > crate::agent::files::limits().file_max_bytes(kind) {
        return Err(IpcError::new(ErrorCode::TooLarge, "the file is too large"));
    }
    let mut bytes = Vec::new();
    file.seek(SeekFrom::Start(args.offset))
        .and_then(|_| {
            file.take(uploads::PIECE_BYTES as u64)
                .read_to_end(&mut bytes)
        })
        .map_err(|_| none())?;
    Ok(ChatFileGetReply { size, bytes })
}

static CHAT_FILE_GET: Adapted<ChatFileGetCmd> = Adapted::new(
    ChatFileGetCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// The long handoff deadline: the branch-summary budget (180 s) plus margin (spec §4.3). The one
/// number of every side: the host's own take, its question to a desktop
/// (`gateway::core::agent::OWNERSHIP_ASK_TIMEOUT`) and a desktop's whole Take over, which adds its
/// margin.
pub const OWNERSHIP_TAKE_TIMEOUT: Duration = Duration::from_secs(200);

pub struct OwnershipTakeCmd;

impl Rpc for OwnershipTakeCmd {
    type Args = OwnershipTakeArgs;
    type Reply = OwnershipTakeReply;

    fn name(&self) -> &'static str {
        "ownership.take"
    }

    fn call(
        &self,
        ctx: Call,
        args: OwnershipTakeArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let requester = call_device_id(&ctx);
            if requester.is_empty() {
                return Err(IpcError::new(
                    ErrorCode::Unauthorized,
                    "the requesting device is unknown",
                ));
            }
            let writes = host_writes(&ctx);
            let host = ctx.host.clone();
            let chat_id = args.chat_id;
            let request_id = args
                .request_id
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let take = crate::agent::handoff::begin_take(&root, &chat_id, &request_id);
            let cancel = take.cancel_token();
            let _on_deadline = cancel.on_drop();
            blocking(move || {
                let _take = take;
                let replaced = devices::replaced_ids(&data_dir, &requester)
                    .map_err(|m| IpcError::new(ErrorCode::Internal, m))?;
                let host_device = host_device_id(&data_dir)?;
                let host_name = identity::load_public(&data_dir).ok().map(|i| i.name);
                let feature_host = host.feature_host();
                let sessions = host.control_chat_sessions();
                let outcome = crate::agent::handoff::host_take_over(
                    feature_host.as_deref(),
                    sessions.as_deref(),
                    &root,
                    &chat_id,
                    &host_device,
                    host_name.as_deref(),
                    crate::agent::handoff::Caller::new(&requester, &replaced),
                    &cancel,
                    crate::features::recovery::now_ms() as i64,
                    &writes,
                )
                .map_err(|e| match e {
                    crate::agent::handoff::TakeOverError::NotOwned => {
                        IpcError::new(ErrorCode::BadRequest, "the chat is not owned by this host")
                    }
                    crate::agent::handoff::TakeOverError::Conflict => IpcError::new(
                        crate::ipc::protocol::ErrorCode::Conflict,
                        super::protocol::OwnershipRefusal::Busy.text(),
                    ),
                    crate::agent::handoff::TakeOverError::Cancelled => IpcError::new(
                        crate::ipc::protocol::ErrorCode::Conflict,
                        "the take over was cancelled",
                    ),
                    crate::agent::handoff::TakeOverError::NotSaved(_) => chat_not_saved(),
                    crate::agent::handoff::TakeOverError::SummaryFailed(_) => {
                        IpcError::new(ErrorCode::Internal, "the handoff summary failed")
                    }
                    crate::agent::handoff::TakeOverError::Store(e) => {
                        map_existing_chat(&root, &chat_id)(e)
                    }
                })?;
                Ok(OwnershipTakeReply {
                    markdown: outcome.markdown,
                    epoch: outcome.epoch,
                })
            })
            .await
        })
    }
}

static OWNERSHIP_TAKE: Adapted<OwnershipTakeCmd> = Adapted::new(
    OwnershipTakeCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: OWNERSHIP_TAKE_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct OwnershipTakeCancelCmd;

impl Rpc for OwnershipTakeCancelCmd {
    type Args = OwnershipTakeCancelArgs;
    type Reply = OwnershipTakeCancelReply;

    fn name(&self) -> &'static str {
        "ownership.take_cancel"
    }

    fn call(
        &self,
        ctx: Call,
        args: OwnershipTakeCancelArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let root = call_vault_root(&ctx)?;
            let chat_id = args.chat_id;
            let request_id = args.request_id;
            blocking(move || {
                let cancelled = crate::agent::handoff::cancel_take(&root, &chat_id, &request_id);
                Ok(OwnershipTakeCancelReply { cancelled })
            })
            .await
        })
    }
}

static OWNERSHIP_TAKE_CANCEL: Adapted<OwnershipTakeCancelCmd> = Adapted::new(
    OwnershipTakeCancelCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

pub struct OwnershipGiveCmd;

impl Rpc for OwnershipGiveCmd {
    type Args = OwnershipGiveArgs;
    type Reply = OwnershipGiveReply;

    fn name(&self) -> &'static str {
        "ownership.give"
    }

    fn call(
        &self,
        ctx: Call,
        args: OwnershipGiveArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let data_dir = call_data_dir(&ctx)?;
            let root = call_vault_root(&ctx)?;
            let caller = call_device_id(&ctx);
            let writes = host_writes(&ctx);
            let chat_id = args.chat_id;
            let markdown = args.markdown;
            let epoch = args.epoch;
            let feature_host = ctx.host.feature_host();
            blocking(move || {
                let host_device = host_device_id(&data_dir)?;
                let replaced = devices::replaced_ids(&data_dir, &caller)
                    .map_err(|m| IpcError::new(ErrorCode::Internal, m))?;
                let reason = crate::agent::handoff::host_adopt_give(
                    &root,
                    &chat_id,
                    crate::agent::handoff::Caller::new(&caller, &replaced),
                    &host_device,
                    &markdown,
                    epoch,
                    &writes,
                )
                .map_err(|m| IpcError::new(ErrorCode::Internal, m))?;
                // its room hears it again at once: the desktop can write to it from here on
                if let Some(feature_host) = feature_host.as_deref().filter(|_| reason.is_none()) {
                    crate::features::host_chat_changed(feature_host, &chat_id);
                }
                Ok(OwnershipGiveReply {
                    accepted: reason.is_none(),
                    reason,
                })
            })
            .await
        })
    }
}

static OWNERSHIP_GIVE: Adapted<OwnershipGiveCmd> = Adapted::new(
    OwnershipGiveCmd,
    CommandDescriptor {
        vault: VaultRule::MustBeOpen,
        timeout: DEFAULT_CALL_TIMEOUT,
        feature: None,
        tools: &[],
    },
);

/// Build the context of one control call exactly as `SPECs/server-mode-spec.md` §4.2 prescribes:
/// `Ctx::for_control` with the vault open and this command's own endpoint, and the origin set by
/// the authenticated session. Kept here so the server and the contract tests share one path.
pub fn control_ctx(
    host: &Arc<ControlHost>,
    vault_root: PathBuf,
    command: &'static dyn Endpoint,
) -> crate::ipc::Ctx {
    let open = host.open_vaults().contains(&vault_root);
    crate::ipc::Ctx::for_control(
        host.as_ipc(),
        Some(Vault {
            root: vault_root,
            open,
        }),
        command,
    )
}
