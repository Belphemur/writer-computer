//! `plugin:server|*` commands (`SPECs/server-mode-spec.md` §5.2): the host list in
//! `<app data>/servers.json`, pairing and setup over the control channel, the Docker target
//! runner (no Docker client crate: the `docker` CLI through the bounded process runner), agent
//! install/update and login forwarding. All disk/process/network work runs on `commands::blocking`;
//! nothing logs a token, credential or pin.

use super::control::{
    self, AgentsInstallReply, CredentialsStatusReply, GatewayStatus, HostAgent, HostInfo, LogLine,
    CREDENTIALS_PUT, HOST_INFO, INSTALL, SHORT,
};
use super::store::{self, HostRecord};
use crate::commands::blocking;
use crate::error::AppError;
use crate::plugin_secrets::PluginSecrets;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{Emitter, Manager, Runtime};

fn app_data<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, AppError> {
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

/// Emitted after any successful change to the configured host list (add, update, remove, pair):
/// the desktop listens for it to re-evaluate host-dependent affordances (Move to server).
pub(crate) const HOSTS_CHANGED: &str = "server:hosts-changed";

fn hosts_changed<R: Runtime>(app: &tauri::AppHandle<R>) {
    let _ = app.emit(HOSTS_CHANGED, ());
}

fn device_identity<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<(String, String), AppError> {
    let data = app_data(app)?;
    let id = crate::device::desktop_id(&data)
        .ok_or_else(|| AppError::Io("the device identity is not available".into()))?;
    Ok((id, crate::device::name()))
}

fn io_err(e: String) -> AppError {
    AppError::Io(e)
}

fn text_field(value: &str, max: usize, what: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > max || trimmed.chars().any(char::is_control) {
        return Err(format!("{what} is empty or too long"));
    }
    Ok(trimmed.to_string())
}

fn validate_key_field(value: &str, what: &str) -> Result<(), String> {
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed.starts_with('-')
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(format!("{what} is invalid"));
    }
    Ok(())
}

fn validate_container_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    let mut chars = trimmed.chars();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err("the container name is invalid".into());
    }
    Ok(())
}

fn validate_volume_name(name: &str) -> Result<(), String> {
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

fn validate_image(image: &str) -> Result<(), String> {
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
    if let Some(volume) = &record.vault_volume {
        validate_volume_name(volume)?;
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
        &mut host.vault_volume,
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
    pub error: Option<String>,
    #[serde(default)]
    pub agents: Vec<HostAgent>,
    #[serde(default)]
    pub gateway: GatewayStatus,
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
) -> Result<Vec<HostRecord>, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        store::load(&data).map_err(io_err)
    })
    .await
}

#[tauri::command]
pub async fn server_host_add<R: Runtime>(
    host: HostRecord,
    token: Option<String>,
    pin: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<HostRecord, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let mut host = host;
        trim_record(&mut host);
        validate_host_record(&host).map_err(AppError::Refused)?;
        let token = token.as_deref().map(str::trim).filter(|t| !t.is_empty());
        let pin = pin.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let (token, pin) = match (token, pin) {
            (Some(token), Some(pin)) => {
                validate_secret_text(token, 256, "token").map_err(AppError::Refused)?;
                validate_secret_text(pin, 128, "pin").map_err(AppError::Refused)?;
                (Some(token), Some(pin))
            }
            (None, None) => (None, None),
            _ => {
                return Err(AppError::Refused(
                    "the token and pin must be given together".into(),
                ))
            }
        };
        let secrets = secrets_of(&app)?;
        let secret = match (token, pin) {
            (Some(token), Some(pin)) => Some((token, pin)),
            _ => None,
        };
        let saved = store::save_host_and_secret(
            &data,
            &secrets,
            host,
            secret.as_ref().map(|(t, p)| (*t, *p)),
        )
        .map_err(io_err)?;
        invalidate_host_connection(&app, &saved.id);
        hosts_changed(&app);
        Ok(saved)
    })
    .await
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
        .map_err(io_err)?;
        let updated = updated.ok_or_else(|| AppError::NotFound("host".into()))?;
        if let Some(address) = new_address {
            if old_address.as_deref() != Some(address.as_str()) {
                // the persistent client carries its own address: drop it so the next call
                // starts a client with the updated host record
                invalidate_host_connection(&app, &id);
            }
        }
        hosts_changed(&app);
        Ok(updated)
    })
    .await
}

#[tauri::command]
pub async fn server_host_remove<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        invalidate_host_connection(&app, &id);
        let data = app_data(&app)?;
        let secrets = secrets_of(&app)?;
        store::remove_host_and_secret(&data, &secrets, &id).map_err(io_err)?;
        hosts_changed(&app);
        Ok(())
    })
    .await
}

fn stored_connection<R: Runtime>(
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
    HostCheck {
        status: status.into(),
        version: None,
        host_name: None,
        vault: None,
        error: Some(error.message),
        agents: Vec::new(),
        gateway: GatewayStatus::default(),
    }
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
            return Ok(HostCheck {
                status: "not-paired".into(),
                version: None,
                host_name: None,
                vault: None,
                error: Some("this host has no stored device token".into()),
                agents: Vec::new(),
                gateway: GatewayStatus::default(),
            });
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
                    error: None,
                    agents: info.agents,
                    gateway: info.gateway,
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
    blocking(move || {
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        control::call::<HostInfo, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            HOST_INFO,
            "host.info",
            None,
        )
        .map_err(AppError::Refused)
    })
    .await
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn store_paired<R: Runtime>(
    app: &tauri::AppHandle<R>,
    paired: &control::Paired,
    name: String,
    address: String,
    pin: String,
    context: Option<String>,
    container: Option<String>,
    data_volume: Option<String>,
    vault_volume: Option<String>,
) -> Result<HostRecord, String> {
    let mut record = HostRecord {
        id: paired.host_id.clone(),
        name,
        address,
        host_id: paired.host_id.clone(),
        device_id: paired.host_device_id.clone(),
        version: paired.host_version.clone(),
        last_seen: Some(crate::features::recovery::now_ms() as f64),
        context,
        container,
        data_volume,
        vault_volume,
    };
    // The paired host supplies these fields: apply the same trim + validation as every other
    // record write before saving, so a malformed version/device id never lands in servers.json.
    trim_record(&mut record);
    validate_host_record(&record)?;
    let secrets = secrets_of(app).map_err(|e| e.to_string())?;
    let data = app_data(app).map_err(|e| e.to_string())?;
    let saved = store::save_host_and_secret(&data, &secrets, record, Some((&paired.token, &pin)))?;
    invalidate_host_connection(app, &saved.id);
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
    context: Option<String>,
    container: Option<String>,
    data_volume: Option<String>,
    vault_volume: Option<String>,
) -> Result<HostRecord, String> {
    let (device_id, device_name) = device_identity(app).map_err(|e| e.to_string())?;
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
        return Err("the host identity did not match the pairing output".into());
    }
    // The host already stored the device and consumed the code: store the record and the token
    // now, before anything that can fail (A6). `host.info` below is best effort only.
    let saved = match store_paired(
        app,
        &paired,
        name,
        address.clone(),
        pin.clone(),
        context,
        container,
        data_volume,
        vault_volume,
    ) {
        Ok(saved) => saved,
        Err(e) => {
            revoke_orphan(&address, &pin, &paired);
            return Err(e);
        }
    };
    if let Ok((host, token, pin, device_id, device_name)) = stored_connection(app, &saved.id) {
        if let Ok(info) = control::call::<HostInfo, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            HOST_INFO,
            "host.info",
            None,
        ) {
            let data = app_data(app).map_err(|e| e.to_string())?;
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
            None,
            None,
            None,
            None,
        )
        .map_err(AppError::Refused)?;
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
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        control::call::<Vec<LogLine>, LogsTailArgs>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            SHORT,
            "logs.tail",
            Some(&LogsTailArgs { target, limit }),
        )
        .map_err(AppError::Refused)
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

/// A Docker context as the server commands compare it: blank and `"default"` fold to None.
pub(crate) fn normalized_context(context: Option<&str>) -> Option<&str> {
    context
        .map(str::trim)
        .filter(|c| !c.is_empty() && *c != "default")
}

/// Whether a stored host record already owns `(container, context)`: a refused Start or an
/// aborted setup never stores a diagnosis under a managed host's name, which would shadow its
/// live logs.
pub(crate) fn container_is_managed(data: &Path, container: &str, context: Option<&str>) -> bool {
    let context = normalized_context(context);
    store::load(data).is_ok_and(|hosts| {
        hosts.iter().any(|host| {
            host.container.as_deref().map(str::trim) == Some(container)
                && normalized_context(host.context.as_deref()) == context
        })
    })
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
    if container_is_managed(data, container, context) {
        return;
    }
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
        if let Ok(data) = app_data(&app) {
            if let Ok(Some(text)) = store::failed_logs(&data, &container, context_norm) {
                if !text.is_empty() {
                    return Ok(text);
                }
            }
        }
        let args = docker_logs_args(&container, lines);
        let live = docker_run(context_norm, &args, Duration::from_secs(30));
        if let Ok(out) = &live {
            if out.ok() {
                return Ok(combined_log_text(out.stdout.clone(), &out.stderr));
            }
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
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        control::call::<Vec<ServerDevice>, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            SHORT,
            "devices.list",
            None,
        )
        .map_err(AppError::Refused)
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
        let (host, token, pin, device, device_name) = stored_connection(&app, &id)?;
        let _: serde_json::Value = control::call(
            &host.address,
            &pin,
            &token,
            &device,
            &device_name,
            SHORT,
            "devices.revoke",
            Some(&DeviceArgs { device_id }),
        )
        .map_err(AppError::Refused)?;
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
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        let cmd = if update {
            "agents.update"
        } else {
            "agents.install"
        };
        control::call::<AgentsInstallReply, BackendArgs>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            INSTALL,
            cmd,
            Some(&BackendArgs { backend }),
        )
        .map_err(AppError::Refused)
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
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        let reply: CredentialsStatusReply = control::call(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            SHORT,
            "credentials.status",
            Some(&BackendArgs { backend }),
        )
        .map_err(AppError::Refused)?;
        Ok(reply.configured)
    })
    .await
}

fn credential_secret_key(backend: &str) -> Option<(&'static str, &'static str)> {
    crate::control::commands::backend_credential(backend)
}

fn put_credential<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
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
    let (host, token, pin, device_id, device_name) =
        stored_connection(app, id).map_err(|e| e.to_string())?;
    let _: serde_json::Value = control::call(
        &host.address,
        &pin,
        &token,
        &device_id,
        &device_name,
        CREDENTIALS_PUT,
        "credentials.put",
        Some(&CredentialsPutArgs {
            backend: backend.to_string(),
            kind: kind.to_string(),
            value: value.clone(),
        }),
    )?;
    // No desktop copy is kept: the login lives on the host (B16; "use what the user already has,
    // never a copy of it").
    Ok(())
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
        put_credential(&app, &id, &backend, &kind, &value).map_err(AppError::Refused)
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
        let program = local_program("opencode")
            .ok_or_else(|| AppError::Refused("OpenCode is not installed".into()))?;
        let stdout = capture_program(&program, &["auth", "export"], Duration::from_secs(30))
            .map_err(AppError::Refused)?;
        let value = crate::serve::agents::normalize_credential("auth-export", stdout.trim())
            .map_err(AppError::Refused)?;
        put_credential(&app, &id, "opencode", "auth-export", &value).map_err(AppError::Refused)
    })
    .await
}

fn login_registry<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<Arc<super::login::LoginRegistry>, AppError> {
    crate::features::state_of::<R, super::login::LoginRegistry>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// Start the interactive Claude Code login (`claude setup-token` with piped stdin/stdout/stderr);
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
        let host_id = id;
        let app_for_token = app.clone();
        let on_token: super::login::TokenHandler = Arc::new(move |token: &str| {
            put_credential(&app_for_token, &host_id, "claude", "oauth-token", token)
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

/// Write one line to the running login child's stdin (a pasted code or confirmation).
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

/// The `docker run` argv for one server container: named `writer-server`, restart unless stopped,
/// pinned hostname, the published control port, the data volume and the vault bind.
pub(crate) fn docker_run_args(
    container: &str,
    data_volume: &str,
    vault_source: &str,
    bind: &str,
    port: u16,
    image: &str,
) -> Vec<String> {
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
        container,
        "--restart",
        "unless-stopped",
        "--hostname",
        "writer-server",
        "--stop-timeout",
        &stop_timeout,
        "-p",
        &published,
        "-v",
        &format!("{data_volume}:/data"),
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    if vault_source.starts_with('/') {
        // a bind mount errors on a missing source folder instead of creating it (B5)
        args.push("--mount".into());
        args.push(format!(
            "type=bind,source={vault_source},target=/data/vault"
        ));
    } else {
        args.push("-v".into());
        args.push(format!("{vault_source}:/data/vault"));
    }
    args.push(image.to_string());
    args
}

/// A `docker exec` argv naming `--user writer-host:writer-agent` (a bare exec would run as root).
pub(crate) fn docker_exec_args(container: &str, command: &[&str]) -> Vec<String> {
    let mut args = vec![
        "exec".to_string(),
        "--user".to_string(),
        "writer-host:writer-agent".to_string(),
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

fn container_exists(context: Option<&str>, container: &str) -> Result<bool, AppError> {
    let out = docker_run(
        context,
        &docker_probe_args(container),
        Duration::from_secs(15),
    )?;
    if !out.ok() {
        return Err(AppError::Refused("Docker did not answer".into()));
    }
    Ok(!out.stdout.trim().is_empty())
}

/// One idempotent Docker step: exit 0, or a non-zero exit whose stderr is Docker's own
/// "already gone" message for the object kind (`No such container`/`No such volume`). A missing
/// container or volume is success so a retried Remove reaches `remove_host_and_secret`; any real
/// error still surfaces.
fn docker_step_ok(out: &crate::process_run::Output, missing_markers: &[&str]) -> bool {
    if out.ok() {
        return true;
    }
    let stderr = out.stderr.to_lowercase();
    missing_markers
        .iter()
        .any(|marker| stderr.contains(&marker.to_lowercase()))
}

fn docker_program() -> Result<PathBuf, AppError> {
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

/// The default server image for a version string: the release ref with any leading `v` stripped
/// (`v0.16.0-rc.1` -> `0.16.0-rc.1`), matching the tag the release image job pushes.
pub fn server_image_for(version: &str) -> String {
    let version = version.trim().trim_start_matches('v');
    format!("ghcr.io/belphemur/writer-server:{version}")
}

/// The version of this build: `WRITER_BUILD_VERSION` set by the release workflow (the tag ref),
/// else the Cargo package version (base `X.Y.Z`).
fn build_version() -> &'static str {
    option_env!("WRITER_BUILD_VERSION")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// Why the published server image cannot run on a Docker machine, from `docker info`'s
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
        (said != "the vault is open").then(|| crate::logging::redact(bounded_tail(said, 512)))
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
    let Ok(program) = docker_program() else {
        return false;
    };
    let mut cmd = std::process::Command::new(program);
    crate::host_env::apply(&mut cmd);
    cmd.env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT");
    cmd.args([
        "context",
        "inspect",
        &name,
        "--format",
        "{{.Endpoints.docker.Host}}",
    ])
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::piped())
    .stderr(std::process::Stdio::piped());
    let opts =
        crate::process_run::RunOptions::new(docker_timeout(Duration::from_secs(10))).max_out(4096);
    match crate::process_run::run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        crate::process_run::Keep::Ends,
    ) {
        Ok(out) if out.output.ok() => {
            let endpoint = out.output.stdout.lines().next().unwrap_or("").trim();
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
    let out = docker_run(
        None,
        &["context".into(), "show".into()],
        Duration::from_secs(10),
    )?;
    let name = out.stdout.trim();
    if name.is_empty() {
        return Ok("default".into());
    }
    validate_context(name).map_err(AppError::Refused)?;
    if !out.ok() {
        return Err(AppError::Refused(
            "the Docker context could not be resolved".into(),
        ));
    }
    Ok(name.to_string())
}

fn docker_run(
    context: Option<&str>,
    args: &[String],
    timeout: Duration,
) -> Result<crate::process_run::Output, AppError> {
    let program = docker_program()?;
    let mut cmd = std::process::Command::new(&program);
    crate::host_env::apply(&mut cmd);
    // the pinned context is the only target: ambient Docker overrides never reach the CLI
    cmd.env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT");
    // always pin the context, including Docker's "default": the ambient DOCKER_CONTEXT or a
    // switched current context must never retarget Stop/Remove/Delete volumes (B3)
    cmd.arg("--context").arg(pinned_context(context));
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let opts = crate::process_run::RunOptions::new(docker_timeout(timeout)).max_out(256 * 1024);
    let finished = crate::process_run::run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        crate::process_run::Keep::Ends,
    )
    .map_err(|e| match e {
        crate::process_run::RunError::Absent => AppError::Refused("Docker not found".into()),
        crate::process_run::RunError::Timeout => {
            AppError::Refused("Docker did not answer in time".into())
        }
        crate::process_run::RunError::Cancelled => AppError::Refused("Docker was stopped".into()),
        crate::process_run::RunError::Io(_) => AppError::Refused("Docker could not start".into()),
    })?;
    if finished.timed_out {
        return Err(AppError::Refused("Docker did not answer in time".into()));
    }
    Ok(finished.output)
}

#[tauri::command]
pub async fn server_docker_info() -> Result<DockerInfo, AppError> {
    blocking(move || {
        let Some(docker) = crate::plugin_env::which("docker").ok().flatten() else {
            return Ok(DockerInfo {
                found: false,
                contexts: Vec::new(),
            });
        };
        let mut cmd = std::process::Command::new(docker);
        crate::host_env::apply(&mut cmd);
        cmd.env_remove("DOCKER_HOST").env_remove("DOCKER_CONTEXT");
        cmd.args(["context", "ls", "--format", "{{json .}}"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let opts = crate::process_run::RunOptions::new(Duration::from_secs(15)).max_out(64 * 1024);
        let out = crate::process_run::run_to_end(
            &crate::features::scope::Spawner::detached(),
            cmd,
            &opts,
            crate::process_run::Keep::Ends,
        );
        let mut contexts = Vec::new();
        if let Ok(done) = out {
            if done.output.ok() {
                for line in done.output.stdout.lines() {
                    let Ok(value) = serde_json::from_str::<serde_json::Value>(line.trim()) else {
                        continue;
                    };
                    let get = |keys: &[&str]| -> Option<String> {
                        keys.iter().find_map(|k| {
                            value.get(*k).and_then(|v| v.as_str()).map(str::to_string)
                        })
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
            }
        }
        Ok(DockerInfo {
            found: true,
            contexts,
        })
    })
    .await
}

/// Paths refused as a vault folder (B5): `/`, system roots and their immediate system dirs, and
/// the home roots themselves (a home folder made group-writable would expose `.ssh` etc.).
pub(crate) fn protected_vault_path(path: &str) -> bool {
    let p = std::path::Path::new(path);
    let exact: &[&str] = &[
        "/",
        "/bin",
        "/sbin",
        "/lib",
        "/lib32",
        "/lib64",
        "/usr",
        "/etc",
        "/boot",
        "/dev",
        "/proc",
        "/sys",
        "/run",
        "/var",
        "/opt",
        "/private",
        "/System",
        "/Library",
        "/Applications",
        "/Users",
        "/home",
        "/root",
    ];
    if exact.iter().any(|e| p == std::path::Path::new(e)) {
        return true;
    }
    // a home folder itself (/home/<name> or /Users/<name>): files directly in it would be
    // re-owned; folders below it are allowed
    let depth = p.components().count();
    let under_home = p.starts_with("/home") || p.starts_with("/Users");
    under_home && depth <= 3
}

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
            if !path.starts_with('/')
                || path.len() > 1024
                || path.chars().any(|c| c.is_control() || c == ',')
            {
                return Err("the vault path is invalid".into());
            }
            if protected_vault_path(&path) {
                return Err(
                    "the vault path must be a dedicated folder, not /, a system root or a home folder"
                        .into(),
                );
            }
            Ok((path, None))
        }
        None => {
            let volume = vault_volume
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "writer-vault".into());
            validate_volume_name(&volume)?;
            Ok((volume.clone(), Some(volume)))
        }
    }
}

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

/// Capture a failed start's bounded logs (so "Show logs" still has the diagnosis) and remove the
/// container: used for a `docker run` that failed or timed out after creating it and for every
/// failure after the run. Only a `docker logs` that succeeded against a container that exists is
/// stored; a failed `docker logs` (for example `No such container` after `docker run` refused
/// before creating one) never overwrites stored logs. Best-effort; a cleanup failure is logged
/// and never replaces the error. Returns whether the container's own logs were captured.
pub(crate) fn cleanup_failed_start(data: &Path, context: Option<&str>, container: &str) -> bool {
    let mut captured = false;
    if let Ok(logs) = docker_run(
        context,
        &docker_logs_args(container, Some(200)),
        Duration::from_secs(10),
    ) {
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
    match docker_run(
        context,
        &docker_remove_args(container),
        Duration::from_secs(30),
    ) {
        Ok(out) if out.ok() => {}
        Ok(out) => log::warn!(
            target: "server",
            "cleaning up the failed server container failed (exit {})",
            out.code.map_or("none".to_string(), |c| c.to_string())
        ),
        Err(ce) => {
            log::warn!(target: "server", "cleaning up the failed server container failed: {ce}");
        }
    }
    captured
}

#[tauri::command]
pub async fn server_start_and_pair<R: Runtime>(
    input: StartServerInput,
    app: tauri::AppHandle<R>,
) -> Result<HostRecord, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        // Every attempt clears the previous attempt's failed-start logs first, so a failure
        // before `docker run` (probe, image inspect/pull) never shows stale logs.
        let _ = store::set_failed_logs(&data, None);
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
        let data_volume = input
            .data_volume
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "writer-data".into());
        validate_volume_name(&data_volume).map_err(AppError::Refused)?;
        let (vault_source, vault_volume) =
            vault_target(input.vault_path, input.vault_volume).map_err(AppError::Refused)?;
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
        let address = resolve_host_address(local, input.address.as_deref(), port)
            .map_err(AppError::Refused)?;
        let image = input
            .image
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| server_image_for(build_version()));
        validate_image(&image).map_err(AppError::Refused)?;
        let _ = docker_program()?;
        let container = "writer-server".to_string();
        // A pre-existing container of that name is the user's (a running host, a stale record or
        // an unrelated container): refuse cleanly and never log or remove it.
        if container_exists(context.as_deref(), &container)? {
            let message = docker_name_conflict(&container);
            store_failed_reason(&data, context.as_deref(), &container, &message);
            return Err(AppError::Refused(message));
        }
        // image check / pull on Start
        let inspect = match docker_run(
            context.as_deref(),
            &["image".into(), "inspect".into(), image.clone()],
            Duration::from_secs(30),
        ) {
            Ok(out) => out,
            Err(e) => {
                store_failed_reason(&data, context.as_deref(), &container, &e.to_string());
                return Err(e);
            }
        };
        if !inspect.ok() {
            // An ARM Linux machine cannot run the published image: said before the pull. An image
            // already there (pulled or built by hand) is the user's own choice and is not asked.
            let info = docker_run(
                context.as_deref(),
                &[
                    "info".into(),
                    "--format".into(),
                    "{{.OperatingSystem}}|{{.Architecture}}".into(),
                ],
                Duration::from_secs(15),
            );
            let published = image == server_image_for(build_version());
            if let Some(message) = info
                .ok()
                .filter(|out| published && out.ok())
                .and_then(|out| image_unsupported_on(&out.stdout))
            {
                store_failed_reason(&data, context.as_deref(), &container, &message);
                return Err(AppError::Refused(message));
            }
            let pulled = match docker_run(
                context.as_deref(),
                &["pull".into(), image.clone()],
                Duration::from_secs(600),
            ) {
                Ok(out) => out,
                Err(e) => {
                    store_failed_reason(&data, context.as_deref(), &container, &e.to_string());
                    return Err(e);
                }
            };
            if !pulled.ok() {
                let message = "the server image could not be pulled".to_string();
                store_failed_reason(&data, context.as_deref(), &container, &message);
                return Err(AppError::Refused(message));
            }
        }
        let run_args =
            docker_run_args(&container, &data_volume, &vault_source, &bind, port, &image);
        let started = match docker_run(context.as_deref(), &run_args, Duration::from_secs(60)) {
            Ok(out) => out,
            Err(e) => {
                if !cleanup_failed_start(&data, context.as_deref(), &container) {
                    store_failed_reason(&data, context.as_deref(), &container, &e.to_string());
                }
                return Err(e);
            }
        };
        if !started.ok() {
            // A race can create the name between the probe and `docker run`: Docker's own name
            // conflict is still a refusal, never a reason to remove that other container.
            if output_is_name_conflict(&started) {
                let message = docker_name_conflict(&container);
                store_failed_reason(&data, context.as_deref(), &container, &message);
                return Err(AppError::Refused(message));
            }
            let redacted = crate::logging::redact(&started.stderr);
            let reason = bounded_tail(&redacted, 2048).to_string();
            let captured = cleanup_failed_start(&data, context.as_deref(), &container);
            // When Docker refused before creating a container there are no container logs to show:
            // store Docker's own reason (bounded) so "Show logs" tells the same truth as the error.
            if !captured {
                store_failed_reason(&data, context.as_deref(), &container, &reason);
            }
            let message = if reason.is_empty() {
                "the server container could not start".to_string()
            } else {
                format!("the server container could not start: {reason}")
            };
            return Err(AppError::Refused(message));
        }
        // The whole post-run sequence has one exit: any Err captures the container's bounded logs
        // (so "Show logs" still has the diagnosis after the container is gone) and removes it.
        let outcome = (|| -> Result<HostRecord, AppError> {
            // wait until it reports running and answers the in-container health check (bounded)
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut running = false;
            while Instant::now() < deadline {
                let out = docker_run(
                    context.as_deref(),
                    &[
                        "inspect".into(),
                        "-f".into(),
                        "{{.State.Running}}".into(),
                        container.clone(),
                    ],
                    Duration::from_secs(10),
                )?;
                if out.ok() && out.stdout.trim() == "true" {
                    running = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if !running {
                return Err(failed_start(
                    context.as_deref(),
                    &container,
                    "the server container did not start",
                ));
            }
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut healthy = false;
            while Instant::now() < deadline {
                let out = docker_run(
                    context.as_deref(),
                    &docker_health_args(&container),
                    Duration::from_secs(10),
                )?;
                if out.ok() {
                    healthy = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            if !healthy {
                return Err(failed_start(
                    context.as_deref(),
                    &container,
                    "the server did not become healthy",
                ));
            }
            // Every docker exec names --user writer-host:writer-agent (a bare exec would be root).
            let pair_out = docker_run(
                context.as_deref(),
                &docker_pair_args(&container),
                Duration::from_secs(30),
            )?;
            if !pair_out.ok() {
                return Err(AppError::Refused("pairing the server failed".into()));
            }
            let Some((host_id, pin, code)) = parse_pair_output(&pair_out.stdout).ok() else {
                return Err(AppError::Refused(
                    "the pairing output was not understood".into(),
                ));
            };
            pair_and_store(
                &app,
                name,
                address,
                pin,
                host_id,
                code,
                context.clone(),
                Some(container.clone()),
                Some(data_volume),
                vault_volume,
            )
            .map_err(AppError::Refused)
        })();
        match outcome {
            Ok(record) => {
                hosts_changed(&app);
                Ok(record)
            }
            Err(e) => {
                let captured = cleanup_failed_start(&data, context.as_deref(), &container);
                if !captured {
                    store_failed_reason(&data, context.as_deref(), &container, &e.to_string());
                }
                Err(e)
            }
        }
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
    if let Some(container) = host.container.as_deref().filter(|c| !c.trim().is_empty()) {
        let out = docker_run(
            host.context.as_deref(),
            &docker_stop_args(container),
            Duration::from_secs(60),
        )?;
        if !docker_step_ok(&out, &["no such container"]) {
            return Err(AppError::Refused("the server could not be stopped".into()));
        }
    }
    Ok(())
}

#[tauri::command]
pub async fn server_stop_host<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let secrets = secrets_of(&app)?;
        stop_host_in(&data, &secrets, &id)
    })
    .await
}

pub(crate) fn remove_host_in(
    data: &Path,
    secrets: &PluginSecrets,
    id: &str,
    delete_volumes: bool,
) -> Result<(), AppError> {
    let host = store::find(data, id).map_err(io_err)?;
    let Some(host) = host else {
        return store::remove(data, id).map_err(io_err);
    };
    // Docker is touched only when this record carries the Docker metadata it names: a
    // manually added host must never run `docker rm` against a default container name.
    if let Some(container) = host.container.as_deref().filter(|c| !c.trim().is_empty()) {
        // Stop first so the host gets its shutdown budget instead of `rm -f`'s immediate SIGKILL.
        let out = docker_run(
            host.context.as_deref(),
            &docker_stop_args(container),
            Duration::from_secs(60),
        )?;
        if !docker_step_ok(&out, &["no such container"]) {
            return Err(AppError::Refused(
                "the server container could not be stopped".into(),
            ));
        }
        let out = docker_run(
            host.context.as_deref(),
            &docker_remove_args(container),
            Duration::from_secs(60),
        )?;
        if !docker_step_ok(&out, &["no such container"]) {
            return Err(AppError::Refused(
                "the server container could not be removed".into(),
            ));
        }
    }
    if delete_volumes {
        // an old record stored before contexts were pinned names no context: never guess the
        // current one and delete volumes on another machine (issue #121 S2, decision 4)
        if host
            .context
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .is_none()
        {
            return Err(AppError::Refused(
                "This host has no Docker context recorded; delete its volumes from the Docker CLI after choosing the right context.".into(),
            ));
        }
        let mut volumes: Vec<(&str, &str)> = Vec::new();
        if let Some(volume) = host
            .data_volume
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            volumes.push((volume, "data"));
        }
        if let Some(volume) = host
            .vault_volume
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            if volumes.iter().all(|(seen, _)| *seen != volume) {
                volumes.push((volume, "vault"));
            }
        }
        for (volume, what) in volumes {
            let out = docker_run(
                host.context.as_deref(),
                &docker_volume_rm_args(volume),
                Duration::from_secs(30),
            )?;
            if !docker_step_ok(&out, &["no such volume"]) {
                return Err(AppError::Refused(format!(
                    "the server {what} volume could not be removed"
                )));
            }
        }
    }
    store::remove_host_and_secret(data, secrets, id).map_err(io_err)
}

#[tauri::command]
pub async fn server_remove_host<R: Runtime>(
    id: String,
    delete_volumes: bool,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        if let Ok(registry) = connections_of(&app) {
            registry.remove(&id);
        }
        let data = app_data(&app)?;
        let secrets = secrets_of(&app)?;
        remove_host_in(&data, &secrets, &id, delete_volumes)?;
        hosts_changed(&app);
        Ok(())
    })
    .await
}

// ----- persistent connection: follow, routed chat actions, handoff, gateway setup -----

use super::connection::PersistentClient;
use super::connections::ConnectionRegistry;
use crate::control::protocol::{
    ChatActionArgs, ChatActionReply, ChatReadArgs, ChatReadReply, FollowSnapshot,
    OwnershipGiveArgs, OwnershipGiveReply, OwnershipTakeArgs, OwnershipTakeCancelArgs,
    OwnershipTakeCancelReply, OwnershipTakeReply,
};

fn connections_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<Arc<ConnectionRegistry>, AppError> {
    crate::features::state_of::<R, ConnectionRegistry>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

/// Drop the cached persistent client for `id` so the next call starts from the current host
/// record and secret (a changed address, token, pin or device id never rides a stale client).
fn invalidate_host_connection<R: Runtime>(app: &tauri::AppHandle<R>, id: &str) {
    if let Ok(registry) = connections_of(app) {
        registry.remove(id);
    }
}

fn ensure_connection<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
) -> Result<Arc<PersistentClient>, AppError> {
    let (host, token, pin, device_id, device_name) = stored_connection(app, id)?;
    let registry = connections_of(app)?;
    let config = super::connection::PersistentConfig::production(
        host.id.clone(),
        host.device_id.clone(),
        host.address.clone(),
        pin,
        device_id,
        device_name,
        token,
    );
    registry
        .get_or_start(app, config)
        .map_err(AppError::Refused)
}

fn control_err(error: crate::control::protocol::ControlError) -> AppError {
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
    app: tauri::AppHandle<R>,
) -> Result<FollowSubscribeReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        let (subscription_id, snapshot) =
            client.subscribe(&chat_id, after_seq).map_err(control_err)?;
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
        let reply = client
            .call_typed::<OwnershipTakeReply, _>(
                "ownership.take",
                Some(&OwnershipTakeArgs {
                    chat_id: chat_id.clone(),
                    request_id: Some(request_id),
                }),
                Some(std::time::Duration::from_secs(205)),
            )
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
        let reply = client
            .call_typed::<OwnershipTakeCancelReply, _>(
                "ownership.take_cancel",
                Some(&OwnershipTakeCancelArgs {
                    chat_id,
                    request_id,
                }),
                None,
            )
            .map_err(control_err)?;
        Ok(reply.cancelled)
    })
    .await
}

#[tauri::command]
pub async fn server_ownership_give<R: Runtime>(
    host_id: String,
    chat_id: String,
    markdown: String,
    epoch: u32,
    app: tauri::AppHandle<R>,
) -> Result<OwnershipGiveReply, AppError> {
    blocking(move || {
        let client = ensure_connection(&app, &host_id)?;
        client
            .call_typed::<OwnershipGiveReply, _>(
                "ownership.give",
                Some(&OwnershipGiveArgs {
                    chat_id,
                    markdown,
                    epoch,
                }),
                None,
            )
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

/// The `server_move_chat_to_host` reply: the final handoff note and its epoch (the local note is
/// already host-owned even if the host adopts it later through Git sync).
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
    app: tauri::AppHandle<R>,
) -> Result<MoveToServerReply, AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let host = store::find(&data, &host_id)
            .map_err(io_err)?
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        let outcome = super::connections::desktop_handoff_to_host(&app, &chat_id, &host.device_id)
            .map_err(AppError::Refused)?;
        // deliver the exact bytes over control when the host is reachable; a call queued while
        // the persistent client is still connecting is sent as soon as it connects, and a short
        // timeout keeps an unreachable host best-effort (the note is already host-owned and Git
        // sync brings it; spec §4.5)
        if let Ok(client) = ensure_connection(&app, &host_id) {
            let _ = client.call_typed::<OwnershipGiveReply, _>(
                "ownership.give",
                Some(&OwnershipGiveArgs {
                    chat_id,
                    markdown: outcome.markdown.clone(),
                    epoch: outcome.epoch,
                }),
                Some(std::time::Duration::from_secs(2)),
            );
        }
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
