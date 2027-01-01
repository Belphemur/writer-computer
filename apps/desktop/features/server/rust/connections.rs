//! The desktop `server` feature's one persistent connection per configured host
//! (`SPECs/server-mode-spec.md` §4.1, §4.4, §4.5): connection lifecycle, Tauri events for follow
//! pushes/resyncs, and the desktop answer to the host's `ownership.request` Ask (writes the
//! host's owner keys through the shared handoff core with this window's own-write marks).

use super::connection::{
    AskHandler, ConnectionObserver, FollowEventNotice, FollowResyncNotice, PersistentClient,
    PersistentConfig,
};
use super::store::{self, HostOperation, HostRecord, PendingGive};
use crate::agent::chat_store::{self, WindowWrites, Writes};
use crate::agent::handoff::{self, GiveRefusal};
use crate::agent::session::AgentSessions;
use crate::control::protocol::{
    ControlError, ControlErrorCode, OwnershipGiveArgs, OwnershipGiveReply, OwnershipRefusal,
    OwnershipRequestArgs, OwnershipRequestReply, OwnershipTakeArgs, OwnershipTakeCancelArgs,
    OwnershipTakeCancelReply, OwnershipTakeReply,
};
use crate::error::AppError;
use crate::features::scope::{CancelToken, Spawner};
use parking_lot::{Condvar, Mutex, MutexGuard};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager, Runtime};

pub(crate) const FOLLOW_EVENT: &str = "server:follow-event";
pub(crate) const FOLLOW_RESYNC: &str = "server:follow-resync";
pub(crate) const CONNECTION_STATUS: &str = "server:connection-status";
pub(crate) const CHAT_RETURNED: &str = "server:chat-returned";

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FollowEventPayload {
    pub host_id: String,
    pub subscription_id: u64,
    pub seq: u64,
    #[specta(type = crate::agent::events::AgentEvent)]
    pub event: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FollowResyncPayload {
    pub host_id: String,
    pub subscription_id: u64,
    #[specta(type = crate::control::protocol::FollowSnapshot)]
    pub snapshot: serde_json::Value,
    pub resync: bool,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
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
    pub(crate) registry: Weak<ConnectionRegistry>,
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
    /// This desktop's id, the owner the chat goes back to.
    device_id: String,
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

    /// The host declined: the chat is this desktop's again.
    fn undo(&self) -> Result<(), chat_store::ChatStoreError> {
        chat_store::undo_handoff(
            &self.give.vault,
            &self.give.chat_id,
            &self.outcome.markdown,
            &self.before,
            &self.device_id,
            crate::features::recovery::now_ms() as i64,
            self.writes.as_ref(),
        )
    }
}

pub(super) fn app_sessions<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<AgentSessions>> {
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
    let registry = ConnectionRegistry::new(Spawner::detached());
    let data = app.path().app_data_dir().map_err(|e| e.to_string())?;
    store::ensure_host_for_tests(&data, "host-1");
    let handed = desktop_handoff_to_host(
        app,
        &registry,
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
/// being told at some point: the caller hands the give to the host, or leaves it to
/// [`ConnectionRegistry::deliver_pending`]. A refusal or a failure leaves the note as it was.
pub(crate) fn desktop_handoff_to_host<R: Runtime>(
    app: &AppHandle<R>,
    registry: &ConnectionRegistry,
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
    let (label, root) = window_where(app, |root| holds_chat(root, chat_id))
        .ok_or_else(|| OwnershipRefusal::ChatNotOpen.text().to_string())?;
    let read = || -> Result<(String, chat_store::ChatMeta), String> {
        let (_, markdown) = chat_store::load(&root, chat_id)
            .map_err(|_| "the chat note could not be read".to_string())?;
        let meta = chat_store::meta_from_text(&markdown)
            .ok()
            .flatten()
            .ok_or_else(|| "the chat note could not be read".to_string())?;
        Ok((markdown, meta))
    };
    let (_, meta) = read()?;
    if chat_store::owner_allows(&meta, Some(&device_id)).is_err() {
        return Err(OwnershipRefusal::NotOwner.text().to_string());
    }
    (to.may_go)()?;
    // the per-chat handoff gate (spec §3.3 step 2) spans quiesce → summarize → handoff; released
    // on both success and failure
    let _gate = match &sessions {
        Some(s) => match s.begin_handoff(chat_id) {
            Some(g) => Some(g),
            None => return Err(OwnershipRefusal::Busy.text().to_string()),
        },
        None => None,
    };
    // quiesce: the live turn ends, and the pane saves what it wrote, before anything reads the note
    if let Some(sessions) = &sessions {
        if sessions.quiesce(&label, chat_id) {
            await_pane_save(&root, chat_id);
        }
    }
    // the one expectation of this handoff: what its write is fenced with after the summary
    let expected = handoff::desktop_writer(&root, chat_id, &device_id)?;
    let writes = writes_of(app, &label);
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
    let (before, _) = read()?;
    let give = PendingGive {
        host: to.host_id.to_string(),
        vault: root.clone(),
        chat_id: chat_id.to_string(),
        // a chat from before ownership keys is claimed below, at epoch 1
        epoch: expected.epoch.unwrap_or(1).saturating_add(1),
    };
    let _giving = registry.giving(&give)?;
    // after the give is in hand: a removal that ends before this has dropped the record, one that
    // begins after it finds the give
    if store::find(&data_dir, to.host_id)?.is_none() {
        return Err("the server is no longer configured".to_string());
    }
    store::add_pending_give(&data_dir, give.clone())?;
    let written = (|| {
        // a chat with no owner cannot be handed off: this desktop claims it, as its next save
        // would. Only now, so a refusal above leaves the note the open pane knows.
        let claimed = if expected.owner.is_none() {
            chat_store::claim_if_unowned(&root, chat_id, &device_id, now, writes.as_ref())
                .map_err(|_| "the chat note could not be written".to_string())?;
            Some(read()?.0)
        } else {
            None
        };
        // the claim is the first epoch of a chat that had none; every other chat is given only at
        // the owner and epoch it had before the summary
        let expected = match &claimed {
            Some(_) => chat_store::ExpectedWriter::at(Some(device_id.clone()), Some(1)),
            None => expected,
        };
        handoff::desktop_handoff_with_summary(
            &summary,
            &root,
            chat_id,
            &expected,
            Some(device_name),
            to.device_id,
            now,
            writes.as_ref(),
        )
        .inspect_err(|_| {
            let Some(claimed) = &claimed else { return };
            if let Err(e) = chat_store::put_back(&root, chat_id, claimed, &before, writes.as_ref())
            {
                log::warn!(target: "server", "a chat that did not move stays claimed ({})", e.save_reason());
            }
        })
    })();
    match written {
        Ok(outcome) => Ok(HandedOff {
            outcome,
            give,
            before,
            device_id,
            sessions,
            label,
            writes,
        }),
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

/// Tells the windows that have the chat's vault open that it is this desktop's again (its owner
/// keys changed). One of them says why: the one that `asked` for what brought it back, else the one
/// the user is in, else the first. The others only read the note again (`quiet`). A window on
/// another vault has no such chat.
fn emit_chat_returned<R: Runtime>(
    app: &AppHandle<R>,
    give: &PendingGive,
    message: &str,
    asked: Option<&str>,
) {
    let Some(state) = app.try_state::<crate::state::AppState>() else {
        return;
    };
    let mut labels = state.labels();
    labels.retain(|label| {
        let open = state.get(label);
        open.is_some_and(|w| w.workspace_root.read().as_deref() == Some(&*give.vault))
    });
    labels.sort();
    let focused = |label: &&String| {
        let window = app.get_webview_window(label);
        window.is_some_and(|w| w.is_focused().unwrap_or(false))
    };
    let says = labels
        .iter()
        .find(|label| Some(label.as_str()) == asked)
        .or_else(|| labels.iter().find(focused))
        .or(labels.first());
    for label in &labels {
        let quiet = Some(label) != says;
        let payload =
            serde_json::json!({ "chatId": give.chat_id, "message": message, "quiet": quiet });
        let _ = app.emit_to(label.as_str(), CHAT_RETURNED, payload);
    }
}

const STAYS_HERE: &str = "The chat stays here.";

/// Move to server: the host answers first, then the note names it as owner, then it gets the
/// note. A host that has no such chat and declines it gives it back, one that may have it keeps it
/// ([`comes_back`]), and one that gives no clear answer gets the note
/// again ([`ConnectionRegistry::deliver_pending`]), and the error says so. `window` asked.
pub(crate) fn move_chat_to_host<R: Runtime>(
    app: &AppHandle<R>,
    registry: &Arc<ConnectionRegistry>,
    client: &PersistentClient,
    host: &HostRecord,
    chat_id: &str,
    window: &str,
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
        registry,
        HandoffTo {
            chat_id,
            host_id: &host.id,
            device_id: &host.device_id,
            sessions: app_sessions(app),
            may_go: &answers,
        },
    )?;
    match registry.deliver(&data, client, &host.device_id, &handed.give) {
        Delivery::Taken => {
            handed.close_session();
            Ok(handed.outcome)
        }
        Delivery::Gone => settled_elsewhere(handed, host),
        // the answer never came: the host may have the chat, so it is the host's from here on
        Delivery::Later(e) if may_have_arrived(&e) => {
            handed.close_session();
            emit_chat_moved(app, chat_id);
            registry.deliver_pending(app, &host.id);
            Err("The server did not take the chat yet. Writer keeps trying.".to_string())
        }
        Delivery::Declined(reason) if !comes_back(reason) => {
            handed.close_session();
            leave_with_host(&data, &handed.give, reason);
            emit_chat_moved(app, chat_id);
            Err(match reason {
                Some(GiveRefusal::MovedOn) => "The server already has this chat.",
                _ => "The server did not say why it refused the chat. It may already have it.",
            }
            .to_string())
        }
        Delivery::Declined(_) | Delivery::Later(_) => {
            // the pane and the session know the old owner epoch: both start again from the note
            handed.close_session();
            match registry.undo_move(&data, &handed) {
                Undone::Yes => {
                    let message = format!("The server did not take the chat. {STAYS_HERE}");
                    emit_chat_returned(app, &handed.give, &message, Some(window));
                    Err(message)
                }
                Undone::Settled => settled_elsewhere(handed, host),
                Undone::No => {
                    emit_chat_moved(app, chat_id);
                    registry.deliver_pending(app, &host.id);
                    Err("The server did not take the chat, and its note could not be written. Writer keeps trying.".to_string())
                }
            }
        }
    }
}

/// How the undo of a declined move ended.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Undone {
    /// The chat is this desktop's again.
    Yes,
    /// Another delivery ended the give first: the note is not touched.
    Settled,
    /// The note, or whether the give still waits, could not be read or written.
    No,
}

/// The end of a move whose give another delivery settled first, or whose note went on from there:
/// the note says whose the chat is.
fn settled_elsewhere(
    handed: HandedOff,
    host: &HostRecord,
) -> Result<handoff::HandoffOutcome, String> {
    handed.close_session();
    let owner = chat_store::load(&handed.give.vault, &handed.give.chat_id)
        .ok()
        .and_then(|(summary, _)| summary.owner);
    if owner.as_deref() == Some(host.device_id.as_str()) {
        Ok(handed.outcome)
    } else {
        Err("The chat did not move to the server.".to_string())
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

/// Whether a give that ended in `error` never reaches the host, however often it is sent.
fn never_taken(error: &ControlError) -> bool {
    matches!(
        error.code,
        ControlErrorCode::BadRequest
            | ControlErrorCode::InvalidArgs
            | ControlErrorCode::InvalidPath
            | ControlErrorCode::NotFound
            | ControlErrorCode::TooLarge
            | ControlErrorCode::UnknownCommand
            | ControlErrorCode::UnsupportedVersion
            | ControlErrorCode::Conflict
    )
}

/// Whether a chat the host refused is this desktop's again, for a move and for every retry: only
/// when the host says that it has no such chat. After any other answer it may have it, and taking it
/// back could leave two owners.
fn comes_back(reason: Option<GiveRefusal>) -> bool {
    match reason {
        Some(GiveRefusal::NotTaken) => true,
        Some(GiveRefusal::MovedOn | GiveRefusal::Other) | None => false,
    }
}

/// The other half of [`comes_back`]: the chat stays the host's, and is not sent again.
fn leave_with_host(data: &Path, give: &PendingGive, reason: Option<GiveRefusal>) {
    if reason == Some(GiveRefusal::MovedOn) {
        log::info!(target: "server", "the server already went on with a given chat");
    } else {
        log::warn!(target: "server", "the server refused a given chat and did not say why");
    }
    settle(data, give);
}

/// How long after a handoff a refusal still says nothing. A chat the phone took travels twice, in
/// the reply to the host's question and as a give, and the host adopts the reply on its own time:
/// a chat taken back before that would have two owners.
const REPLY_LANDS: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 30 });

fn settle(data: &Path, give: &PendingGive) {
    if let Err(e) = store::settle_give(data, give) {
        log::warn!(target: "server", "a delivered chat could not be recorded: {e}");
    }
}

/// Whether `give` still waits for its host; `None` when the record cannot be read. Asked under the
/// host's delivery lock.
fn is_pending(data: &Path, give: &PendingGive) -> Option<bool> {
    store::pending_gives(data, &give.host)
        .map_err(|e| log::warn!(target: "server", "the chats to deliver are unreadable: {e}"))
        .ok()
        .map(|pending| pending.contains(give))
}

/// Whether `error` says that the note of `give` is gone for good (`chat_store::is_gone`). One that
/// is missing with its vault (a disk pulled after the vault was seen) is only away, and stays
/// recorded.
fn note_is_gone(give: &PendingGive, error: &chat_store::ChatStoreError) -> bool {
    matches!(
        chat_store::confirm_gone(&give.vault, &give.chat_id, error.clone()),
        chat_store::ChatStoreError::NotFound(_)
    )
}

/// What became of one [`PendingGive`]. The first two are settled, the others are still pending.
pub(crate) enum Delivery {
    /// The host has the chat.
    Taken,
    /// There is nothing (left) to send: the chat went on, or was deleted.
    Gone,
    /// The host answered that it does not take the chat, with its reason when it gave one.
    Declined(Option<GiveRefusal>),
    /// No answer, or the host cannot take it yet.
    Later(ControlError),
}

/// The first window whose open vault is one `is_it` accepts, and that vault.
fn window_where<R: Runtime>(
    app: &AppHandle<R>,
    is_it: impl Fn(&Path) -> bool,
) -> Option<(String, std::path::PathBuf)> {
    let state = app.try_state::<crate::state::AppState>()?;
    state.labels().into_iter().find_map(|label| {
        let root = state.get(&label)?.workspace_root.read().clone()?;
        is_it(&root).then_some((label, root))
    })
}

fn holds_chat(root: &Path, chat_id: &str) -> bool {
    chat_store::find(root, chat_id).ok().flatten().is_some()
}

/// The own-write marks of the window `label`.
fn writes_of<R: Runtime>(app: &AppHandle<R>, label: &str) -> Arc<dyn Writes + Send + Sync> {
    let window = app
        .try_state::<crate::state::AppState>()
        .and_then(|state| state.get(label));
    Arc::new(WindowWrites::for_state(label.to_string(), window))
}

/// The own-write marks of the window that has `root` open; none when no window has.
fn writes_for<R: Runtime>(app: &AppHandle<R>, root: &Path) -> Arc<dyn Writes + Send + Sync> {
    match window_where(app, |open| open == root) {
        Some((label, _)) => writes_of(app, &label),
        None => Arc::new(chat_store::Quiet),
    }
}

/// The desktop's notes are written by the pane, half a second after a turn ends. Once a turn was
/// stopped, wait for the write that follows: one still under way from before the stop can land
/// first, so the note must also stay as it is for longer than the pane waits. For a short time
/// only: a pane that has nothing to add writes nothing.
fn await_pane_save(root: &std::path::Path, chat_id: &str) {
    let note = || chat_store::load(root, chat_id).map(|(_, now)| now).ok();
    let until = Instant::now() + PANE_SAVE_WAIT;
    let mut last = note();
    let mut changed: Option<Instant> = None;
    while Instant::now() < until && changed.is_none_or(|at| at.elapsed() < PANE_SETTLES) {
        std::thread::sleep(Duration::from_millis(50));
        let now = note();
        if now.is_some() && now != last {
            (last, changed) = (now, Some(Instant::now()));
        }
    }
}

const PANE_SAVE_WAIT: Duration = Duration::from_secs(2);
const PANE_SETTLES: Duration = Duration::from_millis(600);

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
    // a closed chat tab still adopts into the open vault root (the adopt creates the note when
    // the host handed off a chat this vault did not have yet); with no open vault the note is
    // adopted later by the next open/Git sync, so the take still succeeds
    let Some((label, root)) =
        window_where(app, |root| holds_chat(root, chat_id)).or_else(|| window_where(app, |_| true))
    else {
        return Ok(());
    };
    if let Some(features) = app.try_state::<Arc<crate::features::runtime::Features>>() {
        if let Some(sessions) = crate::features::agent_sessions(&features) {
            let _ = sessions.close(&label, chat_id);
        }
    }
    let writes = writes_of(app, &label);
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
                refusal: OwnershipRefusal::of_text(reason),
            })
            .unwrap_or(serde_json::Value::Null))
        };
        if args.host_device_id != self.expected_device_id {
            return refused("the request names a different host device");
        }
        // a request the host already timed out or cancelled changes nothing here
        let in_time = || match args.deadline_ms {
            Some(deadline) if crate::features::recovery::now_ms() >= deadline => {
                Err(OwnershipRefusal::Expired.text().to_string())
            }
            _ => Ok(()),
        };
        if let Err(reason) = in_time() {
            return refused(&reason);
        }
        let Some(registry) = self.registry.upgrade() else {
            return refused("the server feature is not running");
        };
        match desktop_handoff_to_host(
            &self.app,
            &registry,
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
                // the reply goes back on the connection that asked, which may be gone while another
                // one is up: the give is sent as well, and the host takes the same note twice
                registry.deliver_pending(&self.app, &self.host_id);
                Ok(serde_json::to_value(OwnershipRequestReply {
                    accepted: true,
                    markdown: Some(done.markdown),
                    epoch: Some(done.epoch),
                    reason: None,
                    refusal: None,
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
    /// How often a connection was closed because its host changed or went.
    changes: u64,
    /// The feature stopped: a host connected late (the launch thread) starts nothing.
    stopped: bool,
}

/// One persistent connection per configured host, opened when the feature starts and when a host
/// is added, paired or changed, and kept for the app's life: the host reaches this desktop only
/// through it (Matrix `/take`).
pub struct ConnectionRegistry {
    clients: Mutex<Clients>,
    /// One give at a time per host: the pending record is read, sent and settled under it, so a
    /// chat is never sent again after the host took it and went on with it.
    delivery: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// The newest delivery run per host; an older one ends when it sees a newer.
    runs: Mutex<HashMap<String, u64>>,
    /// The gives that are recorded and whose note is being written ([`Self::giving`]).
    in_hand: Mutex<Vec<PendingGive>>,
    /// The takes in flight by request id; `true` once the host acknowledged a cancel.
    takes: Mutex<HashMap<String, bool>>,
    /// What runs on which server now ([`Self::operate`]).
    running: Arc<Running>,
    spawner: Spawner,
}

/// What is done to a server that nothing else may be done beside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Start,
    /// The start of a server that has no record yet.
    SetUp,
    /// Its container is replaced with one of a newer version.
    Update,
    Stop,
    Remove,
    Forget,
    /// The user is asked about it in a native dialog ([`OperationKey::Question`]).
    Ask,
}

impl Operation {
    /// What another operation on the same server is refused with while this one runs.
    pub(crate) fn running(self) -> &'static str {
        match self {
            Operation::Start | Operation::SetUp => "this server is already starting",
            Operation::Update => "this server is being updated",
            Operation::Stop => "this server is being stopped",
            Operation::Remove => "this server is being removed",
            Operation::Forget => "this server is being forgotten",
            Operation::Ask => "Writer is already asking about this server",
        }
    }

    /// What the server list shows of it.
    fn shown(self) -> Option<HostOperation> {
        match self {
            Operation::Start => Some(HostOperation::Starting),
            Operation::Update => Some(HostOperation::Updating),
            Operation::Stop => Some(HostOperation::Stopping),
            Operation::Remove | Operation::Forget => Some(HostOperation::Removing),
            Operation::SetUp | Operation::Ask => None,
        }
    }

    /// A start, or an update, which ends in one: a Stop ends it.
    fn is_start(self) -> bool {
        matches!(
            self,
            Operation::Start | Operation::SetUp | Operation::Update
        )
    }
}

/// What an operation holds: a setup knows only its container, a removal the host and its container.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum OperationKey {
    Host(String),
    Container {
        context: String,
        name: String,
    },
    /// The dialog about a server, by its record's id and by its host id: one at a time. It is a key
    /// of its own, so a dialog nobody answers keeps the server from nothing.
    Question(String),
}

/// How a Stop ends a start that runs: every wait of the start ends when it fires, and a Stop that
/// comes after [`Self::keep`] changes nothing of the start any more. (An update has one part it does
/// not end: between the old container and the new one, `update.rs`.)
#[derive(Clone, Default)]
pub(crate) struct StopSignal {
    token: CancelToken,
    kept: Arc<Mutex<bool>>,
}

impl StopSignal {
    pub(crate) fn token(&self) -> &CancelToken {
        &self.token
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.token.is_cancelled()
    }

    /// The start did what it is for: from here on no Stop undoes it. False: a Stop came first.
    pub(crate) fn keep(&self) -> bool {
        let mut kept = self.kept.lock();
        *kept = *kept || !self.token.is_cancelled();
        *kept
    }

    fn stop(&self) {
        let kept = self.kept.lock();
        if !*kept {
            self.token.cancel();
        }
    }
}

type RunningByKey = HashMap<OperationKey, (Operation, StopSignal)>;

/// What runs on which server now. The app's, not the feature's: an operation that did not end in time
/// goes on when the feature is switched off, and must still be the only one when it is on again.
#[derive(Default)]
pub(crate) struct Running {
    by_key: Mutex<RunningByKey>,
    /// An operation ended.
    over: Condvar,
    /// Called when an operation the user can see began or ended ([`ConnectionRegistry::on_operation`]).
    changed: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Running {
    /// Never under `by_key`: what it tells reads the operations.
    fn tell(&self, what: Operation) {
        if let Some(changed) = self.changed.get().filter(|_| what != Operation::Ask) {
            changed();
        }
    }
}

/// How long a Stop waits for the start it ended to let go of the server: longer than what no Stop
/// cuts of an update, of which the removal of a stopped setup's container is a part. The rest is for
/// Docker commands that end after their limit, a few seconds each. Only a Docker that hangs at every
/// step takes that long.
pub(super) const START_LETS_GO: Duration =
    super::update::UNCUT.saturating_add(Duration::from_secs(90));

/// One operation on a server, until it is dropped.
pub(crate) struct Operating {
    running: Arc<Running>,
    what: Operation,
    keys: Vec<OperationKey>,
    /// Fired by a Stop; only a start looks at it.
    pub(crate) stop: StopSignal,
}

impl Drop for Operating {
    fn drop(&mut self) {
        let mut running = self.running.by_key.lock();
        for key in &self.keys {
            running.remove(key);
        }
        self.running.over.notify_all();
        drop(running);
        self.running.tell(self.what);
    }
}

/// The note of `give` names this desktop as owner again, and the open pane is told with `message`
/// (`asked`: [`emit_chat_returned`]). Returns whether the give is settled. The caller holds the
/// host's delivery lock.
fn take_back_from<R: Runtime>(
    app: &AppHandle<R>,
    data: &Path,
    host: &HostRecord,
    give: &PendingGive,
    message: &str,
    asked: Option<&str>,
) -> bool {
    let Some(device_id) = crate::device::desktop_id(data) else {
        return false;
    };
    match chat_store::take_back(
        &give.vault,
        &give.chat_id,
        &host.device_id,
        give.epoch,
        &device_id,
        crate::features::recovery::now_ms() as i64,
        writes_for(app, &give.vault).as_ref(),
    ) {
        Ok(()) => {
            log::warn!(target: "server", "the server did not take a given chat: it is back here");
            settle(data, give);
            emit_chat_returned(app, give, message, asked);
            true
        }
        Err(chat_store::ChatStoreError::Io(_)) => {
            log::warn!(target: "server", "a chat the server did not take could not be written");
            false
        }
        Err(e @ chat_store::ChatStoreError::NotFound(_)) if !note_is_gone(give, &e) => false,
        // the note went on meanwhile, or is gone
        Err(_) => {
            settle(data, give);
            true
        }
    }
}

/// The start that runs on any of `keys`.
fn running_start(running: &RunningByKey, keys: &[OperationKey]) -> Option<StopSignal> {
    keys.iter().find_map(|key| match running.get(key) {
        Some((what, stop)) if what.is_start() => Some(stop.clone()),
        _ => None,
    })
}

fn any_start(running: &RunningByKey) -> bool {
    running.values().any(|(what, _)| what.is_start())
}

/// The operation that runs on any of `keys`.
fn running_on(running: &RunningByKey, keys: &[OperationKey]) -> Option<Operation> {
    keys.iter()
        .find_map(|key| running.get(key))
        .map(|(what, _)| *what)
}

/// What `ask` answers on a thread of `spawner`, unless it is `over` before.
fn answer_until<T: Send + 'static>(
    spawner: &Spawner,
    over: impl Fn() -> bool,
    ask: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = mpsc::channel();
    spawner
        .spawn("server-ask", move |_| {
            let _ = tx.send(ask());
        })
        .ok()?;
    loop {
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(answer) => return Some(answer),
            Err(RecvTimeoutError::Timeout) if !over() => {}
            Err(_) => return None,
        }
    }
}

fn not_running() -> AppError {
    AppError::Refused("the server feature is not running".into())
}

/// Marks a give whose note is being written, until it is dropped.
pub(crate) struct Giving<'a> {
    registry: &'a ConnectionRegistry,
    give: PendingGive,
}

impl Drop for Giving<'_> {
    fn drop(&mut self) {
        let mut in_hand = self.registry.in_hand.lock();
        if let Some(at) = in_hand.iter().position(|g| *g == self.give) {
            in_hand.swap_remove(at);
        }
    }
}

/// The whole time of a Take over, repeats included: the host's own deadline and an answer.
const TAKE_BUDGET: Duration =
    crate::control::commands::OWNERSHIP_TAKE_TIMEOUT.saturating_add(Duration::from_secs(5));
/// Between two tries while the host still runs the take whose answer was lost.
const TAKE_RETRY: Duration = Duration::from_millis(500);

impl ConnectionRegistry {
    #[cfg(test)]
    pub fn new(spawner: Spawner) -> Self {
        Self::with_running(spawner, Arc::default())
    }

    /// `running`: what ran before the feature was switched off and on.
    pub(crate) fn with_running(spawner: Spawner, running: Arc<Running>) -> Self {
        Self {
            clients: Mutex::default(),
            delivery: Mutex::default(),
            runs: Mutex::default(),
            in_hand: Mutex::default(),
            takes: Mutex::default(),
            running,
            spawner,
        }
    }

    /// Taken before `give` is recorded and held until the note names the host: a recorded give
    /// with an older note is dropped otherwise, as what a crash left ([`Self::deliver`]). Refused
    /// while the host is being removed. The give is in hand before that is asked, and a removal
    /// holds its operation before it looks at what is in hand ([`Self::leave_none_waiting`]): one
    /// of the two always sees the other.
    pub(crate) fn giving(&self, give: &PendingGive) -> Result<Giving<'_>, String> {
        self.in_hand.lock().push(give.clone());
        let giving = Giving {
            registry: self,
            give: give.clone(),
        };
        let running = self.running.by_key.lock();
        match running.get(&OperationKey::Host(give.host.clone())) {
            Some((leaving @ (Operation::Remove | Operation::Forget), _)) => {
                Err(leaving.running().to_string())
            }
            _ => Ok(giving),
        }
    }

    /// The one operation on what `keys` name; while another one runs on any of it, the refusal
    /// says which. A Stop is never refused for a start: it ends the start first.
    pub(crate) fn operate(
        &self,
        what: Operation,
        keys: Vec<OperationKey>,
    ) -> Result<Operating, AppError> {
        self.begin(what, keys)?
            .map_err(|other| AppError::Refused(other.running().into()))
    }

    /// The one question about the server `keys` name ([`OperationKey::Question`]). `None`: one about
    /// it is open already, which is no error: whoever asks again gets nothing, and the open one is
    /// answered.
    pub(crate) fn begin_question(
        &self,
        keys: Vec<OperationKey>,
    ) -> Result<Option<Operating>, AppError> {
        Ok(self.begin(Operation::Ask, keys)?.ok())
    }

    /// The operation, or the one that runs on any of `keys` already.
    fn begin(
        &self,
        what: Operation,
        keys: Vec<OperationKey>,
    ) -> Result<Result<Operating, Operation>, AppError> {
        let mut running = self.running.by_key.lock();
        if what == Operation::Stop {
            self.end_start(&mut running, &keys);
        }
        // read under `by_key`, which [`Self::stop_all`] takes after it is set: what begins is ended
        if self.clients.lock().stopped {
            return Err(not_running());
        }
        if let Some(other) = running_on(&running, &keys) {
            return Ok(Err(other));
        }
        let stop = StopSignal::default();
        running.extend(keys.iter().map(|key| (key.clone(), (what, stop.clone()))));
        drop(running);
        self.running.tell(what);
        Ok(Ok(Operating {
            running: Arc::clone(&self.running),
            what,
            keys,
            stop,
        }))
    }

    /// Whether an operation on `keys` could begin now: asked before the user is, so a question that
    /// a yes could not act on is not put.
    pub(crate) fn check_free(&self, keys: &[OperationKey]) -> Result<(), AppError> {
        match running_on(&self.running.by_key.lock(), keys) {
            Some(other) => Err(AppError::Refused(other.running().into())),
            None => Ok(()),
        }
    }

    /// `told` is called whenever an operation on a server began or ended, however it ended. Once.
    pub(crate) fn on_operation(&self, told: impl Fn() + Send + Sync + 'static) {
        let _ = self.running.changed.set(Box::new(told));
    }

    /// What is done to the server of this record now.
    pub(crate) fn operation_on(&self, host_id: &str) -> Option<HostOperation> {
        let running = self.running.by_key.lock();
        let (what, _) = running.get(&OperationKey::Host(host_id.to_string()))?;
        what.shown()
    }

    /// The Docker contexts a new server is being set up in: it has no row to show that on.
    pub(crate) fn setups(&self) -> Vec<String> {
        let running = self.running.by_key.lock();
        let mut contexts: Vec<String> = running
            .iter()
            .filter(|(_, (what, _))| *what == Operation::SetUp)
            .filter_map(|(key, _)| match key {
                OperationKey::Container { context, .. } => Some(context.clone()),
                _ => None,
            })
            .collect();
        contexts.sort();
        contexts
    }

    /// Whether a server is being started or updated: turning the feature off would end it.
    pub(crate) fn is_starting(&self) -> bool {
        any_start(&self.running.by_key.lock())
    }

    /// Ends the start that runs on what `keys` name and waits until it let go of the server. With
    /// none running there is nothing to do.
    pub(crate) fn stop_start(&self, keys: &[OperationKey]) -> Result<(), AppError> {
        let mut running = self.running.by_key.lock();
        self.end_start(&mut running, keys);
        match running_on(&running, keys).filter(|what| what.is_start()) {
            Some(what) => Err(AppError::Refused(what.running().into())),
            None => Ok(()),
        }
    }

    fn end_start(&self, running: &mut MutexGuard<'_, RunningByKey>, keys: &[OperationKey]) {
        let deadline = Instant::now() + START_LETS_GO;
        while let Some(start) = running_start(running, keys) {
            start.stop();
            if self.running.over.wait_until(running, deadline).timed_out() {
                return;
            }
        }
    }

    /// Asks the server on a thread of its own and waits for its answer, or until `stop` fires: an
    /// address that is not there holds up no Stop. `None`: there is no answer.
    pub(crate) fn ask_until_stopped<T: Send + 'static>(
        &self,
        stop: &StopSignal,
        ask: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        answer_until(&self.spawner, || stop.is_stopped(), ask)
    }

    /// Asks the user in a dialog, which may stay unanswered for ever: the wait ends with `stop`, and
    /// with the feature. Nothing can close the dialog, so its thread is not one the feature waits
    /// for when it stops; what it answers later is not read.
    pub(crate) fn ask_user_until_stopped<T: Send + 'static>(
        &self,
        stop: &StopSignal,
        ask: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let over = || stop.is_stopped() || self.spawner.token().is_cancelled();
        answer_until(&Spawner::detached(), over, ask)
    }

    pub(crate) fn delivery_of(&self, host_id: &str) -> Arc<Mutex<()>> {
        let mut locks = self.delivery.lock();
        Arc::clone(locks.entry(host_id.to_string()).or_default())
    }

    pub fn get(&self, host_id: &str) -> Option<Arc<PersistentClient>> {
        self.clients.lock().open.get(host_id).cloned()
    }

    /// The client of `host_id`, for what `stored` says now: one that runs for another address,
    /// token, pin or device is replaced. `stored` reads the keychain, which can wait on the user, so
    /// it is not read under the lock but again when a host changed meanwhile: a call that began
    /// before a change never brings the old target back.
    pub fn get_or_start<R: Runtime>(
        self: &Arc<Self>,
        app: &AppHandle<R>,
        host_id: &str,
        stored: impl Fn() -> Result<PersistentConfig, AppError>,
    ) -> Result<Arc<PersistentClient>, AppError> {
        // the lock is held until the client is stored: one client per host, and what its
        // `connected` starts finds it here
        let (mut clients, config) = loop {
            let before = {
                let clients = self.clients.lock();
                if clients.stopped {
                    return Err(not_running());
                }
                clients.changes
            };
            let config = stored()?;
            let clients = self.clients.lock();
            if clients.stopped {
                return Err(not_running());
            }
            if clients.changes == before {
                break (clients, config);
            }
        };
        let host_id = host_id.to_string();
        if let Some(client) = clients.open.get(&host_id) {
            if client.serves(&config) {
                return Ok(Arc::clone(client));
            }
            client.signal_shutdown();
        }
        let observer: Arc<dyn ConnectionObserver> = Arc::new(TauriObserver {
            app: app.clone(),
            registry: Arc::downgrade(self),
        });
        let asker: Arc<dyn AskHandler> = Arc::new(DesktopAsk {
            app: app.clone(),
            host_id: host_id.clone(),
            expected_device_id: config.host_device_id.clone(),
            registry: Arc::downgrade(self),
        });
        let client = PersistentClient::start(config, observer, asker, self.spawner.clone())
            .map_err(AppError::Refused)?;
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
        let one = self.delivery_of(&give.host);
        let _one = one.lock();
        if is_pending(data, give) == Some(false) {
            return Delivery::Gone;
        }
        // asked before the note is read: once it is not in hand, the note says what was written
        let in_hand = self.in_hand.lock().contains(give);
        let note = match chat_store::load(&give.vault, &give.chat_id) {
            Ok((_, note)) => note,
            Err(e) if note_is_gone(give, &e) => {
                settle(data, give);
                return Delivery::Gone;
            }
            // an unplugged disk among them: the chat is given when the vault is back
            Err(_) => {
                return Delivery::Later(ControlError::unavailable(
                    "the chat note could not be read",
                ))
            }
        };
        let (owner, epoch) = chat_store::meta_from_text(&note)
            .ok()
            .flatten()
            .map_or((None, 0), |m| (m.owner, m.owner_epoch.unwrap_or(0)));
        if in_hand && epoch < give.epoch {
            // recorded, and the note does not name the host yet
            return Delivery::Later(ControlError::unavailable("the chat is still being given"));
        }
        // the note says who owns the chat: one that moved on, or that a crash kept from being
        // given, is not the host's to get
        if owner.as_deref() != Some(host_device_id) {
            settle(data, give);
            return Delivery::Gone;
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
            Ok(reply) if reply.accepted => {
                settle(data, give);
                Delivery::Taken
            }
            Ok(reply) => Delivery::Declined(reply.reason),
            Err(e) if never_taken(&e) => {
                log::warn!(target: "server", "the server refused a given chat ({})", e.code.as_str());
                Delivery::Declined(Some(GiveRefusal::NotTaken))
            }
            Err(e) => Delivery::Later(e),
        }
    }

    /// Before the server `host_id` is removed: no chat may still wait to be delivered to it, or it
    /// would be nobody's to go on with. They are taken back, which only the user can decide (a server
    /// that did not answer may have one): the question they said yes to named them. A chat whose
    /// vault cannot be read in full (an unplugged disk) stays recorded, and is delivered if the same
    /// server is paired again. The caller holds the removal's [`Operation`], so no move
    /// begins while this looks and after. `window` asked for the removal.
    pub(crate) fn leave_none_waiting<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        data: &Path,
        host_id: &str,
        window: &str,
    ) -> Result<(), AppError> {
        // before anything is recorded for it, a move is only in hand
        if self.in_hand.lock().iter().any(|give| give.host == host_id) {
            return Err(AppError::Refused(
                "A chat is being moved to this server: try again in a moment.".into(),
            ));
        }
        // ends the delivery run
        *self.runs.lock().entry(host_id.to_string()).or_insert(0) += 1;
        let one = self.delivery_of(host_id);
        let _one = one.lock();
        let waiting = store::pending_gives(data, host_id).map_err(AppError::Io)?;
        if waiting.is_empty() {
            return Ok(());
        }
        let Some(host) = store::find(data, host_id).map_err(AppError::Io)? else {
            return Ok(());
        };
        let away = store::away(&waiting.iter().collect::<Vec<_>>());
        for give in &waiting {
            if away.contains(&give) {
                log::warn!(target: "server", "a chat of a vault that cannot be read in full still waits for a removed server");
            } else if !take_back_from(
                app,
                data,
                &host,
                give,
                "The chat is on this computer again.",
                Some(window),
            ) {
                return Err(AppError::Refused(
                    "A chat could not be taken back: its note could not be written.".into(),
                ));
            }
        }
        Ok(())
    }

    /// The host declined the move `handed`. The give may have been sent again since that answer (a
    /// new connection): the note is written back only while it still waits, or the chat would have
    /// two owners.
    pub(crate) fn undo_move(&self, data: &Path, handed: &HandedOff) -> Undone {
        let one = self.delivery_of(&handed.give.host);
        let _one = one.lock();
        match is_pending(data, &handed.give) {
            Some(true) => {}
            Some(false) => return Undone::Settled,
            None => return Undone::No,
        }
        if let Err(e) = handed.undo() {
            log::warn!(target: "server", "a declined chat could not be taken back ({})", e.save_reason());
            return Undone::No;
        }
        settle(data, &handed.give);
        Undone::Yes
    }

    /// A chat the host does not take and does not have is this desktop's again. Returns whether
    /// the give is settled.
    pub(crate) fn bring_back<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        data: &Path,
        host: &HostRecord,
        give: &PendingGive,
    ) -> bool {
        let one = self.delivery_of(&host.id);
        let _one = one.lock();
        // another delivery may have ended it since the refusal: the host took it after all
        match is_pending(data, give) {
            Some(true) => {}
            Some(false) => return true,
            None => return false,
        }
        let handed_at = chat_store::load(&give.vault, &give.chat_id)
            .ok()
            .and_then(|(_, note)| chat_store::meta_from_text(&note).ok().flatten())
            .and_then(|m| m.owner_at);
        let now = crate::features::recovery::now_ms() as i64;
        if handed_at.is_some_and(|at| u128::from(now.abs_diff(at)) < REPLY_LANDS.as_millis()) {
            return false;
        }
        take_back_from(
            app,
            data,
            host,
            give,
            "The server did not take the chat. It is on this computer again.",
            None,
        )
    }

    /// Hands `host_id` every chat it was given and has not confirmed, on a thread of its own, and
    /// again while it stays connected and cannot take them yet (its vault is still opening). The
    /// one rule: this is called whenever a give may be pending while a connection is up, so at
    /// each connect and after each handoff that no answer settled.
    pub(crate) fn deliver_pending<R: Runtime>(self: &Arc<Self>, app: &AppHandle<R>, host_id: &str) {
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
                    Delivery::Taken | Delivery::Gone => {}
                    Delivery::Declined(reason) if comes_back(reason) => {
                        left |= !self.bring_back(app, &data, &host, give);
                    }
                    Delivery::Declined(reason) => leave_with_host(&data, give, reason),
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
        let client = {
            let mut clients = self.clients.lock();
            clients.changes += 1;
            clients.open.remove(host_id)
        };
        if let Some(client) = client {
            client.shutdown();
        }
    }

    /// Feature stop / app exit: close every connection thread and end every start that runs, which
    /// then removes what it made. All of it within one limit: a container that takes longer to stop
    /// is recognized by the next setup.
    pub fn stop_all(&self) {
        let clients: Vec<Arc<PersistentClient>> = {
            let mut clients = self.clients.lock();
            clients.stopped = true;
            clients.open.drain().map(|(_, c)| c).collect()
        };
        for client in &clients {
            client.signal_shutdown();
        }
        let mut running = self.running.by_key.lock();
        for (_, stop) in running.values().filter(|(what, _)| what.is_start()) {
            stop.stop();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while any_start(&running) {
            if self
                .running
                .over
                .wait_until(&mut running, deadline)
                .timed_out()
            {
                log::warn!(target: "server", "a start of a server had not ended when the feature stopped");
                break;
            }
        }
        drop(running);
        for client in &clients {
            client.wait_shutdown_until(deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_that_is_missing_with_its_vault_is_not_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let give = |vault: std::path::PathBuf| PendingGive {
            host: "host-1".into(),
            vault,
            chat_id: "4b0f8a53-1c1e-4a53-9f0c-0d5a3f1c2b7e".into(),
            epoch: 2,
        };
        let empty = root.join("mount point");
        std::fs::create_dir(&empty).unwrap();
        for (vault, gone) in [
            (root.clone(), true),
            (root.join("unplugged"), false),
            (empty, false),
        ] {
            let give = give(vault);
            let error = chat_store::load(&give.vault, &give.chat_id).unwrap_err();
            assert_eq!(note_is_gone(&give, &error), gone, "{error:?}");
        }
    }

    /// A save under way when the turn was stopped is not the save that follows the stop.
    #[test]
    fn the_wait_for_the_pane_goes_past_a_save_from_before_the_stop() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let note = std::fs::read_to_string(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tests/fixtures/agent-chat-notes/basic.md"),
        )
        .unwrap();
        let id = chat_store::meta_from_text(&note).unwrap().unwrap().chat_id;
        chat_store::save(&root, &id, &note, None).unwrap();
        let (at, chat) = (root.clone(), id.clone());
        let pane = std::thread::spawn(move || {
            for (after, text) in [(100, "in flight"), (400, "after the stop")] {
                std::thread::sleep(Duration::from_millis(after));
                chat_store::save(&at, &chat, &format!("{note}\n{text}\n"), None).unwrap();
            }
        });
        await_pane_save(&root, &id);
        let (_, seen) = chat_store::load(&root, &id).unwrap();
        pane.join().unwrap();
        assert!(seen.contains("after the stop"), "{seen}");
    }
    use crate::control::protocol::{ControlError, ControlErrorCode};
    use std::time::{Duration, Instant};

    fn keys() -> Vec<OperationKey> {
        vec![OperationKey::Host("host-1".into())]
    }

    /// A Stop ends the start and holds the server only once the start let go of it; an end of the
    /// start never releases what the Stop holds.
    #[test]
    fn a_stop_takes_the_server_after_the_start_let_go_of_it() {
        let registry = ConnectionRegistry::new(Spawner::detached());
        let start = registry.operate(Operation::Start, keys()).unwrap();
        let let_go = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            let stop = s.spawn(|| {
                let stop = registry.operate(Operation::Stop, keys()).unwrap();
                assert!(let_go.load(std::sync::atomic::Ordering::SeqCst));
                stop
            });
            assert!(!start.stop.token().sleep(Duration::from_secs(20)), "told");
            std::thread::sleep(Duration::from_millis(100));
            let_go.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(start);
            let _stop = stop.join().unwrap();
            let refused = registry.operate(Operation::Start, keys()).err().unwrap();
            assert!(refused.to_string().contains("being stopped"), "{refused}");
        });
        registry.operate(Operation::Start, keys()).unwrap();
    }

    /// What a start finished is not undone by a Stop that comes after it.
    #[test]
    fn a_stop_after_a_start_is_done_does_not_undo_it() {
        let done = StopSignal::default();
        assert!(done.keep());
        done.stop();
        assert!(!done.is_stopped() && done.keep());
        let stopped = StopSignal::default();
        stopped.stop();
        assert!(stopped.is_stopped() && !stopped.keep());
    }

    /// A question that is never answered (a dialog, an address that is not there) holds up no Stop.
    #[test]
    fn a_question_nobody_answers_ends_with_the_stop() {
        let registry = ConnectionRegistry::new(Spawner::detached());
        let stop = StopSignal::default();
        assert_eq!(registry.ask_until_stopped(&stop, || 7), Some(7));
        let (answer, waits) = mpsc::channel::<()>();
        let (asked, is_asked) = mpsc::channel();
        std::thread::scope(|s| {
            let asking = s.spawn(|| {
                registry.ask_until_stopped(&stop, move || {
                    asked.send(()).unwrap();
                    waits.recv()
                })
            });
            is_asked.recv().unwrap();
            stop.stop();
            assert!(asking.join().unwrap().is_none());
        });
        drop(answer);
    }

    /// A dialog left open when the feature stops: the command answers at once, and the feature does
    /// not wait for the dialog's thread.
    #[test]
    fn a_dialog_left_open_does_not_outlive_the_feature() {
        let scope = crate::features::scope::FeatureScope::new("server", None);
        let registry = ConnectionRegistry::new(scope.spawner());
        let (answer, waits) = mpsc::channel::<()>();
        let (asked, is_asked) = mpsc::channel();
        std::thread::scope(|s| {
            let asking = s.spawn(|| {
                registry.ask_user_until_stopped(&StopSignal::default(), move || {
                    asked.send(()).unwrap();
                    waits.recv()
                })
            });
            is_asked.recv().unwrap();
            let left = scope.shutdown(Duration::from_millis(200));
            let end = Instant::now() + Duration::from_secs(5);
            while !asking.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(10));
            }
            let ended = asking.is_finished();
            // whatever happened, the dialog is answered now: a failure is not a test that hangs
            drop(answer);
            assert!(ended, "the command still waits for the dialog");
            assert!(left.is_empty(), "{left:?}");
            assert!(asking.join().unwrap().is_none());
        });
    }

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
