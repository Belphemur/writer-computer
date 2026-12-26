//! Ownership handoff orchestration (`SPECs/server-mode-spec.md` §3.3, §4.5): one place that
//! summarizes a chat and moves its ownership. Reuses `chat_store::handoff`,
//! `chat_store::adopt_owned_handoff`, `branch::summarize` and the existing one-shot `TitleAsker`;
//! nothing here opens a session or writes a note outside the store's fenced functions.

use super::branch::{self, BranchError, Fallback, SummarySource};
use super::branch_notes;
use super::chat_store::{
    self, ChatStoreError, ExpectedWriter, HandoffComment, HandoffSource, OnWrite,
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
pub fn begin_take(root: &Path, chat_id: &str, request_id: &str) -> TakeGuard {
    let key = take_key(root, chat_id, request_id);
    let slot = Arc::new(TakeSlot {
        state: Mutex::new(TakeState::Running),
        cv: Condvar::new(),
    });
    takes()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key.clone(), Arc::clone(&slot));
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
    let Some(slot) = slot else {
        return false;
    };
    let mut state = slot.state.lock().unwrap_or_else(|e| e.into_inner());
    match *state {
        TakeState::Running | TakeState::Cancelled => {
            *state = TakeState::Cancelled;
            slot.cv.notify_all();
            true
        }
        TakeState::Committing | TakeState::Done => false,
    }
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
/// keys and append the handoff comment. The caller has already quiesced the chat.
#[allow(clippy::too_many_arguments)]
pub fn handoff_chat(
    root: &Path,
    chat_id: &str,
    from_device: &str,
    from_name: Option<String>,
    to_device: &str,
    summary: &HandoffSummary,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, ChatStoreError> {
    let (_, markdown) = chat_store::load(root, chat_id)?;
    let meta = chat_store::meta_from_text(&markdown)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
    let expected = ExpectedWriter::from_meta(&meta);
    let comment = HandoffComment {
        from: from_device.to_string(),
        from_name,
        to: to_device.to_string(),
        epoch: 0,
        at: 0,
        source: summary.source,
        reason: summary.reason.clone(),
        summary: summary.text.clone(),
    };
    let (markdown, epoch) =
        chat_store::handoff(root, chat_id, &expected, to_device, comment, now, on_write)?;
    Ok(HandoffOutcome {
        markdown,
        epoch,
        source: summary.source,
    })
}

/// The host takes ownership from a requesting paired desktop: validates host ownership, asks the
/// host's own agent for a summary (falling back to the replay), writes the fenced handoff and
/// closes the chat's host session before answering. `sessions` is `None` when no host agent has
/// started; the replay summary stands in and there is no session to close.
#[allow(clippy::too_many_arguments)]
pub fn host_take_over(
    host: Option<&dyn Host>,
    sessions: Option<&AgentSessions>,
    root: &Path,
    chat_id: &str,
    host_device: &str,
    host_name: Option<&str>,
    requester_device: &str,
    cancel: &TakeCancel,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, TakeOverError> {
    if cancel.is_cancelled() {
        return Err(TakeOverError::Cancelled);
    }
    let _gate = match sessions {
        Some(s) => match s.begin_handoff(chat_id) {
            Some(g) => Some(g),
            None => return Err(TakeOverError::Conflict),
        },
        None => None,
    };
    if cancel.is_cancelled() {
        return Err(TakeOverError::Cancelled);
    }
    // a handoff must read the host note writer's finished turn, not its debounced disk copy
    if let Some(host) = host {
        crate::features::flush_host_chat(host, chat_id);
    }
    let (_, markdown) = chat_store::load(root, chat_id).map_err(TakeOverError::Store)?;
    let meta = chat_store::meta_from_text(&markdown)
        .map_err(|_| TakeOverError::NotOwned)?
        .ok_or(TakeOverError::NotOwned)?;
    if meta.owner.as_deref() != Some(host_device) {
        return Err(TakeOverError::NotOwned);
    }
    if let Some(s) = sessions {
        let _ = s.cancel(crate::serve::SERVE_LABEL, chat_id);
    }
    if cancel.is_cancelled() {
        return Err(TakeOverError::Cancelled);
    }
    let summary =
        summarize_host_chat(host, sessions, root, chat_id).map_err(TakeOverError::SummaryFailed)?;
    if cancel.is_cancelled() {
        return Err(TakeOverError::Cancelled);
    }
    // the ownership write is the point of no return: a cancel acknowledged before this is
    // committed aborts here with the owner/epoch and session untouched
    let outcome = cancel
        .commit(|| {
            handoff_chat(
                root,
                chat_id,
                host_device,
                host_name.map(str::to_string),
                requester_device,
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
    Ok(outcome)
}

/// Why a host take-over failed.
#[derive(Debug)]
pub enum TakeOverError {
    NotOwned,
    /// Another handoff already holds the chat's per-chat gate (spec §3.3 step 2).
    Conflict,
    /// The requester cancelled before the handoff write: ownership and session are unchanged.
    Cancelled,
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
    check_desktop_owner(root, chat_id, from_device)?;
    let summary = summarize_handoff(root, chat_id, asker)?;
    write_desktop_handoff(
        &summary,
        root,
        chat_id,
        from_device,
        from_name,
        to_device,
        now,
        on_write,
    )
}

/// The desktop handoff with a summary already produced by [`summarize_chat`] (the production path
/// builds the chat backend's asker; tests pass a fake asker through [`desktop_handoff`]).
#[allow(clippy::too_many_arguments)]
pub fn desktop_handoff_with_summary(
    summary: &HandoffSummary,
    root: &Path,
    chat_id: &str,
    from_device: &str,
    from_name: Option<String>,
    to_device: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, String> {
    check_desktop_owner(root, chat_id, from_device)?;
    write_desktop_handoff(
        summary,
        root,
        chat_id,
        from_device,
        from_name,
        to_device,
        now,
        on_write,
    )
}

fn check_desktop_owner(root: &Path, chat_id: &str, from_device: &str) -> Result<(), String> {
    let (_, markdown) = chat_store::load(root, chat_id).map_err(|e| handoff_error_text(&e))?;
    let meta = chat_store::meta_from_text(&markdown)
        .map_err(|_| "the chat note could not be read".to_string())?
        .ok_or_else(|| "not a chat note".to_string())?;
    if chat_store::owner_allows(&meta, Some(from_device)).is_err() {
        return Err("chat is not owned by this device".to_string());
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_desktop_handoff(
    summary: &HandoffSummary,
    root: &Path,
    chat_id: &str,
    from_device: &str,
    from_name: Option<String>,
    to_device: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<HandoffOutcome, String> {
    handoff_chat(
        root,
        chat_id,
        from_device,
        from_name,
        to_device,
        summary,
        now,
        on_write,
    )
    .map_err(|e| handoff_error_text(&e))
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
    caller_device: &str,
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
                .map_err(|_| "the chat note could not be read".to_string())?
                .ok_or_else(|| "the chat note could not be read".to_string())?;
            if let Some(owner) = disk_meta.owner.as_deref() {
                let replay = owner == host_device
                    && disk_meta.owner_epoch == Some(epoch)
                    && disk == markdown;
                if owner != caller_device && !replay {
                    return Ok(Some(refusal(root, chat_id, epoch)));
                }
            }
        }
        Err(ChatStoreError::NotFound(_)) => {}
        Err(_) => return Err("the chat note could not be read".to_string()),
    }
    match chat_store::adopt_owned_handoff(root, chat_id, host_device, markdown, epoch, on_write) {
        Ok(_) => Ok(None),
        Err(ChatStoreError::Io(_)) => Err("the chat note could not be written".to_string()),
        Err(_) => Ok(Some(refusal(root, chat_id, epoch))),
    }
}

/// What a refusal of a give at `epoch` says, from the copy that is here now.
fn refusal(root: &Path, chat_id: &str, epoch: u32) -> GiveRefusal {
    let here = chat_store::load(root, chat_id)
        .ok()
        .and_then(|(_, text)| chat_store::meta_from_text(&text).ok().flatten());
    match here {
        Some(m) if m.owner.is_some() && m.owner_epoch.is_some_and(|e| e >= epoch) => {
            GiveRefusal::MovedOn
        }
        _ => GiveRefusal::NotTaken,
    }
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
                last = Some(
                    handoff_chat(&root, &chat_id, from, None, to, &summary, 2_000, &writes)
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
}
