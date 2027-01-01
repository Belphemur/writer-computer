//! `plugin:server|*` commands (`SPECs/server-mode-spec.md` §5.2): the host list in
//! `<app data>/servers.json`, pairing and setup over the control channel, the Docker target
//! runner (no Docker client crate: the `docker` CLI through the bounded process runner), agent
//! install/update and login forwarding. All disk/process/network work runs on `commands::blocking`;
//! nothing logs a token, credential or pin.

use super::control::{
    self, AgentsInstallReply, CredentialsStatusReply, GatewayStatus, HostAgent, HostInfo, LogLine,
    CREDENTIALS_PUT, HOST_INFO, INSTALL, SHORT,
};
use super::questions::{self, Behind, Question};
use super::store::{self, normalized_context, HostRecord, HostSummary};
use crate::commands::blocking;
use crate::control::commands::{
    CredentialsDeleteReply, ListedSecret, SecretsDeleteArgs, SecretsPutArgs,
};
use crate::control::protocol::{ControlError, ControlErrorCode, SecretWire};
use crate::error::AppError;
use crate::features::scope::CancelToken;
use crate::plugin_secrets::PluginSecrets;
use crate::secret_entry::Purpose;
use crate::serve::health::{VAULT_FAILED, VAULT_OPENING};
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, Runtime};

pub(super) fn app_data<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, AppError> {
    app.path()
        .app_data_dir()
        .map_err(|_| AppError::Io("the app data folder is not available".into()))
}

fn secrets_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<tauri::State<'_, PluginSecrets>, AppError> {
    app.try_state::<PluginSecrets>()
        .ok_or_else(|| AppError::Io("the secret store is not available".into()))
}

/// Whether this desktop may move a chat with `owner` to a host: true for an unowned note or one
/// this device owns (including replaced ids), false when another device/host owns it.
#[tauri::command]
pub async fn server_can_move_chat<R: Runtime>(
    owner: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || {
        let Some(owner) = owner.filter(|o| !o.trim().is_empty()) else {
            return Ok(true);
        };
        let data = app_data(&app)?;
        let id = crate::device::desktop_id(&data)
            .ok_or_else(|| AppError::Io("the device identity is not available".into()))?;
        Ok(crate::device::is_own_replaced_id(&id, &owner))
    })
    .await
}

/// Emitted after any successful change to the configured host list (update, remove, pair), and when
/// an operation on a server began or ended ([`ConnectionRegistry::on_operation`]): the desktop
/// listens for it to re-evaluate host-dependent affordances (Move to server) and to show the
/// operation.
pub(crate) const HOSTS_CHANGED: &str = "server:hosts-changed";

pub(super) fn hosts_changed<R: Runtime>(app: &tauri::AppHandle<R>) {
    let _ = app.emit(HOSTS_CHANGED, ());
}

fn device_identity<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<(String, String), AppError> {
    let data = app_data(app)?;
    let id = crate::device::desktop_id(&data)
        .ok_or_else(|| AppError::Io("the device identity is not available".into()))?;
    Ok((id, crate::device::name()))
}

pub(super) fn io_err(e: String) -> AppError {
    AppError::Io(e)
}

/// The record of the server `id`.
pub(super) fn stored_host(data: &Path, id: &str) -> Result<HostRecord, AppError> {
    store::find(data, id)
        .map_err(io_err)?
        .ok_or_else(|| AppError::NotFound("host".into()))
}

fn text_field(value: &str, max: usize, what: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > max || trimmed.chars().any(char::is_control) {
        return Err(format!("{what} is empty or too long"));
    }
    Ok(trimmed.to_string())
}

/// A short plain name used as a key, an argument or a Docker name: trimmed, 1 to `max` bytes, a
/// letter or digit first, then letters, digits or `extra`. Never an option, a path, a list
/// separator or anything a shell reads.
pub(super) fn plain_name(value: &str, max: usize, extra: &[char]) -> Option<String> {
    let value = value.trim();
    let mut chars = value.chars();
    let first = chars.next()?;
    (value.len() <= max
        && first.is_ascii_alphanumeric()
        && chars.all(|c| c.is_ascii_alphanumeric() || extra.contains(&c)))
    .then(|| value.to_string())
}

fn validate_key_field(value: &str, what: &str) -> Result<(), String> {
    plain_name(value, 64, &['-', '_', '.'])
        .map(|_| ())
        .ok_or_else(|| format!("{what} is invalid"))
}

pub(super) fn validate_container_name(name: &str) -> Result<(), String> {
    plain_name(name, 128, &['-', '_', '.'])
        .map(|_| ())
        .ok_or_else(|| "the container name is invalid".into())
}

pub(super) fn validate_volume_name(name: &str) -> Result<(), String> {
    validate_container_name(name).map_err(|_| "the volume name is invalid".into())
}

fn validate_context(context: &str) -> Result<(), String> {
    let trimmed = context.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("the Docker context is invalid".into());
    }
    Ok(())
}

pub(super) fn validate_image(image: &str) -> Result<(), String> {
    let trimmed = image.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("the image name is invalid".into());
    }
    Ok(())
}

fn validate_host_record(record: &HostRecord) -> Result<(), String> {
    validate_key_field(&record.id, "host id")?;
    validate_key_field(&record.host_id, "host identity")?;
    validate_key_field(&record.device_id, "device id")?;
    text_field(&record.name, 128, "host name")?;
    control::parse_addr(&record.address).map_err(|_| "the host address is invalid".to_string())?;
    if let Some(version) = &record.version {
        text_field(version, 64, "version")?;
    }
    if let Some(last_seen) = record.last_seen {
        if !last_seen.is_finite() || last_seen < 0.0 {
            return Err("last seen is invalid".into());
        }
    }
    if let Some(context) = &record.context {
        validate_context(context)?;
    }
    if let Some(container) = &record.container {
        validate_container_name(container)?;
    }
    if let Some(volume) = &record.data_volume {
        validate_volume_name(volume)?;
    }
    for volume in [record.vault_volume(), record.secrets_volume()] {
        volume.map(validate_volume_name).transpose()?;
    }
    Ok(())
}

/// Trim every text field of a host record before validation/storage, so padded input never
/// lands in `servers.json` or `server_hosts_list`.
pub(crate) fn trim_record(host: &mut HostRecord) {
    host.id = host.id.trim().to_string();
    host.name = host.name.trim().to_string();
    host.address = host.address.trim().to_string();
    host.host_id = host.host_id.trim().to_string();
    host.device_id = host.device_id.trim().to_string();
    for value in [
        &mut host.version,
        &mut host.container,
        &mut host.data_volume,
    ]
    .into_iter()
    .flatten()
    {
        *value = value.trim().to_string();
    }
    host.context = host
        .context
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(str::to_string);
}

fn validate_host_patch(id: &str, patch: &HostPatch) -> Result<(), String> {
    validate_key_field(id, "host id")?;
    if let Some(name) = &patch.name {
        text_field(name, 128, "host name")?;
    }
    if let Some(address) = &patch.address {
        control::parse_addr(address).map_err(|_| "the host address is invalid".to_string())?;
    }
    if let Some(version) = &patch.version {
        text_field(version, 64, "version")?;
    }
    if let Some(last_seen) = patch.last_seen {
        if !last_seen.is_finite() || last_seen < 0.0 {
            return Err("last seen is invalid".into());
        }
    }
    Ok(())
}

fn validate_secret_text(value: &str, max: usize, what: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > max || trimmed.chars().any(char::is_control) {
        return Err(format!("the {what} is invalid"));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HostPatch {
    pub name: Option<String>,
    pub address: Option<String>,
    pub version: Option<String>,
    pub last_seen: Option<f64>,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostCheck {
    /// `connected`, `offline` or `not-paired`.
    pub status: String,
    pub version: Option<String>,
    pub host_name: Option<String>,
    pub vault: Option<String>,
    /// Why it is not connected; of a connected host, what the user should know about it.
    pub error: Option<String>,
    #[serde(default)]
    pub agents: Vec<HostAgent>,
    #[serde(default)]
    pub gateway: GatewayStatus,
    /// As [`HostInfo`] has them.
    pub confinement: Option<String>,
    pub python: Option<String>,
    pub safe_mode: bool,
    pub crash_disabled: Vec<String>,
}

impl HostCheck {
    fn not_connected(status: &str, error: String) -> Self {
        Self {
            status: status.into(),
            version: None,
            host_name: None,
            vault: None,
            error: Some(error),
            agents: Vec::new(),
            gateway: GatewayStatus::default(),
            confinement: None,
            python: None,
            safe_mode: false,
            crash_disabled: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ServerDevice {
    pub device_id: String,
    pub name: String,
    pub created_at: f64,
    pub this_device: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DockerContext {
    pub name: String,
    pub current: bool,
    pub endpoint: Option<String>,
    /// Computed once in Rust from the context endpoint (`unix://`/`npipe://` is local); the
    /// setup dialog never re-derives locality from the context name.
    pub local: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DockerInfo {
    pub found: bool,
    pub contexts: Vec<DockerContext>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StartServerInput {
    pub name: String,
    pub context: Option<String>,
    pub vault_path: Option<String>,
    pub vault_volume: Option<String>,
    pub data_volume: Option<String>,
    /// A folder on the Docker machine or a volume; blank: in the data volume.
    pub secrets_source: Option<String>,
    pub port: u16,
    pub bind: String,
    pub address: Option<String>,
    pub image: Option<String>,
}

#[derive(Serialize)]
struct BackendArgs {
    backend: String,
}

#[derive(Serialize)]
struct CredentialsPutArgs {
    backend: String,
    kind: String,
    value: String,
}

#[derive(Serialize)]
struct LogsTailArgs {
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceArgs {
    device_id: String,
}

#[tauri::command]
pub async fn server_hosts_list<R: Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Vec<HostSummary>, AppError> {
    blocking(move || {
        let registry = connections_of(&app)?;
        store::summaries(&app_data(&app)?, |id| registry.operation_on(id)).map_err(io_err)
    })
    .await
}

/// The Docker contexts a new server is being set up in now, whichever window asked for it: it has
/// no row in the list yet.
#[tauri::command]
pub async fn server_setups<R: Runtime>(app: tauri::AppHandle<R>) -> Result<Vec<String>, AppError> {
    blocking(move || Ok(connections_of(&app)?.setups())).await
}

/// The one dialog about `host`, while it is held. `None`: another one about it is open already.
pub(super) fn question_about<R: Runtime>(
    app: &tauri::AppHandle<R>,
    host: &HostRecord,
) -> Result<Option<super::connections::Operating>, AppError> {
    let keys = [&host.id, &host.host_id].map(|id| OperationKey::Question(id.clone()));
    connections_of(app)?.begin_question(keys.into())
}

/// The user's answer to `question` in the native dialog; `held` is what keeps another one about the
/// same server away. One that `stop` or the end of the feature ends is a no: what the dialog still
/// on the screen answers is not read.
pub(super) fn ask_user<R: Runtime>(
    app: &tauri::AppHandle<R>,
    _held: &super::connections::Operating,
    question: Question,
    stop: &StopSignal,
) -> Result<bool, AppError> {
    let confirm = app
        .try_state::<crate::commands::confirm::ConfirmPort>()
        .ok_or_else(|| AppError::Refused(crate::secret_confirm::UNAVAILABLE.into()))?
        .0
        .clone();
    let ask = move || confirm.confirm(question.title, &question.message, question.yes);
    let answer = connections_of(app)?.ask_user_until_stopped(stop, ask);
    Ok(answer.unwrap_or(false))
}

/// What the user said yes to in one pairing: its next try does not ask again.
pub(crate) type Agreed = parking_lot::Mutex<Option<store::IdentityChange>>;

/// The user's yes to `record` (and `pin`) taking the place of a server this desktop knows; `None`
/// when it takes nobody's. Asked once for one change (`agreed`). The save checks the answer against
/// what is stored then ([`store::save_host_and_secret`]).
pub(crate) fn agreed_identity<R: Runtime>(
    app: &tauri::AppHandle<R>,
    record: &HostRecord,
    pin: Option<&str>,
    stop: &StopSignal,
    agreed: &Agreed,
) -> Result<Option<store::IdentityChange>, AppError> {
    let change =
        store::identity_change(&app_data(app)?, &*secrets_of(app)?, record, pin).map_err(io_err)?;
    let Some(change) = change else {
        return Ok(None);
    };
    if agreed.lock().as_ref() == Some(&change) {
        return Ok(Some(change));
    }
    let held = question_about(app, record)?
        .ok_or_else(|| AppError::Refused(Operation::Ask.running().into()))?;
    let question = questions::replace(&change.server, &record.address);
    if !ask_user(app, &held, question, stop)? {
        return Err(AppError::Refused("The server was not replaced.".into()));
    }
    *agreed.lock() = Some(change.clone());
    Ok(Some(change))
}

/// The one write of a paired host: its record and secret, and a connection to what they say now.
pub(crate) fn save_host<R: Runtime>(
    app: &tauri::AppHandle<R>,
    mut record: HostRecord,
    secret: Option<(&str, &str)>,
    agreed: Option<&store::IdentityChange>,
) -> Result<HostRecord, String> {
    // The paired host supplies some of these fields: the same trim and validation as every other
    // record write, so a malformed version or device id never lands in servers.json.
    trim_record(&mut record);
    validate_host_record(&record)?;
    if let Some((token, pin)) = secret {
        validate_secret_text(token, 256, "token")?;
        validate_secret_text(pin, 128, "pin")?;
    }
    let secrets = secrets_of(app).map_err(|e| e.to_string())?;
    let data = app_data(app).map_err(|e| e.to_string())?;
    let saved = store::save_host_and_secret(&data, &secrets, record, secret, agreed)?;
    restart_host_connection(app, &saved.id);
    Ok(saved)
}

#[tauri::command]
pub async fn server_host_update<R: Runtime>(
    id: String,
    patch: HostPatch,
    app: tauri::AppHandle<R>,
) -> Result<HostRecord, AppError> {
    blocking(move || {
        validate_host_patch(&id, &patch).map_err(AppError::Refused)?;
        let data = app_data(&app)?;
        let old_address = store::find(&data, &id).map_err(io_err)?.map(|h| h.address);
        let new_address = patch.address.as_deref().map(|a| a.trim().to_string());
        let updated = store::update_host(&data, &id, |host| {
            if let Some(name) = patch.name {
                host.name = name.trim().to_string();
            }
            if let Some(address) = patch.address {
                host.address = address.trim().to_string();
            }
            if let Some(version) = patch.version {
                host.version = Some(version.trim().to_string());
            }
            if let Some(last_seen) = patch.last_seen {
                host.last_seen = Some(last_seen);
            }
        })
        .map_err(AppError::Refused)?;
        let updated = updated.ok_or_else(|| AppError::NotFound("host".into()))?;
        if let Some(address) = new_address {
            if old_address.as_deref() != Some(address.as_str()) {
                // the persistent client carries its own address
                restart_host_connection(&app, &id);
            }
        }
        hosts_changed(&app);
        Ok(updated)
    })
    .await
}

/// How a removal the user was asked about ended. A refusal is an error of the command instead: the
/// removal did not begin, and nothing was removed.
#[derive(Debug, Serialize, specta::Type)]
#[serde(tag = "end", rename_all = "lowercase")]
pub enum RemovalEnd {
    #[serde(rename_all = "camelCase")]
    Removed {
        /// The server's deploy keys that are still on their forge.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        keys_left: Vec<super::git_setup::KeyLeft>,
    },
    /// The user said no.
    Kept,
    /// It began and failed: the entry is still there, and what it names may be half gone.
    #[serde(rename_all = "camelCase")]
    Failed {
        error: AppError,
        /// Its container is known to be gone: the server does not run.
        container_gone: bool,
    },
}

/// Drops the host from this computer and leaves the server itself alone. `None`: the user is being
/// asked about it already.
#[tauri::command]
pub async fn server_host_remove<R: Runtime>(
    id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<RemovalEnd>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let removal = Removal {
            what: Operation::Forget,
            // Docker is not asked: this is the way out when it does not answer
            behind: &|_| Ok(Behind::NoContainer),
            question: &|host, chats, _| questions::forget(host, chats),
            window: &window,
        };
        remove_on_yes(&app, &id, removal, |data, secrets, host, _| {
            store::remove_host_and_secret(data, secrets, &host.id).map_err(io_err)
        })
    })
    .await
}

pub(super) fn stored_connection<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
) -> Result<(HostRecord, String, String, String, String), AppError> {
    let data = app_data(app)?;
    let host = store::find(&data, id)
        .map_err(io_err)?
        .ok_or_else(|| AppError::NotFound("host".into()))?;
    let secret = store::host_secret(&*secrets_of(app)?, &host.host_id)
        .map_err(io_err)?
        .ok_or_else(|| AppError::Refused("this host has no stored device token".into()))?;
    let (device_id, device_name) = device_identity(app)?;
    Ok((host, secret.token, secret.pin, device_id, device_name))
}

/// How the error of a sent value begins that the server may have stored
/// (`shared/secret-errors.json`; the page reads the same file).
pub(crate) fn maybe_stored() -> &'static str {
    #[derive(serde::Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Codes {
        maybe_stored: String,
    }
    static CODES: std::sync::OnceLock<Codes> = std::sync::OnceLock::new();
    let codes = CODES.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/secret-errors.json"))
            .expect("shared/secret-errors.json")
    });
    &codes.maybe_stored
}

/// Why a write to a server failed, for the person. A write the server may have done begins with
/// [`maybe_stored`], so nobody is told that it was not.
pub(super) fn write_failed(error: ControlError) -> String {
    if error.may_be_done() {
        format!("{}: {}", maybe_stored(), error.message)
    } else {
        error.message
    }
}

/// A server as it was when something for it began: a value typed, printed or exported later goes to
/// this address, with this certificate, or nowhere. The record can be rewritten meanwhile by
/// anything that runs in the main window, so it is never resolved again by its id alone.
#[derive(Clone)]
pub(crate) struct Target {
    pub(super) host: HostRecord,
    token: String,
    pin: String,
    device_id: String,
    device_name: String,
}

impl Target {
    pub(super) fn of<R: Runtime>(app: &tauri::AppHandle<R>, id: &str) -> Result<Self, AppError> {
        let (host, token, pin, device_id, device_name) = stored_connection(app, id)?;
        Ok(Self {
            host,
            token,
            pin,
            device_id,
            device_name,
        })
    }

    fn is_same_server(&self, other: &Target) -> bool {
        (
            &self.host.id,
            &self.host.host_id,
            &self.host.address,
            &self.pin,
        ) == (
            &other.host.id,
            &other.host.host_id,
            &other.host.address,
            &other.pin,
        )
    }

    /// The same server as it is recorded now, with the token of now: pairing it again changes only
    /// that. Refused when the record names another address or certificate, or none.
    pub(super) fn unchanged<R: Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
    ) -> Result<Target, AppError> {
        let now = Target::of(app, &self.host.id)?;
        if !now.is_same_server(self) {
            return Err(AppError::Refused(
                "This server was changed meanwhile. Nothing was sent: start again.".into(),
            ));
        }
        Ok(now)
    }

    /// What the persistent connection to it is made of.
    pub(super) fn persistent(self) -> super::connection::PersistentConfig {
        super::connection::PersistentConfig::production(
            self.host.id,
            self.host.device_id,
            self.host.address,
            self.pin,
            self.device_id,
            self.device_name,
            self.token,
        )
    }

    pub(super) fn call_typed<T: serde::de::DeserializeOwned, A: Serialize>(
        &self,
        limit: Duration,
        cmd: &str,
        args: Option<&A>,
    ) -> Result<T, ControlError> {
        control::call_typed(
            &self.host.address,
            &self.pin,
            &self.token,
            &self.device_id,
            &self.device_name,
            limit,
            cmd,
            args,
        )
    }

    pub(super) fn call<T: serde::de::DeserializeOwned, A: Serialize>(
        &self,
        limit: Duration,
        cmd: &str,
        args: Option<&A>,
    ) -> Result<T, AppError> {
        self.call_typed(limit, cmd, args)
            .map_err(|e| AppError::Refused(e.message))
    }

    /// Send a value that was given for this server: refused when the record names another one now.
    /// The error is [`write_failed`]'s.
    fn send_value<R: Runtime, A: Serialize>(
        &self,
        app: &tauri::AppHandle<R>,
        limit: Duration,
        cmd: &str,
        args: &A,
    ) -> Result<(), AppError> {
        self.unchanged(app)?
            .call_typed::<serde_json::Value, _>(limit, cmd, Some(args))
            .map(|_| ())
            .map_err(|e| AppError::Refused(write_failed(e)))
    }
}

/// Classify a failed `host.info` by the typed control error code (never by message substrings):
/// `unauthorized` means the stored device token is no longer accepted (`not-paired`); anything
/// else is `offline`.
pub(crate) fn host_check_for_control_error(
    error: crate::control::protocol::ControlError,
) -> HostCheck {
    let status = if error.code == crate::control::protocol::ControlErrorCode::Unauthorized {
        "not-paired"
    } else {
        "offline"
    };
    HostCheck::not_connected(status, error.message)
}

#[tauri::command]
pub async fn server_test_connection<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<HostCheck, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let host = store::find(&data, &id)
            .map_err(io_err)?
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        // a missing token is "not paired"; a malformed secret store stays an explicit error
        let secret = store::host_secret(&*secrets_of(&app)?, &host.host_id).map_err(io_err)?;
        let Some(secret) = secret else {
            return Ok(HostCheck::not_connected(
                "not-paired",
                "this host has no stored device token".into(),
            ));
        };
        let (device_id, device_name) = device_identity(&app)?;
        let (token, pin) = (secret.token, secret.pin);
        match control::call_typed::<HostInfo, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            HOST_INFO,
            "host.info",
            None,
        ) {
            Ok(info) => {
                let data = app_data(&app)?;
                let now = crate::features::recovery::now_ms() as f64;
                // locked read-modify-write: re-reads inside the lock and no-ops when the host was
                // removed meanwhile (never resurrects or loses another call's metadata)
                let _ = store::update_host(&data, &id, |h| {
                    h.version = Some(info.version.clone());
                    h.last_seen = Some(now);
                });
                Ok(HostCheck {
                    status: "connected".into(),
                    version: Some(info.version),
                    host_name: Some(info.host_name),
                    vault: Some(info.vault),
                    error: info.warning,
                    agents: info.agents,
                    gateway: info.gateway,
                    confinement: info.confinement,
                    python: info.python,
                    safe_mode: info.safe_mode,
                    crash_disabled: info.crash_disabled,
                })
            }
            Err(error) => Ok(host_check_for_control_error(error)),
        }
    })
    .await
}

#[tauri::command]
pub async fn server_info<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<HostInfo, AppError> {
    blocking(move || Target::of(&app, &id)?.call::<HostInfo, ()>(HOST_INFO, "host.info", None))
        .await
}

/// The record a pairing makes, before the host said more than its id.
fn paired_record(host_id: &str, name: &str, address: &str) -> HostRecord {
    HostRecord {
        id: host_id.to_string(),
        name: name.to_string(),
        address: address.to_string(),
        host_id: host_id.to_string(),
        device_id: String::new(),
        version: None,
        last_seen: None,
        context: None,
        container: None,
        data_volume: None,
        setup: None,
        run_shape: None,
        legacy_vault_volume: None,
    }
}

pub(crate) fn store_paired<R: Runtime>(
    app: &tauri::AppHandle<R>,
    paired: &control::Paired,
    name: String,
    address: String,
    pin: String,
    place: store::Place,
    agreed: Option<&store::IdentityChange>,
) -> Result<HostRecord, String> {
    let mut record = HostRecord {
        device_id: paired.host_device_id.clone(),
        version: paired.host_version.clone(),
        last_seen: Some(crate::features::recovery::now_ms() as f64),
        ..paired_record(&paired.host_id, &name, &address)
    };
    record.set_place(place);
    let secret = Some((paired.token.as_str(), pin.as_str()));
    let saved = save_host(app, record, secret, agreed)?;
    let data = app_data(app).map_err(|e| e.to_string())?;
    // the server answered there with its certificate: this address is no surprise any more
    if let Err(e) = store::address_paired(&data, &saved.id) {
        log::warn!(target: "server", "the changed address of a server is still shown: {e}");
    }
    Ok(saved)
}

#[allow(clippy::too_many_arguments)]
fn pair_and_store<R: Runtime>(
    app: &tauri::AppHandle<R>,
    name: String,
    address: String,
    pin: String,
    expected_host_id: String,
    code: String,
    place: store::Place,
    stop: &StopSignal,
    agreed: &Agreed,
) -> Result<HostRecord, ControlError> {
    let (device_id, device_name) =
        device_identity(app).map_err(|e| ControlError::internal(e.to_string()))?;
    // before the code is used up; the host id of the pairing output is the record's id
    let refused = |e: String| ControlError::new(ControlErrorCode::Conflict, e);
    let expected = paired_record(&expected_host_id, &name, &address);
    let data = app_data(app).map_err(|e| ControlError::internal(e.to_string()))?;
    store::replaced_by(&data, &expected).map_err(refused)?;
    let agreed = agreed_identity(app, &expected, Some(&pin), stop, agreed)
        .map_err(|e| refused(e.to_string()))?;
    let stopped = || ControlError::new(ControlErrorCode::Conflict, STOPPED);
    if stop.is_stopped() {
        return Err(stopped());
    }
    let paired = control::pair(
        &address,
        &pin,
        &device_id,
        &device_name,
        &expected_host_id,
        &code,
        HOST_INFO,
    )?;
    let revoke_orphan = |address: &str, pin: &str, paired: &control::Paired| {
        // S10: a refused record must not leave an orphan device on the host. The host stored the
        // device under the desktop's own id from the pairing Hello (the `PairIssued` device id is
        // the host's), so the revoke authenticates and names that same desktop id.
        let args = serde_json::json!({ "deviceId": device_id });
        let _ = control::call::<serde_json::Value, _>(
            address,
            pin,
            &paired.token,
            &device_id,
            &device_name,
            control::SHORT,
            "devices.revoke",
            Some(&args),
        );
    };
    if paired.host_id != expected_host_id {
        revoke_orphan(&address, &pin, &paired);
        return Err(ControlError::internal(
            "the host identity did not match the pairing output",
        ));
    }
    if !stop.keep() {
        revoke_orphan(&address, &pin, &paired);
        return Err(stopped());
    }
    // The host already stored the device and consumed the code: store the record and the token
    // now, before anything that can fail (A6). `host.info` below is best effort only.
    let saved = match store_paired(
        app,
        &paired,
        name,
        address.clone(),
        pin.clone(),
        place,
        agreed.as_ref(),
    ) {
        Ok(saved) => saved,
        Err(e) => {
            revoke_orphan(&address, &pin, &paired);
            return Err(ControlError::internal(e));
        }
    };
    if let Ok(target) = Target::of(app, &saved.id) {
        if let Ok(info) = target.call_typed::<HostInfo, ()>(HOST_INFO, "host.info", None) {
            let now = crate::features::recovery::now_ms() as f64;
            if let Ok(Some(updated)) = store::update_host(&data, &saved.id, |h| {
                h.version = Some(info.version.clone());
                h.last_seen = Some(now);
            }) {
                return Ok(updated);
            }
        }
    }
    Ok(saved)
}

#[tauri::command]
pub async fn server_pair<R: Runtime>(
    name: String,
    address: String,
    pin: String,
    host_id: String,
    code: String,
    app: tauri::AppHandle<R>,
) -> Result<HostRecord, AppError> {
    blocking(move || {
        let name = text_field(&name, 128, "host name").map_err(AppError::Refused)?;
        control::parse_addr(&address)
            .map_err(|_| AppError::Refused("the host address is invalid".into()))?;
        validate_secret_text(&pin, 128, "pin").map_err(AppError::Refused)?;
        validate_key_field(&host_id, "host identity").map_err(AppError::Refused)?;
        validate_secret_text(&code, 64, "pairing code").map_err(AppError::Refused)?;
        let saved = pair_and_store(
            &app,
            name,
            address.trim().to_string(),
            pin.trim().to_string(),
            host_id.trim().to_string(),
            code.trim().to_string(),
            store::Place::default(),
            &StopSignal::default(),
            &Agreed::default(),
        )
        .map_err(control_err)?;
        hosts_changed(&app);
        Ok(saved)
    })
    .await
}

/// The last lines of a paired host's log: of one target, or of all of it without a `target`.
#[tauri::command]
pub async fn server_logs_tail<R: Runtime>(
    id: String,
    target: Option<String>,
    limit: Option<u32>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<LogLine>, AppError> {
    blocking(move || {
        Target::of(&app, &id)?.call::<Vec<LogLine>, LogsTailArgs>(
            SHORT,
            "logs.tail",
            Some(&LogsTailArgs { target, limit }),
        )
    })
    .await
}

pub(crate) fn docker_logs_args(container: &str, lines: Option<u32>) -> Vec<String> {
    let mut args: Vec<String> = vec!["logs".into()];
    if let Some(n) = lines {
        args.push("--tail".into());
        args.push(n.to_string());
    }
    args.push(container.to_string());
    args
}

pub(crate) fn combined_log_text(mut text: String, stderr: &str) -> String {
    if !stderr.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(stderr);
    }
    // Redact before the cap so a secret crossing the cut is still replaced; the cap then bounds
    // the (possibly longer) redacted text.
    let mut text = crate::logging::redact(&text);
    let cap = 64 * 1024;
    if text.len() > cap {
        let mut cut = cap;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    text
}

/// The pinned Docker context name for an operation: an explicit trimmed name or Docker's own
/// `"default"` context (blank and the `"default"` alias are the same target). Every `docker`
/// invocation passes it explicitly so the daemon's current context can never switch the target.
pub(crate) fn pinned_context(context: Option<&str>) -> String {
    context
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .unwrap_or("default")
        .to_string()
}

/// Whether a stored host record already owns `(container, context)`: a refused Start or an
/// aborted setup never stores a diagnosis under a managed host's name, which would shadow its
/// live logs.
pub(crate) fn container_is_managed(data: &Path, container: &str, context: Option<&str>) -> bool {
    store::load(data).is_ok_and(|hosts| hosts.iter().any(|h| h.runs_in(container, context)))
}

/// Store one failed start's bounded error reason when the container's own logs were not
/// captured, so "Show logs" always tells the same truth as the error. Redacted like every
/// other shown/stored container log; skipped when a host record owns the same container and
/// context (the managed host keeps its live logs).
pub(crate) fn store_failed_reason(
    data: &Path,
    context: Option<&str>,
    container: &str,
    reason: &str,
) {
    if !container_is_managed(data, container, context) {
        keep_failed_reason(data, context, container, reason);
    }
}

/// [`store_failed_reason`] whoever the container belongs to: a failed update is about a host's own.
pub(super) fn keep_failed_reason(
    data: &Path,
    context: Option<&str>,
    container: &str,
    reason: &str,
) {
    let redacted = crate::logging::redact(reason);
    let reason = bounded_tail(&redacted, 2048);
    if reason.is_empty() {
        return;
    }
    let _ = store::set_failed_logs(
        data,
        Some(store::FailedContainerLogs {
            container: container.to_string(),
            context: normalized_context(context).map(str::to_string),
            text: reason.to_string(),
        }),
    );
}

/// The last `cap` bytes of `text`, trimmed, starting on a UTF-8 character boundary.
pub(crate) fn bounded_tail(text: &str, cap: usize) -> &str {
    let text = text.trim();
    if text.len() <= cap {
        return text;
    }
    let mut cut = text.len() - cap;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    text[cut..].trim_start()
}

#[tauri::command]
pub async fn server_container_logs<R: Runtime>(
    container: String,
    context: Option<String>,
    lines: Option<u32>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    blocking(move || {
        validate_container_name(&container).map_err(AppError::Refused)?;
        let context_norm = normalized_context(context.as_deref());
        if let Some(ctx) = context_norm {
            validate_context(ctx).map_err(AppError::Refused)?;
        }
        if let Some(n) = lines {
            if n == 0 || n > 10_000 {
                return Err(AppError::Refused("the log line count is invalid".into()));
            }
        }
        // A failed start's stored logs/reason are that attempt's diagnosis: return them before
        // any Docker call, so a pre-existing or unrelated container is never read for it.
        // A host's own container is read too: what is stored is an update that failed, and the
        // old version runs again.
        let mut before = String::new();
        if let Ok(data) = app_data(&app) {
            if let Ok(Some(text)) = store::failed_logs(&data, &container, context_norm) {
                if !text.is_empty() {
                    if !container_is_managed(&data, &container, context_norm) {
                        return Ok(text);
                    }
                    before = format!("The start that failed:\n{}\n\nNow:\n", text.trim_end());
                }
            }
        }
        let args = docker_logs_args(&container, lines);
        let live = docker_run(context_norm, &args, Duration::from_secs(30));
        if let Ok(out) = &live {
            if out.ok() {
                let live = combined_log_text(out.stdout.clone(), &out.stderr);
                return Ok(before + live.as_str());
            }
        }
        if !before.is_empty() {
            return Ok(before);
        }
        match live {
            Ok(_) => Err(AppError::Refused(
                "the container logs are not available".into(),
            )),
            Err(e) => Err(e),
        }
    })
    .await
}

#[tauri::command]
pub async fn server_devices_list<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<Vec<ServerDevice>, AppError> {
    blocking(move || {
        Target::of(&app, &id)?.call::<Vec<ServerDevice>, ()>(SHORT, "devices.list", None)
    })
    .await
}

#[tauri::command]
pub async fn server_devices_revoke<R: Runtime>(
    id: String,
    device_id: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let _: serde_json::Value = Target::of(&app, &id)?.call(
            SHORT,
            "devices.revoke",
            Some(&DeviceArgs { device_id }),
        )?;
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn server_agents_install<R: Runtime>(
    id: String,
    backend: String,
    update: bool,
    app: tauri::AppHandle<R>,
) -> Result<AgentsInstallReply, AppError> {
    blocking(move || {
        let cmd = if update {
            "agents.update"
        } else {
            "agents.install"
        };
        Target::of(&app, &id)?.call::<AgentsInstallReply, BackendArgs>(
            INSTALL,
            cmd,
            Some(&BackendArgs { backend }),
        )
    })
    .await
}

#[tauri::command]
pub async fn server_credentials_status<R: Runtime>(
    id: String,
    backend: String,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || {
        let reply: CredentialsStatusReply = Target::of(&app, &id)?.call(
            SHORT,
            "credentials.status",
            Some(&BackendArgs { backend }),
        )?;
        Ok(reply.configured)
    })
    .await
}

/// Takes a login sent to the host back off it (`credentials.delete`); the answer says what is left
/// for the user to do on the server.
#[tauri::command]
pub async fn server_credentials_delete<R: Runtime>(
    id: String,
    backend: String,
    app: tauri::AppHandle<R>,
) -> Result<CredentialsDeleteReply, AppError> {
    blocking(move || {
        Target::of(&app, &id)?.call::<CredentialsDeleteReply, BackendArgs>(
            CREDENTIALS_PUT,
            "credentials.delete",
            Some(&BackendArgs { backend }),
        )
    })
    .await
}

/// One short call to a configured host with its stored token.
fn short_call<R: Runtime, T: serde::de::DeserializeOwned, A: Serialize>(
    app: &tauri::AppHandle<R>,
    id: &str,
    cmd: &str,
    args: Option<&A>,
) -> Result<T, AppError> {
    Target::of(app, id)?.call(SHORT, cmd, args)
}

/// The names of the host's secrets and their state, never a value.
#[tauri::command]
pub async fn server_secrets_list<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<Vec<ListedSecret>, AppError> {
    blocking(move || short_call(&app, &id, "secrets.list", None::<&()>)).await
}

/// What the secret-entry window does with a value for `name` on the host `id`: it sends it to the
/// server as it is now ([`Target`]), over a connection made at that moment. Only a name the host
/// lists: `secrets.put` grants nothing new (`SPECs/server-mode-spec.md` §6.8).
pub(crate) fn secret_for_host<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
    name: &str,
) -> Result<Purpose, AppError> {
    let target = Target::of(app, id)?;
    let server = target.host.name.clone();
    let listed: Vec<ListedSecret> = target.call(SHORT, "secrets.list", None::<&()>)?;
    let known = listed
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| AppError::Refused(format!("{server} does not ask for this secret")))?;
    let app = app.clone();
    Ok(Purpose::Server {
        server,
        address: target.host.address.clone(),
        replaces: known.set,
        put: Arc::new(move |name, value| {
            let args = SecretsPutArgs {
                name: name.to_string(),
                value: SecretWire::new(value),
            };
            target
                .send_value(&app, SHORT, "secrets.put", &args)
                .map_err(|e| e.to_string())
        }),
    })
}

/// Opens the secret-entry window for `name` on the host. The value is typed there and goes to the
/// host from there; this command takes and returns none.
#[tauri::command]
pub async fn server_secret_enter<R: Runtime>(
    id: String,
    name: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let opener = webview.label().to_string();
    blocking(move || {
        let purpose = secret_for_host(&app, &id, &name)?;
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: Some(name),
                suggested: None,
                purpose,
                done: crate::commands::secret_entry::tell_opener(app.clone(), opener.clone()),
                opener,
                prefill: None,
            },
        )
    })
    .await
}

/// Takes a secret off the host.
#[tauri::command]
pub async fn server_secrets_delete<R: Runtime>(
    id: String,
    name: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let args = SecretsDeleteArgs { name };
        short_call(&app, &id, "secrets.delete", Some(&args)).map(|_: serde_json::Value| ())
    })
    .await
}

fn credential_secret_key(backend: &str) -> Option<(&'static str, &'static str)> {
    crate::control::commands::backend_credential(backend)
}

fn put_credential<R: Runtime>(
    app: &tauri::AppHandle<R>,
    target: &Target,
    backend: &str,
    kind: &str,
    value: &str,
) -> Result<(), String> {
    let Some((_, expected_kind)) = credential_secret_key(backend) else {
        return Err("unknown backend".into());
    };
    if kind != expected_kind {
        return Err("unknown credential".into());
    }
    let value = crate::serve::agents::normalize_credential(kind, value)?;
    // No desktop copy is kept: the login lives on the host (B16; "use what the user already has,
    // never a copy of it").
    target
        .send_value(
            app,
            CREDENTIALS_PUT,
            "credentials.put",
            &CredentialsPutArgs {
                backend: backend.to_string(),
                kind: kind.to_string(),
                value,
            },
        )
        .map_err(|e| e.to_string())
}

fn sort_credentials_checked(backend: &str, kind: &str) -> Result<(), AppError> {
    let Some((_, expected_kind)) = crate::control::commands::backend_credential(backend) else {
        return Err(AppError::Refused("unknown backend".into()));
    };
    if kind != expected_kind {
        return Err(AppError::Refused("unknown credential".into()));
    }
    Ok(())
}

#[tauri::command]
pub async fn server_credentials_put<R: Runtime>(
    id: String,
    backend: String,
    kind: String,
    value: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        sort_credentials_checked(&backend, &kind)?;
        let target = Target::of(&app, &id)?;
        put_credential(&app, &target, &backend, &kind, &value).map_err(AppError::Refused)
    })
    .await
}

#[cfg(test)]
pub(crate) static CLAUDE_PROGRAM_OVERRIDE: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_claude_program_for_tests(path: Option<PathBuf>) {
    *CLAUDE_PROGRAM_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = path;
}

fn local_program(name: &str) -> Option<PathBuf> {
    #[cfg(test)]
    if name == "claude" {
        if let Some(path) = CLAUDE_PROGRAM_OVERRIDE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
        {
            return Some(path);
        }
    }
    crate::plugin_env::which(name).ok().flatten()
}

fn capture_program(program: &Path, args: &[&str], timeout: Duration) -> Result<String, String> {
    let mut cmd = std::process::Command::new(program);
    crate::host_env::apply(&mut cmd);
    cmd.args(args)
        .env_clear()
        .envs(crate::agent::env::current_with(None, &[], None))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let opts = crate::process_run::RunOptions::new(timeout).max_out(256 * 1024);
    let out = crate::process_run::run(&crate::features::scope::Spawner::detached(), cmd, &opts)
        .map_err(|e| match e {
            crate::process_run::RunError::Absent => "the program was not found".to_string(),
            crate::process_run::RunError::Timeout => "the login command timed out".to_string(),
            crate::process_run::RunError::Cancelled => "the login command was stopped".to_string(),
            crate::process_run::RunError::Io(_) => "the login command could not start".to_string(),
        })?;
    if !out.ok() {
        return Err("the login command did not finish".into());
    }
    Ok(out.stdout)
}

#[cfg(test)]
pub(crate) fn claude_token_from_stdout(stdout: &str) -> Option<String> {
    super::login::claude_token_from_stdout(stdout)
}

/// Run the desktop's non-interactive OpenCode export CLI and forward its output to the host's
/// credential store (`credentials.put`) only: no desktop keychain copy is kept (only
/// `features.server.host-tokens` is stored locally). Claude Code uses the interactive streaming
/// login (`server_login_start`/`input`/`stop`). Never logs the value.
#[tauri::command]
pub async fn server_forward_login<R: Runtime>(
    id: String,
    backend: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        if backend != "opencode" {
            return Err(AppError::Refused(if backend == "claude" {
                "Claude Code signs in interactively".into()
            } else {
                "unknown backend".into()
            }));
        }
        let target = Target::of(&app, &id)?;
        let program = local_program("opencode")
            .ok_or_else(|| AppError::Refused("OpenCode is not installed".into()))?;
        let stdout = capture_program(&program, &["auth", "export"], Duration::from_secs(30))
            .map_err(AppError::Refused)?;
        let value = crate::serve::agents::normalize_credential("auth-export", stdout.trim())
            .map_err(AppError::Refused)?;
        put_credential(&app, &target, "opencode", "auth-export", &value).map_err(AppError::Refused)
    })
    .await
}

fn login_registry<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<Arc<super::login::LoginRegistry>, AppError> {
    crate::features::state_of::<R, super::login::LoginRegistry>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// Start the interactive Claude Code login (`claude setup-token` in a pseudo-terminal);
/// output streams to the dialog and the token is forwarded on exit, redacted from every event.
#[tauri::command]
pub async fn server_login_start<R: Runtime>(
    id: String,
    backend: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        if backend != "claude" {
            return Err(AppError::Refused(if backend == "opencode" {
                "OpenCode signs in with Send OpenCode login".into()
            } else {
                "unknown backend".into()
            }));
        }
        let registry = login_registry(&app)?;
        let program = local_program("claude")
            .ok_or_else(|| AppError::Refused("Claude Code is not installed".into()))?;
        let target = Target::of(&app, &id)?;
        let app_for_token = app.clone();
        let on_token: super::login::TokenHandler = Arc::new(move |token: &str| {
            put_credential(&app_for_token, &target, "claude", "oauth-token", token)
        });
        registry
            .start(
                app.clone(),
                window,
                super::login::LoginLaunch {
                    backend: "claude".into(),
                    program,
                    args: vec!["setup-token".into()],
                    timeout: Duration::from_secs(300),
                    on_token,
                },
            )
            .map_err(AppError::Refused)
    })
    .await
}

/// Write one line to the running login's terminal (a pasted code or confirmation).
#[tauri::command]
pub async fn server_login_input<R: Runtime>(
    login_id: String,
    line: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        if line.len() > 4096
            || line
                .chars()
                .any(|c| c == '\n' || c == '\r' || (c.is_control() && c != '\t'))
        {
            return Err(AppError::Refused("the login input is invalid".into()));
        }
        let registry = login_registry(&app)?;
        registry.input(&login_id, &line).map_err(AppError::Refused)
    })
    .await
}

/// Stop a running login at once (the dialog also calls this on close/unmount).
#[tauri::command]
pub async fn server_login_stop<R: Runtime>(
    login_id: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        if let Some(registry) =
            crate::features::state_of::<R, super::login::LoginRegistry>(&app, "server")
        {
            registry.stop(&login_id);
        }
        Ok(())
    })
    .await
}

// ----- Docker target (the docker CLI through process_run, no Docker client crate) -----

#[cfg(test)]
pub(crate) static DOCKER_PROGRAM_OVERRIDE: std::sync::Mutex<Option<PathBuf>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) static DOCKER_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
pub(crate) static DOCKER_TIMEOUT_CAP: std::sync::Mutex<Option<Duration>> =
    std::sync::Mutex::new(None);

#[cfg(test)]
pub(crate) fn set_docker_program_for_tests(path: Option<PathBuf>) {
    *DOCKER_PROGRAM_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = path;
}

#[cfg(test)]
pub(crate) fn set_docker_timeout_cap_for_tests(cap: Option<Duration>) {
    *DOCKER_TIMEOUT_CAP.lock().unwrap_or_else(|e| e.into_inner()) = cap;
}

fn docker_timeout(timeout: Duration) -> Duration {
    #[cfg(test)]
    {
        DOCKER_TIMEOUT_CAP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map_or(timeout, |cap| timeout.min(cap))
    }
    #[cfg(not(test))]
    {
        timeout
    }
}

/// The label of a container Writer made: the id of the setup it was made in.
pub(crate) const SETUP_LABEL: &str = "computer.writer.setup";

/// One server container as `docker run` makes it. `packaging/docker/compose.yaml` is the same shape
/// for a user who starts it by hand; a test compares the two.
pub(crate) struct ContainerRun<'a> {
    pub container: &'a str,
    /// The id its setup labelled it with.
    pub setup: &'a str,
    pub data_volume: &'a str,
    pub shape: &'a store::RunShape,
    /// The image to run, which an update takes from this app and not from the shape.
    pub image: &'a str,
    /// This computer's time zone, so "today" is the same day on both.
    pub zone: Option<&'a str>,
}

/// Where the encrypted secrets and their key are in the container.
pub(crate) const SECRETS_TARGET: &str = "/data/pass";
/// `/run` in memory: the passphrase of the secrets is there while the server runs, and would
/// otherwise be on the machine's disk. The programs of s6 start from it.
pub(crate) const RUN_TMPFS: &str = "/run:exec";
/// Where a mounted deploy key is. The image closes that folder to the server's user, opens the file
/// as root and hands `writer serve` the descriptor (`--git-key-fd`).
pub(crate) const GIT_KEY_TARGET: &str = "/run/writer-mounts/git-key";

/// What lets an agent's sandbox start in the container (bubblewrap, for its Python and around the
/// agent itself): Docker's own rules forbid an unprivileged user to make one. The seven system calls it
/// needs; all of `/proc`, which the sandbox then hides from what runs in it; and no AppArmor profile,
/// since Docker's refuses every mount (Debian, Ubuntu; elsewhere the option changes nothing).
pub(crate) const SANDBOX_OPTIONS: [&str; 3] = [
    "seccomp=/dev/stdin",
    "systempaths=unconfined",
    "apparmor=unconfined",
];
/// The first of [`SANDBOX_OPTIONS`]: Docker's own profile with those calls. The `docker` program reads
/// it where it runs, so it is given on its input ([`Docker::run_server`]): a file would have to be
/// where a `docker` in a sandbox of its own (snap) can read it.
const SECCOMP_PROFILE: &str = include_str!("../../../../../packaging/docker/seccomp.json");

impl ContainerRun<'_> {
    pub fn args(&self) -> Vec<String> {
        let store::RunShape {
            vault_source,
            secrets_source,
            git_key,
            bind,
            port,
            image: _,
        } = self.shape;
        let published = if bind.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{bind}]:{port}:8443")
        } else {
            format!("{bind}:{port}:8443")
        };
        // Docker's default stop timeout is 10 s, shorter than the host's own shutdown budget
        // (`close::CLOSE_TOTAL`): give the container more than the host budget to drain.
        let stop_timeout = docker_stop_timeout_secs().to_string();
        let mut args: Vec<String> = [
            "run",
            "-d",
            "--name",
            self.container,
            "--label",
            &format!("{SETUP_LABEL}={}", self.setup),
            "--restart",
            "unless-stopped",
            "--hostname",
            "writer-server",
            "--stop-timeout",
            &stop_timeout,
            "--tmpfs",
            RUN_TMPFS,
            "-p",
            &published,
            "-v",
            &format!("{}:/data", self.data_volume),
        ]
        .into_iter()
        .map(str::to_string)
        .collect();
        for option in SANDBOX_OPTIONS {
            args.extend(["--security-opt".into(), option.into()]);
        }
        args.extend(mount(vault_source, "/data/vault"));
        if let Some(source) = secrets_source {
            args.extend(mount(source, SECRETS_TARGET));
        }
        if let Some(key) = git_key {
            let [option, bind] = mount(key, GIT_KEY_TARGET);
            args.extend([option, format!("{bind},readonly")]);
        }
        if let Some(zone) = self.zone {
            args.extend(["-e".into(), format!("TZ={zone}")]);
        }
        args.push(self.image.to_string());
        args
    }
}

/// The options that put the folder or volume `source` at `target`.
fn mount(source: &str, target: &str) -> [String; 2] {
    if source.starts_with('/') {
        // a bind mount errors on a missing source folder instead of creating it (B5)
        let bind = format!("type=bind,source={source},target={target}");
        return ["--mount".into(), bind];
    }
    ["-v".into(), format!("{source}:{target}")]
}

/// The name of the variable a user may give the passphrase of the secrets in.
pub(crate) const PASSPHRASE_VARIABLE: &str = "WRITER_PASS_PASSPHRASE";

/// A `docker exec` argv naming `--user writer-host:writer-agent` (a bare exec would run as root; the
/// two names are of the server's one user). Docker gives such a process every `-e` of the container
/// again, and an agent can read it there: the passphrase is emptied.
pub(crate) fn docker_exec_args(container: &str, command: &[&str]) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--user".to_string(),
        "writer-host:writer-agent".to_string(),
        "-e".to_string(),
        format!("{PASSPHRASE_VARIABLE}="),
        container.to_string(),
    ];
    args.extend(command.iter().map(|s| s.to_string()));
    args
}

pub(crate) fn docker_pair_args(container: &str) -> Vec<String> {
    docker_exec_args(
        container,
        &["writer", "serve", "pair", "--data-dir", "/data/writer"],
    )
}

pub(crate) fn docker_health_args(container: &str) -> Vec<String> {
    docker_exec_args(
        container,
        &["writer", "serve", "health", "--data-dir", "/data/writer"],
    )
}

/// The Docker stop grace period: the host's own shutdown budget (`close.rs`), which starts only
/// once the signal is noticed, and a few seconds for that and for the process to end.
pub(crate) fn docker_stop_timeout_secs() -> u64 {
    crate::close::CLOSE_TOTAL.as_secs() + 6
}

pub(crate) fn docker_stop_args(container: &str) -> Vec<String> {
    vec![
        "stop".into(),
        "-t".into(),
        docker_stop_timeout_secs().to_string(),
        container.into(),
    ]
}

pub(crate) fn docker_remove_args(container: &str) -> Vec<String> {
    vec!["rm".into(), "-f".into(), container.into()]
}

pub(crate) fn docker_volume_rm_args(volume: &str) -> Vec<String> {
    vec!["volume".into(), "rm".into(), volume.into()]
}

/// The exact-name probe argv: `docker ps -a -q -f name=^/<container>$` prints the id of a
/// container of that name in any state and nothing when none exists.
pub(crate) fn docker_probe_args(container: &str) -> Vec<String> {
    vec![
        "ps".into(),
        "-a".into(),
        "-q".into(),
        "-f".into(),
        format!("name=^/{container}$"),
    ]
}

/// A name conflict is a clean refusal, never a reason to touch the existing container.
pub(crate) fn docker_name_conflict(container: &str) -> String {
    format!("a container named {container} already exists — stop/remove it first")
}

/// Whether `docker run` failed because a container of that name already exists (a race after a
/// probe that said absent, or Docker's own conflict when the probe could not see it).
pub(crate) fn output_is_name_conflict(out: &crate::process_run::Output) -> bool {
    let text = format!("{}\n{}", out.stdout, out.stderr).to_lowercase();
    text.contains("already in use")
        && (text.contains("conflict") || text.contains("container name"))
}

/// What Docker said when it failed, redacted and bounded.
pub(super) fn docker_reason(out: &crate::process_run::Output) -> String {
    let said = if out.stderr.trim().is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    bounded_tail(&crate::logging::redact(said), 2048).to_string()
}

/// How Docker says that its daemon is not running, in lower case.
pub(super) const NO_DAEMON: &[&str] = &[
    "cannot connect to the docker daemon",
    "is the docker daemon running",
    "failed to connect to the docker api",
];

/// The error of a Docker command that ran and failed: `what`, with Docker's own reason. A daemon
/// that is not running is the one case the user can fix at once, so it says how.
pub(super) fn docker_failure(what: &str, out: &crate::process_run::Output) -> AppError {
    let reason = docker_reason(out);
    let lower = reason.to_lowercase();
    AppError::Refused(if NO_DAEMON.iter().any(|m| lower.contains(m)) {
        format!("Start Docker and try again: {reason}")
    } else if reason.is_empty() {
        what.to_string()
    } else {
        format!("{what}: {reason}")
    })
}

fn container_exists(docker: &Docker, container: &str) -> Result<bool, AppError> {
    let out = docker.run(&docker_probe_args(container), Duration::from_secs(15))?;
    if !out.ok() {
        return Err(docker_failure("Docker did not answer", &out));
    }
    Ok(!out.stdout.trim().is_empty())
}

/// How Docker says that a container is not there. Never "no such" alone: a machine whose name does
/// not resolve ("no such host") says nothing about its containers.
pub(super) const NO_CONTAINER: &[&str] = &["no such container", "no such object"];
pub(super) const NO_VOLUME: &[&str] = &["no such volume"];

/// The longest one look at a container or a volume takes.
pub(super) const LOOK: Duration = Duration::from_secs(10);
/// The longest one start, stop, removal or `docker run` takes.
pub(super) const STEP: Duration = Duration::from_secs(60);

/// Who made a container, as its label says ([`SETUP_LABEL`]).
#[derive(Debug, PartialEq, Eq)]
enum Maker {
    /// There is no such container.
    Gone,
    /// It has no label: Writer did not make it, or made it before there was one.
    Unnamed,
    Setup(String),
}

/// An error: Docker did not say, so nothing is known.
fn maker_of(docker: &Docker, container: &str) -> Result<Maker, AppError> {
    let format = format!("{{{{index .Config.Labels \"{SETUP_LABEL}\"}}}}");
    let args = ["inspect", "-f", &format, "--type", "container", container].map(String::from);
    let out = docker.run(&args, LOOK)?;
    if !out.ok() {
        return if docker_step_ok(&out, NO_CONTAINER) {
            Ok(Maker::Gone)
        } else {
            Err(docker_failure("Docker did not answer", &out))
        };
    }
    Ok(match out.stdout.trim() {
        "" | "<no value>" => Maker::Unnamed,
        setup => Maker::Setup(setup.to_string()),
    })
}

/// What is behind the container name of `host` now.
pub(crate) fn behind(host: &HostRecord) -> Result<Behind, AppError> {
    behind_in(&Docker::of(host), host)
}

fn behind_in(docker: &Docker, host: &HostRecord) -> Result<Behind, AppError> {
    let Some(container) = host.container_name() else {
        return Ok(Behind::NoContainer);
    };
    Ok(
        match (maker_of(docker, container)?, host.setup.as_deref()) {
            // in a context that is only guessed, a container that is missing may be on another machine
            (Maker::Gone, _) if !has_context(host) => Behind::Unknown,
            (Maker::Gone, _) => Behind::Gone,
            (Maker::Setup(id), Some(own)) if id == own => Behind::Own,
            (Maker::Unnamed, None) => Behind::Unknown,
            _ => Behind::Other,
        },
    )
}

/// Refused when the container `host` names is another server's now.
pub(super) fn is_not_anothers(docker: &Docker, host: &HostRecord) -> Result<(), AppError> {
    match behind_in(docker, host)? {
        Behind::Other => Err(AppError::Refused(format!(
            "The container {} belongs to another server now. Nothing was done to it.",
            host.container_name().unwrap_or_default()
        ))),
        _ => Ok(()),
    }
}

/// One idempotent Docker step: exit 0, or a non-zero exit whose stderr is Docker's own
/// "already gone" message for the object kind (`No such container`/`No such volume`). A missing
/// container or volume is success so a retried Remove reaches `remove_host_and_secret`; any real
/// error still surfaces.
pub(super) fn docker_step_ok(out: &crate::process_run::Output, missing_markers: &[&str]) -> bool {
    if out.ok() {
        return true;
    }
    let stderr = out.stderr.to_lowercase();
    missing_markers
        .iter()
        .any(|marker| stderr.contains(&marker.to_lowercase()))
}

/// Whether the record names the Docker context its container lives in. Records written before
/// contexts were pinned do not (issue #121 S2, decision 4): the default context they fall back to
/// is a guess.
pub(super) fn has_context(host: &HostRecord) -> bool {
    host.context
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty())
}

/// Stop or remove the host's container, unless it is another server's now. "No such container" is
/// success only in a recorded context: in a guessed one the server may still run on another machine.
pub(super) fn container_step(
    host: &HostRecord,
    container: &str,
    args: &[String],
    failed: &str,
) -> Result<(), AppError> {
    let docker = Docker::of(host);
    is_not_anothers(&docker, host)?;
    let out = docker.run(args, STEP)?;
    if out.ok() {
        return Ok(());
    }
    if !docker_step_ok(&out, NO_CONTAINER) {
        return Err(docker_failure(failed, &out));
    }
    match not_in_guessed_context(host, container, &out) {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}

/// What to say when `out` is Docker finding no `container` in a context that was only guessed.
pub(super) fn not_in_guessed_context(
    host: &HostRecord,
    container: &str,
    out: &crate::process_run::Output,
) -> Option<AppError> {
    let missing = !out.ok() && docker_step_ok(out, NO_CONTAINER);
    (missing && !has_context(host)).then(|| {
        AppError::Refused(format!(
            "No container named {container} in the default Docker context, and this server's own context was not recorded. Look for {container} with the Docker CLI."
        ))
    })
}

pub(super) fn docker_program() -> Result<PathBuf, AppError> {
    #[cfg(test)]
    if let Some(path) = DOCKER_PROGRAM_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
    {
        return Ok(path);
    }
    let found = crate::plugin_env::which("docker")
        .ok()
        .flatten()
        .ok_or_else(|| AppError::Refused("Docker not found".into()))?;
    Ok(found)
}

/// The image tag of a version and its build identity: a dev build uses the moving `dev` tag (also
/// when it has no git sha), and a release build keeps its ref with any leading `v` stripped
/// (`v0.16.0-rc.1` -> `0.16.0-rc.1`), matching the tags the dev-image and release image jobs push.
fn server_image_tag(version: &str, release_build: bool) -> &str {
    if release_build {
        version.trim().trim_start_matches('v')
    } else {
        "dev"
    }
}

/// The repository of the published server image.
pub const SERVER_IMAGE_PREFIX: &str = "ghcr.io/belphemur/writer-server";

fn image_with_tag(tag: &str) -> String {
    format!("{SERVER_IMAGE_PREFIX}:{tag}")
}

/// The server image for an explicit release version string ([`server_image_tag`]): release-only,
/// never for a dev build ([`default_server_image`] is the build's own image).
pub fn server_image_for_release(version: &str) -> String {
    image_with_tag(server_image_tag(version, true))
}

/// The server image for a version and its build identity ([`crate::version::is_release_build`]).
pub fn server_image_for_build(version: &str, release_build: bool) -> String {
    if release_build {
        server_image_for_release(version)
    } else {
        image_with_tag(server_image_tag(version, release_build))
    }
}

/// This build's default server image, from the one build identity.
pub fn default_server_image() -> String {
    server_image_for_build(
        crate::version::build_version(),
        crate::version::is_release_build(),
    )
}

/// The argv whose output [`image_unsupported_on`] reads.
pub(super) fn docker_info_args() -> Vec<String> {
    ["info", "--format", "{{.OperatingSystem}}|{{.Architecture}}"]
        .map(String::from)
        .to_vec()
}

/// Why the published server image cannot run on a Docker machine, from [`docker_info_args`]'
/// `<operating system>|<architecture>`: the image is built for x86_64 only, and a plain ARM Linux
/// host restarts it for ever ("exec format error"). Docker Desktop and OrbStack emulate x86_64.
pub(crate) fn image_unsupported_on(info: &str) -> Option<String> {
    let (system, arch) = info.trim().split_once('|')?;
    let arm = ["aarch64", "arm64", "arm", "armv7l", "armv6l"].contains(&arch.trim());
    let emulates = ["Docker Desktop", "OrbStack"]
        .iter()
        .any(|s| system.contains(s));
    (arm && !emulates).then(|| {
        format!(
            "the server image is for x86_64 and this Docker machine is {}",
            arch.trim()
        )
    })
}

/// What a container that did not become healthy said about it: the last line of its log that the
/// entrypoint (`writer-server: `) or `writer serve` printed, without the prefix. A good step
/// ("the vault is open", "listening on") is no reason.
pub(crate) fn start_reason(logs: &str) -> Option<String> {
    logs.lines().rev().find_map(|line| {
        let line = line.trim();
        let said = line
            .strip_prefix("writer-server: ")
            .or_else(|| line.strip_prefix("writer serve: "))?;
        (said != "the vault is open")
            .then(|| crate::plain_text::plain(&crate::logging::redact(bounded_tail(said, 512))))
            .filter(|shown| !shown.is_empty())
    })
}

/// `what`, with [`start_reason`] when the container's log has one.
fn failed_start(context: Option<&str>, container: &str, what: &str) -> AppError {
    let logs = docker_run(
        context,
        &docker_logs_args(container, Some(50)),
        Duration::from_secs(10),
    )
    .ok()
    .filter(|out| out.ok())
    .map(|out| combined_log_text(out.stdout, &out.stderr));
    AppError::Refused(match logs.as_deref().and_then(start_reason) {
        Some(why) => format!("{what}: {why}"),
        None => what.to_string(),
    })
}

/// Whether a Docker context endpoint is on this machine: `unix://` and `npipe://` are local;
/// anything else (ssh/tcp/http) may be remote. A missing endpoint counts as remote, the safe side
/// for the default host address (`"default"` itself is resolved separately when it is local).
pub(crate) fn is_local_endpoint(endpoint: Option<&str>) -> bool {
    matches!(endpoint, Some(e) if e.starts_with("unix://") || e.starts_with("npipe://"))
}

/// The argv that prints the endpoint of the context `name`.
pub(super) fn context_endpoint_args(name: &str) -> Vec<String> {
    let format = "{{.Endpoints.docker.Host}}";
    ["context", "inspect", name, "--format", format]
        .map(String::from)
        .to_vec()
}

/// Resolve whether the pinned Docker context `context` is local, from its endpoint (Rust owns the
/// one rule so the dialog's `local` flag and the start command agree).
pub(crate) fn context_is_local(context: &str) -> bool {
    let name = pinned_context(Some(context));
    if name == "default" {
        return true;
    }
    if name.starts_with("ssh://")
        || name.starts_with("tcp://")
        || name.starts_with("http://")
        || name.starts_with("https://")
    {
        return false;
    }
    match docker_run_raw(&context_endpoint_args(&name), Duration::from_secs(10)) {
        Ok(out) if out.ok() => {
            let endpoint = out.stdout.lines().next().unwrap_or("").trim();
            is_local_endpoint((!endpoint.is_empty()).then_some(endpoint))
        }
        _ => false,
    }
}

/// Whether an explicit address already carries a port, following `control::parse_addr`'s rules: a
/// `SocketAddr` literal has one, a bracketed host only after `]:`, and any other string with a
/// colon is already treated by `parse_addr` as `host:port`.
fn address_has_port(address: &str) -> bool {
    let trimmed = address
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://");
    if trimmed.parse::<SocketAddr>().is_ok() {
        return true;
    }
    if trimmed.starts_with('[') {
        trimmed.contains("]:")
    } else {
        trimmed.contains(':')
    }
}

/// The host address to pair with: an explicit address (validated; a missing port gets the chosen
/// `port`) or the local loopback default for a local context; a remote context requires an
/// explicit address.
pub fn resolve_host_address(
    local: bool,
    address: Option<&str>,
    port: u16,
) -> Result<String, String> {
    let trimmed = address.map(str::trim).filter(|a| !a.is_empty());
    let resolved = match trimmed {
        Some(a) if address_has_port(a) => a.to_string(),
        Some(a) => format!("{a}:{port}"),
        None if local => format!("127.0.0.1:{port}"),
        None => return Err("the host address is required for a remote Docker context".into()),
    };
    control::parse_addr(&resolved)?;
    Ok(resolved)
}

/// The current Docker context's explicit name (`docker context show`), resolved once at setup
/// so a new host record pins a real context name (issue #121 S2 / decision 4). Blank output
/// falls back to Docker's own `default` context.
pub(crate) fn resolve_current_context() -> Result<String, AppError> {
    let out = docker_run_raw(&["context".into(), "show".into()], Duration::from_secs(10))?;
    if !out.ok() {
        return Err(docker_failure(
            "the Docker context could not be resolved",
            &out,
        ));
    }
    let name = out.stdout.trim();
    if name.is_empty() {
        return Ok("default".into());
    }
    validate_context(name).map_err(AppError::Refused)?;
    Ok(name.to_string())
}

/// Run Docker against the pinned context, including Docker's `default`: an ambient setting or a
/// switched current context must never retarget Stop/Remove/Delete volumes (B3).
pub(super) fn docker_run(
    context: Option<&str>,
    args: &[String],
    timeout: Duration,
) -> Result<crate::process_run::Output, AppError> {
    Docker::in_context(context).run(args, timeout)
}

/// Docker in one context, for calls that `stop` ends at once.
#[derive(Clone)]
pub(super) struct Docker {
    context: Option<String>,
    stop: CancelToken,
}

impl Docker {
    /// With nothing to stop it.
    fn in_context(context: Option<&str>) -> Self {
        Self {
            context: context.map(str::to_string),
            stop: CancelToken::default(),
        }
    }

    pub(super) fn of(host: &HostRecord) -> Self {
        Self::in_context(host.context.as_deref())
    }

    pub(super) fn run(
        &self,
        args: &[String],
        limit: impl Into<crate::process_run::RunOptions>,
    ) -> Result<crate::process_run::Output, AppError> {
        let mut pinned = vec![
            "--context".to_string(),
            pinned_context(self.context.as_deref()),
        ];
        pinned.extend_from_slice(args);
        docker_run_until(&pinned, limit, &self.stop)
    }

    /// The one `docker run` of a server.
    pub(super) fn run_server(
        &self,
        server: &ContainerRun<'_>,
        limit: Duration,
    ) -> Result<crate::process_run::Output, AppError> {
        let limit = crate::process_run::RunOptions::new(limit).stdin(SECCOMP_PROFILE);
        self.run(&server.args(), limit)
    }
}

/// [`docker_run_until`] with nothing to stop it.
fn docker_run_raw(
    args: &[String],
    timeout: Duration,
) -> Result<crate::process_run::Output, AppError> {
    docker_run_until(args, timeout, &CancelToken::default())
}

/// The one Docker runner, with nothing pinned. Only the commands about the contexts themselves call
/// it directly: `--context` would win over the selected context they ask for.
fn docker_run_until(
    args: &[String],
    limit: impl Into<crate::process_run::RunOptions>,
    stop: &CancelToken,
) -> Result<crate::process_run::Output, AppError> {
    let spawner = crate::features::scope::Spawner::detached().with_token(stop.clone());
    run_bounded(&docker_program()?, &spawner, args, limit).map_err(|e| match e {
        crate::process_run::RunError::Absent => AppError::Refused("Docker not found".into()),
        crate::process_run::RunError::Timeout => {
            AppError::Refused("Docker did not answer in time".into())
        }
        crate::process_run::RunError::Cancelled => AppError::Refused("Docker was stopped".into()),
        crate::process_run::RunError::Io(_) => AppError::Refused("Docker could not start".into()),
    })
}

/// A `docker` or `ssh` command: arguments as a list, and ambient Docker overrides never reach it.
pub(super) fn cli_command(program: &Path, args: &[String]) -> std::process::Command {
    let mut cmd = std::process::Command::new(program);
    crate::host_env::apply(&mut cmd);
    cmd.env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT");
    cmd.args(args);
    cmd
}

/// The one runner of the `docker` and `ssh` CLIs, with a time limit (a [`Duration`] for the whole
/// run) and a size limit.
pub(super) fn run_bounded(
    program: &Path,
    spawner: &crate::features::scope::Spawner,
    args: &[String],
    limit: impl Into<crate::process_run::RunOptions>,
) -> Result<crate::process_run::Output, crate::process_run::RunError> {
    let mut cmd = cli_command(program, args);
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut opts = limit.into().max_out(256 * 1024);
    opts.timeout = docker_timeout(opts.timeout);
    crate::process_run::run_keeping(spawner, cmd, &opts, crate::process_run::Keep::Ends)
}

#[tauri::command]
pub async fn server_docker_info() -> Result<DockerInfo, AppError> {
    blocking(move || {
        if docker_program().is_err() {
            return Ok(DockerInfo {
                found: false,
                contexts: Vec::new(),
            });
        }
        let args = ["context", "ls", "--format", "{{json .}}"].map(String::from);
        let out = docker_run_raw(&args, Duration::from_secs(15))?;
        if !out.ok() {
            return Err(docker_failure(
                "the Docker contexts could not be listed",
                &out,
            ));
        }
        let mut contexts = Vec::new();
        for line in out.stdout.lines() {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                continue;
            };
            let get = |keys: &[&str]| -> Option<String> {
                keys.iter()
                    .find_map(|k| value.get(*k).and_then(|v| v.as_str()).map(str::to_string))
            };
            let Some(name) = get(&["Name", "name"]) else {
                continue;
            };
            let current = value
                .get("Current")
                .or_else(|| value.get("current"))
                .is_some_and(|v| {
                    v.as_bool().unwrap_or(false)
                        || v.as_str() == Some("true")
                        || v.as_str() == Some("*")
                });
            let endpoint = get(&["DockerEndpoint", "Endpoints", "endpoint"]);
            let local = if name == "default" && endpoint.is_none() {
                true
            } else {
                is_local_endpoint(endpoint.as_deref())
            };
            contexts.push(DockerContext {
                name,
                current,
                endpoint,
                local,
            });
        }
        Ok(DockerInfo {
            found: true,
            contexts,
        })
    })
    .await
}

/// Paths refused as a vault folder (B5): root in the container changes the group and mode of
/// everything below it. System folders and what is in them, the shared roots where folders of
/// several owners live, a home folder itself and any `.ssh`; a dedicated folder below `/srv`,
/// `/opt`, `/var/lib/<x>`, `/run/media/...` or a home is fine. A socket is no folder: Docker's own
/// would give the server its machine. By name only, since the path is on the Docker host, and in
/// any case, since a Mac reads `/ETC` as `/etc`: a `..` is refused, a symlink there is seen only on
/// this machine ([`check_local_vault`]).
pub(crate) fn protected_vault_path(path: &str) -> bool {
    use std::path::Component;
    /// Refused with everything below them.
    const SYSTEM: &[&str] = &[
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/libx32",
        "/usr",
        "/etc",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/private/etc",
        "/system",
        "/library",
        "/var/lib/docker",
    ];
    /// Refused themselves; a folder in them is somebody's own.
    const SHARED: &[&str] = &[
        "/",
        "/applications",
        "/data",
        "/media",
        "/mnt",
        "/opt",
        "/private",
        "/private/tmp",
        "/private/var",
        "/private/var/root",
        "/root",
        "/run",
        "/run/media",
        "/srv",
        "/tmp",
        "/var",
        "/var/lib",
        "/var/root",
        "/var/tmp",
        "/volumes",
    ];
    /// Refused, and each home in them.
    const HOMES: &[&str] = &["/home", "/users", "/var/home"];

    let path = path.to_lowercase();
    let path = Path::new(&path);
    if path.extension().is_some_and(|e| e == "sock") {
        return true;
    }
    if path
        .components()
        .any(|c| c == Component::ParentDir || c.as_os_str() == ".ssh")
    {
        return true;
    }
    // macOS keeps the homes on its data volume, below a system folder
    let path = match path.strip_prefix("/system/volumes/data/users") {
        Ok(rest) => Path::new("/users").join(rest),
        Err(_) => path.to_path_buf(),
    };
    // `Path` equality is by component: a trailing or doubled slash changes nothing
    SHARED.iter().any(|root| path == Path::new(root))
        || SYSTEM.iter().any(|root| path.starts_with(root))
        || HOMES.iter().any(|root| {
            path.strip_prefix(root)
                .is_ok_and(|rest| rest.components().count() <= 1)
        })
}

/// Where a folder on this machine really is, for the names [`protected_vault_path`] refuses. One
/// that is not there is Docker's to report.
pub(crate) fn check_local_vault(path: &str) -> Result<(), String> {
    match std::fs::canonicalize(path) {
        Ok(real) if protected_vault_path(&real.to_string_lossy()) => Err(PROTECTED_VAULT.into()),
        _ => Ok(()),
    }
}

const PROTECTED_VAULT: &str =
    "the vault path must be a dedicated folder, not /, a system root or a home folder";

/// The vault mount source and the named volume to remember (bind-mounted vault paths have no
/// volume; a blank path uses the named vault volume, default `writer-vault`).
pub(crate) fn vault_target(
    vault_path: Option<String>,
    vault_volume: Option<String>,
) -> Result<(String, Option<String>), String> {
    let path = vault_path
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match path {
        Some(path) => {
            check_mounted_folder(&path)?;
            if protected_vault_path(&path) {
                return Err(PROTECTED_VAULT.into());
            }
            Ok((path, None))
        }
        None => {
            let volume = vault_volume
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| VAULT_VOLUME.into());
            validate_volume_name(&volume)?;
            Ok((volume.clone(), Some(volume)))
        }
    }
}

/// A folder of the Docker machine that is mounted in the container.
fn check_mounted_folder(path: &str) -> Result<(), String> {
    if !path.starts_with('/') {
        return Err("Use a full path such as /home/me/Notes".into());
    }
    // `docker run --mount` reads its value as one CSV line
    if path.contains([',', '"']) {
        return Err("Docker cannot use a path with a comma or a quote".into());
    }
    if path.len() > 1024 || path.chars().any(char::is_control) {
        return Err("the folder path is invalid".into());
    }
    Ok(())
}

/// Where the user wants the secrets: a folder of the Docker machine, a volume, or `None` for the
/// data volume. Never in the vault, which is synced and which the agents read, and never the data
/// volume by its name: the agents see all of that but the folder the secrets are mounted on. (The
/// image looks at what is really mounted: `init`.)
pub(crate) fn secrets_target(
    source: Option<String>,
    vault_source: &str,
    data_volume: &str,
) -> Result<Option<String>, String> {
    let source = source.map(|s| s.trim().to_string());
    let Some(source) = source.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    if !source.starts_with('/') {
        validate_volume_name(&source)?;
        if source == vault_source {
            return Err(SECRETS_IN_THE_VAULT.into());
        }
        if source == data_volume {
            return Err("Leave the secrets folder blank to keep them in the data volume".into());
        }
        return Ok(Some(source));
    }
    check_mounted_folder(&source)?;
    let (folder, vault) = (Path::new(&source), Path::new(vault_source));
    if vault.is_absolute() && (folder.starts_with(vault) || vault.starts_with(folder)) {
        return Err(SECRETS_IN_THE_VAULT.into());
    }
    if protected_vault_path(&source) {
        return Err("Choose a folder of its own for the secrets".into());
    }
    Ok(Some(source))
}

/// A deploy key the user mounts: one file of the Docker machine, and not in the vault.
pub(crate) fn check_git_key(key: &str, vault_source: &str) -> Result<(), String> {
    check_mounted_folder(key)?;
    let (key, vault) = (Path::new(key), Path::new(vault_source));
    if vault.is_absolute() && key.starts_with(vault) {
        return Err("Keep the deploy key out of the vault".into());
    }
    let plain = key
        .components()
        .all(|c| !matches!(c, std::path::Component::ParentDir));
    (plain && key.file_name().is_some())
        .then_some(())
        .ok_or_else(|| "the path of the deploy key is invalid".into())
}

const SECRETS_IN_THE_VAULT: &str = "Keep the secrets folder apart from the vault";

pub(crate) fn parse_pair_output(stdout: &str) -> Result<(String, String, String), String> {
    let line = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| "pairing produced no output".to_string())?;
    let parts: Vec<&str> = line.split_whitespace().collect();
    if parts.len() != 3 {
        return Err("pairing output was not understood".into());
    }
    Ok((
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].to_string(),
    ))
}

/// Keeps a failed start's bounded logs, so "Show logs" still has the diagnosis once the container is
/// gone: used for a `docker run` that failed or timed out after creating it and for every failure
/// after the run. Only a `docker logs` that succeeded against a container that exists is stored; a
/// failed `docker logs` (for example `No such container` after `docker run` refused before creating
/// one) never overwrites stored logs. Returns whether the container's own logs were captured.
pub(crate) fn capture_failed_logs(data: &Path, context: Option<&str>, container: &str) -> bool {
    let mut captured = false;
    if let Ok(logs) = docker_run(context, &docker_logs_args(container, Some(200)), LOOK) {
        if logs.ok() {
            let text = combined_log_text(logs.stdout, &logs.stderr);
            // A `created` container's `docker logs` exits 0 with no output: that is not a capture,
            // it must not displace the bounded start reason with an empty document.
            if !text.trim().is_empty() {
                let _ = store::set_failed_logs(
                    data,
                    Some(store::FailedContainerLogs {
                        container: container.to_string(),
                        context: normalized_context(context).map(str::to_string),
                        text,
                    }),
                );
                captured = true;
            }
        }
    }
    captured
}

/// Stops and removes the container a start made (stopped first: a host killed before it counts as
/// started brings the next one nearer to safe mode). Best-effort: a failure is logged. True: it is
/// gone.
fn remove_container(context: Option<&str>, container: &str) -> bool {
    let mut gone = false;
    for args in [docker_stop_args(container), docker_remove_args(container)] {
        gone = false;
        match docker_run(context, &args, STEP) {
            Ok(out) if docker_step_ok(&out, NO_CONTAINER) => gone = true,
            Ok(out) => log::warn!(
                target: "server",
                "cleaning up the failed server container failed ({}, exit {})",
                args[0],
                out.code.map_or("none".to_string(), |c| c.to_string())
            ),
            Err(e) => log::warn!(
                target: "server",
                "cleaning up the failed server container failed ({}): {e}",
                args[0]
            ),
        }
    }
    gone
}

/// What a start of a server is doing now, for the window that asked.
pub(crate) const START_PROGRESS: &str = "server:start-progress";

#[derive(Debug, Clone, Copy, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum StartPhase {
    Pull,
    /// Of an update: the old container stops.
    Stop,
    Start,
    OpenVault,
    Pair,
    /// An update failed: the old version is started again.
    Restore,
}

/// The data volume of a server set up here, unless its input names another.
pub(crate) const DATA_VOLUME: &str = "writer-data";
/// The vault volume of a server set up here without a vault folder, unless its input names another.
pub(crate) const VAULT_VOLUME: &str = "writer-vault";

/// The time zone a new container gets: this computer's.
pub(super) fn this_zone() -> Option<String> {
    crate::local_time::system_name()
        .inspect_err(|e| log::warn!(target: "server", "the server runs in UTC: {e}"))
        .ok()
}

/// The payload of [`START_PROGRESS`].
#[derive(Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StartProgress {
    phase: StartPhase,
    #[serde(flatten)]
    of: StartOf,
}

/// The server a start is about: one with a record, or a new one, by the Docker context it is set up
/// in.
#[derive(Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum StartOf {
    HostId(String),
    Context(String),
}

/// What an operation on `host` holds: the record, and the container it names.
pub(super) fn operation_keys(host: &HostRecord) -> Vec<OperationKey> {
    let mut keys = vec![OperationKey::Host(host.id.clone())];
    keys.extend(
        host.container_name()
            .map(|c| container_key(host.context.as_deref(), c)),
    );
    keys
}

pub(super) fn container_key(context: Option<&str>, container: &str) -> OperationKey {
    OperationKey::Container {
        context: pinned_context(context),
        name: container.trim().to_string(),
    }
}

/// Tells the window that asked for a start what it is doing.
pub(super) struct Progress<R: Runtime> {
    app: tauri::AppHandle<R>,
    window: String,
    of: StartOf,
}

// derived, it would ask the runtime itself to be `Clone`
impl<R: Runtime> Clone for Progress<R> {
    fn clone(&self) -> Self {
        Self {
            app: self.app.clone(),
            window: self.window.clone(),
            of: self.of.clone(),
        }
    }
}

impl<R: Runtime> Progress<R> {
    pub(super) fn at(&self, phase: StartPhase) {
        let progress = StartProgress {
            phase,
            of: self.of.clone(),
        };
        let _ = self
            .app
            .emit_to(self.window.as_str(), START_PROGRESS, progress);
    }
}

/// Why a start ended when a Stop ended it. Inside a start only: the command answers `None`.
const STOPPED: &str = "Stopped by you.";

/// The one way a server's container is started, new, stopped or in the place of an older one
/// (`update.rs`): its steps are told to the window that asked, and nothing else is done to the same
/// server while it runs, except a Stop, which ends it: every wait of it returns at once, and it
/// answers that it was stopped.
pub(super) struct Start<'a, R: Runtime> {
    pub(super) app: &'a tauri::AppHandle<R>,
    pub(super) progress: Progress<R>,
    /// Every call of it ends with a Stop.
    pub(super) docker: Docker,
    pub(super) container: &'a str,
    pub(super) only: super::connections::Operating,
}

impl<'a, R: Runtime> Start<'a, R> {
    /// `host`: the record of the server, which a new one does not have yet.
    pub(super) fn begin(
        app: &'a tauri::AppHandle<R>,
        window: &str,
        what: Operation,
        context: Option<&str>,
        container: &'a str,
        host: Option<&HostRecord>,
    ) -> Result<Self, AppError> {
        let (keys, of) = match host {
            Some(host) => (operation_keys(host), StartOf::HostId(host.id.clone())),
            None => (
                vec![container_key(context, container)],
                StartOf::Context(pinned_context(context)),
            ),
        };
        let only = connections_of(app)?.operate(what, keys)?;
        Ok(Self {
            app,
            progress: Progress {
                app: app.clone(),
                window: window.to_string(),
                of,
            },
            docker: Docker {
                context: context.map(str::to_string),
                stop: only.stop.token().clone(),
            },
            container,
            only,
        })
    }

    /// Asks the server once, on a thread of its own, until a Stop.
    pub(super) fn ask<T: Send + 'static>(
        &self,
        ask: impl FnOnce() -> Result<T, AskFailed> + Send + 'static,
    ) -> Result<T, AskFailed> {
        connections_of(self.app)
            .map_err(AskFailed::Refused)?
            .ask_until_stopped(&self.only.stop, ask)
            .unwrap_or_else(|| Err(AskFailed::Again("the server could not be asked".into())))
    }

    /// [`when_up`], shown as `phase`: it is mostly the vault being opened.
    pub(super) fn wait<T: Send + 'static>(
        &self,
        phase: StartPhase,
        restarts: u32,
        ask: impl Fn() -> Result<T, AskFailed> + Send + Sync + 'static,
    ) -> Result<T, AppError> {
        self.progress.at(phase);
        let ask = Arc::new(ask);
        when_up(self, restarts, || {
            let ask = Arc::clone(&ask);
            self.ask(move || ask())
        })
    }

    /// A new container that did not come up goes, and its reason is kept for "Show logs", by `keep`
    /// when it has no logs. One the user stopped has no reason to show. `made` says whether
    /// `docker run` had answered. Only the container of this `setup` is logged and removed: another
    /// one can have come to that name since it was looked at.
    pub(super) fn clean_up(
        &self,
        data: &Path,
        setup: &str,
        reason: &AppError,
        made: Made,
        keep: impl Fn(&Path, Option<&str>, &str, &str),
    ) {
        let context = self.docker.context.as_deref();
        let docker = Docker::in_context(context);
        // `None`: Docker did not say
        let is_there = || match maker_of(&docker, self.container) {
            Ok(maker) => Some(maker == Maker::Setup(setup.to_string())),
            // not the error itself: over SSH, Docker names the machine and the user there
            Err(_) => {
                log::warn!(target: "server", "the container of a failed start could not be looked at: Docker did not answer");
                None
            }
        };
        let there = is_there();
        if !self.only.stop.is_stopped()
            && !(there == Some(true) && capture_failed_logs(data, context, self.container))
        {
            keep(data, context, self.container, &reason.to_string());
        }
        let gone = match there {
            Some(true) => remove_container(context, self.container),
            Some(false) => true,
            None => false,
        };
        match made {
            Made::Answered if gone => forget_setup(data, setup),
            Made::Answered => {}
            // Docker may still make the container of a command that was cut: it is looked for again,
            // and one that comes later still is known by its setup, which stays on record
            Made::Cut => {
                for _ in 0..LATE_LOOKS {
                    std::thread::sleep(LATE_LOOK);
                    if is_there() == Some(true) {
                        remove_container(context, self.container);
                    }
                }
            }
        }
    }

    /// What the command answers: `None` when the user stopped the start, whatever it was doing.
    pub(super) fn end(
        &self,
        outcome: Result<HostRecord, AppError>,
    ) -> Result<Option<HostRecord>, AppError> {
        match outcome {
            Ok(host) => Ok(self.only.stop.keep().then_some(host)),
            Err(_) if self.only.stop.is_stopped() => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Whether the `docker run` of a start ended by itself, or was cut by a Stop or by its limit.
pub(super) enum Made {
    Answered,
    Cut,
}

/// How often, and how far apart, a container is looked for that Docker may still make.
const LATE_LOOKS: u32 = 2;
const LATE_LOOK: Duration = Duration::from_secs(1);

/// The longest [`remove_container`] takes.
const REMOVAL: Duration = STEP.saturating_mul(2);
/// The longest [`Start::clean_up`] takes, which no Stop cuts: it looks at the container, reads its
/// logs and removes it, then does so for one that comes late.
pub(super) const CLEAN_UP: Duration = LOOK
    .saturating_mul(2)
    .saturating_add(REMOVAL)
    .saturating_add(
        LATE_LOOK
            .saturating_add(LOOK)
            .saturating_add(REMOVAL)
            .saturating_mul(LATE_LOOKS),
    );

/// The setup's container is gone, or was never made: a later one of that name is not its own.
fn forget_setup(data: &Path, setup: &str) {
    if let Err(e) = store::setup_ended(data, setup) {
        log::warn!(target: "server", "a setup that ended is still on record: {e}");
    }
}

/// The setup that made `container`, when it never ended (Writer quit, or was cut off from Docker)
/// and no record names the container.
fn unfinished_setup_of(
    data: &Path,
    docker: &Docker,
    container: &str,
) -> Result<Option<String>, AppError> {
    if container_is_managed(data, container, docker.context.as_deref()) {
        return Ok(None);
    }
    let Maker::Setup(setup) = maker_of(docker, container)? else {
        return Ok(None);
    };
    let left = store::is_unfinished_setup(data, &setup).map_err(io_err)?;
    Ok(left.then_some(setup))
}

/// The container name is free and the image is here (pulled when it was not). A container that a
/// setup of this desktop left when it was cut off is replaced; any other of that name is the user's
/// (a running host, a stale record or an unrelated one): it is refused, never logged or removed.
fn ready_to_run<R: Runtime>(
    start: &Start<'_, R>,
    data: &Path,
    image: &str,
) -> Result<(), AppError> {
    let (docker, container) = (&start.docker, start.container);
    if container_exists(docker, container)? {
        let left = unfinished_setup_of(data, docker, container)?;
        let Some(left) = left.filter(|_| remove_container(docker.context.as_deref(), container))
        else {
            return Err(AppError::Refused(docker_name_conflict(container)));
        };
        log::info!(target: "server", "the container of a setup that was cut off is replaced");
        forget_setup(data, &left);
    }
    image_ready(start, docker, image, false)
}

/// How long a pull may print nothing before it is cut. Without a terminal Docker prints a line when
/// a layer changes state and nothing while it downloads, so this is the longest one layer may take:
/// long, since Stop ends a pull at any time.
const PULL_QUIET: Duration = Duration::from_secs(30 * 60);

/// The image is on the Docker machine, pulled when it was not. `force_pull` pulls it even when it
/// is already there (a mutable dev tag names whatever the registry holds now). `docker` says
/// whether a Stop cuts it.
pub(super) fn image_ready<R: Runtime>(
    start: &Start<'_, R>,
    docker: &Docker,
    image: &str,
    force_pull: bool,
) -> Result<(), AppError> {
    let inspect = docker.run(
        &["image".into(), "inspect".into(), image.to_string()],
        Duration::from_secs(30),
    )?;
    if inspect.ok() && !force_pull {
        return Ok(());
    }
    // An ARM Linux machine cannot run the published image: said before the pull. An image already
    // there (pulled or built by hand) is the user's own choice and is not asked, unless it is
    // pulled again (a forced pull).
    if image == default_server_image() {
        let info = docker.run(&docker_info_args(), Duration::from_secs(15));
        if let Some(message) = info
            .ok()
            .filter(|out| out.ok())
            .and_then(|out| image_unsupported_on(&out.stdout))
        {
            return Err(AppError::Refused(message));
        }
    }
    start.progress.at(StartPhase::Pull);
    let limit = crate::process_run::RunOptions::new(PULL_QUIET).while_printing();
    let pulled = docker.run(&["pull".into(), image.to_string()], limit)?;
    if !pulled.ok() {
        return Err(docker_failure(
            "the server image could not be pulled",
            &pulled,
        ));
    }
    Ok(())
}

/// The longest a new server may take to answer. A large vault on a slow disk needs minutes
/// before its host process starts; a container that stops ends the wait at once.
const SETUP_LIMIT: Duration = Duration::from_secs(15 * 60);
/// How often a server that is up is tried at its address before that is the answer.
const REACH_TRIES: u32 = 3;

/// Whether the container stopped, or was restarted more than `restarts` times. An inspect that
/// failed says nothing, unless the container is gone.
pub(super) fn container_stopped(out: &crate::process_run::Output, restarts: u32) -> bool {
    if !out.ok() {
        return docker_step_ok(out, NO_CONTAINER);
    }
    let mut state = out.stdout.split_whitespace();
    let running = state.next() == Some("true");
    let restarting = state.next() == Some("true");
    !running || restarting || restart_count(out) > restarts
}

pub(super) fn restart_count(out: &crate::process_run::Output) -> u32 {
    let count = out.stdout.split_whitespace().nth(2);
    count.and_then(|n| n.parse().ok()).unwrap_or(0)
}

pub(super) fn inspect_state(
    docker: &Docker,
    container: &str,
) -> Result<crate::process_run::Output, AppError> {
    let args = [
        "inspect",
        "-f",
        "{{.State.Running}} {{.State.Restarting}} {{.RestartCount}}",
        container,
    ]
    .map(String::from);
    docker.run(&args, LOOK)
}

/// Wait for the started container and `ask` its server until it answers. The control listener
/// answers before the vault's first index scan ends, so the wait is not for the scan, only for the
/// host process (its health record). A vault that failed to open is no answer: the reason the
/// container printed is, after the same few tries (the record can be the one of the run before).
/// `restarts` is how often Docker had restarted it before.
fn when_up<R: Runtime, T>(
    start: &Start<'_, R>,
    restarts: u32,
    ask: impl Fn() -> Result<T, AskFailed>,
) -> Result<T, AppError> {
    let (docker, container) = (&start.docker, start.container);
    let context = docker.context.as_deref();
    let limit = Instant::now() + docker_timeout(SETUP_LIMIT);
    let mut tries = 0;
    // the last failure: at the limit it says more than the time that passed
    let mut last: Option<String> = None;
    loop {
        // the feature was switched off meanwhile
        connections_of(start.app)?;
        if docker.stop.is_cancelled() {
            return Err(AppError::Refused(STOPPED.into()));
        }
        // a Docker call that failed or timed out says nothing about the server: ask again
        if inspect_state(docker, container).is_ok_and(|out| container_stopped(&out, restarts)) {
            return Err(failed_start(
                context,
                container,
                "the server stopped while starting",
            ));
        }
        let health = docker.run(&docker_health_args(container), Duration::from_secs(10));
        let answer = match health {
            Ok(out) if out.ok() || out.stderr.contains(VAULT_OPENING) => Some(ask()),
            Ok(out) if out.stderr.contains(VAULT_FAILED) => {
                let why = failed_start(context, container, "the server did not become healthy");
                Some(Err(AskFailed::Again(why.to_string())))
            }
            _ => None,
        };
        match answer {
            Some(Ok(answer)) => return Ok(answer),
            Some(Err(AskFailed::Refused(e))) => return Err(e),
            Some(Err(AskFailed::Answered(e))) => return Err(control_err(e)),
            Some(Err(AskFailed::Again(why))) => {
                tries += 1;
                if tries >= REACH_TRIES {
                    return Err(AppError::Refused(why));
                }
                last = Some(why);
            }
            None => {}
        }
        if Instant::now() >= limit {
            return Err(match last {
                Some(why) => AppError::Refused(why),
                None => failed_start(context, container, "the server did not answer in time"),
            });
        }
        // a Stop ends it early, and the next round says so
        docker.stop.sleep(Duration::from_millis(500));
    }
}

/// Why a server that is up did not answer.
pub(super) enum AskFailed {
    /// It gave its answer.
    Refused(AppError),
    /// It could not be asked: worth another try.
    Again(String),
    /// It answered with a refusal that still proves the server is there (an unavailable reply):
    /// a caller that asks whether it runs treats this like an answer, never like silence.
    Answered(ControlError),
}

impl From<ControlError> for AskFailed {
    fn from(e: ControlError) -> Self {
        if e.answered {
            return match e.code {
                ControlErrorCode::Unavailable => AskFailed::Answered(e),
                _ => AskFailed::Refused(control_err(e)),
            };
        }
        match e.code {
            ControlErrorCode::Timeout | ControlErrorCode::Unavailable => AskFailed::Again(format!(
                "the server is running but could not be reached at its address: {}",
                e.message
            )),
            _ => AskFailed::Refused(control_err(e)),
        }
    }
}

/// Ask the server for a code of its own and pair with it through `pair(pin, host id, code)`.
fn pair_once(
    docker: &Docker,
    container: &str,
    pair: impl Fn(String, String, String) -> Result<HostRecord, ControlError>,
) -> Result<HostRecord, AskFailed> {
    let out = docker
        .run(&docker_pair_args(container), Duration::from_secs(30))
        .map_err(|e| AskFailed::Again(e.to_string()))?;
    if !out.ok() {
        let failure = docker_failure("pairing the server failed", &out);
        return Err(AskFailed::Again(failure.to_string()));
    }
    let (host_id, pin, code) = parse_pair_output(&out.stdout).map_err(|_| {
        AskFailed::Refused(AppError::Refused(
            "the pairing output was not understood".into(),
        ))
    })?;
    pair(pin, host_id, code).map_err(AskFailed::from)
}

/// The container name of every server Writer sets up.
const SETUP_CONTAINER: &str = "writer-server";

/// Sets a new server up; `None`: the user stopped it ([`server_stop_setup`]).
#[tauri::command]
pub async fn server_start_and_pair<R: Runtime>(
    input: StartServerInput,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<HostRecord>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let data = app_data(&app)?;
        let name = text_field(&input.name, 128, "host name").map_err(AppError::Refused)?;
        // pin the real context name: an explicit choice as given, else the current context's
        // name resolved once here, so every later operation names it explicitly (B3, decision 4)
        let explicit = input
            .context
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_string);
        let context = Some(match explicit {
            Some(name) => {
                validate_context(&name).map_err(AppError::Refused)?;
                name
            }
            None => resolve_current_context()?,
        });
        // before anything slow: a Stop finds the start from here on
        let start = Start::begin(
            &app,
            &window,
            Operation::SetUp,
            context.as_deref(),
            SETUP_CONTAINER,
            None,
        )?;
        // said before the image is pulled; the host id, which may be a known server's, comes later
        store::replaced_by(&data, &paired_record("", &name, "")).map_err(AppError::Refused)?;
        let data_volume = input
            .data_volume
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DATA_VOLUME.into());
        validate_volume_name(&data_volume).map_err(AppError::Refused)?;
        let (vault_source, vault_volume) =
            vault_target(input.vault_path, input.vault_volume).map_err(AppError::Refused)?;
        let secrets_source = secrets_target(input.secrets_source, &vault_source, &data_volume)
            .map_err(AppError::Refused)?;
        if input.port == 0 {
            return Err(AppError::Refused(
                "the port must be between 1 and 65535".into(),
            ));
        }
        let port = input.port;
        let bind = if input.bind.trim().is_empty() {
            "127.0.0.1".to_string()
        } else {
            input.bind.trim().to_string()
        };
        if bind.parse::<std::net::IpAddr>().is_err() {
            return Err(AppError::Refused("the bind address is invalid".into()));
        }
        let local = context.as_deref().map(context_is_local).unwrap_or(true);
        if local && vault_volume.is_none() {
            check_local_vault(&vault_source).map_err(AppError::Refused)?;
        }
        let address = resolve_host_address(local, input.address.as_deref(), port)
            .map_err(AppError::Refused)?;
        let image = input
            .image
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(default_server_image);
        validate_image(&image).map_err(AppError::Refused)?;
        let _ = docker_program()?;
        let container = SETUP_CONTAINER.to_string();
        // Every attempt clears the previous attempt's failed-start logs first, so a failure
        // before `docker run` (probe, image inspect/pull) never shows stale logs.
        let _ = store::set_failed_logs(&data, None);
        // A failure before `docker run` leaves nothing to clean up; its reason is kept for
        // "Show logs".
        if let Err(e) = ready_to_run(&start, &data, &image) {
            if !start.only.stop.is_stopped() {
                store_failed_reason(&data, context.as_deref(), &container, &e.to_string());
            }
            return start.end(Err(e));
        }
        let setup = uuid::Uuid::new_v4().to_string();
        store::setup_began(&data, &setup).map_err(io_err)?;
        let shape = store::RunShape {
            vault_source,
            secrets_source,
            git_key: None,
            bind,
            port,
            image,
        };
        let zone = this_zone();
        let server = ContainerRun {
            container: &container,
            setup: &setup,
            data_volume: &data_volume,
            shape: &shape,
            image: &shape.image,
            zone: zone.as_deref(),
        };
        start.progress.at(StartPhase::Start);
        let started = match start.docker.run_server(&server, Duration::from_secs(60)) {
            Ok(out) => out,
            Err(e) => {
                start.clean_up(&data, &setup, &e, Made::Cut, store_failed_reason);
                return start.end(Err(e));
            }
        };
        if !started.ok() {
            // A race can create the name between the probe and `docker run`: Docker's own name
            // conflict is still a refusal, never a reason to remove that other container.
            if output_is_name_conflict(&started) {
                forget_setup(&data, &setup);
                let message = docker_name_conflict(&container);
                store_failed_reason(&data, context.as_deref(), &container, &message);
                return Err(AppError::Refused(message));
            }
            let failure = docker_failure("the server container could not start", &started);
            // When Docker refused before creating a container there are no container logs to show:
            // store Docker's own reason so "Show logs" tells the same truth as the error.
            start.clean_up(&data, &setup, &failure, Made::Answered, store_failed_reason);
            return start.end(Err(failure));
        }
        // The whole post-run sequence has one exit: any Err captures the container's bounded logs
        // (so "Show logs" still has the diagnosis after the container is gone) and removes it.
        let (progress, docker) = (start.progress.clone(), start.docker.clone());
        let stop = start.only.stop.clone();
        let place = store::Place {
            context,
            container: Some(container.clone()),
            data_volume: Some(data_volume),
            setup: Some(setup.clone()),
            // in the same write as the record: a server without it is the user's to update
            run_shape: Some(shape),
        };
        let agreed = Agreed::default();
        let outcome = start.wait(StartPhase::OpenVault, 0, move || {
            progress.at(StartPhase::Pair);
            pair_once(&docker, &container, |pin, host_id, code| {
                pair_and_store(
                    &progress.app,
                    name.clone(),
                    address.clone(),
                    pin,
                    host_id,
                    code,
                    place.clone(),
                    &stop,
                    &agreed,
                )
            })
        });
        // one that is stored ended the setup in the same write
        if let Err(e) = &outcome {
            start.clean_up(&data, &setup, e, Made::Answered, store_failed_reason);
        }
        start.end(outcome)
    })
    .await
}

/// Ends the setup that runs in `context`: its container is stopped and removed, and
/// [`server_start_and_pair`] answers `None`. With no setup running there is nothing to do.
#[tauri::command]
pub async fn server_stop_setup<R: Runtime>(
    context: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let context = match context.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            Some(name) => {
                validate_context(name).map_err(AppError::Refused)?;
                name.to_string()
            }
            None => resolve_current_context()?,
        };
        connections_of(&app)?.stop_start(&[container_key(Some(&context), SETUP_CONTAINER)])
    })
    .await
}

pub(crate) fn stop_host_in(
    data: &Path,
    _secrets: &PluginSecrets,
    id: &str,
) -> Result<(), AppError> {
    let host = store::find(data, id)
        .map_err(io_err)?
        .ok_or_else(|| AppError::NotFound("host".into()))?;
    if let Some(container) = host.container_name() {
        container_step(
            &host,
            container,
            &docker_stop_args(container),
            "the server could not be stopped",
        )?;
    }
    Ok(())
}

/// Stops the stored host's container. A start of it that runs ends first ([`server_start_host`]
/// answers `None`), so this never waits for a server to come up. An update does too, and what is
/// stopped is then the container it left.
#[tauri::command]
pub async fn server_stop_host<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let secrets = secrets_of(&app)?;
        let host = stored_host(&data, &id)?;
        let _only = connections_of(&app)?.operate(Operation::Stop, operation_keys(&host))?;
        stop_host_in(&data, &secrets, &id)
    })
    .await
}

/// Takes the entry off this computer, and before it what is shown to be the server's own: the
/// container its setup made and, when `delete_volumes`, the volumes it named. `behind` is what the
/// user was told is there. In every other case Docker is not touched: the container can be another
/// server's by now, and the volumes with it (their names are the same for every setup), or be on
/// another machine (issue #121 S2, decision 4).
pub(crate) fn remove_host_in(
    data: &Path,
    secrets: &PluginSecrets,
    host: &HostRecord,
    delete_volumes: bool,
    behind: Behind,
) -> Result<(), AppError> {
    if let Some(container) = host.container_name().filter(|_| behind == Behind::Own) {
        // Stop first so the host gets its shutdown budget instead of `rm -f`'s immediate SIGKILL.
        container_step(
            host,
            container,
            &docker_stop_args(container),
            "the server container could not be stopped",
        )?;
        container_step(
            host,
            container,
            &docker_remove_args(container),
            "the server container could not be removed",
        )?;
        if delete_volumes {
            remove_volumes(host)?;
        }
    }
    store::remove_host_and_secret(data, secrets, &host.id).map_err(io_err)
}

/// Deletes the volumes of a server whose container was just removed. With the container goes what
/// shows that they are its own, so a later try deletes none: the error names those that are left.
fn remove_volumes(host: &HostRecord) -> Result<(), AppError> {
    let docker = Docker::of(host);
    let (mut left, mut why) = (Vec::new(), None);
    for volume in host.volumes() {
        let failed = match docker.run(&docker_volume_rm_args(volume), Duration::from_secs(30)) {
            Ok(out) if docker_step_ok(&out, NO_VOLUME) => continue,
            Ok(out) => docker_failure("Docker did not delete it", &out),
            Err(e) => e,
        };
        left.push(volume);
        why.get_or_insert(failed);
    }
    match why {
        None => Ok(()),
        Some(why) => Err(AppError::Refused(format!(
            "The container is removed, but {} could not be deleted. Delete it with Docker. {why}",
            left.join(" and ")
        ))),
    }
}

/// Removes the server: its container, its volumes when `delete_volumes`, and its record here. `None`:
/// the user is being asked about it already.
#[tauri::command]
pub async fn server_remove_host<R: Runtime>(
    id: String,
    delete_volumes: bool,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<RemovalEnd>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let removal = Removal {
            what: Operation::Remove,
            behind: &behind,
            question: &|host, chats, behind| questions::remove(host, chats, delete_volumes, behind),
            window: &window,
        };
        remove_on_yes(&app, &id, removal, |data, secrets, host, behind| {
            remove_host_in(data, secrets, host, delete_volumes, behind)
        })
    })
    .await
}

// ----- persistent connection: follow, routed chat actions, handoff, gateway setup -----

use super::connection::PersistentClient;
use super::connections::{ConnectionRegistry, Operation, OperationKey, StopSignal};
use crate::control::protocol::{
    ChatActionArgs, ChatActionReply, ChatReadArgs, ChatReadReply, FollowSnapshot,
    OwnershipTakeReply,
};

pub(super) fn connections_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<Arc<ConnectionRegistry>, AppError> {
    crate::features::state_of::<R, ConnectionRegistry>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// Replace the persistent client for `id` with one of the current host record and secret (a
/// changed address, token, pin or device id never rides a stale client). A host without a token
/// has no connection until it is paired.
pub(super) fn restart_host_connection<R: Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    let Ok(registry) = connections_of(app) else {
        return;
    };
    registry.remove(id);
    if let Err(e) = connect_host(app, &registry, id) {
        log::debug!(target: "server", "no connection to the changed server: {e}");
    }
}

/// One way to take a server off this computer.
struct Removal<'a> {
    what: Operation,
    /// Looks at what the removal would act on.
    behind: &'a dyn Fn(&HostRecord) -> Result<Behind, AppError>,
    question: &'a dyn Fn(&HostRecord, &store::WaitingChats, &Behind) -> Question,
    /// The window that asked for it.
    window: &'a str,
}

/// Runs `remove` when the user says yes to it in the native dialog, which names the server and what
/// becomes of the chats it has not received: those are this desktop's again first. A record that
/// goes frees its name for another server, so no page may take one off by itself. The host's
/// connection is closed meanwhile; a removal that failed leaves the host, and its connection with
/// it. The operation is held to the end: no start, stop or move of a chat begins on a host that is
/// going. What is behind the record's container is looked at before the question, which says it, and
/// again after the yes: the removal does what the user was told, or does not begin.
fn remove_on_yes<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
    removal: Removal<'_>,
    remove: impl FnOnce(&Path, &PluginSecrets, &HostRecord, Behind) -> Result<(), AppError>,
) -> Result<Option<RemovalEnd>, AppError> {
    let (data, registry) = (app_data(app)?, connections_of(app)?);
    let id = id.trim();
    let stored = || {
        let Some((host, chats)) = store::find_with_waiting(&data, id)? else {
            return Ok(None);
        };
        let keys = store::deploy_keys(&data, &host.host_id)?;
        Ok(Some((host, chats, keys)))
    };
    let stored = || stored().map_err(io_err);
    // what the user is asked about, and what the removal then works on
    let subject = |host: &HostRecord,
                   chats: &store::WaitingChats,
                   keys: &[store::DeployKey],
                   behind: &Behind| {
        (
            (removal.question)(host, chats, behind).with_keys(keys),
            host.host_id.clone(),
            operation_keys(host),
            behind.clone(),
        )
    };
    // gone already: there is nothing to ask about
    let gone = || RemovalEnd::Removed { keys_left: vec![] };
    let Some((host, chats, deploy_keys)) = stored()? else {
        return Ok(Some(gone()));
    };
    let keys = operation_keys(&host);
    // nothing a yes could not act on is asked
    registry.check_free(&keys)?;
    let Some(held) = question_about(app, &host)? else {
        return Ok(None);
    };
    // Docker did not answer: nothing is asked about a removal that cannot happen
    let told = (removal.behind)(&host)?;
    let asked = subject(&host, &chats, &deploy_keys, &told);
    if !ask_user(app, &held, asked.0.clone(), &StopSignal::default())? {
        return Ok(Some(RemovalEnd::Kept));
    }
    let _only = registry.operate(removal.what, keys)?;
    let Some((now, chats, deploy_keys)) = stored()? else {
        return Ok(Some(gone()));
    };
    let behind = (removal.behind)(&now);
    let is_now = behind.as_ref().unwrap_or(&told);
    if subject(&now, &chats, &deploy_keys, is_now) != asked {
        return Err(AppError::Refused(
            "This server changed meanwhile. Nothing was removed: try again.".into(),
        ));
    }
    // a Docker that does not answer is not asked once more
    let answers = behind.is_ok();
    registry.remove(id);
    let left = registry.leave_none_waiting(app, &data, id, removal.window);
    let done = left.map(|()| {
        let secrets = secrets_of(app)?;
        remove(&data, &secrets, &now, behind?)
    });
    if let Ok(Ok(())) = done {
        // stopping the container can take a minute: a call meanwhile connected again
        registry.remove(id);
    } else {
        restart_host_connection(app, id);
    }
    Ok(Some(match done? {
        // last: a key that goes first would cut off a server that stays
        Ok(()) => RemovalEnd::Removed {
            keys_left: super::git_setup::retire(app, &data, &now.host_id, &deploy_keys),
        },
        Err(error) => RemovalEnd::Failed {
            error,
            container_gone: answers && matches!((removal.behind)(&now), Ok(Behind::Gone)),
        },
    }))
}

/// Every configured host, when the feature starts. A host that is down costs its backoff.
pub(crate) fn connect_configured_hosts<R: Runtime>(
    app: &tauri::AppHandle<R>,
    registry: &Arc<ConnectionRegistry>,
    token: &crate::features::scope::CancelToken,
) {
    let hosts = match app_data(app).and_then(|data| store::load(&data).map_err(io_err)) {
        Ok(hosts) => hosts,
        Err(e) => {
            log::warn!(target: "server", "the configured servers could not be read: {e}");
            return;
        }
    };
    for host in hosts {
        if token.is_cancelled() {
            return;
        }
        if let Err(e) = connect_host(app, registry, &host.id) {
            log::info!(target: "server", "a configured server was not connected: {e}");
        }
    }
}

pub(super) fn ensure_connection<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
) -> Result<Arc<PersistentClient>, AppError> {
    connect_host(app, &connections_of(app)?, id)
}

/// The persistent client of `id`, started when there is none.
fn connect_host<R: Runtime>(
    app: &tauri::AppHandle<R>,
    registry: &Arc<ConnectionRegistry>,
    id: &str,
) -> Result<Arc<PersistentClient>, AppError> {
    registry.get_or_start(app, id, || Ok(Target::of(app, id)?.persistent()))
}

pub(super) fn control_err(error: crate::control::protocol::ControlError) -> AppError {
    AppError::Refused(error.message)
}

/// The `server_follow_subscribe` reply: the local subscription id and the host snapshot.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FollowSubscribeReply {
    pub subscription_id: u64,
    pub snapshot: FollowSnapshot,
}

#[tauri::command]
pub async fn server_follow_subscribe<R: Runtime>(
    host_id: String,
    chat_id: String,
    after_seq: Option<u64>,
    stream: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<FollowSubscribeReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        let (subscription_id, snapshot) = client
            .subscribe(&chat_id, after_seq, stream)
            .map_err(control_err)?;
        Ok(FollowSubscribeReply {
            subscription_id,
            snapshot,
        })
    })
    .await
}

#[tauri::command]
pub async fn server_follow_unsubscribe<R: Runtime>(
    host_id: String,
    subscription_id: u64,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let registry = connections_of(&app)?;
        let Some(client) = registry.get(&host_id) else {
            return Ok(());
        };
        client.unsubscribe(subscription_id).map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_chat_read<R: Runtime>(
    host_id: String,
    chat_id: String,
    app: tauri::AppHandle<R>,
) -> Result<ChatReadReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<ChatReadReply, _>("chat.read", Some(&ChatReadArgs { chat_id }), None)
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_chat_action<R: Runtime>(
    host_id: String,
    chat_id: String,
    action: String,
    title: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<ChatActionReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<ChatActionReply, _>(
                "chat.action",
                Some(&ChatActionArgs {
                    chat_id,
                    action,
                    title,
                }),
                None,
            )
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_ownership_take<R: Runtime>(
    host_id: String,
    chat_id: String,
    request_id: String,
    app: tauri::AppHandle<R>,
) -> Result<OwnershipTakeReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        let reply = connections_of(&app)?
            .take_chat(&client, &chat_id, &request_id)
            .map_err(control_err)?;
        super::connections::desktop_adopt_handoff(&app, &chat_id, &reply.markdown, reply.epoch)
            .map_err(AppError::Refused)?;
        Ok(reply)
    })
    .await
}

/// Cancel an in-flight `server_ownership_take` by the same request id: the host cancels before
/// it writes the ownership change and answers whether the cancel took effect (false: too late).
#[tauri::command]
pub async fn server_ownership_take_cancel<R: Runtime>(
    host_id: String,
    chat_id: String,
    request_id: String,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        connections_of(&app)?
            .cancel_take(&client, &chat_id, &request_id)
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_connection_status<R: Runtime>(
    host_id: String,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || {
        let registry = connections_of(&app)?;
        Ok(registry.is_connected(&host_id))
    })
    .await
}

/// The `server_move_chat_to_host` reply: the final handoff note and its epoch, once the host has
/// them.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct MoveToServerReply {
    pub markdown: String,
    pub epoch: u32,
}

#[tauri::command]
pub async fn server_move_chat_to_host<R: Runtime>(
    host_id: String,
    chat_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<MoveToServerReply, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let data = app_data(&app)?;
        let host = store::find(&data, &host_id)
            .map_err(io_err)?
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        let registry = connections_of(&app)?;
        let client = connect_host(&app, &registry, &host_id)?;
        let outcome = super::connections::move_chat_to_host(
            &app, &registry, &client, &host, &chat_id, &window,
        )
        .map_err(AppError::Refused)?;
        Ok(MoveToServerReply {
            markdown: outcome.markdown,
            epoch: outcome.epoch,
        })
    })
    .await
}

use crate::control::protocol::{ConfigSet, ConfigView, GatewayFlowArgs, GatewayStatusData};

#[tauri::command]
pub async fn server_gateway_config_get<R: Runtime>(
    host_id: String,
    app: tauri::AppHandle<R>,
) -> Result<ConfigView, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<ConfigView, ()>("gateway.config.get", None, None)
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_gateway_config_set<R: Runtime>(
    host_id: String,
    config: ConfigSet,
    app: tauri::AppHandle<R>,
) -> Result<ConfigView, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<ConfigView, _>("gateway.config.set", Some(&config), None)
            .map_err(control_err)
    })
    .await
}

/// Send the typed-once bot credentials to `gateway.login` over the persistent connection. The
/// password/access token values are wrapped in the control `SecretWire` and never logged,
/// stored desktop-side or echoed in events.
#[tauri::command]
pub async fn server_gateway_login<R: Runtime>(
    host_id: String,
    homeserver: String,
    user: String,
    password: Option<String>,
    access_token: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<crate::control::commands::GatewayLoginReply, AppError> {
    blocking(move || {
        // the client keeps the address and the pin it was started with: a record changed from here
        // on cannot turn the login to another server
        let client = ensure_connection(&app, &host_id)?;
        let args = crate::control::protocol::LoginArgs {
            homeserver,
            user,
            password: password
                .filter(|p| !p.is_empty())
                .map(crate::control::protocol::SecretWire::new),
            access_token: access_token
                .filter(|t| !t.is_empty())
                .map(crate::control::protocol::SecretWire::new),
        };
        client
            .call_typed::<crate::control::commands::GatewayLoginReply, _>(
                "gateway.login",
                Some(&args),
                Some(std::time::Duration::from_secs(45)),
            )
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_gateway_pairing_code<R: Runtime>(
    host_id: String,
    app: tauri::AppHandle<R>,
) -> Result<crate::control::commands::GatewayPairingReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<crate::control::commands::GatewayPairingReply, ()>(
                "gateway.pairing.code",
                None,
                None,
            )
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_gateway_status<R: Runtime>(
    host_id: String,
    app: tauri::AppHandle<R>,
) -> Result<GatewayStatusData, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<GatewayStatusData, ()>("gateway.status", None, None)
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_gateway_verification_accept<R: Runtime>(
    host_id: String,
    flow_id: String,
    app: tauri::AppHandle<R>,
) -> Result<crate::control::commands::GatewayOkReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<crate::control::commands::GatewayOkReply, _>(
                "gateway.verification.accept",
                Some(&GatewayFlowArgs { flow_id }),
                None,
            )
            .map_err(control_err)
    })
    .await
}

#[tauri::command]
pub async fn server_gateway_verification_reject<R: Runtime>(
    host_id: String,
    flow_id: String,
    app: tauri::AppHandle<R>,
) -> Result<crate::control::commands::GatewayOkReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<crate::control::commands::GatewayOkReply, _>(
                "gateway.verification.reject",
                Some(&GatewayFlowArgs { flow_id }),
                None,
            )
            .map_err(control_err)
    })
    .await
}
