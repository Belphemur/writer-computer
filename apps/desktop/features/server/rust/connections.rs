//! The desktop `server` feature's one persistent connection per configured host
//! (`SPECs/server-mode-spec.md` §4.1, §4.4, §4.5): connection lifecycle, Tauri events for follow
//! pushes/resyncs, and the desktop answer to the host's `ownership.request` Ask (writes the
//! host's owner keys through the shared handoff core with this window's own-write marks).

use super::connection::{
    AskHandler, ConnectionObserver, FollowEventNotice, FollowResyncNotice, PersistentClient,
    PersistentConfig,
};
use crate::agent::branch::Fallback;
use crate::agent::chat_store::{self, WindowWrites, Writes};
use crate::agent::handoff;
use crate::control::protocol::{ControlError, OwnershipRequestArgs, OwnershipRequestReply};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::sync::Arc;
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
struct DesktopAsk<R: Runtime> {
    app: AppHandle<R>,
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
        let Ok(data_dir) = self.app.path().app_data_dir() else {
            return refused("the desktop data directory is unavailable");
        };
        let Some(device_id) = crate::device::desktop_id(&data_dir) else {
            return refused("the desktop identity is unavailable");
        };
        let device_name = crate::device::name();
        let Some(state) = self.app.try_state::<crate::state::AppState>() else {
            return refused("the vault is not open");
        };
        // Find the open window whose vault holds this chat note.
        let mut found: Option<(String, std::path::PathBuf)> = None;
        for label in state.labels() {
            let Some(window) = state.get(&label) else {
                continue;
            };
            let Some(root) = window.workspace_root.read().clone() else {
                continue;
            };
            if chat_store::find(&root, &args.chat_id)
                .ok()
                .flatten()
                .is_some()
            {
                found = Some((label, root));
                break;
            }
        }
        let Some((label, root)) = found else {
            return refused("the chat is not open in this window");
        };
        let (summary, markdown) = match chat_store::load(&root, &args.chat_id) {
            Ok(v) => v,
            Err(_) => return refused("the chat note could not be read"),
        };
        let meta = match chat_store::meta_from_text(&markdown) {
            Ok(Some(meta)) => meta,
            _ => return refused("the chat note could not be read"),
        };
        if chat_store::owner_allows(&meta, Some(&device_id)).is_err()
            || summary.owner.as_deref() != Some(device_id.as_str())
        {
            return refused("the chat is not owned by this device");
        }
        // quiesce: stop the chat's live turn/session before summarizing
        if let Some(features) = self
            .app
            .try_state::<Arc<crate::features::runtime::Features>>()
        {
            if let Some(sessions) = crate::features::agent_sessions(&features) {
                let _ = sessions.cancel(&label, &args.chat_id);
            }
        }
        let workspace = state.get(&label);
        let writes: Arc<dyn Writes + Send + Sync> =
            Arc::new(WindowWrites::for_state(label.clone(), workspace));
        let outcome = handoff::desktop_handoff(
            Err(Fallback::Unavailable),
            &root,
            &args.chat_id,
            &device_id,
            Some(device_name),
            &args.host_device_id,
            crate::features::recovery::now_ms() as i64,
            writes.as_ref(),
        );
        // close the chat's desktop session before answering (the handoff is the final write)
        if let Some(features) = self
            .app
            .try_state::<Arc<crate::features::runtime::Features>>()
        {
            if let Some(sessions) = crate::features::agent_sessions(&features) {
                let _ = sessions.close(&label, &args.chat_id);
            }
        }
        match outcome {
            Ok(done) => Ok(serde_json::to_value(OwnershipRequestReply {
                accepted: true,
                markdown: Some(done.markdown),
                epoch: Some(done.epoch),
                reason: None,
            })
            .unwrap_or(serde_json::Value::Null)),
            Err(reason) => refused(&reason),
        }
    }
}

/// One persistent connection per configured host, opened lazily on the first persistent command
/// (follow, routed actions, handoff, gateway setup) and kept for the app's life.
pub struct ConnectionRegistry {
    clients: Mutex<HashMap<String, Arc<PersistentClient>>>,
}

impl ConnectionRegistry {
    pub fn new() -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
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
        let asker: Arc<dyn AskHandler> = Arc::new(DesktopAsk { app: app.clone() });
        let client = PersistentClient::start(config, observer, asker)?;
        let mut guard = self.clients.lock();
        if let Some(existing) = guard.get(&host_id).cloned() {
            client.shutdown();
            return Ok(existing);
        }
        guard.insert(host_id, Arc::clone(&client));
        Ok(client)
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
        for client in clients {
            client.shutdown();
        }
    }
}

impl Default for ConnectionRegistry {
    fn default() -> Self {
        Self::new()
    }
}
