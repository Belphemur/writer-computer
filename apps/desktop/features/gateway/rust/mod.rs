//! The built-in `gateway` feature (SPECs/server-mode-spec.md §6): the host-only Matrix gateway.
//!
//! Layout: [`core`] is the pure, Tauri-free mapping (`GatewayTransport` seam, commands, policy,
//! rendering, state, pairing, control value shapes); [`matrix`] is the only module importing
//! `matrix_sdk`; [`host_agent`] drives the host's one agent (`agent::host_chats`); this
//! file is the `Feature` glue and the runtime that owns the engine and its worker thread inside
//! the feature scope. No desktop UI exists and the feature registers no Tauri commands:
//! `gateway.*` control commands reach it through `Feature::control_call`.

pub mod core;
pub mod host_agent;
pub mod matrix;

use crate::config::ConfigValue;
use crate::control::protocol::ControlArgs;
use crate::features::host::Host;
use crate::features::scope::{FeatureScope, Spawner};
use crate::features::{points, Feature};
use crate::ipc::protocol::{ErrorCode, IpcError};
use host_agent::HostAgent;
use matrix::MatrixTransport;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::git::api::{SyncState, SYNC_ATTENTION};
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
    /// Bumped whenever a worker is spawned; a leaving worker only clears `worker_running` while
    /// its own generation is still the current one.
    worker_generation: u64,
    stopped: bool,
    init_error: Option<String>,
}

pub struct GatewayRuntime {
    host: Arc<dyn Host>,
    spawner: Spawner,
    queue: Arc<Mutex<VecDeque<(String, AgentNotification)>>>,
    /// What the vault's sync needs of the user, not yet said in the control rooms
    /// (`git.sync-attention`). It is told once, so it waits here for the engine and its worker.
    attention: Mutex<VecDeque<SyncState>>,
    /// Set by the watcher observer; the worker checks it (never the watcher thread locks the
    /// engine).
    reconcile_pending: AtomicBool,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// One pumper drains and applies the engine outbox at a time, preserving FIFO order.
    pump_lock: Mutex<()>,
    /// Set by shutdown: stops draining queued actions and starting new worker passes.
    cancelled: AtomicBool,
    /// `gateway.login` is single-flight: a concurrent login fails fast while one is running.
    login_lock: Mutex<()>,
    #[cfg(test)]
    worker_starts: AtomicU64,
    inner: Mutex<RuntimeInner>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Execute the engine's queued I/O actions with the engine lock released around each transport,
/// agent and settings call, then apply each result under a short lock in order. The caller holds
/// `pump_lock` (one pumper at a time), so results always apply in queue order.
fn drain_engine(engine: &Arc<Mutex<Engine>>, stop: &dyn Fn() -> bool, now: u64) {
    let io = { engine.lock().io() };
    loop {
        if stop() {
            break;
        }
        let action = { engine.lock().pop_action() };
        let Some(action) = action else {
            break;
        };
        let result = io.execute(&action);
        if stop() {
            break;
        }
        engine.lock().apply_action(action, result, now);
    }
}

/// Waits for the current pumper (if any) to finish, then drains the outbox FIFO.
fn pump_engine(
    engine: &Arc<Mutex<Engine>>,
    pump_lock: &Mutex<()>,
    stop: &dyn Fn() -> bool,
    now: u64,
) {
    let _guard = pump_lock.lock();
    drain_engine(engine, stop, now);
}

/// What a control room is told (ADR 2026-12-30): how many, never which note or which remote.
fn attention_line(state: SyncState) -> Option<String> {
    Some(match state {
        SyncState::Conflicts { count: 1 } => {
            "1 note has a conflict. Resolve it in Writer.".to_string()
        }
        SyncState::Conflicts { count } => {
            format!("{count} notes have conflicts. Resolve them in Writer.")
        }
        SyncState::NeedsLogin => "Git needs a new login. Set it in Writer.".to_string(),
        SyncState::HostKeyChanged => {
            "The Git server's host key changed. Check it in Writer.".to_string()
        }
        SyncState::Clear => return None,
    })
}

/// Does this watcher batch touch a chat note that is not the gateway's own write?
fn changed_chat_note(root: &Path, paths: &[PathBuf], own: &[PathBuf]) -> bool {
    paths.iter().any(|path| {
        if own.contains(path) {
            return false;
        }
        let rel = path.strip_prefix(root).unwrap_or(path);
        let rel = rel.to_string_lossy().replace('\\', "/");
        crate::agent::chat_store::is_chat_note_path(&rel)
    })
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
        let host_agent = Arc::new(HostAgent::new(Arc::clone(&host), points));
        Ok(Self {
            host,
            spawner,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            attention: Mutex::default(),
            reconcile_pending: AtomicBool::new(false),
            clock: Arc::new(now_ms),
            pump_lock: Mutex::new(()),
            cancelled: AtomicBool::new(false),
            login_lock: Mutex::new(()),
            #[cfg(test)]
            worker_starts: AtomicU64::new(0),
            inner: Mutex::new(RuntimeInner {
                label: crate::serve::SERVE_LABEL.to_string(),
                root: None,
                engine: None,
                host_agent: Some(host_agent),
                worker_running: false,
                worker_generation: 0,
                stopped: false,
                init_error: None,
            }),
        })
    }

    fn host_name(&self) -> String {
        let configured = self
            .host
            .global_setting("workspace.device-name")
            .and_then(|v| v.text());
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
        // the open hook runs before the control listener binds: never pump network I/O here,
        // let the worker pass reconcile and drain the outbox (issue #121 M5)
        self.reconcile_pending.store(true, Ordering::Release);
        self.ensure_worker();
    }

    fn engine(&self) -> Option<Arc<Mutex<Engine>>> {
        self.inner.lock().engine.clone()
    }

    fn stopped(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn pump(&self, engine: &Arc<Mutex<Engine>>, now: u64) {
        pump_engine(engine, &self.pump_lock, &|| self.stopped(), now);
    }

    /// Drain if no other pumper is active; a busy pumper drains what we queued on its next loop
    /// (so a control reply never waits on a parked transport call).
    fn pump_if_idle(&self, engine: &Arc<Mutex<Engine>>, now: u64) {
        if let Some(_guard) = self.pump_lock.try_lock() {
            drain_engine(engine, &|| self.stopped(), now);
        }
    }

    fn init_error(&self) -> Option<String> {
        self.inner.lock().init_error.clone()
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
        let device_id = crate::device::host_id(&data_dir)
            .ok_or_else(|| "the host identity is missing".to_string())?;
        let host_name = self.host_name();
        let config = GatewayConfig::from_lookup(|k| host.global_setting(k));
        let transport = Arc::new(MatrixTransport::new(&data_dir, host_name)?);
        let host_agent = {
            let inner = self.inner.lock();
            inner
                .host_agent
                .clone()
                .ok_or_else(|| "the gateway agent is not available".to_string())?
        };
        let host_agent: Arc<dyn AgentPort> = host_agent;
        let settings = Arc::new(HostSettings {
            host: host.clone_host(),
        });
        let queue = Arc::clone(&self.queue);
        let weak_rt = Arc::downgrade(self);
        let notify = Arc::new(move |chat: String, n: AgentNotification| {
            if let Some(rt) = weak_rt.upgrade() {
                rt.on_notification(chat, n);
            } else {
                queue.lock().push_back((chat, n));
            }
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
        let mut engine = Engine::new(
            config,
            &data_dir,
            root.to_path_buf(),
            label.to_string(),
            device_id,
            transport,
            host_agent,
            Some(settings),
            on_write,
            notify,
        )?;
        engine.set_spawner(self.spawner.clone());
        let mut inner = self.inner.lock();
        inner.engine = Some(Arc::new(Mutex::new(engine)));
        inner.init_error = None;
        Ok(())
    }

    /// One agent notification: queue it and make sure a worker drains it (issue #121 M3).
    fn on_notification(self: &Arc<Self>, chat: String, n: AgentNotification) {
        self.queue.lock().push_back((chat, n));
        self.ensure_worker();
    }

    /// Git needs the user, or no longer does: what was not said yet is not said then.
    fn on_sync_attention(self: &Arc<Self>, state: SyncState) {
        {
            let mut waiting = self.attention.lock();
            match state {
                SyncState::Clear => waiting.clear(),
                state => waiting.push_back(state),
            }
        }
        self.ensure_worker();
    }

    fn has_queued(&self) -> bool {
        !self.queue.lock().is_empty() || !self.attention.lock().is_empty()
    }

    fn ensure_worker(self: &Arc<Self>) {
        let (engine, spawner, generation) = {
            let mut inner = self.inner.lock();
            if inner.stopped || inner.worker_running {
                return;
            }
            let Some(engine) = inner.engine.clone() else {
                return;
            };
            let active = self.has_queued() || {
                let mut eng = engine.lock();
                eng.wants_worker((self.clock)())
            };
            if !active {
                return;
            }
            inner.worker_running = true;
            inner.worker_generation = inner.worker_generation.wrapping_add(1);
            #[cfg(test)]
            self.worker_starts.fetch_add(1, Ordering::SeqCst);
            (engine, self.spawner.clone(), inner.worker_generation)
        };
        let weak = Arc::downgrade(self);
        let spawned = spawner.spawn("gateway-sync", move |token| {
            if let Some(rt) = weak.upgrade() {
                rt.worker_loop(engine, token, generation);
            }
        });
        if let Err(e) = spawned {
            log::warn!(target: "gateway", "gateway: worker did not start ({e})");
            self.finish_worker(generation);
        }
    }

    /// One worker pass: transport sync outside the engine lock, then apply the events, drain the
    /// agent notification queue and run the time-driven work under the lock.
    #[cfg(test)]
    fn sync_pass(&self, engine: &Arc<Mutex<Engine>>, now: u64) -> bool {
        self.sync_pass_checked(engine, None, now)
    }

    fn sync_pass_checked(
        &self,
        engine: &Arc<Mutex<Engine>>,
        token: Option<&crate::features::scope::CancelToken>,
        now: u64,
    ) -> bool {
        let cancelled = |t: Option<&crate::features::scope::CancelToken>| {
            self.stopped() || t.is_some_and(|t| t.is_cancelled())
        };
        if cancelled(token) {
            return false;
        }
        let (do_sync, transport) = {
            let mut eng = engine.lock();
            (eng.prepare_sync(now), eng.transport())
        };
        let result = if do_sync {
            Some(transport.sync_once())
        } else {
            None
        };
        if cancelled(token) {
            return false;
        }
        let items: Vec<(String, AgentNotification)> = {
            let mut q = self.queue.lock();
            q.drain(..).collect()
        };
        let attention = std::mem::take(&mut *self.attention.lock());
        let reconcile = self.reconcile_pending.swap(false, Ordering::AcqRel);
        // fresh timestamp after the long-poll: card expiry, pairing timers and rate windows
        // never use the pre-sync time
        let after = (self.clock)();
        let synced = {
            let mut eng = engine.lock();
            if reconcile {
                eng.reconcile_chats(after);
            }
            let synced = match result {
                Some(r) => eng.apply_sync(r, after),
                None => {
                    eng.tick(after);
                    true
                }
            };
            for (chat, n) in items {
                eng.on_agent_notification(&chat, n, after);
            }
            for line in attention.into_iter().filter_map(attention_line) {
                eng.tell_control_rooms(&line);
            }
            synced
        };
        self.pump(engine, after);
        synced
    }

    fn finish_worker(&self, generation: u64) {
        let mut inner = self.inner.lock();
        if inner.worker_generation == generation {
            inner.worker_running = false;
        }
    }

    fn worker_loop(
        &self,
        engine: Arc<Mutex<Engine>>,
        token: crate::features::scope::CancelToken,
        generation: u64,
    ) {
        let mut failures: u32 = 0;
        loop {
            if token.is_cancelled() {
                break;
            }
            let now = (self.clock)();
            let synced = self.sync_pass_checked(&engine, Some(&token), now);
            let keep = {
                let mut inner = self.inner.lock();
                if inner.stopped {
                    if inner.worker_generation == generation {
                        inner.worker_running = false;
                    }
                    false
                } else {
                    let active = self.has_queued() || {
                        let mut eng = engine.lock();
                        eng.wants_worker(now)
                    };
                    if !active && inner.worker_generation == generation {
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
                // logged out with a card open, nothing happens before the card expires; the short
                // cap keeps a login or a new request from waiting on this sleep
                let quiet = engine.lock().quiet_until();
                match quiet {
                    Some(at) => Duration::from_millis(at.saturating_sub(now).clamp(200, 1_000)),
                    None => Duration::from_millis(200),
                }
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
        self.finish_worker(generation);
    }

    fn apply_config(self: &Arc<Self>, host: &dyn Host) {
        if let Some(engine) = self.engine() {
            // read under the engine's lock: a value read before it could undo a write that the
            // engine took in meanwhile
            let mut engine = engine.lock();
            let config = GatewayConfig::from_lookup(|k| host.global_setting(k));
            engine.set_config(config, (self.clock)());
        } else {
            // a failed engine init is retried when settings change (e.g. after the corrupt
            // state file is repaired); a successful rebuild clears init_error
            let target = {
                let inner = self.inner.lock();
                if inner.stopped {
                    None
                } else {
                    inner.root.clone().map(|root| (inner.label.clone(), root))
                }
            };
            if let Some((label, root)) = target {
                if let Err(e) = self.build_engine(host, &label, &root) {
                    log::warn!(target: "gateway", "gateway: engine could not start ({e})");
                    self.inner.lock().init_error = Some(e);
                }
            }
        }
        self.ensure_worker();
    }

    /// `agent.permission-mode` was written: chats already running follow it.
    fn apply_permission_mode(&self) {
        let agent = self.inner.lock().host_agent.clone();
        if let Some(agent) = agent {
            AgentPort::apply_permission_mode(agent.as_ref());
        }
    }

    /// The watcher observer only flags a reconcile; the worker does it under the engine lock.
    fn reconcile_on_change(&self) {
        self.reconcile_pending.store(true, Ordering::Release);
    }

    /// Record one watcher batch: only a chat note the gateway did not write itself can change
    /// the archive/delete state the reconcile reads.
    fn reconcile_on_paths(&self, root: &Path, paths: &[PathBuf], own: &[PathBuf]) -> bool {
        if !changed_chat_note(root, paths, own) {
            return false;
        }
        self.reconcile_on_change();
        true
    }

    /// Names of the agent secret requests waiting in any open chat (names only).
    fn pending_secret_names(&self) -> Vec<String> {
        let engine = { self.inner.lock().engine.clone() };
        engine
            .map(|e| e.lock().pending_secret_names())
            .unwrap_or_default()
    }

    /// Every pending host-agent secret request for `name` (chat, request, project), sorted.
    fn pending_secret_targets(&self, name: &str) -> Vec<(String, String, Option<String>)> {
        let engine = { self.inner.lock().engine.clone() };
        engine
            .map(|e| e.lock().pending_secret_targets(name))
            .unwrap_or_default()
    }

    /// Answer the pending agent secret request `name` (the value is already in the host secret
    /// store): queue the agent-core call and run the actions outside the engine lock.
    fn answer_secret(&self, name: &str) -> bool {
        let Some(engine) = self.engine() else {
            return false;
        };
        let queued = { engine.lock().request_answer_secret(name) };
        if queued {
            self.pump(&engine, now_ms());
        }
        queued
    }

    fn on_workspace_close(&self, label: &str) {
        // not under the lock: an ending chat still has news for its room
        let agent = {
            let inner = self.inner.lock();
            inner.host_agent.clone().filter(|_| inner.label == label)
        };
        if let Some(agent) = agent {
            agent.end_window(label);
        }
    }

    fn shutdown(&self) {
        self.cancelled.store(true, Ordering::Release);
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

/// One host-settings adapter for both the control commands (`SettingsIo`) and the engine
/// (`SettingsWriter`), over the same host get/batch-write seam.
struct HostSettings {
    host: Arc<dyn Host>,
}

impl core::control::SettingsIo for HostSettings {
    fn get(&self, key: &str) -> Option<ConfigValue> {
        self.host.global_setting(key)
    }

    fn set(&self, key: &str, value: ConfigValue) -> Result<(), String> {
        self.host.write_global_setting(key, value)
    }

    fn set_many(&self, entries: &[(String, ConfigValue)]) -> Result<(), String> {
        self.host.write_global_settings(entries)
    }
}

impl SettingsWriter for HostSettings {
    fn set_string(&self, key: &str, value: &str) -> Result<(), String> {
        self.host
            .write_global_setting(key, ConfigValue::String(value.to_string()))
    }

    fn allow_user(&self, user: &str, listed: bool) -> Result<bool, String> {
        let mut allowed = true;
        self.host
            .update_global_setting(core::config::keys::ALLOWLIST, &mut |now| {
                let (is_allowed, list) = core::config::with_user(now, user, listed);
                allowed = is_allowed;
                list
            })?;
        Ok(allowed)
    }

    fn allows(&self, user: &str) -> bool {
        core::config::lists(
            self.host
                .global_setting(core::config::keys::ALLOWLIST)
                .as_ref(),
            user,
        )
    }

    fn set_strings(&self, entries: &[(&str, &str)]) -> Result<(), String> {
        let batch: Vec<(String, ConfigValue)> = entries
            .iter()
            .map(|(k, v)| ((*k).to_string(), ConfigValue::String((*v).to_string())))
            .collect();
        self.host.write_global_settings(&batch)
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

fn handle_control(
    host: &dyn Host,
    command: &str,
    args: &ControlArgs,
) -> Option<Result<Value, IpcError>> {
    handle_control_with(host, runtime(host), command, args)
}

/// The live engine for a control command, or the init error class when the feature is live but
/// its engine could not start (never the generic "turned off" line).
fn control_engine(live: Option<&Arc<GatewayRuntime>>) -> Result<Arc<Mutex<Engine>>, IpcError> {
    if let Some(engine) = live.and_then(|rt| rt.engine()) {
        return Ok(engine);
    }
    if let Some(err) = live.and_then(|rt| rt.init_error()) {
        return Err(internal(format!("the gateway could not start: {err}")));
    }
    Err(unavailable("the gateway is turned off"))
}

fn handle_control_with(
    host: &dyn Host,
    live: Option<Arc<GatewayRuntime>>,
    command: &str,
    args: &ControlArgs,
) -> Option<Result<Value, IpcError>> {
    if !command.starts_with("gateway.") {
        return None;
    }
    let io = HostSettings {
        host: host.clone_host(),
    };
    let failed = host
        .features()
        .is_some_and(|f| f.containment.is_failed("gateway"));
    if failed && command != "gateway.status" {
        return Some(Err(IpcError::new(
            ErrorCode::FeatureOff,
            "the gateway failed this session",
        )));
    }
    let result: Result<Value, IpcError> = match command {
        "gateway.config.get" => core::control::config_get(&io).map_err(internal),
        "gateway.config.set" => match args {
            ControlArgs::Config(set) => {
                let live_default = live
                    .as_ref()
                    .and_then(|rt| rt.engine())
                    .map(|engine| engine.lock().default_backend())
                    .unwrap_or_else(|| "claude".to_string());
                match core::control::config_set_typed(&io, set.clone(), &live_default) {
                    Ok((view, wrote)) => {
                        // a no-op config.set writes nothing and cannot resolve an earlier
                        // settings write failure
                        if wrote {
                            if let Some(rt) = live.as_ref() {
                                rt.apply_config(host);
                                if set.permission_mode.is_some() {
                                    rt.apply_permission_mode();
                                }
                                if let Some(engine) = rt.engine() {
                                    engine.lock().confirm_settings_written();
                                }
                            }
                        }
                        Ok(view)
                    }
                    Err(e) => {
                        if matches!(e, core::control::ConfigSetError::Write) {
                            if let Some(engine) = live.as_ref().and_then(|rt| rt.engine()) {
                                engine
                                    .lock()
                                    .fail_settings_write("the gateway settings could not be saved");
                            }
                        }
                        Err(match e {
                            core::control::ConfigSetError::Invalid(msg) => invalid(msg),
                            core::control::ConfigSetError::Write
                            | core::control::ConfigSetError::Internal => internal(e.to_string()),
                        })
                    }
                }
            }
            _ => Err(invalid("config arguments must be typed")),
        },
        "gateway.status" => {
            if failed {
                let mut status = core::control::off_status(&io);
                status.state = "failed".to_string();
                status.last_error = Some("the gateway failed this session".to_string());
                core::control::status_value(&status).map_err(internal)
            } else {
                match live.as_ref().and_then(|rt| rt.engine()) {
                    Some(engine) => {
                        // transport reads happen outside the engine lock
                        let transport = engine.lock().transport();
                        let tstatus = transport.status();
                        let sas = transport.pending_sas();
                        let status = engine.lock().status_with(now_ms(), tstatus, sas);
                        core::control::status_value(&status).map_err(internal)
                    }
                    None => {
                        let mut status = core::control::off_status(&io);
                        if let Some(err) = live.as_ref().and_then(|rt| rt.init_error()) {
                            status.state = "failed".to_string();
                            status.last_error = Some(err);
                        } else if live.is_none() {
                            // off, and not because the user turned it off
                            status.last_error = host
                                .features()
                                .and_then(|f| f.containment.recovery().reason("gateway"))
                                .map(str::to_string);
                        }
                        core::control::status_value(&status).map_err(internal)
                    }
                }
            }
        }
        "gateway.login" => (|| -> Result<Value, IpcError> {
            let engine = control_engine(live.as_ref())?;
            // single-flight: a concurrent login fails fast instead of queuing behind a slow one
            let _login_guard = match live.as_ref() {
                Some(rt) => Some(
                    rt.login_lock
                        .try_lock()
                        .ok_or_else(|| unavailable("another login is in progress"))?,
                ),
                None => None,
            };
            let login = match args {
                ControlArgs::Login(login) => login,
                ControlArgs::Json(_) | ControlArgs::Config(_) | ControlArgs::Flow(_) => {
                    return Err(invalid("login arguments must be typed"))
                }
            };
            let request = core::control::parse_login(login).map_err(invalid)?;
            let (request, transport) = {
                let mut eng = engine.lock();
                eng.prepare_login(request).map_err(invalid)?
            };
            // the network login runs outside the engine lock
            let result = transport.login(request.clone());
            let (info, entries, writer) = {
                let mut eng = engine.lock();
                let info = match result {
                    Ok(info) => info,
                    Err(e) => {
                        let class = eng.record_login_failure(e);
                        return Err(unavailable(format!("login failed: {class}")));
                    }
                };
                let entries = eng.login_setting_entries(&info, &request);
                let writer = eng.login_settings_writer();
                (info, entries, writer)
            };
            // write the two login settings as one atomic host mutation before replying ok; a
            // failed write rolls the transport back so config, settings and session stay equal
            if !entries.is_empty() {
                let written = match writer {
                    Some(writer) => {
                        let pairs: Vec<(&str, &str)> = entries
                            .iter()
                            .map(|(k, v)| (k.as_str(), v.as_str()))
                            .collect();
                        writer.set_strings(&pairs)
                    }
                    None => Ok(()),
                };
                if let Err(e) = written {
                    let _ = transport.rollback_login();
                    engine.lock().fail_login_settings(e);
                    return Err(internal("the login settings could not be saved"));
                }
            }
            transport.confirm_login();
            let now = now_ms();
            {
                let mut eng = engine.lock();
                eng.finish_login(&entries, now);
            }
            if let Some(rt) = live.as_ref() {
                rt.pump_if_idle(&engine, now);
                rt.ensure_worker();
            }
            Ok(serde_json::json!({
                "ok": true,
                "userId": info.user_id,
                "deviceId": info.device_id,
                "verifyAgain": info.verify_again,
            }))
        })(),
        "gateway.pairing.code" => (|| -> Result<Value, IpcError> {
            let engine = control_engine(live.as_ref())?;
            let now = live.as_ref().map(|rt| (rt.clock)()).unwrap_or_else(now_ms);
            let issued = {
                let mut eng = engine.lock();
                // replacing a live pairing room queues its leave through the persisted retry
                // path (`request_pairing_leave`), never a dropped inline leave
                let _ = eng.begin_pairing_code();
                eng.finish_pairing_code(now)
            }
            .map_err(internal)?;
            if let Some(rt) = live.as_ref() {
                rt.pump_if_idle(&engine, now);
                rt.ensure_worker();
            }
            Ok(core::control::pairing_reply(&issued))
        })(),
        "gateway.verification.accept" | "gateway.verification.reject" => {
            let accept = command == "gateway.verification.accept";
            (|| -> Result<Value, IpcError> {
                let flow = match args {
                    ControlArgs::Flow(flow) => flow.flow_id.trim().to_string(),
                    _ => return Err(invalid("verification arguments must be typed")),
                };
                if flow.is_empty() {
                    return Err(invalid("flowId is required"));
                }
                let engine = control_engine(live.as_ref())?;
                let transport = { engine.lock().transport() };
                let result = if accept {
                    transport.accept_verification(&flow)
                } else {
                    transport.reject_verification(&flow)
                };
                match result {
                    Ok(()) => Ok(core::control::ok_reply()),
                    Err(e) => {
                        let class = e.kind.class().to_string();
                        engine.lock().record_error_class(&class);
                        Err(unavailable(format!("verification failed: {class}")))
                    }
                }
            })()
        }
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
        let sync_weak = weak.clone();
        points::extend(host, &SYNC_ATTENTION, "gateway", move |a| {
            if let Some(rt) = sync_weak.upgrade() {
                rt.on_sync_attention(a.state);
            }
        });
        let observer_weak = weak.clone();
        scope
            .observe(Box::new(move |_label, root, paths, own| {
                if let Some(rt) = observer_weak.upgrade() {
                    rt.reconcile_on_paths(root, &paths, &own);
                }
            }))
            .map_err(|e| e.to_string())?;
        // the one owner of the shutdown: the scope stops with the feature and at app exit
        scope.on_stop(move || {
            if let Some(rt) = weak.upgrade() {
                rt.shutdown();
            }
        });
        Ok(())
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

    fn off(&self) {}

    fn apply_settings(&self, _settings: &crate::config::Settings) {}

    fn control_call(
        &self,
        host: &dyn Host,
        command: &str,
        args: &ControlArgs,
    ) -> Option<Result<Value, IpcError>> {
        handle_control(host, command, args)
    }

    fn handles_control_command(&self, command: &str) -> bool {
        command.starts_with("gateway.")
    }

    fn control_call_when_failed(&self, command: &str) -> bool {
        command == "gateway.status"
    }

    fn pending_secret_names(&self, host: &dyn Host) -> Vec<String> {
        runtime(host)
            .map(|rt| rt.pending_secret_names())
            .unwrap_or_default()
    }

    fn pending_secret_targets(
        &self,
        host: &dyn Host,
        name: &str,
    ) -> Vec<(String, String, Option<String>)> {
        runtime(host)
            .map(|rt| rt.pending_secret_targets(name))
            .unwrap_or_default()
    }

    fn answer_secret(&self, host: &dyn Host, name: &str) -> bool {
        runtime(host).is_some_and(|rt| rt.answer_secret(name))
    }

    fn close_host_chat(&self, host: &dyn Host, chat_id: &str) {
        let Some(rt) = runtime(host) else {
            return;
        };
        let Some(agent) = rt.inner.lock().host_agent.clone() else {
            return;
        };
        // the engine first: it asks the agent whether a message was still waiting
        if let Some(engine) = rt.engine() {
            engine.lock().forget_chat(chat_id);
        }
        AgentPort::close_chat(agent.as_ref(), chat_id);
        // the room is told where the chat went on the worker's next pass
        rt.ensure_worker();
    }

    fn host_chat_changed(&self, host: &dyn Host, _chat_id: &str) {
        // the note change was marked as Writer's own write and the watcher observer skipped it;
        // flag the same reconcile the observer sets so the next worker pass mirrors it
        if let Some(rt) = runtime(host) {
            rt.reconcile_on_change();
        }
    }
}

#[cfg(test)]
mod attention_tests;
#[cfg(all(test, unix))]
mod shared_agent_tests;
#[cfg(test)]
mod take_tests;
#[cfg(test)]
mod tests;
