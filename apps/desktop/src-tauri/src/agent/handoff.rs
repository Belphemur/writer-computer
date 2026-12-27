//! Ownership handoff orchestration (`SPECs/server-mode-spec.md` §3.3, §4.5): one place that
//! summarizes a chat and moves its ownership. Reuses `chat_store::handoff`,
//! `chat_store::adopt_owned_handoff`, `branch::summarize` and the existing one-shot `TitleAsker`;
//! nothing here opens a session or writes a note outside the store's fenced functions.

use super::branch::{self, BranchError, Fallback, SummarySource};
use super::branch_notes;
use super::chat_store::{
    self, ChatMeta, ChatStoreError, ExpectedWriter, HandoffComment, HandoffSource, OnWrite,
};
use super::session::AgentSessions;
use super::title::TitleAsker;
use crate::features::host::Host;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

/// The state of one in-flight host take-over: a cancel may abort it until it commits the handoff
/// write; once committing, ownership moves and the cancel answers not-cancelled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TakeState {
    Running,
    Cancelled,
    Committing,
    Done,
}

struct TakeSlot {
    state: Mutex<TakeState>,
    cv: Condvar,
}

/// The cancellation token of one `ownership.take` (host-side), checked before the summary and
/// before the final handoff write; `commit` makes the final check-and-write atomic against
/// `cancel_take` (spec §3.4: a cancel before the summary finishes leaves ownership unchanged).
#[derive(Clone)]
pub struct TakeCancel {
    slot: Arc<TakeSlot>,
}

/// Registers an in-flight take under `(root, chat_id, request_id)`; dropping it unregisters and
/// marks the take done.
pub struct TakeGuard {
    key: (PathBuf, String, String),
    slot: Arc<TakeSlot>,
}

type TakeKey = (PathBuf, String, String);

static TAKES: OnceLock<Mutex<HashMap<TakeKey, Arc<TakeSlot>>>> = OnceLock::new();

fn takes() -> &'static Mutex<HashMap<TakeKey, Arc<TakeSlot>>> {
    TAKES.get_or_init(|| Mutex::new(HashMap::new()))
}

fn take_key(root: &Path, chat_id: &str, request_id: &str) -> TakeKey {
    (
        root.to_path_buf(),
        chat_id.to_string(),
        request_id.to_string(),
    )
}

/// Register an in-flight host take-over; its [`TakeGuard::cancel_token`] is passed to
/// [`host_take_over`].
///
/// A take repeated under the request id of one that still runs does not hide it: the first stays
/// the one [`cancel_take`] reaches (the repeat is answered `conflict` by the chat's gate).
pub fn begin_take(root: &Path, chat_id: &str, request_id: &str) -> TakeGuard {
    let key = take_key(root, chat_id, request_id);
    let slot = Arc::new(TakeSlot {
        state: Mutex::new(TakeState::Running),
        cv: Condvar::new(),
    });
    takes()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key.clone())
        .or_insert_with(|| Arc::clone(&slot));
    TakeGuard { key, slot }
}

impl TakeGuard {
    pub fn cancel_token(&self) -> TakeCancel {
        TakeCancel {
            slot: Arc::clone(&self.slot),
        }
    }
}

impl Drop for TakeGuard {
    fn drop(&mut self) {
        let mut map = takes().lock().unwrap_or_else(|e| e.into_inner());
        if map
            .get(&self.key)
            .is_some_and(|slot| Arc::ptr_eq(slot, &self.slot))
        {
            map.remove(&self.key);
        }
        drop(map);
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        if *state != TakeState::Cancelled {
            *state = TakeState::Done;
        }
        self.slot.cv.notify_all();
    }
}

impl TakeCancel {
    pub fn is_cancelled(&self) -> bool {
        *self.slot.state.lock().unwrap_or_else(|e| e.into_inner()) == TakeState::Cancelled
    }

    /// Cancel the take if it has not begun its handoff write: `true` when it will never write
    /// ownership, `false` when it is already committing or done.
    pub fn cancel(&self) -> bool {
        let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
        match *state {
            TakeState::Running | TakeState::Cancelled => {
                *state = TakeState::Cancelled;
                self.slot.cv.notify_all();
                true
            }
            TakeState::Committing | TakeState::Done => false,
        }
    }

    /// Cancels the take when dropped: held by the command's future, which is dropped before its
    /// end only when the command's deadline passed. A take whose caller was answered `timeout`
    /// then never commits. (A lost connection does not drop it: the take may be past its write,
    /// and the requester asks again.)
    pub fn on_drop(&self) -> CancelOnDrop {
        CancelOnDrop(self.clone())
    }

    /// Run the final handoff write unless the take was cancelled: the check and the commit are
    /// one critical section against [`cancel_take`], which answers cancelled only while
    /// `Running`, so an acknowledged cancel can never be followed by ownership moving.
    fn commit<T>(&self, f: impl FnOnce() -> T) -> Result<T, TakeOverError> {
        {
            let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            if *state == TakeState::Cancelled {
                return Err(TakeOverError::Cancelled);
            }
            *state = TakeState::Committing;
        }
        let out = f();
        {
            let mut state = self.slot.state.lock().unwrap_or_else(|e| e.into_inner());
            *state = TakeState::Done;
            self.slot.cv.notify_all();
        }
        Ok(out)
    }
}

/// See [`TakeCancel::on_drop`].
pub struct CancelOnDrop(TakeCancel);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Cancel an in-flight host take-over by its request id: `true` when the take was still running
/// (or already cancelled) and will abort before writing ownership; `false` when it is already
/// committing its handoff or is gone.
pub fn cancel_take(root: &Path, chat_id: &str, request_id: &str) -> bool {
    let key = take_key(root, chat_id, request_id);
    let slot = takes()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .cloned();
    slot.is_some_and(|slot| TakeCancel { slot }.cancel())
}

/// What a handoff summary came from.
#[derive(Debug, Clone)]
pub struct HandoffSummary {
    pub text: String,
    pub source: HandoffSource,
    pub reason: Option<String>,
}

impl HandoffSummary {
    fn empty() -> Self {
        Self {
            text: String::new(),
            source: HandoffSource::Agent,
            reason: None,
        }
    }
}

/// The exact outcome of a host-side handoff: the final note bytes, the new epoch and what the
/// summary was.
#[derive(Debug, Clone)]
pub struct HandoffOutcome {
    pub markdown: String,
    pub epoch: u32,
    pub source: HandoffSource,
}

/// Summarize the chat with `asker` (or its replay fallback), exactly the branch summary path.
/// A chat with no messages needs no summary (the empty comment). Store failures propagate.
pub fn summarize_handoff(
    root: &Path,
    chat_id: &str,
    asker: Result<&dyn TitleAsker, Fallback>,
) -> Result<HandoffSummary, String> {
    match branch::summarize(asker, root, chat_id, None, None, None, branch_notes_links()) {
        Ok(summary) => Ok(HandoffSummary {
            text: summary.text,
            source: match summary.source {
                SummarySource::Agent => HandoffSource::Agent,
                SummarySource::Replay => HandoffSource::Replay,
            },
            reason: summary.reason.map(|r| format!("{r:?}")),
        }),
        Err(BranchError::Empty) => Ok(HandoffSummary::empty()),
        Err(BranchError::Store(e)) => Err(match e {
            ChatStoreError::NotFound(_) => "the chat note is missing".to_string(),
            ChatStoreError::Io(_) => "the chat note could not be read".to_string(),
            _ => "the chat note could not be read".to_string(),
        }),
        Err(BranchError::NoSuchMessage) => Err("no such message".to_string()),
    }
}

fn branch_notes_links() -> branch_notes::Links<'static> {
    branch_notes::Links::default()
}

/// Summarize a host chat with its own backend's one-shot asker when a live agent store is
/// available; otherwise the replay stands in (a documented `SummarySource::Replay` with reason).
pub fn summarize_host_chat(
    host: Option<&dyn Host>,
    sessions: Option<&AgentSessions>,
    root: &Path,
    chat_id: &str,
) -> Result<HandoffSummary, String> {
    summarize_chat(host, sessions, root, chat_id, crate::serve::SERVE_LABEL)
}

/// Summarize a chat with its backend's one-shot asker under the given session `label` (the host's
/// `serve`, a desktop window's `main`). No host or no asker falls back to the replay.
pub fn summarize_chat(
    host: Option<&dyn Host>,
    sessions: Option<&AgentSessions>,
    root: &Path,
    chat_id: &str,
    label: &str,
) -> Result<HandoffSummary, String> {
    let (_, markdown) = chat_store::load(root, chat_id).map_err(|e| match e {
        ChatStoreError::NotFound(_) => "the chat note is missing".to_string(),
        _ => "the chat note could not be read".to_string(),
    })?;
    let meta = chat_store::meta_from_text(&markdown)
        .map_err(|_| "the chat note could not be read".to_string())?
        .ok_or_else(|| "not a chat note".to_string())?;
    let cwd = sessions
        .and_then(|s| {
            s.ports()
                .project()
                .resolve_cwd(root, meta.project_path.as_deref())
                .ok()
        })
        .unwrap_or_else(|| root.to_path_buf());
    let Some(host) = host else {
        return summarize_handoff(root, chat_id, Err(Fallback::Unavailable));
    };
    let backend = sessions.and_then(|s| s.backend_for(meta.backend.as_deref()).ok());
    let spawner = sessions.map(|s| s.spawner());
    let program = match (backend.as_ref(), spawner.as_ref()) {
        (Some(b), Some(spawner)) => {
            let override_path = host
                .global_setting(b.ops().binary_setting())
                .and_then(|v| v.as_str().map(str::to_string));
            b.ops().find(spawner, override_path.as_deref())
        }
        _ => None,
    };
    let injected: Vec<(String, String)> = match (backend.as_ref(), sessions) {
        (Some(b), Some(s)) => s.ports().credentials().injected_env_for(b.id),
        _ => Vec::new(),
    };
    let asker: Result<Box<dyn TitleAsker + '_>, Fallback> = match (&backend, &program, &spawner) {
        (None, _, _) => Err(Fallback::Unavailable),
        (Some(_), None, _) | (Some(_), _, None) => Err(Fallback::NoProgram),
        (Some(b), Some(program), Some(spawner)) => {
            let ctx = super::backend::HelperCtx {
                spawner,
                program,
                cwd: &cwd,
                label,
                root,
                injected_env: &injected,
            };
            b.ops().titler(&ctx).ok_or(Fallback::NoProgram)
        }
    };
    let asker_ref: Result<&dyn TitleAsker, Fallback> = match &asker {
        Ok(a) => Ok(&**a),
        Err(f) => Err(*f),
    };
    summarize_handoff(root, chat_id, asker_ref)
}

/// Write the handoff note: bump epoch, set owner `to_device`, drop the machine-local session
/// keys and append the handoff comment. The caller has already quiesced the chat. `expected` is
/// the owner and epoch the caller saw when it checked ownership, before the summary: a note that
/// changed hands meanwhile (a sync) is refused with `OwnershipChanged`, never overwritten.
#[allow(clippy::too_many_arguments)]
fn handoff_chat(
    root: &Path,
    chat_id: &str,
    expected: &ExpectedWriter,
    from_name: Option<String>,
    to_device: &str,
    summary: &HandoffSummary,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, ChatStoreError> {
    let comment = HandoffComment {
        from: expected.owner.clone().unwrap_or_default(),
        from_name,
        to: to_device.to_string(),
        epoch: 0,
        at: 0,
        source: summary.source,
        reason: summary.reason.clone(),
        summary: summary.text.clone(),
    };
    let (markdown, epoch) =
        chat_store::handoff(root, chat_id, expected, to_device, comment, now, on_write)?;
    Ok(HandoffOutcome {
        markdown,
        epoch,
        source: summary.source,
    })
}

/// The paired desktop behind a control call: the id its token stands for and the ids that same
/// token stood for before the desktop's host name changed (`control::devices`), never ids the
/// call's arguments name.
#[derive(Debug, Clone, Copy)]
pub struct Caller<'a> {
    pub id: &'a str,
    pub replaced: &'a [String],
}

impl<'a> Caller<'a> {
    pub fn new(id: &'a str, replaced: &'a [String]) -> Self {
        Self { id, replaced }
    }

    fn is(&self, device: &str) -> bool {
        self.id == device || self.replaced.iter().any(|r| r == device)
    }
}

/// The host takes ownership for a requesting paired desktop: validates host ownership, saves the
/// chat, stops its turn, asks the host's own agent for a summary (falling back to the replay),
/// writes the fenced handoff and closes the chat's host session before answering. `sessions` is
/// `None` when no host agent has started; the replay summary stands in and there is no session to
/// close.
///
/// A take whose answer was lost can be asked again: when the note already names the requester and
/// its last handoff comment is that handoff, the same note and epoch are answered, with no new
/// summary and no write.
#[allow(clippy::too_many_arguments)]
pub fn host_take_over(
    host: Option<&dyn Host>,
    sessions: Option<&AgentSessions>,
    root: &Path,
    chat_id: &str,
    host_device: &str,
    host_name: Option<&str>,
    requester: Caller<'_>,
    cancel: &TakeCancel,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, TakeOverError> {
    let still_wanted = || {
        if cancel.is_cancelled() {
            Err(TakeOverError::Cancelled)
        } else {
            Ok(())
        }
    };
    still_wanted()?;
    let _gate = match sessions {
        Some(s) => match s.begin_handoff(chat_id) {
            Some(g) => Some(g),
            None => return Err(TakeOverError::Conflict),
        },
        None => None,
    };
    still_wanted()?;
    let (_, markdown) = chat_store::load(root, chat_id).map_err(TakeOverError::Store)?;
    let meta = chat_store::meta_from_text(&markdown)
        .map_err(|_| TakeOverError::NotOwned)?
        .ok_or(TakeOverError::NotOwned)?;
    if meta.owner.as_deref() != Some(host_device) {
        return repeated_take(markdown, &meta, requester).ok_or(TakeOverError::NotOwned);
    }
    // the one expectation of this take: what the handoff write is fenced with after the summary
    let expected = ExpectedWriter::from_meta(&meta);
    // the handoff reads the note on disk, so what the host holds in memory must be there. A chat
    // that cannot be saved is refused before its turn is stopped: nothing has changed yet.
    let save = || match host {
        Some(host) => {
            crate::features::flush_host_chat(host, chat_id).map_err(TakeOverError::NotSaved)
        }
        None => Ok(()),
    };
    save()?;
    still_wanted()?;
    if let Some(s) = sessions {
        // the stopped turn's text and the messages it leaves unsent belong to the note too
        s.quiesce(crate::serve::SERVE_LABEL, chat_id);
        save()?;
    }
    still_wanted()?;
    let summary =
        summarize_host_chat(host, sessions, root, chat_id).map_err(TakeOverError::SummaryFailed)?;
    still_wanted()?;
    // the ownership write is the point of no return: a cancel acknowledged before this is
    // committed aborts here with the owner/epoch and session untouched
    let outcome = cancel
        .commit(|| {
            handoff_chat(
                root,
                chat_id,
                &expected,
                host_name.map(str::to_string),
                requester.id,
                &summary,
                now,
                on_write,
            )
        })?
        .map_err(TakeOverError::Store)?;
    // the chat's host session and gateway state are closed before the answer (spec 4.5) through
    // the feature's own AgentPort/close_chat seam
    if let Some(host) = host {
        crate::features::close_host_chat(host, chat_id);
    }
    // the desktops that follow it here read it from its new owner
    if let Some(sessions) = sessions {
        sessions.follow_hub().restart(chat_id);
    }
    Ok(outcome)
}

/// The answer of a take that already happened: the note names the requester, and its last handoff
/// comment is the one that gave it to them at the note's epoch.
fn repeated_take(
    markdown: String,
    meta: &ChatMeta,
    requester: Caller<'_>,
) -> Option<HandoffOutcome> {
    let owner = meta.owner.as_deref().filter(|o| requester.is(o))?;
    let comment = chat_store::handoff_comment(&markdown)?;
    let epoch = meta.owner_epoch?;
    (comment.to == owner && comment.epoch == epoch).then_some(HandoffOutcome {
        markdown,
        epoch,
        source: comment.source,
    })
}

/// Why a host take-over failed.
#[derive(Debug)]
pub enum TakeOverError {
    NotOwned,
    /// Another handoff already holds the chat's per-chat gate (spec §3.3 step 2).
    Conflict,
    /// The requester cancelled before the handoff write: ownership and session are unchanged.
    Cancelled,
    /// The host holds chat text it cannot write to the note: the chat stays with the host, whose
    /// writer keeps trying.
    NotSaved(ChatStoreError),
    SummaryFailed(String),
    Store(ChatStoreError),
}

/// Summarize on the desktop (the owner side of `ownership.request`): the replay stands in when
/// no asker is available; the same handoff core writes the final note.
#[allow(clippy::too_many_arguments)]
pub fn desktop_handoff(
    asker: Result<&dyn TitleAsker, Fallback>,
    root: &Path,
    chat_id: &str,
    from_device: &str,
    from_name: Option<String>,
    to_device: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, String> {
    let expected = desktop_writer(root, chat_id, from_device)?;
    let summary = summarize_handoff(root, chat_id, asker)?;
    desktop_handoff_with_summary(
        &summary, root, chat_id, &expected, from_name, to_device, now, on_write,
    )
}

/// The desktop handoff with a summary already produced by [`summarize_chat`] (the production path
/// builds the chat backend's asker; tests pass a fake asker through [`desktop_handoff`]).
/// `expected` is what [`desktop_writer`] answered before the summary.
#[allow(clippy::too_many_arguments)]
pub fn desktop_handoff_with_summary(
    summary: &HandoffSummary,
    root: &Path,
    chat_id: &str,
    expected: &ExpectedWriter,
    from_name: Option<String>,
    to_device: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, String> {
    handoff_chat(
        root, chat_id, expected, from_name, to_device, summary, now, on_write,
    )
    .map_err(|e| handoff_error_text(&e))
}

/// The refusal of a device that does not own the chat. The words are what the other side reads it
/// by (`OwnershipRefusal::NotOwner`).
pub const NOT_OWNER: &str = "the chat is not owned by this device";

/// The one ownership check of a desktop handoff, made once its turn has stopped: this device owns
/// the note, at the owner and epoch the write is then fenced with.
pub fn desktop_writer(
    root: &Path,
    chat_id: &str,
    from_device: &str,
) -> Result<ExpectedWriter, String> {
    let (_, markdown) = chat_store::load(root, chat_id).map_err(|e| handoff_error_text(&e))?;
    let meta = chat_store::meta_from_text(&markdown)
        .map_err(|_| "the chat note could not be read".to_string())?
        .ok_or_else(|| "not a chat note".to_string())?;
    if chat_store::owner_allows(&meta, Some(from_device)).is_err() {
        return Err(NOT_OWNER.to_string());
    }
    Ok(ExpectedWriter::from_meta(&meta))
}

fn handoff_error_text(e: &ChatStoreError) -> String {
    match e {
        ChatStoreError::NotFound(_) => "the chat note is missing".to_string(),
        ChatStoreError::OwnershipChanged { .. } => "the chat ownership changed".to_string(),
        ChatStoreError::Io(_) => "the chat note could not be written".to_string(),
        ChatStoreError::Invalid(m) => m.clone(),
    }
}

/// Why a host did not take a chat it was given. A string on the wire: one decoder of the control
/// channel takes no bare enum, and a reason of a newer version is still an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(from = "String", into = "String")]
pub enum GiveRefusal {
    /// Its own copy has an owner at the same epoch or a newer one: it has the chat, or the chat
    /// went on from there.
    MovedOn,
    /// It has no such copy and does not take this one: the chat is nobody's but the giver's.
    NotTaken,
    /// A reason this version does not know.
    Other,
}

impl From<String> for GiveRefusal {
    fn from(reason: String) -> Self {
        match reason.as_str() {
            "moved-on" => Self::MovedOn,
            "not-taken" => Self::NotTaken,
            _ => Self::Other,
        }
    }
}

impl From<GiveRefusal> for String {
    fn from(reason: GiveRefusal) -> Self {
        match reason {
            GiveRefusal::MovedOn => "moved-on",
            GiveRefusal::NotTaken => "not-taken",
            GiveRefusal::Other => "other",
        }
        .to_string()
    }
}

/// The host adopts the exact handoff note a desktop sent (`ownership.give`), validating owner
/// and epoch through the store's one fenced function. `Ok(None)` when it has the chat now.
pub fn host_adopt_give(
    root: &Path,
    chat_id: &str,
    caller: Caller<'_>,
    host_device: &str,
    markdown: &str,
    epoch: u32,
    on_write: OnWrite,
) -> Result<Option<GiveRefusal>, String> {
    // the caller must be the chat's current owner, or the disk note is unowned/legacy, or this
    // is an idempotent replay of the same bytes already host-owned at the same epoch
    match chat_store::load(root, chat_id) {
        Ok((_, disk)) => {
            let disk_meta = chat_store::meta_from_text(&disk)
                .map_err(|_| UNREADABLE.to_string())?
                .ok_or_else(|| UNREADABLE.to_string())?;
            if let Some(owner) = disk_meta.owner.as_deref() {
                let replay = owner == host_device
                    && disk_meta.owner_epoch == Some(epoch)
                    && disk == markdown;
                if !caller.is(owner) && !replay {
                    return refusal(root, chat_id, epoch).map(Some);
                }
            }
        }
        // a copy that is here but cannot be read is not written over
        Err(ChatStoreError::NotFound(_))
            if matches!(chat_store::find_readable(root, chat_id), Ok(None)) => {}
        Err(_) => return Err(UNREADABLE.to_string()),
    }
    match chat_store::adopt_owned_handoff(root, chat_id, host_device, markdown, epoch, on_write) {
        Ok(_) => Ok(None),
        Err(ChatStoreError::Io(_)) => Err("the chat note could not be written".to_string()),
        Err(_) => refusal(root, chat_id, epoch).map(Some),
    }
}

/// What a host answers when it cannot read its own copy: an error, so the giver keeps the chat
/// waiting and asks again. `NotTaken` would let it take back a chat that may have gone on here.
const UNREADABLE: &str = "the chat note could not be read";

/// What a refusal of a give at `epoch` says, from the copy that is here now.
fn refusal(root: &Path, chat_id: &str, epoch: u32) -> Result<GiveRefusal, String> {
    let unreadable = |_| UNREADABLE.to_string();
    if chat_store::find_readable(root, chat_id)
        .map_err(unreadable)?
        .is_none()
    {
        return Ok(GiveRefusal::NotTaken);
    }
    let (_, text) = chat_store::load(root, chat_id).map_err(unreadable)?;
    let here = chat_store::meta_from_text(&text)
        .map_err(unreadable)?
        .ok_or_else(|| UNREADABLE.to_string())?;
    let ahead = here.owner.is_some() && here.owner_epoch.is_some_and(|e| e >= epoch);
    Ok(if ahead {
        GiveRefusal::MovedOn
    } else {
        GiveRefusal::NotTaken
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::title::TitleFailure;

    struct FakeAsker(Result<String, TitleFailure>);

    impl TitleAsker for FakeAsker {
        fn ask(&self, _: Option<&str>, _: &str, _: &str) -> Result<String, TitleFailure> {
            Err(TitleFailure::Other)
        }
        fn ask_text(
            &self,
            _: Option<&str>,
            _: &str,
            _: &str,
            _: std::time::Duration,
        ) -> Result<String, TitleFailure> {
            self.0.clone()
        }
    }

    fn fixture_owned_by(owner: &str) -> (tempfile::TempDir, std::path::PathBuf, String) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let note = include_str!("../../../tests/fixtures/agent-chat-notes/basic.md");
        let meta = chat_store::meta_from_text(note).unwrap().unwrap();
        chat_store::save(&root, &meta.chat_id, note, None).unwrap();
        chat_store::claim_if_unowned(&root, &meta.chat_id, owner, 1_000, &chat_store::Quiet)
            .unwrap();
        (dir, root, meta.chat_id)
    }

    #[test]
    fn desktop_handoff_uses_the_agent_summary_when_the_asker_answers_and_replays_without_one() {
        let (_d, root, chat_id) = fixture_owned_by("desk-1");
        let long =
            "Goal\nShip the handoff.\n\nDecisions\nKeep the client notes tagged #client and \
                    review them weekly.\n\nWork done\nRead the notes and wrote the plan.\n\nFiles \
                    changed\nPlan.md\n\nOpen items\nSend it to the team.";
        let asker = FakeAsker(Ok(long.into()));
        let outcome = desktop_handoff(
            Ok(&asker),
            &root,
            &chat_id,
            "desk-1",
            Some("Desk".into()),
            "host-1",
            2_000,
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(outcome.source, HandoffSource::Agent);

        let (_d2, root2, chat2) = fixture_owned_by("desk-1");
        let replay = desktop_handoff(
            Err(Fallback::NoProgram),
            &root2,
            &chat2,
            "desk-1",
            Some("Desk".into()),
            "host-1",
            2_000,
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(replay.source, HandoffSource::Replay);
    }

    /// A give is refused with the one fact the giver needs: may it have the chat back?
    #[test]
    fn a_refused_give_says_whether_the_chat_went_on_here() {
        let given = |epoch: u32| {
            let (_d, root, chat_id) = fixture_owned_by("desk-1");
            let mut last = None;
            let mut from = "desk-1";
            let mut to = "host-1";
            for _ in 1..epoch {
                let summary = HandoffSummary::empty();
                let writes = chat_store::Quiet;
                let expected = desktop_writer(&root, &chat_id, from).unwrap();
                last = Some(
                    handoff_chat(
                        &root, &chat_id, &expected, None, to, &summary, 2_000, &writes,
                    )
                    .unwrap()
                    .markdown,
                );
                std::mem::swap(&mut from, &mut to);
            }
            (chat_id, last.unwrap())
        };
        let (chat_id, note) = given(4);
        let offer = |root: &Path, caller: &str, note: &str, epoch: u32| {
            let writes = chat_store::Quiet;
            let caller = Caller::new(caller, &[]);
            host_adopt_give(root, &chat_id, caller, "host-1", note, epoch, &writes).unwrap()
        };
        // another device owns an older copy here: not taken, and the giver still has it
        let (_d, root, _) = fixture_owned_by("desk-old");
        assert_eq!(
            offer(&root, "desk-1", &note, 4),
            Some(GiveRefusal::NotTaken)
        );
        // a note that is not what the call says
        assert_eq!(
            offer(&root, "desk-old", &note, 9),
            Some(GiveRefusal::NotTaken)
        );
        // no copy at all: taken, also a second time
        let empty = tempfile::tempdir().unwrap();
        let root = empty.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        assert_eq!(offer(&root, "desk-1", &note, 4), None);
        assert_eq!(offer(&root, "desk-1", &note, 4), None);
        // the host wrote on, then an older give arrives late
        let (_, older) = given(2);
        assert_eq!(
            offer(&root, "desk-1", &older, 2),
            Some(GiveRefusal::MovedOn)
        );
        let edited = note.replace("writer-chat-title: ", "writer-chat-title: More ");
        assert_ne!(edited, note);
        assert_eq!(
            offer(&root, "desk-1", &edited, 4),
            Some(GiveRefusal::MovedOn)
        );
    }

    /// A copy that is here but cannot be read may have gone on: the giver is never told that the
    /// chat was not taken, or it would take it back.
    #[test]
    fn a_give_over_a_copy_that_cannot_be_read_is_no_refusal() {
        use std::os::unix::fs::PermissionsExt;
        let (_d, root, chat_id) = fixture_owned_by("desk-1");
        let given = desktop_handoff(
            Err(Fallback::NoProgram),
            &root,
            &chat_id,
            "desk-1",
            None,
            "host-1",
            2_000,
            &chat_store::Quiet,
        )
        .unwrap();
        let path = chat_store::find(&root, &chat_id).unwrap().unwrap();
        let mode = |mode| {
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let offer = || {
            chat_store::forget_location(&root, &chat_id);
            let writes = chat_store::Quiet;
            let caller = Caller::new("desk-1", &[]);
            host_adopt_give(
                &root,
                &chat_id,
                caller,
                "host-1",
                &given.markdown,
                given.epoch,
                &writes,
            )
        };
        mode(0o000);
        if std::fs::read(&path).is_ok() {
            return; // root reads everything
        }
        let answer = offer();
        let direct = refusal(&root, &chat_id, given.epoch);
        mode(0o644);
        assert_eq!(answer, Err(UNREADABLE.to_string()));
        assert_eq!(direct, Err(UNREADABLE.to_string()));
        let kept = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
        assert_eq!(kept, 1, "no second copy is written beside it");
        assert_eq!(
            offer(),
            Ok(None),
            "the same note again, once it can be read"
        );
    }

    /// A host whose vault is on an unplugged disk takes no chat: it would be hidden when the disk is
    /// back, and nobody would have it. The giver keeps it waiting and offers it again.
    #[test]
    fn a_give_to_a_vault_that_is_away_is_no_answer_until_it_is_back() {
        // a chat of no project: one whose project folder is missing is refused anyway
        let loose = include_str!("../../../tests/fixtures/agent-chat-notes/basic.md")
            .replace("writer-chat-project-path: Projects/Demo\n", "");
        let chat_id = chat_store::meta_from_text(&loose).unwrap().unwrap().chat_id;
        let giver = tempfile::tempdir().unwrap();
        let giver = giver.path().canonicalize().unwrap();
        chat_store::save(&giver, &chat_id, &loose, None).unwrap();
        chat_store::claim_if_unowned(&giver, &chat_id, "desk-1", 1_000, &chat_store::Quiet)
            .unwrap();
        let given = desktop_handoff(
            Err(Fallback::NoProgram),
            &giver,
            &chat_id,
            "desk-1",
            None,
            "host-1",
            2_000,
            &chat_store::Quiet,
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("vault");
        std::fs::create_dir(&root).unwrap();
        let seen = "aaaaaaaa-0000-4000-8000-000000000003";
        let text = format!(
            "---\nwriter-chat-id: {seen}\nwriter-chat-created: 1\nwriter-chat-updated: 1\n---\n"
        );
        chat_store::save(&root, seen, &text, None).unwrap();
        let offer = || {
            let caller = Caller::new("desk-1", &[]);
            let (note, epoch) = (&given.markdown, given.epoch);
            let writes = chat_store::Quiet;
            host_adopt_give(&root, &chat_id, caller, "host-1", note, epoch, &writes)
        };
        let away = root.with_extension("unplugged");
        std::fs::rename(&root, &away).unwrap();
        assert!(offer().is_err());
        std::fs::create_dir(&root).unwrap();
        assert!(offer().is_err());
        std::fs::remove_dir(&root).expect("nothing was written in the mount point");
        std::fs::rename(&away, &root).unwrap();
        assert_eq!(offer(), Ok(None));
    }

    #[test]
    fn a_repeated_take_by_the_same_device_returns_the_same_note() {
        let (_d, root, chat_id) = fixture_owned_by("host-1");
        let take = |device: &str| {
            let guard = begin_take(&root, &chat_id, "req");
            host_take_over(
                None,
                None,
                &root,
                &chat_id,
                "host-1",
                Some("Host"),
                Caller::new(device, &[]),
                &guard.cancel_token(),
                2_000,
                &chat_store::Quiet,
            )
        };
        let first = take("desk-1").unwrap();
        // the reply was lost: the desktop asks again
        assert!(matches!(take("desk-2"), Err(TakeOverError::NotOwned)));
        let again = take("desk-1").expect("the same device gets the same answer");
        assert_eq!((again.markdown, again.epoch), (first.markdown, first.epoch));
    }

    #[test]
    fn a_handoff_refuses_a_note_that_changed_hands_during_the_summary() {
        // what `host_take_over` does after the summary, when a sync replaced the note meanwhile
        let (_d, root, chat_id) = fixture_owned_by("other-device");
        for (owner, epoch) in [("host-1", 1), ("other-device", 0)] {
            let got = handoff_chat(
                &root,
                &chat_id,
                &ExpectedWriter::at(Some(owner.into()), Some(epoch)),
                None,
                "desk-1",
                &HandoffSummary::empty(),
                2_000,
                &chat_store::Quiet,
            );
            assert!(
                matches!(got, Err(ChatStoreError::OwnershipChanged { .. })),
                "{got:?}"
            );
        }
        let expected = desktop_writer(&root, &chat_id, "other-device").unwrap();
        assert!(desktop_writer(&root, &chat_id, "host-1").is_err());
        assert_eq!(
            (expected.owner.as_deref(), expected.epoch),
            (Some("other-device"), Some(1))
        );
    }

    #[test]
    fn a_take_dropped_at_its_deadline_never_commits_and_a_repeat_does_not_hide_it() {
        let (_d, root, chat_id) = fixture_owned_by("host-1");
        let guard = begin_take(&root, &chat_id, "req");
        let _repeat = begin_take(&root, &chat_id, "req");
        assert!(cancel_take(&root, &chat_id, "req"));
        assert!(
            guard.cancel_token().is_cancelled(),
            "the running one is reached"
        );

        let guard = begin_take(&root, &chat_id, "late");
        let cancel = guard.cancel_token();
        drop(cancel.on_drop());
        let committed = cancel.commit(|| ());
        assert!(matches!(committed, Err(TakeOverError::Cancelled)));

        // past the write the drop changes nothing
        let guard = begin_take(&root, &chat_id, "done");
        let cancel = guard.cancel_token();
        let on_deadline = cancel.on_drop();
        assert!(cancel.commit(|| ()).is_ok());
        drop(on_deadline);
        assert!(!cancel.cancel());
    }
}
