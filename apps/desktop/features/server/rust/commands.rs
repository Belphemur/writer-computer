//! `plugin:server|*` commands (`SPECs/server-mode-spec.md` §5.2): the host list in
//! `<app data>/servers.json`, pairing and setup over the control channel, the Docker target
//! runner (no Docker client crate: the `docker` CLI through the bounded process runner), agent
//! install/update and login forwarding. All disk/process/network work runs on `commands::blocking`;
//! nothing logs a token, credential or pin.

use super::control::{self, GatewayStatus, HostAgent, HostInfo, LONG, SHORT};
use super::store::{self, HostRecord};
use crate::commands::blocking;
use crate::error::AppError;
use crate::plugin_secrets::PluginSecrets;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tauri::{Manager, Runtime};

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

fn device_identity<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<(String, String), AppError> {
    let data = app_data(app)?;
    let id = crate::device::desktop_id(&data)
        .ok_or_else(|| AppError::Io("the device identity is not available".into()))?;
    Ok((id, crate::device::name()))
}

fn io_err(e: String) -> AppError {
    AppError::Io(e)
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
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
pub struct HostLogLine {
    pub ts: String,
    pub level: String,
    pub target: String,
    pub message: String,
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
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DockerInfo {
    pub found: bool,
    pub contexts: Vec<DockerContext>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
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

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
pub struct AgentInstallResult {
    pub version: String,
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
    target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeviceArgs {
    device_id: String,
}

#[derive(Deserialize)]
struct CredentialsStatusReply {
    configured: bool,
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
        if let (Some(token), Some(pin)) = (token.as_deref(), pin.as_deref()) {
            store::store_host_secret(&*secrets_of(&app)?, &host.host_id, token, pin)
                .map_err(io_err)?;
        }
        store::upsert(&data, host).map_err(io_err)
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
        let data = app_data(&app)?;
        let mut hosts = store::load(&data).map_err(io_err)?;
        let host = hosts
            .iter_mut()
            .find(|h| h.id == id)
            .ok_or_else(|| AppError::NotFound("host".into()))?;
        if let Some(name) = patch.name {
            host.name = name;
        }
        if let Some(address) = patch.address {
            host.address = address;
        }
        if let Some(version) = patch.version {
            host.version = Some(version);
        }
        if let Some(last_seen) = patch.last_seen {
            host.last_seen = Some(last_seen);
        }
        let updated = host.clone();
        store::save(&data, &hosts).map_err(io_err)?;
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
        let data = app_data(&app)?;
        let host = store::find(&data, &id).map_err(io_err)?;
        if let Some(host) = host {
            store::remove_host_secret(&*secrets_of(&app)?, &host.host_id).map_err(io_err)?;
        }
        store::remove(&data, &id).map_err(io_err)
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
    let secret = store::host_secret(&*secrets_of(app)?, &host.host_id).map_err(io_err)?;
    let (device_id, device_name) = device_identity(app)?;
    Ok((host, secret.token, secret.pin, device_id, device_name))
}

#[tauri::command]
pub async fn server_test_connection<R: Runtime>(
    id: String,
    app: tauri::AppHandle<R>,
) -> Result<HostCheck, AppError> {
    blocking(move || {
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        match control::call::<HostInfo, ()>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            SHORT,
            "host.info",
            None,
        ) {
            Ok(info) => {
                let data = app_data(&app)?;
                if let Ok(mut hosts) = store::load(&data) {
                    if let Some(h) = hosts.iter_mut().find(|h| h.id == id) {
                        h.version = Some(info.version.clone());
                        h.last_seen = Some(crate::features::recovery::now_ms() as f64);
                    }
                    let _ = store::save(&data, &hosts);
                }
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
            Err(error) => {
                let lower = error.to_lowercase();
                let status = if lower.contains("auth")
                    || lower.contains("token")
                    || lower.contains("pair")
                {
                    "not-paired"
                } else {
                    "offline"
                };
                Ok(HostCheck {
                    status: status.into(),
                    version: None,
                    host_name: None,
                    vault: None,
                    error: Some(error),
                    agents: Vec::new(),
                    gateway: GatewayStatus::default(),
                })
            }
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
            SHORT,
            "host.info",
            None,
        )
        .map_err(AppError::Refused)
    })
    .await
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
) -> Result<HostRecord, String> {
    let (device_id, device_name) = device_identity(app).map_err(|e| e.to_string())?;
    let paired = control::pair(&address, &pin, &device_id, &device_name, &code, SHORT)?;
    if paired.host_id != expected_host_id {
        return Err("the host identity did not match the pairing output".into());
    }
    let secrets = secrets_of(app).map_err(|e| e.to_string())?;
    store::store_host_secret(&secrets, &paired.host_id, &paired.token, &pin)?;
    let data = app_data(app).map_err(|e| e.to_string())?;
    let record = HostRecord {
        id: paired.host_id.clone(),
        name,
        address,
        host_id: paired.host_id,
        device_id: paired.host_device_id,
        version: Some(paired.host_version),
        last_seen: Some(crate::features::recovery::now_ms() as f64),
        context,
        container,
        data_volume,
    };
    store::upsert(&data, record)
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
        pair_and_store(&app, name, address, pin, host_id, code, None, None, None)
            .map_err(AppError::Refused)
    })
    .await
}

#[tauri::command]
pub async fn server_logs_tail<R: Runtime>(
    id: String,
    target: String,
    limit: Option<u32>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<HostLogLine>, AppError> {
    blocking(move || {
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        control::call::<Vec<HostLogLine>, LogsTailArgs>(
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

#[tauri::command]
pub async fn server_container_logs(
    container: String,
    context: Option<String>,
    lines: Option<u32>,
) -> Result<String, AppError> {
    blocking(move || {
        let mut args: Vec<String> = vec!["logs".into()];
        if let Some(n) = lines {
            args.push("--tail".into());
            args.push(n.to_string());
        }
        args.push(container);
        let out = docker_run(context.as_deref(), &args, Duration::from_secs(30))?;
        let mut text = out.stdout;
        if !out.stderr.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&out.stderr);
        }
        // bounded reply
        let cap = 64 * 1024;
        if text.len() > cap {
            text.truncate(cap);
        }
        Ok(text)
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
) -> Result<AgentInstallResult, AppError> {
    blocking(move || {
        let (host, token, pin, device_id, device_name) = stored_connection(&app, &id)?;
        let cmd = if update {
            "agents.update"
        } else {
            "agents.install"
        };
        control::call::<AgentInstallResult, BackendArgs>(
            &host.address,
            &pin,
            &token,
            &device_id,
            &device_name,
            LONG,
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

fn put_credential<R: Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
    backend: &str,
    kind: &str,
    value: &str,
    secret_key: &str,
) -> Result<(), String> {
    let (host, token, pin, device_id, device_name) =
        stored_connection(app, id).map_err(|e| e.to_string())?;
    let _: serde_json::Value = control::call(
        &host.address,
        &pin,
        &token,
        &device_id,
        &device_name,
        SHORT,
        "credentials.put",
        Some(&CredentialsPutArgs {
            backend: backend.to_string(),
            kind: kind.to_string(),
            value: value.to_string(),
        }),
    )?;
    crate::features::secrets::set_secret(app, "server", secret_key, value)
        .map_err(|_| "the login could not be kept in the keychain".to_string())?;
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
        let secret_key = match backend.as_str() {
            "claude" => store::CLAUDE_TOKEN_KEY,
            "opencode" => store::OPENCODE_AUTH_KEY,
            _ => return Err(AppError::Refused("unknown backend".into())),
        };
        put_credential(&app, &id, &backend, &kind, &value, secret_key).map_err(AppError::Refused)
    })
    .await
}

fn local_program(name: &str) -> Option<PathBuf> {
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
    let out = crate::process_run::run_to_end(
        &crate::features::scope::Spawner::detached(),
        cmd,
        &opts,
        crate::process_run::Keep::Ends,
    )
    .map_err(|e| match e {
        crate::process_run::RunError::Absent => "the program was not found".to_string(),
        crate::process_run::RunError::Timeout => "the login command timed out".to_string(),
        crate::process_run::RunError::Cancelled => "the login command was stopped".to_string(),
        crate::process_run::RunError::Io(_) => "the login command could not start".to_string(),
    })?;
    if !out.output.ok() {
        return Err("the login command did not finish".into());
    }
    Ok(out.output.stdout)
}

fn claude_token_from_stdout(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let line = line.trim();
        if let Some(word) = line.split_whitespace().find(|w| w.starts_with("sk-ant-")) {
            return Some(word.trim_end_matches(',').to_string());
        }
    }
    stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(str::to_string)
}

/// Run the desktop's local login/export CLI and forward its output to the host's credential
/// store (`credentials.put`), keeping Writer's copy in the keychain. Claude: `claude setup-token`;
/// OpenCode: `opencode auth export`. Never logs the value.
#[tauri::command]
pub async fn server_forward_login<R: Runtime>(
    id: String,
    backend: String,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let (program, args, kind, secret_key, timeout) = match backend.as_str() {
            "claude" => (
                local_program("claude")
                    .ok_or_else(|| AppError::Refused("Claude Code is not installed".into()))?,
                vec!["setup-token"],
                "oauth-token",
                store::CLAUDE_TOKEN_KEY,
                Duration::from_secs(300),
            ),
            "opencode" => (
                local_program("opencode")
                    .ok_or_else(|| AppError::Refused("OpenCode is not installed".into()))?,
                vec!["auth", "export"],
                "auth-export",
                store::OPENCODE_AUTH_KEY,
                Duration::from_secs(30),
            ),
            _ => return Err(AppError::Refused("unknown backend".into())),
        };
        let stdout = capture_program(&program, &args, timeout).map_err(AppError::Refused)?;
        let value = if backend == "claude" {
            claude_token_from_stdout(&stdout)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| AppError::Refused("no login token was produced".into()))?
        } else {
            let json = stdout.trim().to_string();
            serde_json::from_str::<serde_json::Value>(&json).map_err(|_| {
                AppError::Refused("opencode auth export did not return JSON".into())
            })?;
            json
        };
        put_credential(&app, &id, &backend, kind, &value, secret_key).map_err(AppError::Refused)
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
pub(crate) fn set_docker_program_for_tests(path: Option<PathBuf>) {
    *DOCKER_PROGRAM_OVERRIDE
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = path;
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

/// A Docker context that runs on this machine (`None`/`default`/local). Any other context may be
/// remote, so the host address cannot default to loopback.
fn is_local_context(context: Option<&str>) -> bool {
    context.is_none_or(|c| c.trim().is_empty() || c.trim() == "default")
}

/// The host address to pair with: an explicit address (validated) or the local loopback default
/// for a local context; a remote context requires an explicit address.
pub fn resolve_host_address(
    context: Option<&str>,
    address: Option<&str>,
    port: u16,
) -> Result<String, String> {
    let trimmed = address.map(str::trim).filter(|a| !a.is_empty());
    let resolved = match trimmed {
        Some(a) => a.to_string(),
        None if is_local_context(context) => format!("127.0.0.1:{port}"),
        None => return Err("the host address is required for a remote Docker context".into()),
    };
    control::parse_addr(&resolved)?;
    Ok(resolved)
}

fn docker_run(
    context: Option<&str>,
    args: &[String],
    timeout: Duration,
) -> Result<crate::process_run::Output, AppError> {
    let program = docker_program()?;
    let mut cmd = std::process::Command::new(&program);
    crate::host_env::apply(&mut cmd);
    if let Some(ctx) = context.filter(|c| !c.trim().is_empty() && *c != "default") {
        cmd.arg("--context").arg(ctx);
    }
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let opts = crate::process_run::RunOptions::new(timeout).max_out(256 * 1024);
    let out = crate::process_run::run_to_end(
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
    Ok(out.output)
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
                    contexts.push(DockerContext {
                        name,
                        current,
                        endpoint: get(&["DockerEndpoint", "Endpoints", "endpoint"]),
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

fn parse_pair_output(stdout: &str) -> Result<(String, String, String), String> {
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

#[tauri::command]
pub async fn server_start_and_pair<R: Runtime>(
    input: StartServerInput,
    app: tauri::AppHandle<R>,
) -> Result<HostRecord, AppError> {
    blocking(move || {
        let _ = docker_program()?;
        let container = "writer-server".to_string();
        let data_volume = input
            .data_volume
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "writer-data".into());
        let vault_source = match input.vault_path.filter(|s| !s.trim().is_empty()) {
            Some(path) => path,
            None => input
                .vault_volume
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "writer-vault".into()),
        };
        let port = if input.port == 0 { 8443 } else { input.port };
        let bind = if input.bind.trim().is_empty() {
            "127.0.0.1".to_string()
        } else {
            input.bind.trim().to_string()
        };
        let context = input
            .context
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let address = resolve_host_address(context.as_deref(), input.address.as_deref(), port)
            .map_err(AppError::Refused)?;
        let image = input
            .image
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| server_image_for(build_version()));
        // image check / pull on Start
        let inspect = docker_run(
            context.as_deref(),
            &["image".into(), "inspect".into(), image.clone()],
            Duration::from_secs(30),
        )?;
        if !inspect.ok() {
            let pulled = docker_run(
                context.as_deref(),
                &["pull".into(), image.clone()],
                Duration::from_secs(600),
            )?;
            if !pulled.ok() {
                return Err(AppError::Refused(
                    "the server image could not be pulled".into(),
                ));
            }
        }
        let run_args = vec![
            "run".into(),
            "-d".into(),
            "--name".into(),
            container.clone(),
            "--restart".into(),
            "unless-stopped".into(),
            "--hostname".into(),
            "writer-server".into(),
            "-p".into(),
            format!("{bind}:{port}:8443"),
            "-v".into(),
            format!("{data_volume}:/data"),
            "-v".into(),
            format!("{vault_source}:/data/vault"),
            image.clone(),
        ];
        let started = docker_run(context.as_deref(), &run_args, Duration::from_secs(60))?;
        if !started.ok() {
            return Err(AppError::Refused(
                "the server container could not start".into(),
            ));
        }
        // wait until it reports running (bounded)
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
            return Err(AppError::Refused(
                "the server container did not start".into(),
            ));
        }
        // Every docker exec names --user writer-host:writer-agent (a bare exec would be root).
        let pair_out = docker_run(
            context.as_deref(),
            &[
                "exec".into(),
                "--user".into(),
                "writer-host:writer-agent".into(),
                container.clone(),
                "writer".into(),
                "serve".into(),
                "pair".into(),
                "--data-dir".into(),
                "/data/writer".into(),
            ],
            Duration::from_secs(30),
        )?;
        if !pair_out.ok() {
            return Err(AppError::Refused("pairing the server failed".into()));
        }
        let (host_id, pin, code) =
            parse_pair_output(&pair_out.stdout).map_err(AppError::Refused)?;
        pair_and_store(
            &app,
            input.name,
            address,
            pin,
            host_id,
            code,
            context,
            Some(container),
            Some(data_volume),
        )
        .map_err(AppError::Refused)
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
            &["stop".into(), container.to_string()],
            Duration::from_secs(60),
        )?;
        if !out.ok() {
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
    if let Some(host) = &host {
        // Docker is touched only when this record carries the Docker metadata it names: a
        // manually added host must never run `docker rm` against a default container name.
        if let Some(container) = host.container.as_deref().filter(|c| !c.trim().is_empty()) {
            let out = docker_run(
                host.context.as_deref(),
                &["rm".into(), "-f".into(), container.to_string()],
                Duration::from_secs(60),
            )?;
            if !out.ok() {
                return Err(AppError::Refused(
                    "the server container could not be removed".into(),
                ));
            }
        }
        if delete_volumes {
            if let Some(volume) = host.data_volume.as_deref().filter(|v| !v.trim().is_empty()) {
                let out = docker_run(
                    host.context.as_deref(),
                    &["volume".into(), "rm".into(), volume.to_string()],
                    Duration::from_secs(30),
                )?;
                if !out.ok() {
                    return Err(AppError::Refused(
                        "the server data volume could not be removed".into(),
                    ));
                }
            }
        }
        store::remove_host_secret(secrets, &host.host_id).map_err(io_err)?;
    }
    store::remove(data, id).map_err(io_err)
}

#[tauri::command]
pub async fn server_remove_host<R: Runtime>(
    id: String,
    delete_volumes: bool,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    blocking(move || {
        let data = app_data(&app)?;
        let secrets = secrets_of(&app)?;
        remove_host_in(&data, &secrets, &id, delete_volumes)
    })
    .await
}
