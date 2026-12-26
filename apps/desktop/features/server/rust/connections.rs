//! The desktop `server` feature's one persistent connection per configured host
//! (`SPECs/server-mode-spec.md` §4.1, §4.4, §4.5): connection lifecycle, Tauri events for follow
//! pushes/resyncs, and the desktop answer to the host's `ownership.request` Ask (writes the
//! host's owner keys through the shared handoff core with this window's own-write marks).

use super::connection::{
    AskHandler, ConnectionObserver, FollowEventNotice, FollowResyncNotice, PersistentClient,
    PersistentConfig,
};
use super::store::{self, HostRecord, PendingGive};
use crate::agent::chat_store::{self, WindowWrites, Writes};
use crate::agent::handoff;
use crate::agent::session::AgentSessions;
use crate::control::protocol::{
    ControlError, ControlErrorCode, OwnershipGiveArgs, OwnershipGiveReply, OwnershipRequestArgs,
    OwnershipRequestReply,
};
use crate::features::scope::{CancelToken, Spawner};
use parking_lot::Mutex;
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Weak};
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
    /// Why there is no connection, when waiting does not help: `not-paired` (the status word of
    /// `HostCheck`), the host no longer knows this desktop.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
}

struct TauriObserver<R: Runtime> {
    app: AppHandle<R>,
    registry: Weak<ConnectionRegistry>,
}

impl<R: Runtime> TauriObserver<R> {
    fn status(&self, host_id: &str, host_name: Option<&str>, reason: Option<&'static str>) {
        let _ = self.app.emit(
            CONNECTION_STATUS,
            ConnectionStatusPayload {
                host_id: host_id.to_string(),
                connected: host_name.is_some(),
                host_name: host_name.map(str::to_string),
                reason,
            },
        );
    }
}

impl<R: Runtime> ConnectionObserver for TauriObserver<R> {
    fn connected(&self, host_id: &str, host_name: &str) {
        self.status(host_id, Some(host_name), None);
        if let Some(registry) = self.registry.upgrade() {
            registry.deliver_pending(&self.app, host_id);
        }
    }

    fn disconnected(&self, host_id: &str) {
        self.status(host_id, None, None);
    }

    fn refused(&self, host_id: &str) {
        self.status(host_id, None, Some("not-paired"));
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
    /// The host record's id: where an accepted handoff is delivered.
    pub(crate) host_id: String,
    /// The configured host's `deviceId`: an `ownership.request` naming another device is refused.
    pub(crate) expected_device_id: String,
}

/// One handoff of a chat this desktop owns to a host.
pub(crate) struct HandoffTo<'a> {
    pub chat_id: &'a str,
    /// The host record's id: where the note is delivered.
    pub host_id: &'a str,
    /// The host's `deviceId`: the note's next owner.
    pub device_id: &'a str,
    pub sessions: Option<Arc<AgentSessions>>,
    /// May the chat still go? Asked before anything is stopped and again right before the note
    /// names the host, which can be minutes later (the summary): an `Err` leaves the chat here.
    pub may_go: &'a dyn Fn() -> Result<(), String>,
}

/// A chat whose note names the host as its owner; the host may not know yet.
pub(crate) struct HandedOff {
    pub outcome: handoff::HandoffOutcome,
    pub give: PendingGive,
    /// The note as it was before the handoff.
    before: String,
    sessions: Option<Arc<AgentSessions>>,
    label: String,
    writes: Arc<dyn Writes + Send + Sync>,
}

impl HandedOff {
    /// The chat is the host's: its session here ends.
    fn close_session(&self) {
        if let Some(sessions) = &self.sessions {
            let _ = sessions.close(&self.label, &self.give.chat_id);
        }
    }

    /// The host declined: the note is what it was, for the pane and session that know it.
    fn undo(&self) -> Result<(), chat_store::ChatStoreError> {
        chat_store::undo_handoff(
            &self.give.vault,
            &self.give.chat_id,
            &self.outcome.markdown,
            &self.before,
            self.writes.as_ref(),
        )
    }
}

fn app_sessions<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<AgentSessions>> {
    app.try_state::<Arc<crate::features::runtime::Features>>()
        .and_then(|features| crate::features::agent_sessions(&features))
}

/// The handoff alone, always allowed, as a test of the store and session side needs it.
#[cfg(test)]
pub(crate) fn desktop_handoff_to_host_with<R: Runtime>(
    app: &AppHandle<R>,
    chat_id: &str,
    host_device_id: &str,
    sessions: Option<Arc<AgentSessions>>,
) -> Result<handoff::HandoffOutcome, String> {
    let handed = desktop_handoff_to_host(
        app,
        HandoffTo {
            chat_id,
            host_id: "host-1",
            device_id: host_device_id,
            sessions,
            may_go: &|| Ok(()),
        },
    )?;
    handed.close_session();
    Ok(handed.outcome)
}

/// The desktop owner side of a handoff to the host (`ownership.request` and Move to server):
/// finds the open window holding the chat, quiesces its session, summarizes with the replay
/// fallback and writes the host's owner keys with that window's own-write marks. The delivery is
/// recorded first ([`store::add_pending_give`]), so a chat is never the host's without the host
/// being told at some point. No change on refusal.
fn desktop_handoff_to_host<R: Runtime>(
    app: &AppHandle<R>,
    to: HandoffTo<'_>,
) -> Result<HandedOff, String> {
    let chat_id = to.chat_id;
    let sessions = to.sessions;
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
    let read = || -> Result<(String, chat_store::ChatMeta), String> {
        let (_, markdown) = chat_store::load(&root, chat_id)
            .map_err(|_| "the chat note could not be read".to_string())?;
        let meta = chat_store::meta_from_text(&markdown)
            .ok()
            .flatten()
            .ok_or_else(|| "the chat note could not be read".to_string())?;
        Ok((markdown, meta))
    };
    if chat_store::owner_allows(&read()?.1, Some(&device_id)).is_err() {
        return Err("the chat is not owned by this device".to_string());
    }
    (to.may_go)()?;
    // the per-chat handoff gate (spec §3.3 step 2) spans quiesce → summarize → handoff; released
    // on both success and failure
    let _gate = match &sessions {
        Some(s) => match s.begin_handoff(chat_id) {
            Some(g) => Some(g),
            None => return Err("a handoff is already in progress for this chat".to_string()),
        },
        None => None,
    };
    // quiesce: stop the chat's live turn/session before summarizing
    if let Some(sessions) = &sessions {
        let _ = sessions.cancel(&label, chat_id);
    }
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
    (to.may_go)()?;
    let now = crate::features::recovery::now_ms() as i64;
    let (before, meta) = read()?;
    // a chat from before ownership keys has no owner to hand it off: this desktop claims it, as
    // its next save would. Only now, so a refusal above leaves the note the open pane knows.
    let epoch = if meta.owner.is_none() {
        chat_store::claim_if_unowned(&root, chat_id, &device_id, now, writes.as_ref())
            .map_err(|_| "the chat note could not be written".to_string())?
            .owner_epoch
    } else {
        meta.owner_epoch
    };
    let give = PendingGive {
        host: to.host_id.to_string(),
        vault: root.clone(),
        chat_id: chat_id.to_string(),
        epoch: epoch.unwrap_or(0).saturating_add(1),
    };
    store::add_pending_give(&data_dir, give.clone())?;
    let outcome = handoff::desktop_handoff_with_summary(
        &summary,
        &root,
        chat_id,
        &device_id,
        Some(device_name),
        to.device_id,
        now,
        writes.as_ref(),
    );
    match outcome {
        Ok(outcome) => Ok(HandedOff {
            outcome,
            give,
            before,
            sessions,
            label,
            writes,
        }),
        // a failed handoff leaves ownership here and its session alone
        Err(e) => {
            settle(&data_dir, &give);
            Err(e)
        }
    }
}

/// Tells the open pane that its chat is the host's now.
fn emit_chat_moved<R: Runtime>(app: &AppHandle<R>, chat_id: &str) {
    let _ = app.emit(
        "server:chat-moved",
        serde_json::json!({ "chatId": chat_id }),
    );
}

const STAYS_HERE: &str = "The chat stays here.";

/// Move to server: the host answers first, then the note names it as owner, then it gets the
/// note. A host that declines gives the chat back; one that goes away in between gets the note on
/// the next connect ([`ConnectionRegistry::deliver_pending`]), and the error says so.
pub(crate) fn move_chat_to_host<R: Runtime>(
    app: &AppHandle<R>,
    registry: &ConnectionRegistry,
    client: &PersistentClient,
    host: &HostRecord,
    chat_id: &str,
) -> Result<handoff::HandoffOutcome, String> {
    // on the connection that will carry the note: a one-shot probe can succeed while this one
    // still waits to reconnect
    let answers = || {
        client
            .call_typed::<serde_json::Value, ()>("devices.list", None, Some(HOST_ANSWERS))
            .map(|_| ())
            .map_err(|e| match e.code {
                ControlErrorCode::Timeout | ControlErrorCode::Unavailable => {
                    format!("The server is offline. {STAYS_HERE}")
                }
                _ => format!("{} {STAYS_HERE}", e.message),
            })
    };
    let data = app
        .path()
        .app_data_dir()
        .map_err(|_| "the desktop data directory is unavailable".to_string())?;
    let handed = desktop_handoff_to_host(
        app,
        HandoffTo {
            chat_id,
            host_id: &host.id,
            device_id: &host.device_id,
            sessions: app_sessions(app),
            may_go: &answers,
        },
    )?;
    match registry.deliver(&data, client, &host.device_id, &handed.give) {
        Delivery::Settled => {
            handed.close_session();
            Ok(handed.outcome)
        }
        // the answer never came: the host may have the chat, so it is the host's from here on
        Delivery::Later(e) if may_have_arrived(&e) => {
            handed.close_session();
            emit_chat_moved(app, chat_id);
            Err("The server did not answer. The chat moves when the server is back.".to_string())
        }
        Delivery::Declined | Delivery::Later(_) => {
            handed.undo().map_err(|e| {
                log::warn!(target: "server", "a declined chat could not be taken back: {e:?}");
                "The server did not take the chat, and its note could not be put back.".to_string()
            })?;
            settle(&data, &handed.give);
            Err(format!("The server did not take the chat. {STAYS_HERE}"))
        }
    }
}

/// How long the host may take to answer the question asked before a move.
const HOST_ANSWERS: Duration = Duration::from_secs(5);

/// Whether a give that ended in `error` may still have reached the host.
fn may_have_arrived(error: &ControlError) -> bool {
    matches!(
        error.code,
        ControlErrorCode::Timeout | ControlErrorCode::Unavailable | ControlErrorCode::Internal
    )
}

fn settle(data: &Path, give: &PendingGive) {
    if let Err(e) = store::settle_give(data, give) {
        log::warn!(target: "server", "a delivered chat could not be recorded: {e}");
    }
}

/// What became of one [`PendingGive`].
pub(crate) enum Delivery {
    /// The host has the chat, or there is nothing (left) to send.
    Settled,
    /// The host answered that it does not take the chat.
    Declined,
    /// No answer, or the host cannot take it yet: still pending.
    Later(ControlError),
}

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
        // a request the host already timed out or cancelled changes nothing here
        let in_time = || match args.deadline_ms {
            Some(deadline) if crate::features::recovery::now_ms() >= deadline => {
                Err("the ownership request expired".to_string())
            }
            _ => Ok(()),
        };
        if let Err(reason) = in_time() {
            return refused(&reason);
        }
        match desktop_handoff_to_host(
            &self.app,
            HandoffTo {
                chat_id: &args.chat_id,
                host_id: &self.host_id,
                device_id: &args.host_device_id,
                sessions: app_sessions(&self.app),
                may_go: &in_time,
            },
        ) {
            Ok(handed) => {
                handed.close_session();
                emit_chat_moved(&self.app, &args.chat_id);
                let done = handed.outcome;
                // the reply goes back on the connection that asked; if that one is gone by now,
                // the pending give delivers the chat on the next connect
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

#[derive(Default)]
struct Clients {
    open: HashMap<String, Arc<PersistentClient>>,
    /// The feature stopped: a host connected late (the launch thread) starts nothing.
    stopped: bool,
}

/// One persistent connection per configured host, opened when the feature starts and when a host
/// is added, paired or changed, and kept for the app's life: the host reaches this desktop only
/// through it (Matrix `/take`).
pub struct ConnectionRegistry {
    clients: Mutex<Clients>,
    /// One give at a time: the pending record is read, sent and settled under it, so a chat is
    /// never sent again after the host took it and went on with it.
    delivery: Mutex<()>,
    /// The newest delivery run per host; an older one ends when it sees a newer.
    runs: Mutex<HashMap<String, u64>>,
    spawner: Spawner,
}

impl ConnectionRegistry {
    pub fn new(spawner: Spawner) -> Self {
        Self {
            clients: Mutex::default(),
            delivery: Mutex::default(),
            runs: Mutex::default(),
            spawner,
        }
    }

    pub fn get(&self, host_id: &str) -> Option<Arc<PersistentClient>> {
        self.clients.lock().open.get(host_id).cloned()
    }

    pub fn get_or_start<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        config: PersistentConfig,
    ) -> Result<Arc<PersistentClient>, String> {
        let host_id = config.host_id.clone();
        // held until the client is stored: one client per host, and what its `connected` starts
        // finds it here
        let mut clients = self.clients.lock();
        if clients.stopped {
            return Err("the server feature is not running".into());
        }
        if let Some(client) = clients.open.get(&host_id) {
            return Ok(Arc::clone(client));
        }
        let observer: Arc<dyn ConnectionObserver> = Arc::new(TauriObserver {
            app: app.clone(),
            registry: Arc::downgrade(self),
        });
        let asker: Arc<dyn AskHandler> = Arc::new(DesktopAsk {
            app: app.clone(),
            host_id: host_id.clone(),
            expected_device_id: config.host_device_id.clone(),
        });
        let client = PersistentClient::start(config, observer, asker, self.spawner.clone())?;
        clients.open.insert(host_id, Arc::clone(&client));
        Ok(client)
    }

    /// Sends the note of one pending give, unless another delivery settled it meanwhile.
    fn deliver(
        &self,
        data: &Path,
        client: &PersistentClient,
        host_device_id: &str,
        give: &PendingGive,
    ) -> Delivery {
        let _one = self.delivery.lock();
        let pending = store::pending_gives(data, &give.host)
            .map_err(|e| log::warn!(target: "server", "the chats to deliver are unreadable: {e}"));
        if pending.is_ok_and(|p| !p.contains(give)) {
            return Delivery::Settled;
        }
        if !give.vault.is_dir() {
            // an unplugged disk: the chat is given when the vault is back
            return Delivery::Later(ControlError::unavailable("the vault is not available"));
        }
        let note = match chat_store::load(&give.vault, &give.chat_id) {
            Ok((_, note)) => note,
            Err(chat_store::ChatStoreError::NotFound(_)) => {
                settle(data, give);
                return Delivery::Settled;
            }
            Err(_) => {
                return Delivery::Later(ControlError::internal("the chat note could not be read"))
            }
        };
        let (owner, epoch) = chat_store::meta_from_text(&note)
            .ok()
            .flatten()
            .map_or((None, 0), |m| (m.owner, m.owner_epoch.unwrap_or(0)));
        if epoch < give.epoch {
            // recorded, and the note does not name the host yet
            return Delivery::Later(ControlError::unavailable("the chat is still being given"));
        }
        // the note says who owns the chat: one that moved on is not the host's to get
        if owner.as_deref() != Some(host_device_id) {
            settle(data, give);
            return Delivery::Settled;
        }
        let answer = client.call_typed::<OwnershipGiveReply, _>(
            "ownership.give",
            Some(&OwnershipGiveArgs {
                chat_id: give.chat_id.clone(),
                markdown: note,
                epoch,
            }),
            None,
        );
        match answer {
            Ok(reply) => {
                settle(data, give);
                if reply.accepted {
                    Delivery::Settled
                } else {
                    Delivery::Declined
                }
            }
            Err(e) => Delivery::Later(e),
        }
    }

    /// Hands `host_id` every chat it was given and has not confirmed, on a thread of its own: at
    /// each connect, and again while it stays connected and cannot take them yet (its vault is
    /// still opening). A declined one is settled: the host took it earlier and went on with it.
    fn deliver_pending<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, host_id: &str) {
        let run = {
            let mut runs = self.runs.lock();
            let run = runs.entry(host_id.to_string()).or_insert(0);
            *run += 1;
            *run
        };
        let (registry, app, host_id) = (Arc::clone(self), app.clone(), host_id.to_string());
        let spawned = self.spawner.spawn("server-deliver", move |token| {
            registry.deliver_run(&app, &host_id, run, &token);
        });
        if let Err(e) = spawned {
            log::warn!(target: "server", "the chats to deliver were not sent: {e}");
        }
    }

    fn deliver_run<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        host_id: &str,
        run: u64,
        token: &CancelToken,
    ) {
        let Ok(data) = app.path().app_data_dir() else {
            return;
        };
        let mut wait = Duration::from_secs(2);
        loop {
            let pending = store::pending_gives(&data, host_id).unwrap_or_default();
            let Ok(Some(host)) = store::find(&data, host_id) else {
                return;
            };
            let Some(client) = self.get(host_id) else {
                return;
            };
            let mut left = false;
            for give in &pending {
                if token.is_cancelled() {
                    return;
                }
                match self.deliver(&data, &client, &host.device_id, give) {
                    Delivery::Settled => {}
                    Delivery::Declined => {
                        log::info!(target: "server", "the server already went on with a given chat");
                    }
                    Delivery::Later(_) => left = true,
                }
            }
            if !left
                || !token.sleep(wait)
                || self.runs.lock().get(host_id) != Some(&run)
                || !client.is_connected()
            {
                return;
            }
            wait = (wait * 2).min(Duration::from_secs(60));
        }
    }

    pub fn is_connected(&self, host_id: &str) -> bool {
        self.get(host_id)
            .is_some_and(|client| client.is_connected())
    }

    pub fn remove(&self, host_id: &str) {
        let client = self.clients.lock().open.remove(host_id);
        if let Some(client) = client {
            client.shutdown();
        }
    }

    /// Feature stop / app exit: close every connection thread.
    pub fn stop_all(&self) {
        let clients: Vec<Arc<PersistentClient>> = {
            let mut clients = self.clients.lock();
            clients.stopped = true;
            clients.open.drain().map(|(_, c)| c).collect()
        };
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
        fn refused(&self, _host_id: &str) {}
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
            registry
                .clients
                .lock()
                .open
                .insert(format!("host-{i}"), client);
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
