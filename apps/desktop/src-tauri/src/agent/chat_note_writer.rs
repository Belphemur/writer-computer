//! The host's chat-note writer (spec `SPECs/server-mode-spec.md` 3.5): one serialised, debounced
//! writer per chat, mirroring `chat-saver.ts`. It owns the in-memory `NoteState`, folds events and
//! accepted sends/steers through `chat_fold`, writes through `chat_store::save_with` with the
//! chat's `(owner, epoch)` expectation and the caller's own-write marks. No Tauri types, no clock
//! of its own beyond the injected clock; never logs note contents.

use super::chat_fold::{self, BuildChat, NoteState, SentMessage};
use super::chat_store::{self, ChatStoreError, ExpectedWriter, Whereabouts, Writes};
use super::events::AgentEvent;
use super::ports::ChatSessionInfo;
use crate::features::scope::Spawner;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// The own-write marks for one window label (the app supplies its `WorkspaceState` marks).
pub type WritesFor = Arc<dyn Fn(&str) -> Arc<dyn Writes + Send + Sync> + Send + Sync>;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Told when a chat stops being saved (the error) and when it is saved again (`None`): once per
/// change, never once per retry. Called with no lock of the writer held.
pub type SaveReport = Arc<dyn Fn(&str, Option<&ChatStoreError>) + Send + Sync>;

/// Failed writes in a row before a chat counts as not being saved (under a second of retries: a
/// file a sync holds for a moment is no news).
const REPORT_AFTER: u32 = 5;
/// Failed writes in a row before a note that is gone counts as deleted while its chat is open (a
/// checkout or a sync can remove a file for a moment).
const GONE_AFTER: u32 = 8;

/// Can no retry change this refusal? The note belongs to another device, or a note that existed
/// (its slot expects an owner) is gone: it was deleted (`chat_store::confirm_gone`: a vault that is
/// away is an `Io` error, retried), and the writer never re-creates it. A chat being closed does
/// not wait for the file to come back.
fn is_final(err: &ChatStoreError, expects_owner: bool, failures: u32, closing: bool) -> bool {
    match err {
        ChatStoreError::OwnershipChanged { .. } => true,
        ChatStoreError::NotFound(_) => expects_owner && (closing || failures >= GONE_AFTER),
        ChatStoreError::Invalid(_) | ChatStoreError::Io(_) => false,
    }
}

/// How long a write that failed `failures` times in a row waits. A vault that cannot be read can be
/// away for hours, and each try looks through all of it.
fn retry_after(err: &ChatStoreError, failures: u32) -> Duration {
    let longest = if err.save_reason() == chat_store::VAULT_UNREADABLE {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(2)
    };
    Duration::from_millis(50)
        .saturating_mul(1u32 << failures.saturating_sub(1).min(10))
        .min(longest)
}

/// One slot's lifecycle under the writer mutex: `Replacing` and `Closing` refuse new updates
/// while a flush runs, so no accepted change can land between a flush and the slot's
/// replacement or removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Open,
    Replacing,
    Closing,
}

struct Slot {
    note: NoteState,
    chat: BuildChat,
    chosen_model: Option<Option<String>>,
    owner: Option<String>,
    epoch: Option<u32>,
    label: String,
    state: SlotState,
    dirty: bool,
    writing: bool,
    due: Option<Instant>,
    last_error: Option<ChatStoreError>,
    /// Consecutive failed writes (bounded retry back-off); reset on success.
    failures: u32,
    /// Writes that ended, failed or not: what a flush waits on.
    ended: u64,
}

struct Inner {
    slots: HashMap<String, Slot>,
    /// `OwnershipChanged` refusals of slots dropped for a foreign device: readable through
    /// [`ChatNoteWriter::last_error`] after the slot is gone.
    errors: HashMap<String, ChatStoreError>,
    /// The chats reported as not being saved ([`SaveReport`]) with the error; outlives a slot, so a
    /// chat opened again is reported as saved again.
    unsaved: HashMap<String, ChatStoreError>,
    stop: bool,
    worker_done: bool,
}

struct Shared {
    root: PathBuf,
    delay: Duration,
    clock: Clock,
    writes_for: WritesFor,
    /// This process's device id (spec 3.1): a write to a note owned by another device refuses.
    device: Option<String>,
    report: Mutex<Option<SaveReport>>,
    /// Held while a chat's state is read or changed and told, so what is told last is what is so.
    telling: Mutex<()>,
    inner: Mutex<Inner>,
    cv: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn telling(&self) -> std::sync::MutexGuard<'_, ()> {
        self.telling.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Tell the change of a chat between saved and not saved, once (`failed`: the error).
    fn report(&self, chat_id: &str, failed: Option<&ChatStoreError>) {
        let _one = self.telling();
        let changed = {
            let mut g = self.lock();
            match failed {
                Some(e) => g.unsaved.insert(chat_id.to_string(), e.clone()).is_none(),
                None => g.unsaved.remove(chat_id).is_some(),
            }
        };
        if changed {
            self.tell(chat_id, failed);
        }
    }

    fn tell(&self, chat_id: &str, failed: Option<&ChatStoreError>) {
        let report = self
            .report
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(report) = report {
            report(chat_id, failed);
        }
    }
}

/// The host's serialised, debounced chat-note writer. One worker thread serves every chat; one
/// chat's writes never overlap, and a change during a write schedules exactly one follow-up write.
pub struct ChatNoteWriter {
    shared: Arc<Shared>,
}

impl ChatNoteWriter {
    /// Create the writer (and its one worker thread) for a vault root, as `device` (spec 3.1):
    /// a write to a note owned by another device refuses instead of writing into it.
    pub fn new(
        root: PathBuf,
        delay: Duration,
        writes_for: WritesFor,
        device: Option<String>,
    ) -> Self {
        Self::with_clock(
            root,
            delay,
            writes_for,
            Arc::new(chat_store::now_ms),
            device,
        )
    }

    /// [`Self::new`] with an injected clock (tests).
    pub fn with_clock(
        root: PathBuf,
        delay: Duration,
        writes_for: WritesFor,
        clock: Clock,
        device: Option<String>,
    ) -> Self {
        Self::with_spawner(Spawner::detached(), root, delay, writes_for, clock, device)
    }

    /// [`Self::with_clock`] on a feature scope's spawner (the host's scope owns the worker thread).
    pub fn with_spawner(
        spawner: Spawner,
        root: PathBuf,
        delay: Duration,
        writes_for: WritesFor,
        clock: Clock,
        device: Option<String>,
    ) -> Self {
        let shared = Arc::new(Shared {
            root,
            delay,
            clock,
            writes_for,
            device,
            report: Mutex::new(None),
            telling: Mutex::new(()),
            inner: Mutex::new(Inner {
                slots: HashMap::new(),
                errors: HashMap::new(),
                unsaved: HashMap::new(),
                stop: false,
                worker_done: false,
            }),
            cv: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        if let Err(e) = spawner.spawn("agent-chat-note-writer", move |_| worker(worker_shared)) {
            log::warn!(target: "agent", "agent: chat note writer thread did not start ({})", e.kind());
            shared.lock().worker_done = true;
        }
        Self { shared }
    }

    /// Who is told that a chat is not being saved, and that it is again.
    pub fn set_report(&self, report: SaveReport) {
        *self.shared.report.lock().unwrap_or_else(|e| e.into_inner()) = Some(report);
    }

    /// Say again that `chat_id` is not being saved, when it is not: for a listener that came after
    /// the change was told.
    pub fn repeat_unsaved(&self, chat_id: &str) {
        let _one = self.shared.telling();
        let unsaved = self.shared.lock().unsaved.get(chat_id).cloned();
        if let Some(e) = unsaved {
            self.shared.tell(chat_id, Some(&e));
        }
    }

    /// The caller has text of `chat_id` this writer cannot take (its note could not be opened):
    /// reported like a write that keeps failing, and cleared by the chat's next good write.
    pub fn cannot_save(&self, chat_id: &str, err: &ChatStoreError) {
        log::warn!(target: "agent", "agent: chat note not saved ({})", err.save_reason());
        self.shared.report(chat_id, Some(err));
    }

    /// Register (or replace) a chat's in-memory state. The first write comes after a send, a
    /// turn end, a session change or `system/init`. `false`: shutdown has begun, so the slot was
    /// not opened (an update is never accepted and then silently dropped).
    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &self,
        chat_id: &str,
        label: &str,
        chat: BuildChat,
        note: NoteState,
        owner: Option<String>,
        epoch: Option<u32>,
    ) -> bool {
        let mut g = self.shared.lock();
        if g.stop || g.worker_done {
            return false;
        }
        let exists = if let Some(slot) = g.slots.get_mut(chat_id) {
            // refuse new updates while the old slot flushes, so none can land after the flush
            // returns and before this call replaces the slot
            slot.state = SlotState::Replacing;
            true
        } else {
            false
        };
        drop(g);
        if exists {
            // a pending write of the slot being replaced lands first: dropping it would lose it
            let _ = self.flush(chat_id);
        }
        let mut g = self.shared.lock();
        if g.stop || g.worker_done {
            return false;
        }
        g.errors.remove(chat_id);
        g.slots.insert(
            chat_id.to_string(),
            Slot {
                note,
                chat,
                chosen_model: None,
                owner,
                epoch,
                label: label.to_string(),
                state: SlotState::Open,
                dirty: false,
                writing: false,
                due: None,
                last_error: None,
                failures: 0,
                ended: 0,
            },
        );
        self.shared.cv.notify_all();
        true
    }

    /// Flush any pending write and drop the chat's in-memory state (the host closes a chat's
    /// session or deletes it): the slot no longer grows the map or takes part in worker wakes.
    /// Returns the last write error (kept in `errors` after the slot is gone).
    pub fn close(&self, chat_id: &str) -> Option<ChatStoreError> {
        {
            let mut g = self.shared.lock();
            if g.stop || g.worker_done {
                return g.errors.get(chat_id).cloned();
            }
            let Some(slot) = g.slots.get_mut(chat_id) else {
                return g.errors.get(chat_id).cloned();
            };
            // refuse new updates while the pending write flushes and the slot leaves
            slot.state = SlotState::Closing;
        }
        let err = self.flush(chat_id);
        let mut g = self.shared.lock();
        let expects_owner = g.slots.get(chat_id).is_some_and(|s| s.owner.is_some());
        if err
            .as_ref()
            .is_none_or(|e| is_final(e, expects_owner, 0, true))
        {
            g.unsaved.remove(chat_id);
            if g.slots
                .get(chat_id)
                .is_some_and(|s| s.state == SlotState::Closing)
            {
                g.slots.remove(chat_id);
            }
        } else if let Some(slot) = g.slots.get_mut(chat_id) {
            // a transient write failure keeps the dirty slot (with its backoff) so a later
            // flush or shutdown retries the pending note content instead of losing it
            if slot.state == SlotState::Closing {
                slot.state = SlotState::Open;
            }
            slot.dirty = true;
        }
        if let Some(e) = &err {
            g.errors.insert(chat_id.to_string(), e.clone());
        }
        self.shared.cv.notify_all();
        err
    }

    /// The last failed save of a chat, when it has one not yet superseded by a successful write.
    pub fn last_error(&self, chat_id: &str) -> Option<ChatStoreError> {
        let g = self.shared.lock();
        g.slots
            .get(chat_id)
            .and_then(|s| s.last_error.clone())
            .or_else(|| g.errors.get(chat_id).cloned())
    }

    /// Set the chosen model (the composer's or `/model`'s choice) for a chat's next writes and
    /// schedule the debounced write that persists it.
    pub fn set_chosen_model(&self, chat_id: &str, chosen_model: Option<Option<String>>) {
        let mut g = self.shared.lock();
        if g.stop || g.worker_done {
            return;
        }
        let Some(slot) = g.slots.get_mut(chat_id) else {
            return;
        };
        if slot.state != SlotState::Open || slot.chosen_model == chosen_model {
            return;
        }
        slot.chosen_model = chosen_model;
        slot.dirty = true;
        slot.due = Some(Instant::now() + self.shared.delay);
        self.shared.cv.notify_all();
    }

    /// Record an accepted send: the note has the message at once (marked unsent) and a write is
    /// scheduled after the debounce. `false`: the chat is closing or being replaced, so the
    /// message was refused and nothing changed.
    pub fn send(&self, chat_id: &str, msg: &SentMessage) -> bool {
        self.update(chat_id, |note| chat_fold::record_send(note, msg), true)
    }

    /// Record an accepted steer: it joins the note after the running turn's assistant message.
    pub fn steer(&self, chat_id: &str, msg: &SentMessage) -> bool {
        self.update(chat_id, |note| chat_fold::record_steer(note, msg), true)
    }

    /// The backend took the message: its `unsent` mark clears.
    pub fn mark_delivered(&self, chat_id: &str, message_id: &str) -> bool {
        let id = message_id.to_string();
        self.update(chat_id, |note| chat_fold::mark_delivered(note, &id), true)
    }

    /// The message never went out: it leaves the note.
    pub fn unrecord_send(&self, chat_id: &str, message_id: &str) -> bool {
        let id = message_id.to_string();
        self.update(chat_id, |note| chat_fold::unrecord_send(note, &id), true)
    }

    /// The turn of a message that was never taken leaves the note: the message is on its way again.
    pub fn forget_unsent(&self, chat_id: &str, message_id: &str) -> bool {
        let id = message_id.to_string();
        self.update(chat_id, |note| chat_fold::forget_unsent(note, &id), true)
    }

    /// One backend event. Streaming deltas do not schedule a write; `turn-finished`, session
    /// changes and `system/init` do. `false`: the slot is missing, closing or being replaced.
    pub fn event(
        &self,
        chat_id: &str,
        event: &AgentEvent,
        now: i64,
        lines: Option<chat_fold::LineLookup<'_>>,
    ) -> bool {
        let mut g = self.shared.lock();
        if g.stop || g.worker_done {
            return false;
        }
        let Some(slot) = g.slots.get_mut(chat_id) else {
            return false;
        };
        if slot.state != SlotState::Open {
            return false;
        }
        // only the session-start arm needs the pre-event facts; the streaming delta path copies
        // nothing out of the note
        let before_session = match event {
            AgentEvent::SessionStarted { .. } => Some((
                slot.note.handoff.is_some(),
                slot.note.meta.session_id.clone(),
                slot.note.meta.cli_version.clone(),
                slot.note.meta.model.clone(),
            )),
            _ => None,
        };
        // a resolved `message-received` appends the user message (the TS store schedules a
        // save for it too); an unresolved one changed nothing
        let resolved_receipt = matches!(
            event,
            AgentEvent::MessageReceived { message_id }
                if lines.is_some_and(|f| f(message_id).is_some())
        );
        let note = std::mem::take(&mut slot.note);
        let res = chat_fold::record_events(note, std::slice::from_ref(event), now, lines);
        let mut next = res.note;
        let mut dirty = res.finished || resolved_receipt;
        if let AgentEvent::SessionStarted {
            session_id,
            cli_version,
            model,
            ..
        } = event
        {
            let info = ChatSessionInfo {
                chat_id: chat_id.to_string(),
                session_id: session_id.clone(),
                cli_version: cli_version.clone(),
                model: model.clone(),
            };
            slot.chat.session = Some(chat_fold::SessionFacts {
                session_id: session_id.clone(),
                cli_version: cli_version.clone(),
                model: model.clone(),
            });
            next = chat_fold::apply_session_started(next, &info);
            let (had_handoff, had_session, had_cli, had_model) =
                before_session.expect("captured for session-started events");
            let changed = had_handoff
                || had_session.as_deref() != Some(session_id.as_str())
                || had_cli.as_deref() != cli_version.as_deref()
                || (model.is_some() && had_model.as_deref() != model.as_deref());
            if changed {
                dirty = true;
            }
        }
        slot.note = next;
        if dirty {
            slot.dirty = true;
            slot.due = Some(Instant::now() + self.shared.delay);
            self.shared.cv.notify_all();
        }
        true
    }

    /// A snapshot of a chat's in-memory note state (tests and callers that inspect it).
    pub fn note(&self, chat_id: &str) -> Option<NoteState> {
        self.shared
            .lock()
            .slots
            .get(chat_id)
            .map(|s| s.note.clone())
    }

    fn update(&self, chat_id: &str, f: impl FnOnce(NoteState) -> NoteState, dirty: bool) -> bool {
        let mut g = self.shared.lock();
        // shutdown began: never accept an update whose write can no longer run
        if g.stop || g.worker_done {
            return false;
        }
        let Some(slot) = g.slots.get_mut(chat_id) else {
            return false;
        };
        if slot.state != SlotState::Open {
            return false;
        }
        let note = std::mem::take(&mut slot.note);
        slot.note = f(note);
        if dirty {
            slot.dirty = true;
            slot.due = Some(Instant::now() + self.shared.delay);
            self.shared.cv.notify_all();
        }
        true
    }

    /// Write now (ignoring the debounce) and wait until everything the chat held when this was
    /// called is on disk. `Some`: it is not, with the error of the write this call forced (never
    /// an older one; also kept in `errors`), or because the worker is gone. A chat with nothing in
    /// memory has nothing to lose: `None`, unless it was reported as not being saved
    /// ([`Self::cannot_save`]), which is its error until a write succeeds.
    pub fn flush(&self, chat_id: &str) -> Option<ChatStoreError> {
        let mut g = self.shared.lock();
        // the write that carries what is held now: the next one to end, or the one after it when
        // one is already on its way with an older text
        let goal = {
            let Some(slot) = g.slots.get(chat_id) else {
                return g.unsaved.get(chat_id).cloned();
            };
            slot.ended + 1 + u64::from(slot.writing && slot.dirty)
        };
        loop {
            let gone = g.stop || g.worker_done;
            let Some(slot) = g.slots.get_mut(chat_id) else {
                // the write was refused for good and took the slot with it
                return g.errors.get(chat_id).cloned();
            };
            if !slot.dirty && !slot.writing {
                return slot.last_error.clone();
            }
            if slot.ended >= goal {
                // done, or a forced write that failed: the slot stays dirty with its backoff and
                // a later flush retries (never spin on a persistent failure)
                return slot.last_error.clone();
            }
            if gone {
                return Some(slot.last_error.clone().unwrap_or_else(|| {
                    ChatStoreError::Io("the chat note writer has stopped".into())
                }));
            }
            let now = Instant::now();
            if !slot.writing && slot.due.is_none_or(|due| due > now) {
                slot.due = Some(now);
                self.shared.cv.notify_all();
            }
            g = self.shared.cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Flush every chat (shutdown, tests).
    pub fn flush_all(&self) {
        let ids: Vec<String> = self.shared.lock().slots.keys().cloned().collect();
        for id in ids {
            let _ = self.flush(&id);
        }
    }

    /// Flush everything, stop the worker thread and join it. A slot whose write keeps failing
    /// stays dirty for the next start; stop never waits on it (`flush_all` already made its one
    /// attempt), and the join has a bounded backstop.
    pub fn shutdown(&self) {
        let worker_alive = !self.shared.lock().worker_done;
        if worker_alive {
            self.flush_all();
        }
        {
            let mut g = self.shared.lock();
            g.stop = true;
        }
        self.shared.cv.notify_all();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut g = self.shared.lock();
        while !g.worker_done {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                log::warn!(target: "agent", "agent: chat note writer worker did not stop in time");
                break;
            }
            let (next, _) = self
                .shared
                .cv
                .wait_timeout(g, left)
                .unwrap_or_else(|e| e.into_inner());
            g = next;
        }
    }
}

impl Drop for ChatNoteWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct SaveJob {
    chat_id: String,
    label: String,
    expected: ExpectedWriter,
    markdown: String,
    title_hint: String,
}

/// Sets `worker_done` and clears every slot's `writing` flag if the worker thread unwinds, so
/// `flush`/`close`/`shutdown` never wait forever after a panic.
struct WorkerGuard(Arc<Shared>);

impl Drop for WorkerGuard {
    fn drop(&mut self) {
        let mut g = self.0.lock();
        g.worker_done = true;
        for slot in g.slots.values_mut() {
            slot.writing = false;
        }
        self.0.cv.notify_all();
    }
}

fn write_note(shared: &Shared, job: &SaveJob) -> Result<(), ChatStoreError> {
    let writes = (shared.writes_for)(&job.label);
    let marks: &dyn Writes = writes.as_ref();
    let existed = job.expected.owner.is_some();
    if existed {
        // one look through the vault says it all, also why there is no note to write to
        match chat_store::whereabouts(&shared.root, &[&job.chat_id]).remove(0) {
            Whereabouts::At(_) => {}
            Whereabouts::Gone => {
                return Err(ChatStoreError::NotFound(
                    "the chat note was deleted".to_string(),
                ))
            }
            Whereabouts::Unknown(e) => return Err(e),
        }
    }
    chat_store::check_device_owner(&shared.root, &job.chat_id, shared.device.as_deref())
        .and_then(|()| {
            chat_store::save_with(
                &shared.root,
                &job.chat_id,
                &job.markdown,
                Some(job.title_hint.as_str()),
                &job.expected,
                marks,
            )
        })
        .map(drop)
        .map_err(|e| match existed {
            // it went away since the look
            true => chat_store::confirm_gone(&shared.root, &job.chat_id, e),
            false => e,
        })
}

fn worker(shared: Arc<Shared>) {
    let _guard = WorkerGuard(Arc::clone(&shared));
    loop {
        let job = {
            let mut g = shared.lock();
            loop {
                if g.stop && g.slots.values().all(|s| !s.writing) {
                    g.worker_done = true;
                    shared.cv.notify_all();
                    return;
                }
                let now = Instant::now();
                let due = g
                    .slots
                    .iter()
                    .filter(|(_, s)| s.dirty && !s.writing)
                    .filter_map(|(id, s)| s.due.map(|d| (d, id.clone())))
                    .min_by_key(|(d, _)| *d);
                match due {
                    Some((when, id)) if when <= now => {
                        let slot = g.slots.get_mut(&id).expect("slot exists");
                        let built = chat_fold::build_note(
                            &slot.chat,
                            &slot.note,
                            (shared.clock)(),
                            slot.chosen_model.clone(),
                        );
                        let job = SaveJob {
                            chat_id: id,
                            label: slot.label.clone(),
                            expected: ExpectedWriter::at(slot.owner.clone(), slot.epoch),
                            markdown: built.markdown,
                            title_hint: built.title_hint,
                        };
                        slot.dirty = false;
                        slot.due = None;
                        slot.writing = true;
                        break Some(job);
                    }
                    Some((when, _)) => {
                        let (g2, _) = shared
                            .cv
                            .wait_timeout(g, when.saturating_duration_since(now))
                            .unwrap_or_else(|e| e.into_inner());
                        g = g2;
                    }
                    None => {
                        g = shared.cv.wait(g).unwrap_or_else(|e| e.into_inner());
                    }
                }
            }
        };
        if let Some(job) = job {
            // a panicking write becomes a failed write, not a dead worker leaving `writing` true
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                write_note(&shared, &job)
            }))
            .unwrap_or_else(|_| {
                log::error!(target: "agent", "agent: chat note write panicked");
                Err(ChatStoreError::Io("the chat note write panicked".into()))
            });
            // what the change of state is, told once the lock is released
            let mut told: Option<Option<ChatStoreError>> = None;
            let mut g = shared.lock();
            let refused = matches!(&result, Err(ChatStoreError::OwnershipChanged { .. }));
            let err = result.err();
            if let Some(reason) = err.as_ref().map(ChatStoreError::save_reason) {
                let before = g
                    .slots
                    .get(&job.chat_id)
                    .and_then(|s| s.last_error.as_ref());
                // the retries of one failure are one line
                if before.map(ChatStoreError::save_reason) != Some(reason) {
                    log::warn!(target: "agent", "agent: chat note write failed ({reason})");
                }
            }
            if refused {
                // the note belongs to another device: drop the slot so nothing more lands in it
                if let Some(slot) = g.slots.get_mut(&job.chat_id) {
                    slot.writing = false;
                    slot.last_error = err.clone();
                }
                g.slots.remove(&job.chat_id);
                g.unsaved.remove(&job.chat_id);
                if let Some(e) = err {
                    g.errors.insert(job.chat_id.clone(), e);
                }
            } else {
                let mut delay = None;
                if let Some(slot) = g.slots.get_mut(&job.chat_id) {
                    slot.writing = false;
                    slot.ended += 1;
                    slot.last_error = err.clone();
                    if let Some(e) = &err {
                        slot.failures = slot.failures.saturating_add(1);
                        slot.dirty = true;
                        if slot.failures >= REPORT_AFTER {
                            told = Some(Some(e.clone()));
                        }
                        // a write no retry can change waits for the chat's next change
                        delay = (!is_final(e, slot.owner.is_some(), slot.failures, false))
                            .then(|| retry_after(e, slot.failures));
                    } else {
                        slot.failures = 0;
                        told = Some(None);
                    }
                }
                if let Some(e) = &err {
                    g.errors.insert(job.chat_id.clone(), e.clone());
                } else {
                    g.errors.remove(&job.chat_id);
                }
                if let Some(delay) = delay {
                    if let Some(slot) = g.slots.get_mut(&job.chat_id) {
                        slot.due = Some(Instant::now() + delay);
                    }
                }
            }
            shared.cv.notify_all();
            drop(g);
            if let Some(failed) = told {
                shared.report(&job.chat_id, failed.as_ref());
            }
        }
    }
}

#[cfg(test)]
#[path = "chat_note_writer_tests.rs"]
mod tests;
