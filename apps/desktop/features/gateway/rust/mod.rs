//! The built-in `gateway` feature (SPECs/server-mode-spec.md §6): the host-only Matrix gateway.
//!
//! Layout: [`core`] is the pure, Tauri-free mapping (`GatewayTransport` seam, commands, policy,
//! rendering, state, pairing, control value shapes); [`matrix`] is the only module importing
//! `matrix_sdk`; [`host_agent`] drives the agent core's `AgentSessions` from host ports; this
//! file is the `Feature` glue and the runtime that owns the engine and its worker thread inside
//! the feature scope. No desktop UI exists and the feature registers no Tauri commands:
//! `gateway.*` control commands reach it through `Feature::gateway_control`.

pub mod core;
pub mod host_agent;
pub mod matrix;

use crate::config::ConfigValue;
use crate::features::host::Host;
use crate::features::scope::{FeatureScope, Spawner};
use crate::features::Feature;
use crate::ipc::protocol::{ErrorCode, IpcError};
use host_agent::HostAgent;
use matrix::MatrixTransport;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use core::agent::{AgentNotification, AgentPort};
use core::config::{GatewayConfig, SettingsWriter};
use core::engine::Engine;

pub struct Gateway;

struct RuntimeInner {
    label: String,
    root: Option<PathBuf>,
    engine: Option<Arc<Mutex<Engine>>>,
    host_agent: Option<Arc<HostAgent>>,
    worker_running: bool,
    stopped: bool,
    init_error: Option<String>,
}

pub struct GatewayRuntime {
    host: Arc<dyn Host>,
    spawner: Spawner,
    queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>>,
    inner: Mutex<RuntimeInner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn runtime(host: &dyn Host) -> Option<Arc<GatewayRuntime>> {
    let features = host.features()?;
    crate::features::lifecycle::state_of::<GatewayRuntime>(&features, "gateway")
}

impl GatewayRuntime {
    fn new(host: &dyn Host, spawner: Spawner) -> Result<Self, String> {
        let points = host
            .points()
            .ok_or_else(|| "points are not installed".to_string())?;
        let host = host.clone_host();
        let host_agent = Arc::new(HostAgent::new(Arc::clone(&host), spawner.clone(), points));
        Ok(Self {
            host,
            spawner,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            inner: Mutex::new(RuntimeInner {
                label: crate::serve::SERVE_LABEL.to_string(),
                root: None,
                engine: None,
                host_agent: Some(host_agent),
                worker_running: false,
                stopped: false,
                init_error: None,
            }),
        })
    }

    fn host_name(&self) -> String {
        let configured = self
            .host
            .global_setting("workspace.device-name")
            .and_then(|v| v.as_str().map(str::trim).map(str::to_string))
            .filter(|s| !s.is_empty());
        configured.unwrap_or_else(crate::device::name)
    }

    fn open_workspace(self: &Arc<Self>, host: &dyn Host, label: &str, root: &Path) {
        let build = {
            let mut inner = self.inner.lock();
            if inner.stopped {
                return;
            }
            if inner.engine.is_some() && inner.root.as_deref() == Some(root) {
                false
            } else {
                inner.label = label.to_string();
                inner.root = Some(root.to_path_buf());
                inner.engine = None;
                true
            }
        };
        if build {
            if let Err(e) = self.build_engine(host, label, root) {
                log::warn!(target: "gateway", "gateway: engine could not start ({e})");
                let mut inner = self.inner.lock();
                inner.init_error = Some(e);
            }
        }
        if let Some(engine) = self.engine() {
            let now = now_ms();
            let mut eng = engine.lock();
            eng.reconcile_chats(now);
        }
        self.ensure_worker();
    }

    fn engine(&self) -> Option<Arc<Mutex<Engine>>> {
        self.inner.lock().engine.clone()
    }

    fn build_engine(
        self: &Arc<Self>,
        host: &dyn Host,
        label: &str,
        root: &Path,
    ) -> Result<(), String> {
        let data_dir = host
            .app_data_dir()
            .ok_or_else(|| "the host has no data directory".to_string())?;
        let device_id = crate::device::existing_id(&data_dir)
            .or_else(|| crate::device::id(&data_dir).ok())
            .ok_or_else(|| "the host identity is missing".to_string())?;
        let host_name = self.host_name();
        let config = GatewayConfig::from_lookup(|k| host.global_setting(k));
        let transport = Arc::new(MatrixTransport::new(&data_dir, host_name.clone())?);
        let host_agent = {
            let inner = self.inner.lock();
            inner
                .host_agent
                .clone()
                .ok_or_else(|| "the gateway agent is not available".to_string())?
        };
        // one chat-note writer per vault: the host chats' turns persist to the vault notes
        let writer = Arc::new(
            crate::agent::chat_note_writer::ChatNoteWriter::with_spawner(
                self.spawner.clone(),
                root.to_path_buf(),
                Duration::from_millis(500),
                host_agent::host_writes_for(host.clone_host()),
                Arc::new(crate::agent::chat_store::now_ms),
                Some(device_id.clone()),
            ),
        );
        host_agent.set_note_writer(writer);
        let host_agent: Arc<dyn AgentPort> = host_agent;
        let settings = Arc::new(HostSettingsWriter {
            host: host.clone_host(),
        });
        let queue = Arc::clone(&self.queue);
        let notify = Arc::new(move |chat: String, n: AgentNotification| {
            queue.lock().push_back((chat, n));
        });
        let on_write: Arc<dyn Fn(&Path) + Send + Sync> = {
            let host = host.clone_host();
            let label = label.to_string();
            Arc::new(move |path: &Path| {
                if let Some(state) = host.workspace_state(&label) {
                    crate::watcher::record_write(&state, path);
                }
            })
        };
        let engine = Engine::new(
            config,
            &data_dir,
            root.to_path_buf(),
            label.to_string(),
            device_id,
            host_name,
            transport,
            host_agent,
            Some(settings),
            on_write,
            notify,
        )?;
        let mut inner = self.inner.lock();
        inner.engine = Some(Arc::new(Mutex::new(engine)));
        inner.init_error = None;
        Ok(())
    }

    fn ensure_worker(self: &Arc<Self>) {
        let (engine, spawner) = {
            let mut inner = self.inner.lock();
            if inner.stopped || inner.worker_running {
                return;
            }
            let Some(engine) = inner.engine.clone() else {
                return;
            };
            let active = {
                let mut eng = engine.lock();
                eng.wants_worker(now_ms())
            };
            if !active {
                return;
            }
            inner.worker_running = true;
            (engine, self.spawner.clone())
        };
        let weak = Arc::downgrade(self);
        let spawned = spawner.spawn("gateway-sync", move |token| {
            if let Some(rt) = weak.upgrade() {
                rt.worker_loop(engine, token);
            }
        });
        if let Err(e) = spawned {
            log::warn!(target: "gateway", "gateway: worker did not start ({e})");
            let mut inner = self.inner.lock();
            inner.worker_running = false;
        }
    }

    fn worker_loop(&self, engine: Arc<Mutex<Engine>>, token: crate::features::scope::CancelToken) {
        let mut failures: u32 = 0;
        loop {
            if token.is_cancelled() {
                break;
            }
            let now = now_ms();
            let synced = {
                let mut eng = engine.lock();
                eng.sync(now)
            };
            let items: Vec<(String, AgentNotification)> = {
                let mut q = self.queue.lock();
                q.drain(..).collect()
            };
            if !items.is_empty() {
                let mut eng = engine.lock();
                for (chat, n) in items {
                    eng.on_agent_notification(&chat, n, now);
                }
            }
            let keep = {
                let mut inner = self.inner.lock();
                if inner.stopped {
                    inner.worker_running = false;
                    false
                } else {
                    let active = {
                        let mut eng = engine.lock();
                        eng.wants_worker(now)
                    };
                    if !active {
                        inner.worker_running = false;
                    }
                    active
                }
            };
            if !keep {
                break;
            }
            let delay = if synced {
                failures = 0;
                Duration::from_millis(200)
            } else {
                failures = failures.saturating_add(1).min(6);
                let backoff_ms = 500u64
                    .saturating_mul(1u64 << failures.saturating_sub(1))
                    .min(30_000);
                Duration::from_millis(backoff_ms)
            };
            if !self.spawner.sleep(delay) {
                break;
            }
        }
        let mut inner = self.inner.lock();
        inner.worker_running = false;
    }

    fn apply_config(self: &Arc<Self>, host: &dyn Host) {
        let config = GatewayConfig::from_lookup(|k| host.global_setting(k));
        if let Some(engine) = self.engine() {
            engine.lock().set_config(config, now_ms());
        }
        self.ensure_worker();
    }

    fn reconcile_on_change(&self) {
        if let Some(engine) = self.engine() {
            engine.lock().reconcile_chats(now_ms());
        }
    }

    fn on_workspace_close(&self, label: &str) {
        let inner = self.inner.lock();
        if inner.label == label {
            if let Some(agent) = &inner.host_agent {
                agent.kill_window(label);
            }
        }
    }

    fn shutdown(&self) {
        let (agent, engine) = {
            let mut inner = self.inner.lock();
            inner.stopped = true;
            inner.worker_running = false;
            (inner.host_agent.clone(), inner.engine.take())
        };
        drop(engine);
        if let Some(agent) = agent {
            agent.shutdown();
        }
    }
}

struct HostSettingsIo {
    host: Arc<dyn Host>,
}

impl core::control::SettingsIo for HostSettingsIo {
    fn get(&self, key: &str) -> Option<ConfigValue> {
        self.host.global_setting(key)
    }

    fn set(&self, key: &str, value: ConfigValue) -> Result<(), String> {
        self.host.write_global_setting(key, value)
    }
}

struct HostSettingsWriter {
    host: Arc<dyn Host>,
}

impl SettingsWriter for HostSettingsWriter {
    fn set_string(&self, key: &str, value: &str) -> Result<(), String> {
        self.host
            .write_global_setting(key, ConfigValue::String(value.to_string()))
    }

    fn set_list(&self, key: &str, values: &[String]) -> Result<(), String> {
        self.host
            .write_global_setting(key, ConfigValue::List(values.to_vec()))
    }
}

fn invalid(msg: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::InvalidArgs, msg)
}

fn unavailable(msg: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::Unavailable, msg)
}

fn internal(msg: impl Into<String>) -> IpcError {
    IpcError::new(ErrorCode::Internal, msg)
}

fn handle_control(host: &dyn Host, command: &str, args: Value) -> Option<Result<Value, IpcError>> {
    if !command.starts_with("gateway.") {
        return None;
    }
    let io = HostSettingsIo {
        host: host.clone_host(),
    };
    let live = runtime(host);
    let result: Result<Value, IpcError> = match command {
        "gateway.config.get" => core::control::config_get(&io).map_err(internal),
        "gateway.config.set" => core::control::config_set(&io, &args)
            .map_err(invalid)
            .inspect(|_| {
                if let Some(rt) = runtime(host) {
                    rt.apply_config(host);
                }
            }),
        "gateway.status" => match live.as_ref().and_then(|rt| rt.engine()) {
            Some(engine) => {
                let status = engine.lock().status(now_ms());
                core::control::status_value(&status).map_err(internal)
            }
            None => core::control::status_value(&core::control::off_status(&io)).map_err(internal),
        },
        "gateway.login" => match live.as_ref().and_then(|rt| rt.engine()) {
            Some(engine) => core::control::parse_login(&args)
                .map_err(invalid)
                .and_then(|request| {
                    let info = engine
                        .lock()
                        .login(request, now_ms())
                        .map_err(|e| unavailable(format!("login failed: {e}")))?;
                    Ok(serde_json::json!({
                        "ok": true,
                        "userId": info.user_id,
                        "deviceId": info.device_id,
                    }))
                })
                .inspect(|_| {
                    if let Some(rt) = live.as_ref() {
                        rt.ensure_worker();
                    }
                }),
            None => Err(unavailable("the gateway is turned off")),
        },
        "gateway.pairing.code" => match live.as_ref().and_then(|rt| rt.engine()) {
            Some(engine) => engine
                .lock()
                .issue_pairing_code(now_ms())
                .map(|issued| core::control::pairing_reply(&issued))
                .map_err(internal)
                .inspect(|_| {
                    if let Some(rt) = live.as_ref() {
                        rt.ensure_worker();
                    }
                }),
            None => Err(unavailable("the gateway is turned off")),
        },
        "gateway.verification.accept" => match live.as_ref().and_then(|rt| rt.engine()) {
            Some(engine) => engine
                .lock()
                .accept_verification()
                .map(|()| core::control::ok_reply())
                .map_err(|e| unavailable(format!("verification failed: {e}"))),
            None => Err(unavailable("the gateway is turned off")),
        },
        "gateway.verification.reject" => match live.as_ref().and_then(|rt| rt.engine()) {
            Some(engine) => engine
                .lock()
                .reject_verification()
                .map(|()| core::control::ok_reply())
                .map_err(|e| unavailable(format!("verification failed: {e}"))),
            None => Err(unavailable("the gateway is turned off")),
        },
        _ => Err(invalid(format!("unknown gateway command: {command}"))),
    };
    Some(result)
}

impl Feature for Gateway {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        let runtime = GatewayRuntime::new(host, scope.spawner())?;
        let managed = scope.manage(runtime);
        let weak = Arc::downgrade(&managed);
        let observer_weak = weak.clone();
        scope
            .observe(Box::new(move |_label, _root, _paths, _own| {
                if let Some(rt) = observer_weak.upgrade() {
                    rt.reconcile_on_change();
                }
            }))
            .map_err(|e| e.to_string())?;
        scope.on_stop(move || {
            if let Some(rt) = weak.upgrade() {
                rt.shutdown();
            }
        });
        Ok(())
    }

    fn stop(&self, host: &dyn Host) {
        if let Some(rt) = runtime(host) {
            rt.shutdown();
        }
    }

    fn on_workspace_open(&self, host: &dyn Host, label: &str, root: &Path) {
        if let Some(rt) = runtime(host) {
            rt.open_workspace(host, label, root);
        }
    }

    fn on_workspace_close(&self, host: &dyn Host, label: &str) {
        if let Some(rt) = runtime(host) {
            rt.on_workspace_close(label);
        }
    }

    fn on_exit(&self, host: &dyn Host) {
        if let Some(rt) = runtime(host) {
            rt.shutdown();
        }
    }

    fn off(&self) {}

    fn apply_settings(&self, _settings: &crate::config::Settings) {}

    fn gateway_control(
        &self,
        host: &dyn Host,
        command: &str,
        args: Value,
    ) -> Option<Result<Value, IpcError>> {
        handle_control(host, command, args)
    }
}

#[cfg(test)]
mod tests;
