//! The chats a headless host runs itself (`SPECs/server-mode-spec.md` §2.3, §3.5): the one start of
//! such a chat, the messages sent to it, and the note it is saved in. The `agent` feature owns one
//! [`HostChats`] on a host, beside its [`AgentSessions`], so a host chat is written whoever asked
//! for it and whatever else is switched off. The gateway is a caller: it registers what it wants to
//! hear of a chat ([`ChatSink`]) with every message it sends. Tauri-free.

use super::backend::{AgentModel, Backend};
use super::chat_fold::{self, BuildChat, SentLine, SentMessage, SessionFacts};
use super::chat_note_writer::{ChatNoteWriter, WritesFor};
use super::chat_store::{self, ChatStoreError, WindowWrites, Writes};
use super::cli_launcher::{self, Launcher};
use super::events::{AgentEvent, AgentSettings, Effort, StartSessionRequest};
use super::host_settings::host_agent_settings;
use super::ports::{CredentialsPort, DesktopChats, InjectAgentsMd};
use super::project_context::{QueryHits, SourceIndex, SourceQuery};
use super::session::{AgentSessions, SessionOrigin, Sink};
use super::start_assembly::{assemble_start, StartInput};
use crate::features::host::{host_text, Host};
use crate::features::scope::Spawner;
use crate::serve::SERVE_LABEL;
use crate::state::IndexRegistry;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// How long a chat's note waits for more before it is written.
const NOTE_DELAY: Duration = Duration::from_millis(500);

/// What [`HostChats::send`] answers when the backend dropped the message.
pub const NOT_ACCEPTED: &str = "the agent did not accept the message";

/// What it answers when the chat was ended while the message was on its way.
const ENDED: &str = "the chat ended before the message was sent";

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

/// What a caller hears of a chat it sends messages to.
pub enum ChatNews<'a> {
    /// An event of the chat, after its note took it. `is_shell`: is this tool the backend's shell?
    Event {
        event: &'a AgentEvent,
        is_shell: &'a dyn Fn(&str) -> bool,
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

struct HostCredentials {
    host: Arc<dyn Host>,
}

impl CredentialsPort for HostCredentials {
    fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
        crate::serve::agents::injected_env_for(self.host.secrets(), backend)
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
    sessions: Arc<AgentSessions>,
    spawner: Spawner,
    told: Arc<Told>,
    /// The open vault's note writer (a slot per chat), built with the first chat operation: an idle
    /// host has no writer thread.
    writer: Mutex<Option<(PathBuf, Arc<ChatNoteWriter>)>>,
    sending: Mutex<Vec<Arc<Sending>>>,
    /// Test seam: runs in a send before it starts a session (an end that overtakes it).
    #[cfg(test)]
    start_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test seam: runs after the busy check and before `queue_line` (a session-terminal race).
    #[cfg(test)]
    queue_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl HostChats {
    pub fn new(host: Arc<dyn Host>, sessions: Arc<AgentSessions>, spawner: Spawner) -> Self {
        Self {
            host,
            sessions,
            spawner,
            told: Arc::default(),
            writer: Mutex::new(None),
            sending: Mutex::default(),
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
        let device = self
            .host
            .app_data_dir()
            .and_then(|dir| crate::device::host_id(&dir));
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

    /// A chat that is not being saved says so where it is read, once, and once when it is again.
    fn report_saves(&self, writer: &ChatNoteWriter) {
        let told = Arc::clone(&self.told);
        writer.set_report(Arc::new(move |chat_id, failed| {
            told.tell(chat_id, ChatNews::Saving(failed));
        }));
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

    /// Send `text` to the chat, starting its session when it has none; `sink` hears of the chat from
    /// now on, until [`Self::end`]. `Ok` once the backend took the message.
    pub fn send(
        &self,
        chat: &HostChat,
        origin: SessionOrigin,
        sink: Option<ChatSink>,
        text: &str,
    ) -> Result<(), String> {
        let sending = Arc::new(Sending {
            chat_id: chat.chat_id.clone(),
            ended: AtomicBool::new(false),
        });
        self.sending.lock().push(Arc::clone(&sending));
        let sent = self.send_unless_ended(chat, origin, sink, text, &sending);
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
        text: &str,
        sending: &Sending,
    ) -> Result<(), String> {
        let chat_id = chat.chat_id.as_str();
        if let Some(sink) = sink {
            let before = self.told.sinks.lock().insert(chat.chat_id.clone(), sink);
            // the first to listen may have missed it (a model chosen before the first message); one
            // that takes over from another has been told
            if before.is_none() {
                self.writer(&chat.root).repeat_unsaved(chat_id);
            }
        }
        let writer = self.open_note(chat);
        self.told_unsent(chat_id);
        let message_id = uuid::Uuid::new_v4().to_string();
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
                        text: text.to_string(),
                        context: Vec::new(),
                    },
                },
            );
            #[cfg(test)]
            {
                let hook = self.queue_hook.lock().clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            match self
                .sessions
                .queue_line(&chat.label, chat_id, &message_id, text.to_string(), &[])
            {
                Ok(handoff) => {
                    if handoff.dropped.iter().any(|d| d == &message_id) {
                        self.told.accepted.lock().remove(&message_id);
                        return Err(NOT_ACCEPTED.into());
                    }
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
                        return Err(e.0);
                    }
                }
            }
        }
        // record the accepted send in the chat note first (marked unsent), then clear the mark
        // when the backend takes it
        let recorded = writer.send(
            chat_id,
            &SentMessage {
                message_id: message_id.clone(),
                text: text.to_string(),
                context: Vec::new(),
                ts: chat_store::now_ms(),
            },
        );
        if !recorded {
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
            {
                let hook = self.start_hook.lock().clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            self.start(chat, origin, &writer)?;
        }
        // an end marks the sends before it looks for sessions: one that did not see this session is
        // seen here
        if sending.ended.load(Ordering::SeqCst) {
            return Err(ENDED.into());
        }
        let handoff = self
            .sessions
            .send(&chat.label, chat_id, &message_id, text.to_string(), &[])
            .map_err(|e| e.0)?;
        if handoff.dropped.iter().any(|d| d == &message_id) {
            // the backend dropped the message: leave it unsent in the note and tell the chat
            return Err(NOT_ACCEPTED.into());
        }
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
        let sessions = Arc::downgrade(&self.sessions);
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
            let is_shell = |tool: &str| {
                sessions
                    .upgrade()
                    .and_then(|s| s.by_chat(&chat_id))
                    .is_some_and(|s| s.backend().tools().is_shell(tool))
            };
            told.tell(
                &chat_id,
                ChatNews::Event {
                    event: &env.event,
                    is_shell: &is_shell,
                },
            );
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
                    host_text(&*self.host, SERVE_LABEL, "agent.inject-agents-md").as_deref(),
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
                credentials: Arc::new(HostCredentials {
                    host: Arc::clone(&self.host),
                }),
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
        let override_path = host_text(&*self.host, SERVE_LABEL, backend.ops().binary_setting());
        let vault = self.host.open_windows().into_iter().next();
        let listed = self.sessions.list_models(
            &backend,
            override_path.as_deref(),
            self.host.app_data_dir().as_deref(),
            vault
                .as_ref()
                .map(|(label, root)| (label.as_str(), root.as_path())),
        )?;
        Ok(self.offered(&backend, listed))
    }

    /// The models of `listed` that are switched on now.
    fn offered(&self, backend: &Backend, mut listed: Vec<AgentModel>) -> Vec<AgentModel> {
        listed.retain(|m| backend.ops().refuse_model(SERVE_LABEL, &m.id).is_none());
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
        let mut settings = host_agent_settings(&*self.host, backend.ops().setting_keys());
        let named = |m: &str| !m.trim().is_empty();
        if let Some(model) = chosen.filter(|m| named(m)) {
            settings.model = Some(model.to_string());
        }
        if backend.blank_is_own_default() {
            return Ok(settings);
        }
        let mut listed = self.kept_models(backend.id);
        if !settings.model.as_deref().is_some_and(named) {
            if listed.is_empty() {
                listed = self.fetch_models(backend.id)?;
            }
            let first = listed.first().ok_or("no model is switched on")?;
            settings.model = Some(first.id.clone());
        }
        let running = settings.model.as_deref().and_then(|m| m.split('#').next());
        if let Some(row) = listed.iter().find(|m| Some(m.id.as_str()) == running) {
            let takes = |e: &Effort| row.effort_levels.iter().any(|l| l == e.as_cli_arg());
            settings.effort = settings.effort.filter(takes);
        }
        Ok(settings)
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
        self.close_vault(SERVE_LABEL);
        self.sessions.stop();
    }

    fn drop_writer(&self) {
        let writer = self.writer.lock().take();
        if let Some((_, writer)) = writer {
            writer.shutdown();
        }
    }
}
