//! The control channel's small command table (`SPECs/server-mode-spec.md` §4.3): typed `Rpc`
//! commands adapted by `ipc::registry::Adapted<T>` over the one `Call`/`Ctx` context, never the
//! local IPC/CLI registry.
//!
//! Rows implemented here: `host.info`, `vault.info`, `logs.tail`, `devices.list` /
//! `devices.revoke`, `secrets.list` / `secrets.put` / `secrets.delete`, `credentials.put` /
//! `credentials.status` (the Claude and OpenCode login rows: `CREDENTIAL_CLAUDE_KEY`,
//! `CREDENTIAL_OPENCODE_KEY`, and the OpenCode import marker recorded by `serve::agents`), and
//! `agents.install` / `agents.update`. Anything else is refused as `unknown_command`. The reply
//! shapes shared with the desktop `server` feature are `HostInfo`, `GatewayStatus`, `HostAgent`,
//! `CredentialsStatusReply` and `AgentsInstallReply` (no second copy).

use super::devices;
use super::identity;
use crate::ipc::host::{BoxFuture, Host as IpcHost};
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::registry::{
    Adapted, Call, CommandDescriptor, Endpoint, Origin, Rpc, Vault, VaultRule,
};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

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
    declared_secrets: Vec<String>,
}

impl ControlHost {
    pub fn new(
        inner: Arc<dyn IpcHost>,
        data_dir: PathBuf,
        vault: PathBuf,
        declared_secrets: Vec<String>,
    ) -> Self {
        Self {
            inner,
            data_dir,
            vault,
            declared_secrets,
        }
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
        vec![self.vault.clone()]
    }

    fn feature_live(&self, id: &str) -> bool {
        self.inner.feature_live(id)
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
        self.declared_secrets.clone()
    }

    fn data_dir(&self) -> Option<PathBuf> {
        Some(self.data_dir.clone())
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

    fn gateway_control(
        &self,
        command: &str,
        args: serde_json::Value,
    ) -> Option<Result<serde_json::Value, IpcError>> {
        self.inner.gateway_control(command, args)
    }
}

fn call_data_dir(call: &Call) -> Result<PathBuf, IpcError> {
    call.host
        .data_dir()
        .ok_or_else(|| IpcError::new(ErrorCode::Internal, "the host has no data directory"))
}

fn call_device_id(call: &Call) -> String {
    match &call.origin {
        Origin::Control { device_id } => device_id.clone(),
        _ => String::new(),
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

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, IpcError> + Send + 'static,
) -> Result<T, IpcError> {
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
static TABLE: [&'static dyn Endpoint; 19] = [
    &HOST_INFO,
    &VAULT_INFO,
    &LOGS_TAIL,
    &DEVICES_LIST,
    &DEVICES_REVOKE,
    &SECRETS_LIST,
    &SECRETS_PUT,
    &SECRETS_DELETE,
    &CREDENTIALS_PUT,
    &CREDENTIALS_STATUS,
    &AGENTS_INSTALL,
    &AGENTS_UPDATE,
    &GATEWAY_CONFIG_GET,
    &GATEWAY_CONFIG_SET,
    &GATEWAY_LOGIN,
    &GATEWAY_PAIRING_CODE,
    &GATEWAY_STATUS,
    &GATEWAY_VERIFICATION_ACCEPT,
    &GATEWAY_VERIFICATION_REJECT,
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
    /// Agent install/version/login status with the host directories and stored credentials.
    #[serde(default)]
    pub agents: Vec<super::super::serve::agents::HostAgent>,
    #[serde(default)]
    pub gateway: GatewayStatus,
    #[serde(default)]
    pub paired_devices: usize,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatus {
    #[serde(default)]
    pub state: String,
    /// Pending SAS emoji while a device verification is in progress (never logged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sas: Option<GatewaySas>,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub rooms: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewaySas {
    pub emojis: Vec<GatewayEmoji>,
    pub decimals: Vec<u16>,
    #[serde(default)]
    pub emoji_line: String,
    #[serde(default)]
    pub description_line: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayEmoji {
    pub symbol: String,
    pub description: String,
}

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
            blocking(move || {
                let identity = identity::load(&data_dir).map_err(|e| {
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
                let gateway = gateway_call(&*host, "gateway.status", serde_json::json!({}))
                    .ok()
                    .and_then(|v| serde_json::from_value::<GatewayStatus>(v).ok())
                    .unwrap_or_else(|| GatewayStatus {
                        state: "off".to_string(),
                        ..GatewayStatus::default()
                    });
                Ok(HostInfo {
                    version,
                    host_id: identity.host_id,
                    host_name: identity.name,
                    device_id,
                    vault: vault_name(&root),
                    features,
                    agents: agent_status,
                    gateway,
                    paired_devices: paired.len(),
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
    pub target: String,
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
            if !crate::logging::tail::watchable(&args.target) {
                return Err(IpcError::invalid_args("unknown log target"));
            }
            let data_dir = call_data_dir(&ctx)?;
            let target = args.target;
            let limit = args
                .limit
                .unwrap_or(200)
                .min(crate::logging::tail::TAIL_MAX_LINES);
            blocking(move || {
                Ok(crate::logging::tail::tail(
                    &data_dir.join("logs"),
                    &target,
                    limit,
                ))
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

fn store_unavailable() -> IpcError {
    IpcError::new(
        ErrorCode::Unavailable,
        "the host secret store is unavailable",
    )
}

fn secret_store_error() -> IpcError {
    IpcError::new(ErrorCode::Internal, "the host secret store is unavailable")
}

pub struct SecretsListCmd;

impl Rpc for SecretsListCmd {
    type Args = NoArgs;
    type Reply = Vec<String>;

    fn name(&self) -> &'static str {
        "secrets.list"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let declared = ctx.host.declared_host_secrets();
            let host = ctx.host.clone();
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                let mut keys = secrets
                    .feature_keys_set(&declared)
                    .map_err(|_| secret_store_error())?;
                keys.sort();
                Ok(keys)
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
            if !ctx.host.declared_host_secrets().contains(&args.name) {
                return Err(IpcError::invalid_args("unknown secret name"));
            }
            let host = ctx.host.clone();
            let name = args.name;
            let value = args.value;
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                secrets.feature_set(&name, value.expose()).map_err(|_| {
                    IpcError::new(ErrorCode::Internal, "the secret could not be stored")
                })?;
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
            if !ctx.host.declared_host_secrets().contains(&args.name) {
                return Err(IpcError::invalid_args("unknown secret name"));
            }
            let host = ctx.host.clone();
            let name = args.name;
            blocking(move || {
                let secrets = host.secrets().ok_or_else(store_unavailable)?;
                secrets
                    .feature_delete(&name)
                    .map_err(|_| secret_store_error())?;
                Ok(EmptyReply {})
            })
            .await
        })
    }
}

static SECRETS_DELETE: Adapted<SecretsDeleteCmd> =
    Adapted::new(SecretsDeleteCmd, DEFAULT_DESCRIPTOR);

// ----- credentials.put / credentials.status -----

/// The host secret-store account of the Claude Code login (the OAuth token forwarded by the
/// desktop, `CLAUDE_CODE_OAUTH_TOKEN`).
pub const CREDENTIAL_CLAUDE_KEY: &str = "features.credentials.claude.oauth-token";
/// The host secret-store account of the OpenCode auth export (JSON from `opencode auth export`).
pub const CREDENTIAL_OPENCODE_KEY: &str = "features.credentials.opencode.auth-export";

/// The one mapping of a credential backend: its fixed host secret-store account and the one
/// accepted `kind`.
fn backend_credential(backend: &str) -> Option<(&'static str, &'static str)> {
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CredentialsStatusArgs {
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
    type Args = CredentialsStatusArgs;
    type Reply = CredentialsStatusReply;

    fn name(&self) -> &'static str {
        "credentials.status"
    }

    fn call(
        &self,
        ctx: Call,
        args: CredentialsStatusArgs,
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
            blocking(move || {
                let identity = host.spawn_identity();
                let version = crate::serve::agents::install_or_update(
                    identity.as_ref(),
                    host.secrets(),
                    &backend,
                    update,
                )
                .map_err(|m| IpcError::new(ErrorCode::Internal, m))?;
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
    args: serde_json::Value,
) -> Result<serde_json::Value, IpcError> {
    match host.gateway_control(command, args) {
        Some(result) => result,
        None => Err(IpcError::new(
            ErrorCode::Unavailable,
            "the gateway feature is not available",
        )),
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayConfigView {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub homeserver: String,
    #[serde(default)]
    pub bot_user: String,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub default_project: String,
    #[serde(default)]
    pub default_agent: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub command_approvals: bool,
    #[serde(default)]
    pub approval_timeout: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayConfigSetArgs {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homeserver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_approvals: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_timeout: Option<u64>,
}

pub struct GatewayConfigGetCmd;

impl Rpc for GatewayConfigGetCmd {
    type Args = NoArgs;
    type Reply = GatewayConfigView;

    fn name(&self) -> &'static str {
        "gateway.config.get"
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(&*host, "gateway.config.get", serde_json::json!({}))?;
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
    type Args = GatewayConfigSetArgs;
    type Reply = GatewayConfigView;

    fn name(&self) -> &'static str {
        "gateway.config.set"
    }

    fn call(
        &self,
        ctx: Call,
        args: GatewayConfigSetArgs,
    ) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        Box::pin(async move {
            let host = ctx.host.clone();
            let value = serde_json::to_value(&args).map_err(|_| {
                IpcError::new(ErrorCode::InvalidArgs, "the gateway config is invalid")
            })?;
            blocking(move || {
                let v = gateway_call(&*host, "gateway.config.set", value)?;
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

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayLoginArgs {
    pub homeserver: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<String>,
}

impl std::fmt::Debug for GatewayLoginArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GatewayLoginArgs")
            .field("homeserver", &self.homeserver)
            .field("user", &self.user)
            .field("password", &self.password.as_deref().map(|_| "<redacted>"))
            .field(
                "access_token",
                &self.access_token.as_deref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayLoginReply {
    #[serde(default)]
    pub ok: bool,
    #[serde(default)]
    pub user_id: String,
    #[serde(default)]
    pub device_id: String,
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
            let value = serde_json::to_value(&args).map_err(|_| {
                IpcError::new(ErrorCode::InvalidArgs, "the login arguments are invalid")
            })?;
            blocking(move || {
                let v = gateway_call(&*host, "gateway.login", value)?;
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
        timeout: Duration::from_secs(30),
        feature: None,
        tools: &[],
    },
);

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
                let v = gateway_call(&*host, "gateway.pairing.code", serde_json::json!({}))?;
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
                let v = gateway_call(&*host, "gateway.status", serde_json::json!({}))?;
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GatewayOkReply {
    pub ok: bool,
}

pub struct GatewayVerificationCmd {
    pub name: &'static str,
    pub command: &'static str,
}

impl Rpc for GatewayVerificationCmd {
    type Args = NoArgs;
    type Reply = GatewayOkReply;

    fn name(&self) -> &'static str {
        self.name
    }

    fn call(&self, ctx: Call, _args: NoArgs) -> BoxFuture<'static, Result<Self::Reply, IpcError>> {
        let command = self.command;
        Box::pin(async move {
            let host = ctx.host.clone();
            blocking(move || {
                let v = gateway_call(&*host, command, serde_json::json!({}))?;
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
        command: "gateway.verification.accept",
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
        command: "gateway.verification.reject",
    },
    CommandDescriptor {
        vault: VaultRule::Optional,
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
    crate::ipc::Ctx::for_control(
        host.as_ipc(),
        Some(Vault {
            root: vault_root,
            open: true,
        }),
        command,
    )
}
