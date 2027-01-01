//! The chats a headless host runs itself (`SPECs/server-mode-spec.md` §2.3, §3.5): the one start of
//! such a chat, the messages sent to it, and the note it is saved in. The `agent` feature owns one
//! [`HostChats`] on a host, beside its [`AgentSessions`], so a host chat is written whoever asked
//! for it and whatever else is switched off. The gateway is a caller: it registers what it wants to
//! hear of a chat ([`ChatSink`]) with every message it sends. Tauri-free.

use super::backend::{self, AgentModel, Backend};
use super::chat_fold::{self, BuildChat, NoteState, SentLine, SentMessage, SessionFacts};
use super::chat_note_writer::{ChatNoteWriter, WritesFor};
use super::chat_store::{self, ChatStoreError, WindowWrites, Writes};
use super::cli_launcher::{self, Launcher};
use super::events::{AgentEvent, AgentSettings, ContextRef, Effort, StartSessionRequest};
use super::files::{self, FileKind, FilePart, FileRefused, NewFile};
use super::host_settings::host_agent_settings;
use super::ports::{DesktopChats, InjectAgentsMd};
use super::project_context::{QueryHits, SourceIndex, SourceQuery};
use super::session::{validate_context, AgentSessions, SessionOrigin, Sink};
use super::start_assembly::{assemble_start, StartInput};
use crate::features::host::{host_text, Host};
use crate::features::scope::Spawner;
use crate::state::IndexRegistry;
use parking_lot::{Condvar, Mutex};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// How long a chat's note waits for more before it is written.
const NOTE_DELAY: Duration = Duration::from_millis(500);

/// What [`SendRefused::NotAccepted`] reads.
pub const NOT_ACCEPTED: &str = "the agent did not accept the message";

/// One message for a chat: what a room, a paired desktop or any other caller hands over. Not `Debug`:
/// it holds what the user wrote.
#[derive(Clone, PartialEq)]
pub struct HostMessage {
    /// A UUID, the caller's own: a repeated send is told by it ([`HostChats::send`]), so a message
    /// that is tried again on purpose, after a refusal, gets a new one.
    pub id: String,
    /// What the user wrote: what the chat's note records.
    pub text: String,
    /// What the model gets, when that is more than `text` (a pane adds what its references are).
    pub prompt: Option<String>,
    /// What the message names in the vault, attached files that are there already among it.
    pub context: Vec<ContextRef>,
    /// Files that came with it. They are checked, saved in the chat's `assets` folder and added to
    /// `context` and to the prompt's lines about files: the caller writes none of that.
    pub files: Vec<NewFile>,
}

impl HostMessage {
    /// A message of words only.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.into(),
            prompt: None,
            context: Vec::new(),
            files: Vec::new(),
        }
    }
}

/// Why [`HostChats::send`] did not deliver. `Display` is what the user can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendRefused {
    /// A file of it is not taken: the note does not have the message, and no file of it was kept. No
    /// program started, but for one case: the chat's first message on a backend whose models are not
    /// known yet ([`HostChats::send`]).
    File(FileRefused),
    /// The message itself is wrong (its id, a path outside the vault). Nothing was written.
    Invalid(String),
    /// The backend dropped it. The note has it, marked unsent, unless it was to wait for a turn.
    NotAccepted,
    /// The chat was ended while the message was on its way.
    Ended,
    /// The session refused it or did not start.
    Failed(String),
}

impl std::fmt::Display for SendRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(why) => why.fmt(f),
            Self::Invalid(why) | Self::Failed(why) => f.write_str(why),
            Self::NotAccepted => f.write_str(NOT_ACCEPTED),
            Self::Ended => f.write_str("the chat ended before the message was sent"),
        }
    }
}

/// What a caller that looks first ([`HostChats::send_once`]) found.
pub enum Look {
    Send(Box<(HostChat, HostMessage)>),
    /// The agent took the message before: the chat's note says so.
    Delivered,
}

/// A message that was checked: what is recorded, what is sent, its files in both forms.
struct Ready {
    id: String,
    text: String,
    prompt: String,
    context: Vec<ContextRef>,
    parts: Vec<FilePart>,
    kinds: Vec<FileKind>,
    saved: SavedFiles,
    /// The note has it already, unsent: its turn is replaced.
    repeats: bool,
}

impl Ready {
    /// The files that came with it, where they are now.
    fn new_files(&self) -> Vec<ContextRef> {
        let new = self.saved.paths.len() + self.saved.earlier.len();
        self.context[self.context.len() - new..].to_vec()
    }
}

/// The files a send saved: taken away again when it ends before the message has a place (the note, or
/// the agent's queue).
#[derive(Default)]
struct SavedFiles {
    paths: Vec<PathBuf>,
    /// Those of a try of the same message before: its turn in the note names them.
    earlier: Vec<PathBuf>,
    keep: bool,
}

impl SavedFiles {
    /// The note has no turn that names them any more.
    fn unnamed(&mut self) {
        self.keep = false;
        self.paths.append(&mut self.earlier);
    }
}

impl Drop for SavedFiles {
    fn drop(&mut self) {
        for path in self.paths.iter().filter(|_| !self.keep) {
            if let Err(e) = crate::open_folder::remove(path) {
                log::warn!(target: "agent", "agent: the file of a refused message stays: {}", e.kind());
            }
        }
    }
}

/// A refusal, logged by its class.
fn refused(why: FileRefused) -> SendRefused {
    log::info!(target: "agent", "agent: a message with files was refused ({})", why.class());
    SendRefused::File(why)
}

#[cfg(test)]
fn run(hook: &Mutex<Option<Arc<dyn Fn() + Send + Sync>>>) {
    let hook = hook.lock().clone();
    if let Some(hook) = hook {
        hook();
    }
}

/// One host chat: where it lives and which backend, project and model it uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostChat {
    pub root: PathBuf,
    pub label: String,
    pub chat_id: String,
    pub project_path: Option<String>,
    pub backend: Option<String>,
    pub model: Option<String>,
}

impl HostChat {
    /// The chat `meta` is the note of, as it says itself.
    pub fn of_note(root: &Path, label: &str, meta: &chat_store::ChatMeta) -> Self {
        Self {
            root: root.to_path_buf(),
            label: label.to_string(),
            chat_id: meta.chat_id.clone(),
            project_path: meta.project_path.clone(),
            backend: meta.backend.clone(),
            model: meta.model.clone(),
        }
    }
}

/// What a caller hears of a chat it sends messages to.
pub enum ChatNews<'a> {
    /// An event of the chat, after its note took it.
    Event { event: &'a AgentEvent },
    /// A message was taken for the chat: the agent has it, or it waits for the running turn. `origin`
    /// says by which door it came, `files` what goes with it, one kind for each. Told once it is
    /// certain, so an event of its turn can be heard just before, and once for a message however often
    /// it is sent again ([`HostChats::send`]).
    Sent {
        origin: SessionOrigin,
        message_id: &'a str,
        text: &'a str,
        files: &'a [FileKind],
    },
    /// The chat is not being saved (`Some`, said once), or it is again.
    Saving(Option<&'a ChatStoreError>),
}

pub type ChatSink = Arc<dyn Fn(ChatNews<'_>) + Send + Sync>;

/// Where a chat's messages are, as far as who talks to it can use it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Turn {
    pub running: bool,
    /// A message waits for the running turn.
    pub waiting: bool,
    /// The agent gave the last message back, until the next one or [`HostChats::told_unsent`].
    pub unsent: bool,
}

/// A vault's [`SourceIndex`] on a host: a project chat resolves its source manifest through the open
/// vault index (`Host::index_registry`, keyed by the window label), never the folder walk when the
/// index is ready. `serves` is false while the index is absent or another vault's.
pub(crate) struct HostVaultIndex {
    registry: IndexRegistry,
    label: String,
    root: PathBuf,
}

impl HostVaultIndex {
    pub(crate) fn new(registry: IndexRegistry, label: String, root: PathBuf) -> Self {
        Self {
            registry,
            label,
            root,
        }
    }

    fn index(&self, root: &Path) -> Option<Arc<crate::index::Index>> {
        if root != self.root {
            return None;
        }
        let entries = self.registry.entries_lock().lock();
        let entry = entries.get(&self.label)?;
        (entry.root == self.root).then(|| Arc::clone(&entry.index))
    }
}

impl SourceIndex for HostVaultIndex {
    fn query(&self, q: &SourceQuery, limit: usize) -> Result<QueryHits, String> {
        let index = self
            .index(&self.root)
            .ok_or_else(|| "the vault index is not ready".to_string())?;
        index.query(q, limit)
    }

    fn serves(&self, root: &Path) -> bool {
        self.index(root).is_some()
    }
}

/// The own-write marks for the host's window label: the watcher records a chat note's writes as
/// Writer's own, so they are not echoed back as outside changes.
pub fn host_writes_for(host: Arc<dyn Host>) -> WritesFor {
    Arc::new(move |label: &str| {
        let host = Arc::clone(&host);
        let window = label.to_string();
        let w: Arc<dyn Writes + Send + Sync> = Arc::new(WindowWrites::new(
            label,
            Arc::new(move |path| {
                if let Some(state) = host.workspace_state(&window) {
                    crate::watcher::record_write(&state, path);
                }
            }),
        ));
        w
    })
}

/// One message written mid-turn (`queue_line`) and waiting for its `MessageReceived` receipt: the
/// note writer resolves the receipt through this table (spec §3.5) instead of recording the user
/// line before the turn ends (which would clear `pending`).
struct AcceptedSend {
    chat_id: String,
    line: SentLine,
}

/// A [`HostChats::send`] under way. An end of its chat marks it, so a session it starts after that
/// is ended by the send itself: the end never waits for a start, and none outlives it.
struct Sending {
    chat_id: String,
    ended: AtomicBool,
}

/// How many sends are remembered, those that are not over yet aside.
const REMEMBERED_SENDS: usize = 256;

/// What a send came to: where the files that came with it are in the vault, in order.
pub type Sent = Result<Vec<ContextRef>, SendRefused>;

/// What a send came to, once it is over; who repeats it meanwhile waits.
#[derive(Default)]
struct Answer {
    said: Mutex<Option<Said>>,
    over: Condvar,
}

/// `None`: there was nothing to send after all, and who waited looks itself.
type Said = Option<Sent>;

impl Answer {
    fn wait(&self) -> Said {
        let mut said = self.said.lock();
        loop {
            if let Some(answer) = said.as_ref() {
                return answer.clone();
            }
            self.over.wait(&mut said);
        }
    }

    fn set(&self, answer: Said) {
        self.said.lock().get_or_insert(answer);
        self.over.notify_all();
    }
}

/// The last sends and what they came to, by chat and message id: a caller whose answer was lost asks
/// again and gets the first one. In memory only.
#[derive(Default)]
struct Sends(Mutex<VecDeque<(SendKey, Arc<Answer>)>>);

/// The chat's id and the message's.
type SendKey = (String, Uuid);

impl Sends {
    fn first(
        &self,
        sends: &VecDeque<(SendKey, Arc<Answer>)>,
        key: &SendKey,
    ) -> Option<Arc<Answer>> {
        let first = sends.iter().find(|(of, _)| of == key);
        first.map(|(_, answer)| Arc::clone(answer))
    }

    /// `send`, or the answer of the first send of this message to this chat. An outer `Err` of `send`
    /// is no answer: it is forgotten.
    fn once<E>(
        &self,
        chat_id: &str,
        message_id: Uuid,
        send: impl FnOnce() -> Result<Sent, E>,
    ) -> Result<Sent, E> {
        /// A send that panics is over too.
        struct Over(Arc<Answer>);
        impl Drop for Over {
            fn drop(&mut self) {
                let why = SendRefused::Failed("the message was not sent".into());
                self.0.set(Some(Err(why)));
            }
        }

        let key = (chat_id.to_string(), message_id);
        let over = loop {
            let mut sends = self.0.lock();
            if let Some(answer) = self.first(&sends, &key) {
                drop(sends);
                let Some(answer) = answer.wait() else {
                    continue;
                };
                log::info!(target: "agent", "agent: a repeated message gets its first answer");
                return Ok(answer);
            }
            while sends.len() >= REMEMBERED_SENDS {
                let done = sends.iter().position(|(_, a)| a.said.lock().is_some());
                let Some(done) = done else { break };
                sends.remove(done);
            }
            let answer = Arc::new(Answer::default());
            sends.push_back((key.clone(), Arc::clone(&answer)));
            break Over(answer);
        };
        let answer = send();
        if answer.is_err() {
            self.0.lock().retain(|(of, _)| *of != key);
        }
        over.0.set(answer.as_ref().ok().cloned());
        answer
    }
}

/// What a chat's event sink shares with [`HostChats`]: never the sessions, which hold the sink.
#[derive(Default)]
struct Told {
    sinks: Mutex<HashMap<String, ChatSink>>,
    /// Queued mid-turn sends by message id, dropped on receipt, on a failed delivery and with the
    /// chat.
    accepted: Mutex<HashMap<String, AcceptedSend>>,
    /// Chats whose last message the agent gave back (a take-over ends the turn it waited for).
    unsent: Mutex<HashSet<String>>,
}

impl Told {
    fn tell(&self, chat_id: &str, news: ChatNews<'_>) {
        let sink = self.sinks.lock().get(chat_id).cloned();
        if let Some(sink) = sink {
            sink(news);
        }
    }

    /// The messages that waited in the agent's queue and will never be sent (`HandOff::dropped`, a
    /// `SteerUndelivered`): they wait no longer, and each goes to its chat's note marked unsent,
    /// once.
    fn record_unsent(&self, writer: Option<&ChatNoteWriter>, message_ids: &[String]) {
        for message_id in message_ids {
            let Some(send) = self.accepted.lock().remove(message_id) else {
                // not a queued one: the note has it since it was sent
                continue;
            };
            let Some(writer) = writer else { continue };
            writer.steer(
                &send.chat_id,
                &SentMessage {
                    message_id: message_id.clone(),
                    text: send.line.text,
                    context: send.line.context,
                    ts: chat_store::now_ms(),
                },
            );
        }
    }

    fn forget(&self, chat_id: &str) {
        self.accepted
            .lock()
            .retain(|_, send| send.chat_id != chat_id);
        self.unsent.lock().remove(chat_id);
        self.sinks.lock().remove(chat_id);
    }
}

pub struct HostChats {
    host: Arc<dyn Host>,
    /// The host's one window label: its settings, its open vault and its chats are under it.
    label: &'static str,
    sessions: Arc<AgentSessions>,
    spawner: Spawner,
    told: Arc<Told>,
    /// The open vault's note writer (a slot per chat), built with the first chat operation: an idle
    /// host has no writer thread.
    writer: Mutex<Option<(PathBuf, Arc<ChatNoteWriter>)>>,
    sending: Mutex<Vec<Arc<Sending>>>,
    sends: Sends,
    /// Test seam: runs in a send once its message was checked and its files are saved.
    #[cfg(test)]
    ready_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test seam: runs in a send before it starts a session (an end that overtakes it).
    #[cfg(test)]
    start_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test seam: runs after the busy check and before `queue_line` (a session-terminal race).
    #[cfg(test)]
    queue_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl HostChats {
    pub fn new(
        host: Arc<dyn Host>,
        label: &'static str,
        sessions: Arc<AgentSessions>,
        spawner: Spawner,
    ) -> Self {
        Self {
            host,
            label,
            sessions,
            spawner,
            told: Arc::default(),
            writer: Mutex::new(None),
            sending: Mutex::default(),
            sends: Sends::default(),
            #[cfg(test)]
            ready_hook: Mutex::new(None),
            #[cfg(test)]
            start_hook: Mutex::new(None),
            #[cfg(test)]
            queue_hook: Mutex::new(None),
        }
    }

    pub fn sessions(&self) -> &Arc<AgentSessions> {
        &self.sessions
    }

    #[cfg(test)]
    pub(crate) fn set_queue_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.queue_hook.lock() = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_ready_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.ready_hook.lock() = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_start_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.start_hook.lock() = hook;
    }

    /// Write notes through `writer` (tests: another delay). The one before it is flushed.
    #[cfg(test)]
    pub(crate) fn set_note_writer(&self, root: &Path, writer: Arc<ChatNoteWriter>) {
        self.report_saves(&writer);
        let old = self.writer.lock().replace((root.to_path_buf(), writer));
        if let Some((_, old)) = old {
            old.shutdown();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_writer(&self) -> bool {
        self.existing_writer().is_some()
    }

    fn existing_writer(&self) -> Option<Arc<ChatNoteWriter>> {
        self.writer.lock().as_ref().map(|(_, w)| Arc::clone(w))
    }

    /// The writer of the vault at `root`. The lock is held while it is built: two first callers get
    /// one writer.
    fn writer(&self, root: &Path) -> Arc<ChatNoteWriter> {
        let mut slot = self.writer.lock();
        if let Some((of, writer)) = slot.as_ref() {
            if of == root {
                return Arc::clone(writer);
            }
        }
        let device = self.device();
        let writer = Arc::new(ChatNoteWriter::with_spawner(
            self.spawner.clone(),
            root.to_path_buf(),
            NOTE_DELAY,
            host_writes_for(Arc::clone(&self.host)),
            Arc::new(chat_store::now_ms),
            device,
        ));
        self.report_saves(&writer);
        let old = slot.replace((root.to_path_buf(), Arc::clone(&writer)));
        drop(slot);
        if let Some((_, old)) = old {
            old.shutdown();
        }
        writer
    }

    fn device(&self) -> Option<String> {
        let dir = self.host.app_data_dir()?;
        crate::device::host_id(&dir)
    }

    /// The chat is another device's by now: its note says so.
    fn refuse_handed_over(&self, chat: &HostChat) -> Result<(), SendRefused> {
        let owner = chat_store::load(&chat.root, &chat.chat_id)
            .ok()
            .and_then(|(_, text)| chat_store::meta_from_text(&text).ok().flatten())
            .and_then(|meta| meta.owner);
        if owner.is_none() || owner == self.device() {
            return Ok(());
        }
        let (owner, epoch) = (None, None);
        let why = ChatStoreError::OwnershipChanged { owner, epoch };
        Err(SendRefused::Failed(why.save_reason().into()))
    }

    /// The files of this message, when the chat's note has it from a try before this host started and
    /// the agent never took it.
    fn unsent_before(&self, chat: &HostChat, message_id: &str) -> Option<Vec<String>> {
        let open = self.existing_writer().and_then(|w| w.note(&chat.chat_id));
        let note: NoteState = open.or_else(|| Self::note_on_disk(chat))?;
        let mut all = note.messages.iter().chain(&note.steers);
        let turn = all.find(|m| m.id == message_id && m.unsent)?;
        Some(turn.images.clone().unwrap_or_default())
    }

    fn note_on_disk(chat: &HostChat) -> Option<NoteState> {
        let (_, text) = chat_store::load(&chat.root, &chat.chat_id).ok()?;
        chat_fold::parse_note(&text).ok()
    }

    /// A chat that is not being saved says so where it is read, once, and once when it is again.
    fn report_saves(&self, writer: &ChatNoteWriter) {
        let told = Arc::clone(&self.told);
        writer.set_report(Arc::new(move |chat_id, failed| {
            told.tell(chat_id, ChatNews::Saving(failed));
        }));
    }

    /// `sink` hears the chat from now on, whoever sends its messages and whether it runs yet, until
    /// the chat ends here. The one place a listener comes in.
    pub fn set_sink(&self, chat_id: &str, sink: ChatSink) {
        let before = self.told.sinks.lock().insert(chat_id.to_string(), sink);
        // the first to listen may have missed that it is not being saved (a model chosen before the
        // first message); one that takes over from another has been told
        if before.is_none() {
            if let Some(writer) = self.existing_writer() {
                writer.repeat_unsaved(chat_id);
            }
        }
    }

    /// Nobody hears the chat any more; it goes on.
    pub fn drop_sink(&self, chat_id: &str) {
        self.told.sinks.lock().remove(chat_id);
    }

    /// Whether somebody hears the chat.
    pub fn is_heard(&self, chat_id: &str) -> bool {
        self.told.sinks.lock().contains_key(chat_id)
    }

    /// Write what the chat's note still waits for, now: who reads the note next sees a finished turn
    /// before the delay is over. `Err`: the note on disk is older than the chat.
    pub fn flush(&self, chat_id: &str) -> Result<(), ChatStoreError> {
        self.existing_writer()
            .and_then(|w| w.flush(chat_id))
            .map_or(Ok(()), Err)
    }

    /// Open the chat's writer slot from the note on disk (the first send or session start of a
    /// chat). With a missing or unreadable note there is nothing to write into: who talks to the
    /// chat is told.
    fn open_note(&self, chat: &HostChat) -> Arc<ChatNoteWriter> {
        let writer = self.writer(&chat.root);
        if writer.note(&chat.chat_id).is_some() {
            return writer;
        }
        let note = chat_store::load(&chat.root, &chat.chat_id).and_then(|(_, text)| {
            chat_fold::parse_note(&text)
                .map_err(|_| ChatStoreError::Invalid("the chat note could not be read".into()))
        });
        let note = match note {
            Ok(note) => note,
            Err(e) => {
                writer.cannot_save(&chat.chat_id, &e);
                return writer;
            }
        };
        let meta = note.meta.clone();
        let facts = BuildChat {
            title: meta.title.clone(),
            project_path: chat
                .project_path
                .clone()
                .or_else(|| meta.project_path.clone()),
            backend_id: chat.backend.clone().or_else(|| meta.backend.clone()),
            session: meta.session_id.as_ref().map(|id| SessionFacts {
                session_id: id.clone(),
                cli_version: meta.cli_version.clone(),
                model: meta.model.clone(),
            }),
            resume_session_id: meta.session_id.clone(),
            reported_model: None,
        };
        let owner = meta.owner.clone();
        let epoch = meta.owner_epoch;
        writer.open(&chat.chat_id, &chat.label, facts, note, owner, epoch);
        writer
    }

    pub fn turn(&self, chat_id: &str) -> Turn {
        Turn {
            running: self
                .sessions
                .by_chat(chat_id)
                .is_some_and(|s| s.is_working()),
            waiting: self
                .told
                .accepted
                .lock()
                .values()
                .any(|send| send.chat_id == chat_id),
            unsent: self.told.unsent.lock().contains(chat_id),
        }
    }

    pub fn told_unsent(&self, chat_id: &str) {
        self.told.unsent.lock().remove(chat_id);
    }

    /// Whether `chat` takes files of these `kinds`, before a caller fetches them: a model that says
    /// it reads none refuses. The sizes are `files::limits()`. What is known is asked, nothing is
    /// started: a chat whose model cannot be told from that is not refused.
    pub fn takes_files(&self, chat: &HostChat, kinds: &[FileKind]) -> Result<(), FileRefused> {
        if kinds.is_empty() {
            return Ok(());
        }
        let live = self
            .sessions
            .by_chat(&chat.chat_id)
            .filter(|s| !s.is_terminal());
        let running = match live {
            Some(session) => Some((session.backend().id, session.model())),
            // the model its start will choose; a start that cannot choose says so itself
            None => self
                .sessions
                .backend_for(chat.backend.as_deref())
                .ok()
                .map(|backend| {
                    let listed = self.kept_models(backend.id);
                    let settings = self.settings_over(&backend, chat.model.as_deref(), &listed);
                    (backend.id, settings.model)
                }),
        };
        let Some((backend, model)) = running else {
            return Ok(());
        };
        let known = self.sessions.ports().settings().known_models(backend);
        files::refuse_unreadable(&known, model.as_deref(), kinds.iter().copied())
    }

    /// The running program of the chat is asked what its models read, where nobody knows and it would
    /// say nothing of a file its model does not take. Nothing is started for it. Blocking.
    fn ask_what_models_read(&self, chat: &HostChat) {
        let live = self.sessions.by_chat(&chat.chat_id);
        let Some(session) = live.filter(|s| !s.is_terminal()) else {
            return;
        };
        let backend = session.backend();
        let known = |dir: PathBuf| super::model_cache::is_current(&dir, backend.id);
        if !backend.ops().models_say_what_they_read() || self.host.app_data_dir().is_none_or(known)
        {
            return;
        }
        // no answer is no "no": the file goes, as for a model that does not say
        if self.fetch_models(backend.id).is_err() {
            log::warn!(target: "agent", "agent: {} did not say what its models read", backend.id);
        }
    }

    /// Everything that can refuse a message, before the note has it; then its new files are saved.
    fn ready(&self, chat: &HostChat, message: HostMessage) -> Result<Ready, SendRefused> {
        let HostMessage {
            id,
            text,
            prompt,
            mut context,
            files: new,
        } = message;
        validate_context(&chat.root, &context).map_err(SendRefused::Invalid)?;
        let new_kinds = files::kinds_of_new(&new).map_err(refused)?;
        let kinds: Vec<FileKind> = files::kinds_of(&context).chain(new_kinds.clone()).collect();
        if !kinds.is_empty() {
            chat_store::attached(&chat.root, &chat.chat_id, files::paths_of(&context));
            self.ask_what_models_read(chat);
        }
        self.takes_files(chat, &kinds).map_err(refused)?;
        let parts = files::load_message(&chat.root, &context, &new).map_err(refused)?;
        let mut saved = SavedFiles::default();
        let before = self.unsent_before(chat, &id);
        let repeats = before.is_some();
        let mut before = before.unwrap_or_default();
        for (kind, file) in new_kinds.iter().zip(&new) {
            let is_it = |path: &String| {
                // one byte more than it says that the file there is longer
                let (at, cap) = (chat.root.join(path), file.bytes.len() as u64);
                crate::open_folder::read_capped(&at, cap).is_ok_and(|b| b == file.bytes)
            };
            if let Some(at) = before.iter().position(is_it) {
                let path = before.remove(at);
                saved.earlier.push(chat.root.join(&path));
                context.push(kind.context_ref(path));
                continue;
            }
            let project = chat.project_path.as_deref();
            let at =
                files::save_bytes(&chat.root, project, &file.name, &file.bytes).map_err(refused)?;
            saved.paths.push(at.abs_path);
            context.push(kind.context_ref(at.rel_path));
        }
        let prompt = files::with_file_lines(
            prompt.as_deref().unwrap_or(&text),
            &context,
            chat.project_path.as_deref(),
        );
        Ok(Ready {
            id,
            text,
            prompt,
            context,
            parts,
            kinds,
            saved,
            repeats,
        })
    }

    /// Send a message to the chat, starting its session when it has none; `sink` hears of the chat
    /// from now on, until [`Self::end`]. `Ok` once the backend took the message. Blocking.
    ///
    /// Once per message id: the same id for the same chat sends nothing, saves nothing and answers
    /// what the first send of it did, refusals too, waiting for it while it is on its way (`sink` is
    /// then not used). The last [`REMEMBERED_SENDS`] are known, until the host stops.
    ///
    /// A file is refused before anything is written or started. The one exception is the first message
    /// of a chat on a backend that would drop a file its model does not read, while nobody knows what
    /// its models read: the program that then runs is asked, and on a "no" the message is taken back.
    pub fn send(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        message: HostMessage,
    ) -> Result<(), SendRefused> {
        self.send_saving(chat, origin, sink, message).map(drop)
    }

    /// [`Self::send`], for a caller that names the files again later ([`HostMessage::context`]): where
    /// each of [`HostMessage::files`] was saved, in their order.
    pub fn send_saving(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        message: HostMessage,
    ) -> Sent {
        let (chat_id, id) = (chat.chat_id.clone(), message.id.clone());
        let look = || Ok(Look::Send(Box::new((chat.clone(), message))));
        let sent = self.send_once::<std::convert::Infallible>(&chat_id, &id, origin, sink, look);
        sent.unwrap_or_else(|never| match never {})
    }

    /// [`Self::send`] for a caller that has to look first whether and what to send: `look` runs only for
    /// the first send of this id, once that one is registered. A repeat meanwhile waits for its answer,
    /// and when `look` fails (nothing was sent, nothing is remembered) it looks itself. The answer is
    /// [`Self::send_saving`]'s; of a message [`Look::Delivered`] before it names no file.
    pub fn send_once<E>(
        &self,
        chat_id: &str,
        message_id: &str,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        look: impl FnOnce() -> Result<Look, E>,
    ) -> Result<Sent, E> {
        let Ok(id) = Uuid::try_parse(message_id) else {
            let why = "a message id must be a UUID".into();
            return Ok(Err(SendRefused::Invalid(why)));
        };
        self.sends.once(chat_id, id, || {
            Ok(match look()? {
                Look::Delivered => Ok(Vec::new()),
                Look::Send(found) => self.send_first(&found.0, origin, sink, found.1),
            })
        })
    }

    fn send_first(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        message: HostMessage,
    ) -> Sent {
        let sending = Arc::new(Sending {
            chat_id: chat.chat_id.clone(),
            ended: AtomicBool::new(false),
        });
        self.sending.lock().push(Arc::clone(&sending));
        let (id, text) = (message.id.clone(), message.text.clone());
        let ready = self
            .refuse_handed_over(chat)
            .and_then(|()| self.ready(chat, message));
        let files: Vec<FileKind> = ready
            .iter()
            .flat_map(|message| message.parts.iter().map(|part| part.kind))
            .collect();
        let sent = ready.and_then(|message| {
            #[cfg(test)]
            run(&self.ready_hook);
            let saved = message.new_files();
            self.send_unless_ended(chat, origin, sink, message, &sending)
                .map(|()| saved)
        });
        if sent.is_ok() {
            let news = ChatNews::Sent {
                origin,
                message_id: &id,
                text: &text,
                files: &files,
            };
            self.told.tell(&chat.chat_id, news);
        }
        self.sending.lock().retain(|s| !Arc::ptr_eq(s, &sending));
        if sent.is_err() && sending.ended.load(Ordering::SeqCst) {
            // what this send opened after the end: its session, its note's slot, its listener
            self.close_ended(&chat.label, &chat.chat_id);
        }
        sent
    }

    fn send_unless_ended(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        mut message: Ready,
        sending: &Sending,
    ) -> Result<(), SendRefused> {
        let chat_id = chat.chat_id.as_str();
        // a large picture takes a while to be made ready
        if sending.ended.load(Ordering::SeqCst) {
            return Err(SendRefused::Ended);
        }
        if let Some(sink) = sink {
            self.set_sink(chat_id, sink);
        }
        let writer = self.open_note(chat);
        self.told_unsent(chat_id);
        let message_id = message.id.clone();
        // A message written while a turn runs goes through the queue path (as the pane does): the
        // note must not record it yet (`record_send` clears the in-flight assistant events); the
        // CLI's `message-received` receipt places it in order through the accepted-send table.
        let busy = self
            .sessions
            .by_chat(chat_id)
            .is_some_and(|s| !s.is_terminal() && s.is_working());
        if busy {
            self.told.accepted.lock().insert(
                message_id.clone(),
                AcceptedSend {
                    chat_id: chat.chat_id.clone(),
                    line: SentLine {
                        text: message.text.clone(),
                        context: message.context.clone(),
                    },
                },
            );
            #[cfg(test)]
            run(&self.queue_hook);
            let (prompt, parts) = (message.prompt.clone(), message.parts.clone());
            match self
                .sessions
                .queue_line_ready(&chat.label, chat_id, &message_id, prompt, parts)
            {
                Ok(handoff) => {
                    if handoff.dropped.iter().any(|d| d == &message_id) {
                        self.told.accepted.lock().remove(&message_id);
                        return Err(SendRefused::NotAccepted);
                    }
                    if message.repeats {
                        // the turn that says "unsent"; the one of its receipt does not
                        writer.forget_unsent(chat_id, &message_id);
                    }
                    message.saved.keep = true;
                    return Ok(());
                }
                Err(e) => {
                    self.told.accepted.lock().remove(&message_id);
                    // the session ended between the busy check and queue_line: fall back to
                    // the idle path (restart + send) instead of failing the user's message
                    if !self
                        .sessions
                        .by_chat(chat_id)
                        .is_none_or(|s| s.is_terminal())
                    {
                        return Err(SendRefused::Failed(e.0));
                    }
                }
            }
        }
        // record the accepted send in the chat note first (marked unsent), then clear the mark
        // when the backend takes it
        if message.repeats {
            writer.forget_unsent(chat_id, &message_id);
        }
        let recorded = writer.send(
            chat_id,
            &SentMessage {
                message_id: message_id.clone(),
                text: message.text,
                context: message.context,
                ts: chat_store::now_ms(),
            },
        );
        if recorded {
            // the note names its files from here on
            message.saved.keep = true;
        } else {
            writer.cannot_save(
                chat_id,
                &ChatStoreError::Io("the chat note is not open".into()),
            );
        }
        if self
            .sessions
            .by_chat(chat_id)
            .is_none_or(|s| s.is_terminal())
        {
            #[cfg(test)]
            run(&self.start_hook);
            self.start(chat, origin, &writer)
                .map_err(SendRefused::Failed)?;
            // a hand-over that ended before this session was there did not see it; a later one does
            if let Err(why) = self.refuse_handed_over(chat) {
                writer.unrecord_send(chat_id, &message_id);
                // the note is the other device's now: its files stay when it was given with the message
                let given = Self::note_on_disk(chat).is_none_or(|note| {
                    let mut all = note.messages.iter().chain(&note.steers);
                    all.any(|m| m.id == message_id)
                });
                if !given {
                    message.saved.unnamed();
                }
                sending.ended.store(true, Ordering::SeqCst);
                return Err(why);
            }
            // what its models read may be known only now
            if !message.kinds.is_empty() {
                self.ask_what_models_read(chat);
                if let Err(why) = self.takes_files(chat, &message.kinds) {
                    if writer.unrecord_send(chat_id, &message_id) {
                        message.saved.unnamed();
                    }
                    return Err(refused(why));
                }
            }
        }
        // an end marks the sends before it looks for sessions: one that did not see this session is
        // seen here
        if sending.ended.load(Ordering::SeqCst) {
            return Err(SendRefused::Ended);
        }
        let handoff = self
            .sessions
            .send_ready(
                &chat.label,
                chat_id,
                &message_id,
                message.prompt,
                message.parts,
            )
            .map_err(|e| SendRefused::Failed(e.0))?;
        if handoff.dropped.iter().any(|d| d == &message_id) {
            // the backend dropped the message: leave it unsent in the note and tell the chat
            return Err(SendRefused::NotAccepted);
        }
        message.saved.keep = true;
        writer.mark_delivered(chat_id, &message_id);
        Ok(())
    }

    /// The `writer` launcher its chats are given. Blocking: file IO.
    pub fn launcher(&self) -> Option<Launcher> {
        let app_data = self.host.app_data_dir()?;
        cli_launcher::given(self.host.spawn_identity().as_ref(), &app_data)
    }

    fn event_sink(&self, chat_id: &str, writer: &Arc<ChatNoteWriter>) -> Sink {
        let chat_id = chat_id.to_string();
        let writer = Arc::clone(writer);
        let told = Arc::clone(&self.told);
        Arc::new(move |env| {
            // the note's fold sees every event (session id, messages, turns) before anybody else
            let lookup = |message_id: &str| {
                told.accepted
                    .lock()
                    .get(message_id)
                    .map(|send| send.line.clone())
            };
            writer.event(&chat_id, &env.event, chat_store::now_ms(), Some(&lookup));
            match &env.event {
                AgentEvent::MessageReceived { message_id } => {
                    told.accepted.lock().remove(message_id);
                }
                AgentEvent::SteerUndelivered { message_id } => {
                    // before it stops waiting: who asks in between must see one or the other
                    told.unsent.lock().insert(chat_id.clone());
                    told.record_unsent(Some(&writer), std::slice::from_ref(message_id));
                }
                _ => {}
            }
            told.tell(&chat_id, ChatNews::Event { event: &env.event });
        })
    }

    fn start(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        writer: &Arc<ChatNoteWriter>,
    ) -> Result<(), String> {
        // the one `start` takes for a chat with no live session, as this one is
        let backend = self
            .sessions
            .backend_for(chat.backend.as_deref())
            .map_err(|e| e.0)?;
        let settings = self.chat_settings(&backend, chat.model.as_deref())?;
        // resume the CLI session the note records, if any (a fresh note starts fresh)
        let resume_session_id = chat_store::load(&chat.root, &chat.chat_id)
            .ok()
            .and_then(|(_, text)| chat_store::meta_from_text(&text).ok().flatten())
            .and_then(|meta| meta.session_id);
        let skills_home = self.host.skills_bundle_home();
        let (user_skills, denied_skills) = skills_home
            .as_deref()
            .map(|home| {
                super::skills::chat_user_skills(
                    &self.sessions,
                    home,
                    &chat.root,
                    chat.project_path.as_deref(),
                    // the skills in the agent user's own home are its own: the host cannot list them
                    None,
                    chat.backend.as_deref(),
                )
            })
            .unwrap_or_default();
        let sources = self.host.index_registry().map(|registry| {
            Arc::new(HostVaultIndex::new(
                registry,
                chat.label.clone(),
                chat.root.clone(),
            )) as Arc<dyn SourceIndex + Send + Sync>
        });
        let params = assemble_start(
            self.sessions.ports(),
            Arc::new(DesktopChats::for_host(&self.host)),
            StartInput {
                label: chat.label.clone(),
                root: chat.root.clone(),
                request: StartSessionRequest {
                    chat_id: chat.chat_id.clone(),
                    project_path: chat.project_path.clone(),
                    resume_session_id,
                    settings,
                    append_system_prompt: None,
                    backend: chat.backend.clone(),
                },
                inject_agents_md: InjectAgentsMd::parse(
                    host_text(&*self.host, self.label, "agent.inject-agents-md").as_deref(),
                ),
                cli_dir: self.launcher(),
                skills_bundle: skills_home
                    .as_deref()
                    .and_then(crate::managed_skills::Bundle::open),
                user_skills,
                denied_skills,
                sources,
                sink: self.event_sink(&chat.chat_id, writer),
                origin,
                note_exists: None,
            },
        );
        // the start request already carries the chat's model; a second set_model would clear the
        // configured effort (a spawn flag) and is never needed here
        self.sessions.start(params).map_err(|e| e.0)?;
        Ok(())
    }

    /// Stop the chat's turn; whether there was one. The messages that waited for it are never sent:
    /// the note keeps them, marked so.
    pub fn stop_turn(&self, label: &str, chat_id: &str) -> Result<bool, String> {
        let answer = self.sessions.cancel(label, chat_id).map_err(|e| e.0)?;
        self.told
            .record_unsent(self.existing_writer().as_deref(), &answer.dropped);
        self.told_unsent(chat_id);
        Ok(answer.stopped)
    }

    /// The chat runs on `chat.model` from now on (`None`: the backend's own choice).
    pub fn set_model(&self, chat: &HostChat) -> Result<(), String> {
        let set = self.change_model(chat);
        // (the snapshot reads the note when no session runs)
        let _ = self.flush(&chat.chat_id);
        self.tell_followers(&chat.chat_id);
        set
    }

    fn change_model(&self, chat: &HostChat) -> Result<(), String> {
        self.open_note(chat)
            .set_chosen_model(&chat.chat_id, Some(chat.model.clone()));
        let Some(session) = self.sessions.by_chat(&chat.chat_id) else {
            return Ok(());
        };
        let backend = session.backend();
        // keep the host's configured effort: a set_model with `None` effort would clear it
        let settings = self.chat_settings(backend, chat.model.as_deref())?;
        let model = if backend.blank_is_own_default() {
            chat.model.clone()
        } else {
            settings.model
        };
        self.sessions
            .set_model(&chat.label, &chat.chat_id, model, settings.effort)
            .map_err(|e| e.0)
    }

    /// Who follows the chat is told anew what its model reads, which the follow's snapshot says.
    fn tell_followers(&self, chat_id: &str) {
        self.sessions.follow_hub().refresh(chat_id);
    }

    /// What the models of `backend` are known not to read.
    fn known_unreadable(&self, backend: &str) -> HashSet<(String, bool, bool)> {
        let known = self.sessions.ports().settings().known_models(backend);
        let refuses =
            |m: &AgentModel| (m.id.clone(), m.images == Some(false), m.pdfs == Some(false));
        known.iter().map(refuses).filter(|m| m.1 || m.2).collect()
    }

    /// The models of `backend` last heard of that are switched on now; nothing is started.
    pub fn kept_models(&self, backend: &str) -> Vec<AgentModel> {
        let Some(dir) = self.host.app_data_dir() else {
            return Vec::new();
        };
        let kept = super::model_cache::read(&dir, backend).unwrap_or_default();
        self.sessions
            .backend_for(Some(backend))
            .map(|b| self.offered(&b, kept))
            .unwrap_or_default()
    }

    /// The models of `backend` that are switched on, asked of its program. Blocking.
    pub fn fetch_models(&self, backend: &str) -> Result<Vec<AgentModel>, String> {
        let backend = self.sessions.backend_for(Some(backend)).map_err(|e| e.0)?;
        let override_path = host_text(&*self.host, self.label, backend.ops().binary_setting());
        let vault = self.host.open_windows().into_iter().next();
        let before = self.known_unreadable(backend.id);
        let listed = self.sessions.list_models(
            &backend,
            override_path.as_deref(),
            self.host.app_data_dir().as_deref(),
            vault
                .as_ref()
                .map(|(label, root)| (label.as_str(), root.as_path())),
        )?;
        if self.known_unreadable(backend.id) != before {
            let hub = self.sessions.follow_hub();
            hub.followed().iter().for_each(|id| hub.refresh(id));
        }
        Ok(self.offered(&backend, listed))
    }

    /// The models of `listed` that are switched on now.
    fn offered(&self, backend: &Backend, mut listed: Vec<AgentModel>) -> Vec<AgentModel> {
        listed.retain(|m| backend.ops().refuse_model(self.label, &m.id).is_none());
        listed
    }

    /// The settings a chat of `backend` runs with: the host's own for that backend, on `chosen`
    /// when the chat names a model. A blank model of a backend with no default of its own is the
    /// first one switched on, and an effort its model does not take is left out (as the pane does,
    /// `resolveStartModel` in `live-models.ts`). Blocking: it may ask for the list.
    fn chat_settings(
        &self,
        backend: &Backend,
        chosen: Option<&str>,
    ) -> Result<AgentSettings, String> {
        let listed = self.kept_models(backend.id);
        let settings = self.settings_over(backend, chosen, &listed);
        if settings.model.is_some() || backend.blank_is_own_default() {
            return Ok(settings);
        }
        let listed = self.fetch_models(backend.id)?;
        let settings = self.settings_over(backend, chosen, &listed);
        if settings.model.is_none() {
            return Err("no model is switched on".into());
        }
        Ok(settings)
    }

    /// [`Self::chat_settings`] by a list that is there: no model where only a longer list could tell.
    fn settings_over(
        &self,
        backend: &Backend,
        chosen: Option<&str>,
        listed: &[AgentModel],
    ) -> AgentSettings {
        let mut settings = host_agent_settings(&*self.host, backend.ops().setting_keys());
        let named = |m: &&str| !m.trim().is_empty();
        let chosen = chosen.filter(named).map(str::to_string);
        settings.model = chosen.or(settings.model.filter(|m| named(&m.as_str())));
        if backend.blank_is_own_default() {
            return settings;
        }
        settings.model = settings.model.or_else(|| Some(listed.first()?.id.clone()));
        let running = settings.model.as_deref();
        if let Some(row) = running.and_then(|m| backend::model_running(listed, m)) {
            let takes = |e: &Effort| row.effort_levels.iter().any(|l| l == e.as_cli_arg());
            settings.effort = settings.effort.filter(takes);
        }
        settings
    }

    /// Close a chat that is over here (archived, deleted, moved away): its turn is stopped, its
    /// session closed, its note written and let go.
    pub fn close(&self, label: &str, chat_id: &str) {
        let _ = self.stop_turn(label, chat_id);
        self.close_ended(label, chat_id);
    }

    fn end_sends(&self, which: impl Fn(&str) -> bool) {
        for sending in self.sending.lock().iter().filter(|s| which(&s.chat_id)) {
            sending.ended.store(true, Ordering::SeqCst);
        }
    }

    fn close_ended(&self, label: &str, chat_id: &str) {
        self.end_sends(|id| id == chat_id);
        let writer = self.existing_writer();
        if let Ok(answer) = self.sessions.close(label, chat_id) {
            self.told.record_unsent(writer.as_deref(), &answer.dropped);
        }
        if let Some(writer) = writer {
            let _ = writer.close(chat_id);
        }
        self.told.forget(chat_id);
    }

    /// End these chats with their notes whole: every turn is stopped, and what its end still had to
    /// say reaches the note before the session closes. Bounded for all of them together
    /// (`AgentSessions::quiesce_all`); the other chats of the store go on.
    pub fn end(&self, label: &str, chat_ids: &[String]) {
        self.sessions.quiesce_all(label, chat_ids);
        for chat_id in chat_ids {
            self.close_ended(label, chat_id);
        }
    }

    /// The vault of `label` closes: its chats end, and the writer of its notes with them.
    pub fn close_vault(&self, label: &str) {
        // a first message on its way has no session yet
        self.end_sends(|_| true);
        self.end(label, &self.sessions.chats_of(label));
        self.sessions.kill_window(label);
        self.drop_writer();
    }

    /// The agent stops: every chat ends, then the note writer.
    pub fn shutdown(&self) {
        self.close_vault(self.label);
        self.sessions.stop();
    }

    fn drop_writer(&self) {
        let writer = self.writer.lock().take();
        if let Some((_, writer)) = writer {
            writer.shutdown();
        }
    }
}
