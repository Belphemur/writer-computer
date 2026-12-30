//! The gateway's agent seam over the agent core on the headless host
//! (`SPECs/server-mode-spec.md` §6.1, §6.6–§6.8, §2.3): a narrow `AgentPort` over one
//! `AgentSessions` built from host ports. The agent core stays the only owner of chats,
//! permissions, the Changes store and processes; the gateway only drives it. Nothing here
//! names Tauri and no process starts until the first message of a chat.

use super::core::agent::{
    notification_from_event, AgentNotification, AgentOpen, AgentPort, AgentSink, TurnState,
    NOT_ACCEPTED,
};
use crate::agent::backend::{AgentModel, Backend, SettingKeys};
use crate::agent::chat_fold::{self, BuildChat, SentLine, SentMessage, SessionFacts};
use crate::agent::chat_note_writer::{ChatNoteWriter, WritesFor};
use crate::agent::chat_store::{self, ChatStoreError, WindowWrites, Writes};
use crate::agent::events::{
    AgentEvent, AgentMemory, AgentPermissionMode, AgentSettings, Effort, PermissionDecision,
    QuestionAnswer, StartSessionRequest,
};
use crate::agent::ports::{
    ApprovalsPort, CredentialsPort, DesktopChats, GuidancePort, InjectAgentsMd, SettingsPort,
};
use crate::agent::project_context::{ProjectLibrary, QueryHits, SourceIndex, SourceQuery};
use crate::agent::session::{AgentSessions, SessionOrigin, Timing};
use crate::agent::shell_gate::{GateData, GateSource, NoGateData};
use crate::agent::start_assembly::{assemble_start, StartInput};
use crate::features::host::{host_list, host_number, host_text, Host};
use crate::features::points::Points;
use crate::features::scope::Spawner;
use crate::serve::SERVE_LABEL;
use crate::state::IndexRegistry;
use crate::text_diff::DiffRowKind;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// Builds the vault's chat-note writer on the first chat use.
pub type NoteWriterFactory = Arc<dyn Fn() -> Arc<ChatNoteWriter> + Send + Sync>;

/// The host vault's [`SourceIndex`]: a project chat resolves its source manifest through the
/// open vault index (`Host::index_registry`, keyed by the window label), never the folder walk
/// when the index is ready. `serves` is false while the index is absent or another vault's.
pub(crate) struct HostVaultIndex {
    registry: IndexRegistry,
    label: String,
    root: std::path::PathBuf,
}

impl HostVaultIndex {
    pub(crate) fn new(registry: IndexRegistry, label: String, root: std::path::PathBuf) -> Self {
        Self {
            registry,
            label,
            root,
        }
    }

    fn index(&self, root: &std::path::Path) -> Option<Arc<crate::index::Index>> {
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

    fn serves(&self, root: &std::path::Path) -> bool {
        self.index(root).is_some()
    }
}

/// One message written mid-turn (`queue_line`) and waiting for its `MessageReceived` receipt:
/// the note writer resolves the receipt through this accepted-send table (spec §3.5)
/// instead of recording the user line before the turn ends (which would clear `pending`).
struct AcceptedSend {
    chat_id: String,
    line: SentLine,
}

/// The gateway's real agent port for the headless host. `sessions` is built lazily on the first
/// chat operation, so an idle/unconfigured gateway starts no agent threads or processes.
pub struct HostAgent {
    host: Arc<dyn Host>,
    spawner: Spawner,
    points: Points,
    sessions: Mutex<Option<Arc<AgentSessions>>>,
    opens: Mutex<HashMap<String, AgentOpen>>,
    sinks: Arc<Mutex<HashMap<String, AgentSink>>>,
    /// Queued mid-turn sends (`message_id -> SentLine`), resolved when `MessageReceived`
    /// arrives and dropped on delivery failure or chat close.
    accepted: Arc<Mutex<HashMap<String, AcceptedSend>>>,
    /// Chats whose last message the agent gave back (a take-over ends the turn it waited for),
    /// until the next one: the room reads it when the chat moves away (`TurnState::unsent`).
    unsent: Arc<Mutex<HashSet<String>>>,
    /// The vault's chat-note writer (one per vault, one slot per chat), built lazily on the
    /// first chat operation (or installed directly by tests). `None` until then.
    writer: Mutex<Option<Arc<ChatNoteWriter>>>,
    /// Builds the writer on first use, so an idle/unconfigured gateway starts no writer thread.
    writer_factory: Mutex<Option<NoteWriterFactory>>,
    /// Test seam: runs after the busy check and before `queue_line` (a session-terminal race).
    #[cfg(test)]
    queue_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Test seam: runs while the session store is built.
    #[cfg(test)]
    build_hook: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    #[cfg(test)]
    pub(crate) shutdowns: std::sync::atomic::AtomicUsize,
}

/// The messages that waited in the agent's queue and will never be sent (`HandOff::dropped`, a
/// `SteerUndelivered`): they wait no longer, and each goes to its chat's note marked unsent, once.
fn record_unsent(
    accepted: &Mutex<HashMap<String, AcceptedSend>>,
    writer: Option<&ChatNoteWriter>,
    message_ids: &[String],
) {
    for message_id in message_ids {
        let Some(send) = accepted.lock().remove(message_id) else {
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

/// The own-write marks for the host's window label: the watcher records the gateway's note
/// writes as Writer's own, so they are not echoed back as outside changes.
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

impl HostAgent {
    pub fn new(host: Arc<dyn Host>, spawner: Spawner, points: Points) -> Self {
        Self {
            host,
            spawner,
            points,
            sessions: Mutex::new(None),
            opens: Mutex::new(HashMap::new()),
            sinks: Arc::new(Mutex::new(HashMap::new())),
            accepted: Arc::new(Mutex::new(HashMap::new())),
            unsent: Arc::default(),
            writer: Mutex::new(None),
            writer_factory: Mutex::new(None),
            #[cfg(test)]
            queue_hook: Mutex::new(None),
            #[cfg(test)]
            build_hook: Mutex::new(None),
            #[cfg(test)]
            shutdowns: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Test seam: a hook run after the busy check and before `queue_line`.
    #[cfg(test)]
    pub(crate) fn set_queue_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.queue_hook.lock() = hook;
    }

    #[cfg(test)]
    pub(crate) fn set_build_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.build_hook.lock() = Some(hook);
    }

    /// Install the vault's chat-note writer directly (tests). Replaces any previous writer after
    /// flushing it.
    #[cfg(test)]
    pub fn set_note_writer(&self, writer: Arc<ChatNoteWriter>) {
        *self.writer_factory.lock() = None;
        self.report_saves(&writer);
        if let Some(old) = self.writer.lock().replace(writer) {
            old.shutdown();
        }
    }

    /// Install the factory that builds the vault's chat-note writer on first chat use: an idle
    /// gateway starts no writer thread. Replaces any previous writer after flushing it.
    pub fn set_note_writer_factory(&self, factory: NoteWriterFactory) {
        if let Some(old) = self.writer.lock().take() {
            old.shutdown();
        }
        *self.writer_factory.lock() = Some(factory);
    }

    fn writer(&self) -> Option<Arc<ChatNoteWriter>> {
        if let Some(writer) = self.writer.lock().clone() {
            return Some(writer);
        }
        let factory = self.writer_factory.lock().clone()?;
        let created = factory();
        let mut slot = self.writer.lock();
        if let Some(existing) = slot.clone() {
            return Some(existing);
        }
        self.report_saves(&created);
        *slot = Some(Arc::clone(&created));
        Some(created)
    }

    /// A chat that is not being saved says so in its own room, once, and once when it is again.
    fn report_saves(&self, writer: &ChatNoteWriter) {
        let sinks = Arc::clone(&self.sinks);
        writer.set_report(Arc::new(move |chat_id, failed| {
            let sink = sinks.lock().get(chat_id).cloned();
            if let Some(sink) = sink {
                sink(AgentNotification::Saving {
                    problem: failed.map(|e| e.save_reason().to_string()),
                });
            }
        }));
    }

    fn existing_writer(&self) -> Option<Arc<ChatNoteWriter>> {
        self.writer.lock().clone()
    }

    #[cfg(test)]
    pub fn has_writer(&self) -> bool {
        self.writer.lock().is_some()
    }

    /// Flush a chat's pending note write now (a control read must see a finished turn before the
    /// debounce elapses). No-op when no writer or slot exists; `Err`: the note on disk is older
    /// than the chat.
    pub fn flush_chat(&self, chat_id: &str) -> Result<(), ChatStoreError> {
        let Some(writer) = self.existing_writer() else {
            return Ok(());
        };
        writer.flush(chat_id).map_or(Ok(()), Err)
    }

    /// Stop the chat's turn; whether there was one. The messages that waited for it are never sent:
    /// the note keeps them, marked so.
    fn stop_turn(&self, sessions: &AgentSessions, chat_id: &str) -> Result<bool, String> {
        let answer = sessions
            .cancel(&self.label(chat_id), chat_id)
            .map_err(|e| e.0)?;
        self.record_dropped(&answer.dropped);
        self.unsent.lock().remove(chat_id);
        Ok(answer.stopped)
    }

    fn record_dropped(&self, message_ids: &[String]) {
        record_unsent(
            &self.accepted,
            self.existing_writer().as_deref(),
            message_ids,
        );
    }

    /// Open the chat's writer slot from the note on disk (lazy: the first send or session start
    /// of a chat). With a missing or unreadable note there is nothing to write into: the chat's
    /// room is told.
    fn ensure_writer_slot(&self, open: &AgentOpen) {
        let Some(writer) = self.writer() else {
            return;
        };
        if writer.note(&open.chat_id).is_some() {
            return;
        }
        let note = chat_store::load(&open.root, &open.chat_id).and_then(|(_, text)| {
            chat_fold::parse_note(&text)
                .map_err(|_| ChatStoreError::Invalid("the chat note could not be read".into()))
        });
        let note = match note {
            Ok(note) => note,
            Err(e) => {
                writer.cannot_save(&open.chat_id, &e);
                return;
            }
        };
        let meta = note.meta.clone();
        let chat = BuildChat {
            title: meta.title.clone(),
            project_path: open
                .project_path
                .clone()
                .or_else(|| meta.project_path.clone()),
            backend_id: open.backend.clone().or_else(|| meta.backend.clone()),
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
        writer.open(&open.chat_id, &open.label, chat, note, owner, epoch);
    }

    /// The one session store, built by the first caller. The lock is held while it is built: a
    /// second first caller would otherwise replace the store a turn already runs in. Nothing below
    /// asks this agent for anything.
    fn sessions(&self) -> Result<Arc<AgentSessions>, String> {
        let mut slot = self.sessions.lock();
        if let Some(s) = slot.as_ref() {
            return Ok(Arc::clone(s));
        }
        let sessions = Arc::new(AgentSessions::with_spawner(
            Timing::default(),
            self.spawner.clone(),
            self.points.clone(),
        )?);
        #[cfg(test)]
        {
            let hook = self.build_hook.lock().clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        let ports = sessions.ports();
        ports.set_project(Arc::new(ProjectLibrary));
        ports.set_settings(Arc::new(HostSettingsPort {
            host: Arc::clone(&self.host),
        }));
        ports.set_guidance(Arc::new(HostGuidance {
            host: Arc::clone(&self.host),
        }));
        ports.set_approvals(Arc::new(HostApprovals {
            host: Arc::clone(&self.host),
        }));
        ports.set_shell_gate(Arc::new(HostGateSource {
            host: Arc::clone(&self.host),
        }));
        if let Some(link) = self.host.app_link_port() {
            ports.set_app_link(link);
        }
        let host_state = Arc::clone(&self.host);
        let state_for = Arc::new(move |label: &str| host_state.ensure_workspace_state(label));
        let data_dir = self.host.app_data_dir();
        let device = Arc::new(move || {
            let dir = data_dir.as_ref()?;
            crate::device::existing_id(dir).or_else(|| crate::device::id(dir).ok())
        });
        ports.set_chats(Arc::new(DesktopChats::new(state_for, device)));
        *slot = Some(Arc::clone(&sessions));
        Ok(sessions)
    }

    fn label(&self, chat_id: &str) -> String {
        self.opens
            .lock()
            .get(chat_id)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| crate::serve::SERVE_LABEL.to_string())
    }

    /// Stop every chat's process and the agent threads (feature stop / exit), flushing the note
    /// writer first.
    pub fn shutdown(&self) {
        #[cfg(test)]
        self.shutdowns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(sessions) = self.sessions.lock().take() {
            sessions.kill_all();
            sessions.stop();
        }
        self.opens.lock().clear();
        self.sinks.lock().clear();
        self.accepted.lock().clear();
        self.unsent.lock().clear();
        *self.writer_factory.lock() = None;
        if let Some(writer) = self.writer.lock().take() {
            writer.shutdown();
        }
    }

    /// The window or vault closed: kill its chats' processes and flush/close their note slots.
    pub fn kill_window(&self, label: &str) {
        if let Some(sessions) = self.sessions.lock().clone() {
            sessions.kill_window(label);
        }
        if let Some(writer) = self.existing_writer() {
            let chats: Vec<String> = self
                .opens
                .lock()
                .iter()
                .filter(|(_, o)| o.label == label)
                .map(|(id, _)| id.clone())
                .collect();
            for chat_id in chats {
                let _ = writer.close(&chat_id);
            }
        }
    }

    fn start_chat(&self, sessions: &Arc<AgentSessions>, open: &AgentOpen) -> Result<(), String> {
        let sink = self
            .sinks
            .lock()
            .get(&open.chat_id)
            .cloned()
            .ok_or_else(|| "the chat has no gateway sink".to_string())?;
        let sessions_for_sink = Arc::clone(sessions);
        let chat_for_sink = open.chat_id.clone();
        let mapped = Arc::clone(&sink);
        let writer_for_sink = self.writer();
        let accepted_for_sink = Arc::clone(&self.accepted);
        let unsent_for_sink = Arc::clone(&self.unsent);
        let event_sink: crate::agent::session::Sink = Arc::new(move |env| {
            // the chat note's fold sees every event (session id, messages, turns) before the
            // gateway's notification mapping
            if let Some(writer) = &writer_for_sink {
                let lookup = |message_id: &str| {
                    accepted_for_sink
                        .lock()
                        .get(message_id)
                        .map(|send| send.line.clone())
                };
                writer.event(
                    &chat_for_sink,
                    &env.event,
                    chat_store::now_ms(),
                    Some(&lookup),
                );
            }
            match &env.event {
                AgentEvent::MessageReceived { message_id } => {
                    accepted_for_sink.lock().remove(message_id);
                }
                AgentEvent::SteerUndelivered { message_id } => {
                    // before it stops waiting: who asks in between must see one or the other
                    unsent_for_sink.lock().insert(chat_for_sink.clone());
                    record_unsent(
                        &accepted_for_sink,
                        writer_for_sink.as_deref(),
                        std::slice::from_ref(message_id),
                    );
                }
                _ => {}
            }
            let is_shell = |tool: &str| {
                sessions_for_sink
                    .by_chat(&chat_for_sink)
                    .is_some_and(|s| s.backend().tools().is_shell(tool))
            };
            if let Some(n) = notification_from_event(&env.event, &is_shell) {
                mapped(n);
            }
        });
        // the one `start` takes for a chat with no live session, as this one is
        let backend = sessions
            .backend_for(open.backend.as_deref())
            .map_err(|e| e.0)?;
        let settings = self.chat_settings(&backend, open.model.as_deref())?;
        // resume the CLI session the note records, if any (a fresh note starts fresh)
        let resume_session_id = chat_store::load(&open.root, &open.chat_id)
            .ok()
            .and_then(|(_, text)| chat_store::meta_from_text(&text).ok().flatten())
            .and_then(|meta| meta.session_id);
        let request = StartSessionRequest {
            chat_id: open.chat_id.clone(),
            project_path: open.project_path.clone(),
            resume_session_id,
            settings,
            append_system_prompt: None,
            backend: open.backend.clone(),
        };
        let skills_bundle = self
            .host
            .skills_bundle_home()
            .and_then(|home| crate::managed_skills::Bundle::open(&home));
        let app_data = self.host.app_data_dir();
        let cli_dir = app_data.as_deref().and_then(|dir| {
            crate::agent::cli_launcher::dir_for(self.host.spawn_identity().as_ref(), dir)
        });
        let inject_agents_md = InjectAgentsMd::parse(
            host_text(&*self.host, SERVE_LABEL, "agent.inject-agents-md").as_deref(),
        );
        let host_state = Arc::clone(&self.host);
        let state_for = Arc::new(move |label: &str| host_state.ensure_workspace_state(label));
        let data_dir = self.host.app_data_dir();
        let device = Arc::new(move || {
            let dir = data_dir.as_ref()?;
            crate::device::existing_id(dir).or_else(|| crate::device::id(dir).ok())
        });
        let chats = Arc::new(DesktopChats::new(state_for, device));
        let sources = self.host.index_registry().map(|registry| {
            Arc::new(HostVaultIndex::new(
                registry,
                open.label.clone(),
                open.root.clone(),
            )) as Arc<dyn SourceIndex + Send + Sync>
        });
        let params = assemble_start(
            sessions.ports(),
            chats,
            StartInput {
                label: open.label.clone(),
                root: open.root.clone(),
                request,
                inject_agents_md,
                cli_dir,
                app_data,
                skills_bundle,
                user_skills: None,
                denied_skills: Vec::new(),
                sources,
                sink: event_sink,
                origin: SessionOrigin::HostGateway,
                credentials: Arc::new(HostCredentialsPort {
                    host: Arc::clone(&self.host),
                }),
                note_exists: None,
            },
        );
        // the start request already carries `open.model`; a second set_model would clear the
        // configured effort (a spawn flag) and is never needed here
        sessions.start(params).map_err(|e| e.0)?;
        Ok(())
    }

    /// The existing sessions, if the gateway has started one (for the host chat lookup, M4).
    pub fn existing_sessions(&self) -> Option<Arc<AgentSessions>> {
        self.sessions.lock().clone()
    }

    /// The session store, built lazily if needed (control follow/ownership only: a paired desktop
    /// explicitly asked, unlike a tool lookup).
    pub fn ensured_sessions(&self) -> Option<Arc<AgentSessions>> {
        self.sessions().ok()
    }

    /// Whether this host still holds a session for `chat_id` (removed when its process exits).
    #[cfg(test)]
    pub fn has_session(&self, chat_id: &str) -> bool {
        let sessions = self.sessions.lock().clone();
        sessions.is_some_and(|s| s.by_chat(chat_id).is_some())
    }

    /// The live session's effort for a chat (tests of `/model` keeping the configured effort).
    #[cfg(test)]
    pub fn session_effort(&self, label: &str, chat_id: &str) -> Option<Option<Effort>> {
        let sessions = self.sessions.lock().clone()?;
        let session = sessions.get(label, chat_id).ok()?;
        Some(session.effort())
    }
}

impl AgentPort for HostAgent {
    fn open(&self, request: AgentOpen, sink: AgentSink) {
        self.sinks.lock().insert(request.chat_id.clone(), sink);
        self.opens.lock().insert(request.chat_id.clone(), request);
    }

    fn is_open(&self, chat_id: &str) -> bool {
        self.opens.lock().contains_key(chat_id)
    }

    fn turn_state(&self, chat_id: &str) -> TurnState {
        let sessions = self.sessions.lock().clone();
        TurnState {
            running: sessions
                .and_then(|s| s.by_chat(chat_id))
                .is_some_and(|s| s.is_working()),
            waiting: self
                .accepted
                .lock()
                .values()
                .any(|send| send.chat_id == chat_id),
            unsent: self.unsent.lock().contains(chat_id),
        }
    }

    fn told_unsent(&self, chat_id: &str) {
        self.unsent.lock().remove(chat_id);
    }

    fn request_ownership(
        &self,
        chat_id: &str,
        host_device_id: &str,
        owner_device_id: &str,
        cancel: &crate::features::scope::CancelToken,
    ) -> super::core::agent::OwnershipRequestResult {
        use super::core::agent::OwnershipRequestResult;
        let timeout = super::core::agent::OWNERSHIP_ASK_TIMEOUT;
        let deadline_ms =
            crate::features::recovery::now_ms().saturating_add(timeout.as_millis() as u64);
        let args = serde_json::json!({
            "chatId": chat_id,
            "hostDeviceId": host_device_id,
            "requester": "host",
            "deadlineMs": deadline_ms,
        });
        match self
            .host
            .ask_device(owner_device_id, "ownership.request", args, timeout, cancel)
        {
            Ok(value) => {
                if value.get("accepted").and_then(serde_json::Value::as_bool) == Some(true) {
                    let markdown = value
                        .get("markdown")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    match value
                        .get("epoch")
                        .and_then(serde_json::Value::as_u64)
                        .map(|e| e as u32)
                    {
                        Some(epoch) if !markdown.is_empty() => {
                            OwnershipRequestResult::Accepted { markdown, epoch }
                        }
                        _ => OwnershipRequestResult::Failed,
                    }
                } else {
                    // a refusal this host does not know reads as no typed reason
                    OwnershipRequestResult::Refused(
                        value
                            .get("refusal")
                            .and_then(|r| serde_json::from_value(r.clone()).ok()),
                    )
                }
            }
            Err(e) if e == "offline" => OwnershipRequestResult::Offline,
            Err(e) if e == "timeout" => OwnershipRequestResult::TimedOut,
            Err(e) if e.starts_with("refused:") => OwnershipRequestResult::Refused(None),
            Err(_) => OwnershipRequestResult::Failed,
        }
    }

    fn send(&self, chat_id: &str, text: &str) -> Result<(), String> {
        let sessions = self.sessions()?;
        let open = self
            .opens
            .lock()
            .get(chat_id)
            .cloned()
            .ok_or_else(|| "chat is not open".to_string())?;
        self.ensure_writer_slot(&open);
        self.unsent.lock().remove(chat_id);
        let message_id = uuid::Uuid::new_v4().to_string();
        // A message written while a turn runs goes through the queue path (as the pane does): the
        // note must not record it yet (`record_send` clears the in-flight assistant events); the
        // CLI's `message-received` receipt places it in order through the accepted-send table.
        let busy = sessions
            .by_chat(chat_id)
            .is_some_and(|s| !s.is_terminal() && s.is_working());
        if busy {
            self.accepted.lock().insert(
                message_id.clone(),
                AcceptedSend {
                    chat_id: chat_id.to_string(),
                    line: SentLine {
                        text: text.to_string(),
                        context: Vec::new(),
                    },
                },
            );
            #[cfg(test)]
            if let Some(hook) = self.queue_hook.lock().clone() {
                hook();
            }
            match sessions.queue_line(&open.label, chat_id, &message_id, text.to_string(), &[]) {
                Ok(handoff) => {
                    if handoff.dropped.iter().any(|d| d == &message_id) {
                        self.accepted.lock().remove(&message_id);
                        return Err(NOT_ACCEPTED.into());
                    }
                    return Ok(());
                }
                Err(e) => {
                    self.accepted.lock().remove(&message_id);
                    // the session ended between the busy check and queue_line: fall back to
                    // the idle path (restart + send) instead of failing the user's message
                    if !sessions.by_chat(chat_id).is_none_or(|s| s.is_terminal()) {
                        return Err(e.0);
                    }
                }
            }
        }
        // record the accepted send in the chat note first (marked unsent), then clear the mark
        // when the backend takes it
        let writer = self.writer();
        if let Some(writer) = &writer {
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
        }
        if sessions.by_chat(chat_id).is_none_or(|s| s.is_terminal()) {
            self.start_chat(&sessions, &open)?;
        }
        let handoff = sessions
            .send(&open.label, chat_id, &message_id, text.to_string(), &[])
            .map_err(|e| e.0)?;
        if handoff.dropped.iter().any(|d| d == &message_id) {
            // the backend dropped the message: leave it unsent in the note and tell the chat
            return Err(NOT_ACCEPTED.into());
        }
        if let Some(writer) = &writer {
            writer.mark_delivered(chat_id, &message_id);
        }
        Ok(())
    }

    fn close_chat(&self, chat_id: &str) {
        // archived or deleted: stop the turn, close the session (terminal, process shut down)
        // before dropping the note slot and maps
        if let Some(sessions) = self.sessions.lock().clone() {
            let _ = self.stop_turn(&sessions, chat_id);
            if let Ok(answer) = sessions.close(&self.label(chat_id), chat_id) {
                self.record_dropped(&answer.dropped);
            }
        }
        if let Some(writer) = self.existing_writer() {
            let _ = writer.close(chat_id);
        }
        self.accepted
            .lock()
            .retain(|_, send| send.chat_id != chat_id);
        self.unsent.lock().remove(chat_id);
        self.opens.lock().remove(chat_id);
        self.sinks.lock().remove(chat_id);
    }

    fn cancel(&self, chat_id: &str) -> Result<bool, String> {
        self.stop_turn(&*self.sessions()?, chat_id)
    }

    fn permission(
        &self,
        chat_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions
            .permission(&label, chat_id, request_id, decision, None, None, None)
            .map_err(|e| e.0)
    }

    fn answer_question(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions
            .answer_question(&label, chat_id, request_id, answers)
            .map_err(|e| e.0)
    }

    fn finish_secret_row(
        &self,
        chat_id: &str,
        request_id: &str,
        name: &str,
        outcome: crate::agent::events::SecretOutcome,
    ) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions
            .finish_secret_row(&label, chat_id, request_id, name, outcome)
            .map_err(|e| e.0)
    }

    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String> {
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            if !crate::agent::session::valid_model_name(m) {
                return Err("invalid model name".into());
            }
        }
        let open = {
            let mut opens = self.opens.lock();
            opens.get_mut(chat_id).map(|open| {
                open.model = model.map(str::to_string);
                open.clone()
            })
        };
        if let Some(open) = &open {
            self.ensure_writer_slot(open);
        }
        if let Some(writer) = self.writer() {
            writer.set_chosen_model(chat_id, Some(model.map(str::to_string)));
        }
        let Some(sessions) = self.sessions.lock().clone() else {
            return Ok(());
        };
        let Some(session) = sessions.by_chat(chat_id) else {
            return Ok(());
        };
        let label = self.label(chat_id);
        let backend = session.backend();
        // keep the host's configured effort: a set_model with `None` effort would clear it
        let settings = self.chat_settings(backend, model)?;
        let model = if backend.blank_is_own_default() {
            model.map(str::to_string)
        } else {
            settings.model
        };
        sessions
            .set_model(&label, chat_id, model, settings.effort)
            .map_err(|e| e.0)
    }

    fn permission_mode(&self) -> String {
        host_permission_mode(&*self.host).as_cli_arg().to_string()
    }

    fn apply_permission_mode(&self) {
        let Some(sessions) = self.sessions.lock().clone() else {
            return;
        };
        let mode = host_permission_mode(&*self.host);
        let opens: Vec<AgentOpen> = self.opens.lock().values().cloned().collect();
        for open in opens {
            // a chat without a session starts with the setting
            let mode = sessions.permission_mode_for(&open.root, open.project_path.as_deref(), mode);
            let _ = sessions.set_permission_mode(&open.label, &open.chat_id, mode);
        }
    }

    fn changes_excerpt(&self, chat_id: &str, turn_id: &str) -> Option<Vec<String>> {
        let sessions = self.sessions.lock().clone()?;
        let open = self.opens.lock().get(chat_id).cloned()?;
        let detail = sessions.changes().detail(chat_id, turn_id, &open.root)?;
        let mut lines = Vec::new();
        for file in detail.files {
            for row in file.rows {
                let prefix = match row.kind {
                    DiffRowKind::Add => "+",
                    DiffRowKind::Del => "-",
                    DiffRowKind::Context => " ",
                };
                lines.push(format!("{prefix}{}", row.text));
            }
        }
        Some(lines)
    }

    fn default_agent(&self) -> String {
        crate::features::default_agent_backend(&*self.host, Some(&self.points))
    }

    fn list_agents(&self) -> Vec<String> {
        crate::features::live_agent_backends(&*self.host, &self.points)
    }

    fn list_models(&self, backend: Option<&str>) -> Vec<AgentModel> {
        let Some(dir) = self.host.app_data_dir() else {
            return Vec::new();
        };
        let backend = backend
            .map(str::to_string)
            .unwrap_or_else(|| self.default_agent());
        let kept = crate::agent::model_cache::read(&dir, &backend).unwrap_or_default();
        self.sessions()
            .and_then(|s| s.backend_for(Some(&backend)).map_err(|e| e.0))
            .map(|b| self.offered(&b, kept))
            .unwrap_or_default()
    }

    fn fetch_models(&self, backend: &str) -> Result<Vec<AgentModel>, String> {
        let sessions = self.sessions()?;
        let backend = sessions.backend_for(Some(backend)).map_err(|e| e.0)?;
        let override_path = host_text(&*self.host, SERVE_LABEL, backend.ops().binary_setting());
        let vault = self.host.open_windows().into_iter().next();
        let listed = sessions.list_models(
            &backend,
            override_path.as_deref(),
            self.host.app_data_dir().as_deref(),
            vault
                .as_ref()
                .map(|(label, root)| (label.as_str(), root.as_path())),
        )?;
        Ok(self.offered(&backend, listed))
    }
}

impl HostAgent {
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
        let mut listed = self.list_models(Some(backend.id));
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
}

/// The host's permission mode, the same for every backend.
pub fn host_permission_mode(host: &dyn Host) -> AgentPermissionMode {
    super::core::config::permission_mode(|key: &str| host.global_setting(key))
}

/// The host's `agent.*` settings as the agent core's `AgentSettings` (the same keys the desktop
/// pane sends in `agent_start`; the program, the model and the effort are the backend's own,
/// `keys`). The gateway never overrides the host's permission mode.
pub fn host_agent_settings(host: &dyn Host, keys: &SettingKeys) -> AgentSettings {
    agent_settings_from(keys, |key| host.global_setting(key))
}

/// Build [`AgentSettings`] from a settings lookup; every absent key falls back to the agent
/// feature's schema default, so the host view and the schema spell the same defaults once.
pub fn agent_settings_from(
    keys: &SettingKeys,
    get: impl Fn(&str) -> Option<crate::config::ConfigValue>,
) -> AgentSettings {
    let setting = |key: &str| get(key).or_else(|| crate::config::schema_default(key));
    let string = |key: &str| setting(key).and_then(|v| v.text());
    let list = |key: &str| setting(key).map(|v| v.list()).unwrap_or_default();
    let boolean = |key: &str| setting(key).and_then(|v| v.as_bool()).unwrap_or(false);
    let effort = string(&keys.effort).and_then(|s| match s.as_str() {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    });
    let memory = match string("agent.memory").as_deref() {
        Some("vault") => AgentMemory::Vault,
        Some("off") => AgentMemory::Off,
        _ => AgentMemory::Default,
    };
    AgentSettings {
        binary_path: string(&keys.binary_path),
        model: string(&keys.model),
        effort,
        permission_mode: super::core::config::permission_mode(&get),
        allowed_tools: list("agent.allowed-tools"),
        disallowed_tools: list("agent.disallowed-tools"),
        orchestrate: boolean("agent.orchestrate"),
        show_thinking: boolean("agent.show-thinking"),
        auto_reload: boolean("agent.auto-reload"),
        memory,
        tier_models: Default::default(),
    }
}

/// [`SettingsPort`] over the host's own settings: it has one layer, whatever the session's label.
struct HostSettingsPort {
    host: Arc<dyn Host>,
}

impl SettingsPort for HostSettingsPort {
    fn list(&self, _label: &str, key: &str) -> Vec<String> {
        host_list(&*self.host, SERVE_LABEL, key)
    }

    fn number(&self, _label: &str, key: &str) -> Option<f64> {
        host_number(&*self.host, SERVE_LABEL, key)
    }
}

struct HostGuidance {
    host: Arc<dyn Host>,
}

impl GuidancePort for HostGuidance {
    fn guidance(&self) -> crate::features::guidance::Guidance {
        crate::features::agent_guidance_host(&*self.host)
    }
}

struct HostApprovals {
    host: Arc<dyn Host>,
}

impl ApprovalsPort for HostApprovals {
    fn approved(&self, project: &Path, names: &[String]) -> bool {
        let project = project.to_string_lossy();
        self.host
            .secrets()
            .and_then(|s| s.approved(&project, names).ok())
            .unwrap_or(false)
    }

    fn approve(&self, _project: &Path, _names: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn shell_rules(&self, project: &Path) -> Vec<String> {
        let project = project.to_string_lossy();
        self.host
            .secrets()
            .and_then(|s| s.shell_rules(&project).ok())
            .unwrap_or_default()
    }

    fn confirm_shell_chat(&self, _rules: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn allow_shell(&self, _project: &Path, _rules: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.host
            .secrets()
            .and_then(|s| s.folder_choices().ok())
            .unwrap_or_default()
    }

    fn approve_for_chat(
        &self,
        _names: &[String],
        _folders: &[crate::pysandbox::grants::Folder],
        _online: bool,
    ) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }
}

struct HostGateSource {
    host: Arc<dyn Host>,
}

impl GateSource for HostGateSource {
    fn data(&self, root: &Path) -> GateData {
        let inner: Arc<dyn GateSource> = match self.host.spawn_identity() {
            Some(identity) => Arc::new(crate::agent::gate_source::DiskGateSource::for_host(
                identity,
            )),
            None => match self.host.app_data_dir() {
                Some(dir) => Arc::new(crate::agent::gate_source::DiskGateSource::for_bare_host(
                    dir,
                )),
                None => Arc::new(NoGateData),
            },
        };
        inner.data(root)
    }
}

struct HostCredentialsPort {
    host: Arc<dyn Host>,
}

impl CredentialsPort for HostCredentialsPort {
    fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
        crate::serve::agents::injected_env_for(self.host.secrets(), backend)
    }
}
