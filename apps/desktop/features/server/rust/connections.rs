//! The desktop `server` feature's one persistent connection per configured host
//! (`SPECs/server-mode-spec.md` §4.1, §4.4, §4.5): connection lifecycle, Tauri events for follow
//! pushes/resyncs, and the desktop answer to the host's `ownership.request` Ask (writes the
//! host's owner keys through the shared handoff core with this window's own-write marks).

use super::connection::{
    AskHandler, ConnectionObserver, FollowEventNotice, FollowResyncNotice, PersistentClient,
    PersistentConfig,
};
use crate::agent::chat_store::{self, WindowWrites, Writes};
use crate::agent::handoff;
use crate::agent::session::AgentSessions;
use crate::control::protocol::{
    ControlError, ControlErrorCode, OwnershipRequestArgs, OwnershipRequestReply, OwnershipTakeArgs,
    OwnershipTakeCancelArgs, OwnershipTakeCancelReply, OwnershipTakeReply,
};
use crate::features::scope::Spawner;
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub(crate) const FOLLOW_EVENT: &str = "server:follow-event";
pub(crate) const FOLLOW_RESYNC: &str = "server:follow-resync";
pub(crate) const CONNECTION_STATUS: &str = "server:connection-status";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowEventPayload {
    pub host_id: String,
    pub subscription_id: u64,
    pub seq: u64,
    pub event: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FollowResyncPayload {
    pub host_id: String,
    pub subscription_id: u64,
    pub snapshot: serde_json::Value,
    pub resync: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionStatusPayload {
    pub host_id: String,
    pub connected: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host_name: Option<String>,
}

struct TauriObserver<R: Runtime> {
    app: AppHandle<R>,
}

impl<R: Runtime> ConnectionObserver for TauriObserver<R> {
    fn connected(&self, host_id: &str, host_name: &str) {
        let _ = self.app.emit(
            CONNECTION_STATUS,
            ConnectionStatusPayload {
                host_id: host_id.to_string(),
                connected: true,
                host_name: Some(host_name.to_string()),
            },
        );
    }

    fn disconnected(&self, host_id: &str) {
        let _ = self.app.emit(
            CONNECTION_STATUS,
            ConnectionStatusPayload {
                host_id: host_id.to_string(),
                connected: false,
                host_name: None,
            },
        );
    }

    fn event(&self, notice: FollowEventNotice) {
        let _ = self.app.emit(
            FOLLOW_EVENT,
            FollowEventPayload {
                host_id: notice.host_id,
                subscription_id: notice.subscription_id,
                seq: notice.seq,
                event: notice.event,
            },
        );
    }

    fn resync(&self, notice: FollowResyncNotice) {
        let _ = self.app.emit(
            FOLLOW_RESYNC,
            FollowResyncPayload {
                host_id: notice.host_id,
                subscription_id: notice.subscription_id,
                snapshot: notice.snapshot,
                resync: notice.resync,
            },
        );
    }
}

/// The desktop's host `ownership.request` answer (`SPECs/server-mode-spec.md` §3.3, §4.5): the
/// desktop owns the chat, quiesces its session, writes the host's owner keys and returns the
/// final note; refusals carry a short reason and change nothing.
pub(crate) struct DesktopAsk<R: Runtime> {
    pub(crate) app: AppHandle<R>,
    /// The configured host's `deviceId`: an `ownership.request` naming another device is refused.
    pub(crate) expected_device_id: String,
}

/// The desktop owner side of a handoff to the host (`ownership.request` and Move to server):
/// finds the open window holding the chat, quiesces its session, summarizes with the replay
/// fallback, writes the host's owner keys with that window's own-write marks and closes the
/// session before returning the final note. No change on refusal.
pub(crate) fn desktop_handoff_to_host<R: Runtime>(
    app: &AppHandle<R>,
    chat_id: &str,
    host_device_id: &str,
) -> Result<handoff::HandoffOutcome, String> {
    let sessions: Option<Arc<AgentSessions>> = app
        .try_state::<Arc<crate::features::runtime::Features>>()
        .and_then(|features| crate::features::agent_sessions(&features));
    desktop_handoff_to_host_with(app, chat_id, host_device_id, sessions)
}

/// [`desktop_handoff_to_host`] with the agent session store supplied (production looks up the
/// window's `AgentSessions`; tests pass a real one to observe the gate and session close).
pub(crate) fn desktop_handoff_to_host_with<R: Runtime>(
    app: &AppHandle<R>,
    chat_id: &str,
    host_device_id: &str,
    sessions: Option<Arc<AgentSessions>>,
) -> Result<handoff::HandoffOutcome, String> {
    desktop_handoff_to_host_with_deadline(app, chat_id, host_device_id, sessions, None)
}

/// [`desktop_handoff_to_host_with`] with an optional owner-request deadline (`ownership.request`
/// Ask): a request past its deadline is refused before summarizing or writing ownership.
fn desktop_handoff_to_host_with_deadline<R: Runtime>(
    app: &AppHandle<R>,
    chat_id: &str,
    host_device_id: &str,
    sessions: Option<Arc<AgentSessions>>,
    deadline_ms: Option<u64>,
) -> Result<handoff::HandoffOutcome, String> {
    if let Some(deadline) = deadline_ms {
        if crate::features::recovery::now_ms() >= deadline {
            return Err("the ownership request expired".to_string());
        }
    }
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "the desktop data directory is unavailable".to_string())?;
    let device_id = crate::device::desktop_id(&data_dir)
        .ok_or_else(|| "the desktop identity is unavailable".to_string())?;
    let device_name = crate::device::name();
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| "the vault is not open".to_string())?;
    let mut found: Option<(String, std::path::PathBuf)> = None;
    for label in state.labels() {
        let Some(window) = state.get(&label) else {
            continue;
        };
        let Some(root) = window.workspace_root.read().clone() else {
            continue;
        };
        if chat_store::find(&root, chat_id).ok().flatten().is_some() {
            found = Some((label, root));
            break;
        }
    }
    let (label, root) = found.ok_or_else(|| "the chat is not open in this window".to_string())?;
    let (_, markdown) = chat_store::load(&root, chat_id)
        .map_err(|_| "the chat note could not be read".to_string())?;
    let meta = chat_store::meta_from_text(&markdown)
        .ok()
        .flatten()
        .ok_or_else(|| "the chat note could not be read".to_string())?;
    if chat_store::owner_allows(&meta, Some(&device_id)).is_err() {
        return Err("the chat is not owned by this device".to_string());
    }
    // the per-chat handoff gate (spec §3.3 step 2) spans quiesce → summarize → handoff; released
    // on both success and failure
    let _gate = match &sessions {
        Some(s) => match s.begin_handoff(chat_id) {
            Some(g) => Some(g),
            None => return Err("a handoff is already in progress for this chat".to_string()),
        },
        None => None,
    };
    // quiesce: the live turn ends, and the pane saves what it wrote, before anything reads the note
    if let Some(sessions) = &sessions {
        if sessions.quiesce(&label, chat_id) {
            await_pane_save(&root, chat_id, &markdown);
        }
    }
    let expected = handoff::desktop_writer(&root, chat_id, &device_id)?;
    let workspace = state.get(&label);
    let writes: Arc<dyn Writes + Send + Sync> =
        Arc::new(WindowWrites::for_state(label.clone(), workspace));
    // the chat backend's own summariser (falling back to the capped replay inside branch)
    let feature_host = crate::features::host::TauriHost::for_workspace(app);
    let summary = handoff::summarize_chat(
        Some(&feature_host),
        sessions.as_deref(),
        &root,
        chat_id,
        &label,
    )?;
    // re-check the ask deadline right before the final ownership write: a request the host
    // already timed out/cancelled while the summary ran leaves ownership unchanged here
    if let Some(deadline) = deadline_ms {
        if crate::features::recovery::now_ms() >= deadline {
            return Err("the ownership request expired".to_string());
        }
    }
    let outcome = handoff::desktop_handoff_with_summary(
        &summary,
        &root,
        chat_id,
        &expected,
        Some(device_name),
        host_device_id,
        crate::features::recovery::now_ms() as i64,
        writes.as_ref(),
    );
    // close the chat's desktop session only when the handoff succeeded (the final write landed);
    // a failed handoff leaves ownership here and its session alone
    if outcome.is_ok() {
        if let Some(sessions) = &sessions {
            let _ = sessions.close(&label, chat_id);
        }
    }
    outcome
}

/// The desktop's notes are written by the pane, half a second after a turn ends. Wait for that
/// write once a turn was stopped, for a short time: a pane that has nothing to add writes nothing.
fn await_pane_save(root: &std::path::Path, chat_id: &str, before: &str) {
    let until = Instant::now() + PANE_SAVE_WAIT;
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        if chat_store::load(root, chat_id).is_ok_and(|(_, now)| now != before) {
            return;
        }
    }
}

const PANE_SAVE_WAIT: Duration = Duration::from_secs(2);

/// Adopt the exact note a host handoff returned (`ownership.take`): writes the local note in
/// the open window holding the chat with that window's own-write marks and closes the local
/// session so the pane reopens editable on the host's final bytes.
pub(crate) fn desktop_adopt_handoff<R: Runtime>(
    app: &AppHandle<R>,
    chat_id: &str,
    markdown: &str,
    epoch: u32,
) -> Result<(), String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|_| "the desktop data directory is unavailable".to_string())?;
    let device_id = crate::device::desktop_id(&data_dir)
        .ok_or_else(|| "the desktop identity is unavailable".to_string())?;
    let state = app
        .try_state::<crate::state::AppState>()
        .ok_or_else(|| "the vault is not open".to_string())?;
    let mut found: Option<(String, std::path::PathBuf)> = None;
    let mut open_vault: Option<(String, std::path::PathBuf)> = None;
    for label in state.labels() {
        let Some(window) = state.get(&label) else {
            continue;
        };
        let Some(root) = window.workspace_root.read().clone() else {
            continue;
        };
        if open_vault.is_none() {
            open_vault = Some((label.clone(), root.clone()));
        }
        if chat_store::find(&root, chat_id).ok().flatten().is_some() {
            found = Some((label, root));
            break;
        }
    }
    // a closed chat tab still adopts into the open vault root (the adopt creates the note when
    // the host handed off a chat this vault did not have yet); with no open vault the note is
    // adopted later by the next open/Git sync, so the take still succeeds
    let Some((label, root)) = found.or(open_vault) else {
        return Ok(());
    };
    if let Some(features) = app.try_state::<Arc<crate::features::runtime::Features>>() {
        if let Some(sessions) = crate::features::agent_sessions(&features) {
            let _ = sessions.close(&label, chat_id);
        }
    }
    let workspace = state.get(&label);
    let writes: Arc<dyn Writes + Send + Sync> = Arc::new(WindowWrites::for_state(label, workspace));
    chat_store::adopt_owned_handoff(&root, chat_id, &device_id, markdown, epoch, writes.as_ref())
        .map(|_| ())
        .map_err(|e| match e {
            chat_store::ChatStoreError::NotFound(_) => "the chat note is missing".to_string(),
            chat_store::ChatStoreError::OwnershipChanged { .. } => {
                "the chat ownership changed".to_string()
            }
            chat_store::ChatStoreError::Invalid(m) => m,
            chat_store::ChatStoreError::Io(_) => "the chat note could not be written".to_string(),
        })
}

impl<R: Runtime> AskHandler for DesktopAsk<R> {
    fn answer(
        &self,
        command: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, ControlError> {
        if command != "ownership.request" {
            return Err(ControlError::unknown_command());
        }
        let args: OwnershipRequestArgs = serde_json::from_value(args)
            .map_err(|_| ControlError::invalid_args("invalid ownership request"))?;
        if args.requester != "host" {
            return Err(ControlError::invalid_args("unknown requester"));
        }
        let refused = |reason: &str| -> Result<serde_json::Value, ControlError> {
            Ok(serde_json::to_value(OwnershipRequestReply {
                accepted: false,
                markdown: None,
                epoch: None,
                reason: Some(reason.to_string()),
            })
            .unwrap_or(serde_json::Value::Null))
        };
        if args.host_device_id != self.expected_device_id {
            return refused("the request names a different host device");
        }
        if let Some(deadline) = args.deadline_ms {
            if crate::features::recovery::now_ms() >= deadline {
                return refused("the ownership request expired");
            }
        }
        let sessions: Option<Arc<AgentSessions>> = self
            .app
            .try_state::<Arc<crate::features::runtime::Features>>()
            .and_then(|features| crate::features::agent_sessions(&features));
        match desktop_handoff_to_host_with_deadline(
            &self.app,
            &args.chat_id,
            &args.host_device_id,
            sessions,
            args.deadline_ms,
        ) {
            Ok(done) => {
                let _ = self.app.emit(
                    "server:chat-moved",
                    serde_json::json!({ "chatId": args.chat_id }),
                );
                Ok(serde_json::to_value(OwnershipRequestReply {
                    accepted: true,
                    markdown: Some(done.markdown),
                    epoch: Some(done.epoch),
                    reason: None,
                })
                .unwrap_or(serde_json::Value::Null))
            }
            Err(reason) => refused(&reason),
        }
    }
}

/// One persistent connection per configured host, opened lazily on the first persistent command
/// (follow, routed actions, handoff, gateway setup) and kept for the app's life.
pub struct ConnectionRegistry {
    clients: Mutex<HashMap<String, Arc<PersistentClient>>>,
    /// The takes in flight by request id; `true` once the host acknowledged a cancel.
    takes: Mutex<HashMap<String, bool>>,
    spawner: Spawner,
}

/// The whole time of a Take over, repeats included: the host's own deadline and an answer.
const TAKE_BUDGET: Duration = Duration::from_secs(205);
/// Between two tries while the host still runs the take whose answer was lost.
const TAKE_RETRY: Duration = Duration::from_millis(500);

impl ConnectionRegistry {
    pub fn new(spawner: Spawner) -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            takes: Mutex::new(HashMap::new()),
            spawner,
        }
    }

    pub fn get(&self, host_id: &str) -> Option<Arc<PersistentClient>> {
        self.clients.lock().get(host_id).cloned()
    }

    pub fn get_or_start<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        config: PersistentConfig,
    ) -> Result<Arc<PersistentClient>, String> {
        let host_id = config.host_id.clone();
        if let Some(client) = self.clients.lock().get(&host_id).cloned() {
            return Ok(client);
        }
        let observer: Arc<dyn ConnectionObserver> = Arc::new(TauriObserver { app: app.clone() });
        let asker: Arc<dyn AskHandler> = Arc::new(DesktopAsk {
            app: app.clone(),
            expected_device_id: config.host_device_id.clone(),
        });
        let client = PersistentClient::start(config, observer, asker, self.spawner.clone())?;
        let mut guard = self.clients.lock();
        if let Some(existing) = guard.get(&host_id).cloned() {
            client.shutdown();
            return Ok(existing);
        }
        guard.insert(host_id, Arc::clone(&client));
        Ok(client)
    }

    /// Take a chat over from the host. The host may have given it away although its answer never
    /// came (the connection dropped, a deadline passed), so a lost answer is asked for once more
    /// under the same request id, within one budget; the client sends it when it is connected
    /// again. A take that fails for good is cancelled on the host, so it does not commit later.
    pub fn take_chat(
        &self,
        client: &PersistentClient,
        chat_id: &str,
        request_id: &str,
    ) -> Result<OwnershipTakeReply, ControlError> {
        self.takes.lock().insert(request_id.to_string(), false);
        let result = self.take_until(client, chat_id, request_id, Instant::now() + TAKE_BUDGET);
        self.takes.lock().remove(request_id);
        result
    }

    fn take_until(
        &self,
        client: &PersistentClient,
        chat_id: &str,
        request_id: &str,
        deadline: Instant,
    ) -> Result<OwnershipTakeReply, ControlError> {
        let args = OwnershipTakeArgs {
            chat_id: chat_id.to_string(),
            request_id: Some(request_id.to_string()),
        };
        let mut lost = false;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let error = match client.call_typed("ownership.take", Some(&args), Some(left)) {
                Ok(reply) => return Ok(reply),
                Err(error) => error,
            };
            let no_answer = matches!(
                error.code,
                ControlErrorCode::Unavailable | ControlErrorCode::Timeout
            );
            match error.code {
                _ if no_answer && !lost => lost = true,
                // the take whose answer was lost still runs there
                ControlErrorCode::Conflict if lost => std::thread::sleep(TAKE_RETRY),
                _ if no_answer => {
                    let _ = self.cancel_take(client, chat_id, request_id);
                    return Err(error);
                }
                _ => return Err(error),
            }
            let cancelled = self.takes.lock().get(request_id) == Some(&true);
            if cancelled || Instant::now() >= deadline {
                return Err(error);
            }
        }
    }

    /// Cancel a take on the host. `true`: it will never move the chat, and its repeats stop.
    pub fn cancel_take(
        &self,
        client: &PersistentClient,
        chat_id: &str,
        request_id: &str,
    ) -> Result<bool, ControlError> {
        let reply: OwnershipTakeCancelReply = client.call_typed(
            "ownership.take_cancel",
            Some(&OwnershipTakeCancelArgs {
                chat_id: chat_id.to_string(),
                request_id: request_id.to_string(),
            }),
            None,
        )?;
        if reply.cancelled {
            if let Some(cancelled) = self.takes.lock().get_mut(request_id) {
                *cancelled = true;
            }
        }
        Ok(reply.cancelled)
    }

    pub fn is_connected(&self, host_id: &str) -> bool {
        self.get(host_id)
            .is_some_and(|client| client.is_connected())
    }

    pub fn remove(&self, host_id: &str) {
        if let Some(client) = self.clients.lock().remove(host_id) {
            client.shutdown();
        }
    }

    /// Feature stop / app exit: close every connection thread.
    pub fn stop_all(&self) {
        let clients: Vec<Arc<PersistentClient>> =
            self.clients.lock().drain().map(|(_, c)| c).collect();
        for client in &clients {
            client.signal_shutdown();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        for client in &clients {
            client.wait_shutdown_until(deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::protocol::{ControlError, ControlErrorCode};
    use std::time::{Duration, Instant};

    struct NoopObserver;

    impl ConnectionObserver for NoopObserver {
        fn connected(&self, _host_id: &str, _host_name: &str) {}
        fn disconnected(&self, _host_id: &str) {}
        fn event(&self, _notice: FollowEventNotice) {}
        fn resync(&self, _notice: FollowResyncNotice) {}
    }

    struct NoopAsk;

    impl AskHandler for NoopAsk {
        fn answer(
            &self,
            _command: &str,
            _args: serde_json::Value,
        ) -> Result<serde_json::Value, ControlError> {
            Err(ControlError::new(
                ControlErrorCode::UnknownCommand,
                "unknown command",
            ))
        }
    }

    #[test]
    fn stop_all_shuts_down_every_connection_under_one_shared_deadline() {
        // a listening socket that never accepts completes TCP but stalls the TLS handshake, so
        // each connection thread is blocked inside connect_once until its connect timeout
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let registry = ConnectionRegistry::new(Spawner::detached());
        for i in 0..2 {
            let mut config = PersistentConfig::production(
                format!("host-{i}"),
                "host-device",
                addr.clone(),
                "a".repeat(64),
                "desk-1",
                "Desk",
                "token",
            );
            config.connect_timeout = Duration::from_secs(30);
            let client = PersistentClient::start(
                config,
                Arc::new(NoopObserver),
                Arc::new(NoopAsk),
                Spawner::detached(),
            )
            .unwrap();
            registry.clients.lock().insert(format!("host-{i}"), client);
        }
        std::thread::sleep(Duration::from_millis(100));
        let began = Instant::now();
        registry.stop_all();
        let elapsed = began.elapsed();
        assert!(
            elapsed < Duration::from_secs(6),
            "stop_all waited sequentially for both connections: {elapsed:?}"
        );
        drop(listener);
    }
}
