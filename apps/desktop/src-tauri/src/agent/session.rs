//! The session registry (chat id -> [`Session`]), the per-chat event log and the facade the Tauri
//! commands call. Spec section 8 (process lifecycle) and 11.
//!
//! - one process per chat tab, at most `agent.max-concurrent-chats` per window (idle ones are
//!   ended to make room, `Shared::end_least_active_idle`);
//! - events are numbered per chat from 1 (`seq`), kept in a ring of the last 2,000 for
//!   `agent_snapshot`, and emitted by one pump thread per chat; consecutive `text-delta`s of one
//!   block that are still waiting to be emitted are merged, nothing else is ever dropped or
//!   reordered (spec 3.5);
//! - sessions die with their window, vault, trust and the app (`kill_window`, `kill_root`,
//!   `kill_all`) and after 30 idle minutes (resumed on the next message).

use super::api::{CardLook, BACKENDS};
use super::backend::{self, is_uuid, Backend};
use super::card_note::CardNote;
use super::cards::{
    self, CardClaim, CardCx, CardEnd, CardKind, CardPlace, CardReply, CardView, ClosedCard,
    OpenCard, OpenCards,
};
use super::changes::ChangeStore;
use super::cli_launcher::Launcher;
use super::config_sync::{self, CliMcpProbe, McpProbe, Msg, Worker};
use super::events::*;
use super::files::{self, FilePart, Outgoing};
use super::follow::FollowHub;
use super::mcp_menu::{McpCache, Switches};
use super::mcp_wiring;
use super::memory;
use super::model_cache::Probes;
use super::ports::{AgentPorts, InjectAgentsMd, SpawnContext};
use super::project_context::{SourceIndex, SpawnSources};
use super::roles::{Flags, RenderInput};
use super::route_memory;
use super::runner::{Session, SessionInit};
use super::tool_route::{self, Rendering, Route, RouteState};
use super::transport::{LaunchConfig, SpawnError};
use super::writer_prompt::MemoryNote;
use crate::features::guidance::Guidance;
use crate::features::points::Points;
use crate::features::scope::Spawner;
use crate::managed_skills::{Bundle, UserSkills};
use crate::plugin_proc::ProcManager;
use parking_lot::{Condvar, Mutex};
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

pub const RING_CAP: usize = 2000;

/// Emits one envelope to the window that owns the chat.
pub type Sink = Arc<dyn Fn(AgentEventEnvelope) + Send + Sync>;

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Interrupt without a `turn-finished` for this long: kill the group.
    pub cancel_grace: Duration,
    /// Graceful close: stdin ends, then the group is signalled after this.
    pub close_grace: Duration,
    /// SIGTERM, then SIGKILL after this.
    pub term_to_kill: Duration,
    pub idle_after: Duration,
    pub reaper_every: Duration,
    /// Quiet time after the last watched config change before a restart (a burst is one change).
    pub config_debounce: Duration,
    /// Waits before the 1st, 2nd and 3rd MCP re-check; the last repeats (`config_sync::backoff`).
    pub mcp_backoff: [Duration; 3],
    /// A `claude mcp list` run is killed after this.
    pub mcp_probe_timeout: Duration,
    /// A steer (or a queued line whose turn ended) the CLI has not echoed after this long is
    /// reported undelivered. Measured: the echo
    /// follows the aborted turn's `result` within about a second, so this only catches a broken
    /// process.
    pub steer_ack: Duration,
    /// The CLI answers a cancel of a waiting line (`Session::unqueue`) within this long.
    pub unqueue_ack: Duration,
    /// How long a Writer server still `pending` after `init` is given before the shell becomes the
    /// route (`tool_route::startup_grace`: Claude's `MCP_TIMEOUT`, else its 30 s default).
    pub route_grace: Duration,
    /// How long the CLI has to answer the hook registration before it counts as refused.
    pub hook_answer_wait: Duration,
    /// The longest a chat's send waits for the contributors of `agent.turn-started`
    /// ([`super::api::TURN_STARTED_LIMIT`]); then it goes on without them.
    pub turn_started_limit: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            cancel_grace: Duration::from_secs(5),
            close_grace: Duration::from_secs(3),
            term_to_kill: Duration::from_secs(3),
            idle_after: Duration::from_secs(30 * 60),
            reaper_every: Duration::from_secs(30),
            config_debounce: Duration::from_secs(2),
            mcp_backoff: [
                Duration::from_secs(60),
                Duration::from_secs(120),
                Duration::from_secs(300),
            ],
            mcp_probe_timeout: config_sync::MCP_LIST_TIMEOUT,
            steer_ack: Duration::from_secs(30),
            unqueue_ack: Duration::from_secs(5),
            route_grace: tool_route::startup_grace(std::env::var("MCP_TIMEOUT").ok().as_deref()),
            hook_answer_wait: super::transport::HOOK_ANSWER_WAIT,
            turn_started_limit: super::api::TURN_STARTED_LIMIT,
        }
    }
}

// ------------------------------------------------------------------------------ event log

struct LogInner {
    next_seq: u64,
    /// The highest `seq` whose sink call returned: what has actually been published (to the
    /// follow hub and the note writer), never events still queued in `outbox` or being delivered.
    published: u64,
    outbox: VecDeque<AgentEventEnvelope>,
    ring: VecDeque<AgentEventEnvelope>,
    /// The cards that are open as far as the events above say: one lock, so the two always agree.
    cards: OpenCards,
    closed: bool,
}

impl LogInner {
    fn enqueue(&mut self, chat_id: &str, event: AgentEvent) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.outbox.push_back(AgentEventEnvelope {
            chat_id: chat_id.to_string(),
            seq,
            event,
        });
    }
}

impl FollowTail {
    /// The tail of a chat with no session.
    pub fn none(after_seq: u64) -> Self {
        Self {
            state: AgentSessionState::Ended,
            events: Vec::new(),
            gap: after_seq > 0,
            head: 0,
            stream: None,
        }
    }
}

/// A secret an open card needs and the host does not have.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct WantedSecret {
    pub name: String,
    pub label: String,
    pub chat_id: String,
    pub card_id: String,
    /// The chat's project folder: what the secret is granted for.
    pub project: String,
    /// The card asks for the secret itself, so storing it answers it.
    pub asks: bool,
}

/// What a follower gets at once: see [`AgentSessions::follow_snapshot`].
#[derive(Debug)]
pub struct FollowTail {
    pub state: AgentSessionState,
    /// The events after the asked seq.
    pub events: Vec<AgentEventEnvelope>,
    /// They do not continue what the follower has: it reads the note.
    pub gap: bool,
    /// The highest published seq (0 with no session).
    pub head: u64,
    /// The stream the seqs belong to (`None` with no session).
    pub stream: Option<String>,
}

pub struct EventLog {
    chat_id: String,
    /// Names this log's `seq` numbering: another log of the same chat counts from 1 again.
    stream: String,
    sink: Sink,
    inner: Mutex<LogInner>,
    wake: Condvar,
}

impl EventLog {
    /// Starts the log's pump thread on `spawner`; an `Err` is a host that has stopped.
    pub fn new(chat_id: String, sink: Sink, spawner: &Spawner) -> std::io::Result<Arc<EventLog>> {
        let log = Arc::new(EventLog {
            chat_id,
            stream: uuid::Uuid::new_v4().to_string(),
            sink,
            inner: Mutex::new(LogInner {
                next_seq: 1,
                published: 0,
                outbox: VecDeque::new(),
                ring: VecDeque::new(),
                cards: OpenCards::default(),
                closed: false,
            }),
            wake: Condvar::new(),
        });
        let pump = Arc::clone(&log);
        spawner.spawn("agent-events", move |_| pump.pump())?;
        Ok(log)
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub fn push(&self, event: AgentEvent) {
        let mut g = self.inner.lock();
        if g.closed {
            return;
        }
        let Some(event) = g.cards.observe(event) else {
            // it closes a card whose answer is being given: it follows that answer
            return;
        };
        if let (
            AgentEvent::TextDelta {
                message_id,
                block_index,
                text,
            },
            Some(AgentEventEnvelope {
                event:
                    AgentEvent::TextDelta {
                        message_id: last_message,
                        block_index: last_block,
                        text: last_text,
                    },
                ..
            }),
        ) = (&event, g.outbox.back_mut())
        {
            if message_id == last_message && block_index == last_block {
                last_text.push_str(text);
                return;
            }
        }
        g.enqueue(&self.chat_id, event);
        self.wake.notify_one();
    }

    /// Takes an open card for an answer from `place` ([`super::cards::CardClaim`]).
    pub(crate) fn claim_card(&self, id: &str, place: CardPlace) -> Result<AgentEvent, String> {
        self.inner.lock().cards.claim(id, place)
    }

    /// The end of a claim: how the card ended, or `None` when no answer was given.
    pub(crate) fn settle_card(&self, id: &str, end: Option<CardEnd>) {
        let mut g = self.inner.lock();
        let events = g.cards.settle(id, end);
        if g.closed {
            return;
        }
        for event in events {
            g.enqueue(&self.chat_id, event);
        }
        self.wake.notify_one();
    }

    /// The events that opened the cards that are open now, and one of them by its card's id.
    pub(crate) fn open_cards(&self) -> Vec<AgentEvent> {
        self.inner.lock().cards.events()
    }

    /// [`OpenCards::stop`].
    pub(super) fn stop_cards(&self) -> Vec<String> {
        self.inner.lock().cards.stop()
    }

    /// [`OpenCards::forget`].
    fn forget_card(&self, id: &str) {
        self.inner.lock().cards.forget(id);
    }

    pub(crate) fn open_card(&self, id: &str) -> Option<AgentEvent> {
        self.inner.lock().cards.event(id)
    }

    /// No more events after this; the pump delivers what is queued and ends.
    pub fn close(&self) {
        let mut g = self.inner.lock();
        g.closed = true;
        self.wake.notify_all();
    }

    pub fn snapshot(&self, after_seq: u64) -> Vec<AgentEventEnvelope> {
        self.snapshot_with_gap(after_seq).0
    }

    /// The highest seq the host has **published** (0 on a fresh log; an event still queued in
    /// the outbox or inside the sink is not published yet): what a resync snapshot reports as
    /// `afterSeq` so a follower restarts from the host's head, never its stale `after`, and never
    /// skips an event its note read has not seen.
    pub fn head(&self) -> u64 {
        self.inner.lock().published
    }

    /// Has every pushed event left through the sink?
    fn delivered(&self) -> bool {
        let g = self.inner.lock();
        g.published + 1 == g.next_seq
    }

    /// `(events after after_seq, resync)`: `resync` is true when the requested seq can no longer
    /// be continued from the ring (trimmed past `after_seq + 1`), or the client is ahead of the
    /// host's sequence. The ring holds the last [`RING_CAP`] events; the caller with no events
    /// and a gap reads the note (`chat.read`) and resumes from the snapshot's `after_seq`.
    pub fn snapshot_with_gap(&self, after_seq: u64) -> (Vec<AgentEventEnvelope>, bool) {
        let g = self.inner.lock();
        let events: Vec<AgentEventEnvelope> = g
            .ring
            .iter()
            .chain(g.outbox.iter())
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect();
        let gap = if after_seq == 0 {
            false
        } else if let Some(first) = events.first() {
            first.seq != after_seq.saturating_add(1)
        } else {
            // nothing new: a client ahead of the host's next seq needs a resync, while one at
            // the current head is caught up
            after_seq.saturating_add(1) > g.next_seq
        };
        (events, gap)
    }

    fn pump(&self) {
        loop {
            let batch: Vec<AgentEventEnvelope> = {
                let mut g = self.inner.lock();
                while g.outbox.is_empty() && !g.closed {
                    self.wake.wait(&mut g);
                }
                if g.outbox.is_empty() {
                    return;
                }
                let batch: Vec<_> = g.outbox.drain(..).collect();
                for e in &batch {
                    if g.ring.len() == RING_CAP {
                        g.ring.pop_front();
                    }
                    g.ring.push_back(e.clone());
                }
                batch
            };
            for e in batch {
                let seq = e.seq;
                (self.sink)(e);
                self.inner.lock().published = seq;
            }
        }
    }
}

// --------------------------------------------------------------------------- registry

pub(crate) struct Shared {
    pub procs: Arc<ProcManager>,
    pub ports: Arc<AgentPorts>,
    pub sessions: Mutex<HashMap<String, Arc<Session>>>,
    /// Serialises "count the window's live processes, then take a slot".
    pub gate: Mutex<()>,
    /// Notified (with `gate`) when a chat's process exits: a start waiting for room counts again.
    pub exited: Condvar,
    pub timing: Timing,
    /// In-memory pre-turn snapshots behind the "Changes" card (`changes.rs`).
    pub changes: Arc<ChangeStore>,
    /// To the config worker (`config_sync::Worker`): watcher paths and MCP status reports.
    pub config_tx: Mutex<Sender<Msg>>,
    /// The host's threads and processes (`features::scope`): every thread and child of the agent
    /// starts here, so stopping the feature ends them.
    pub spawn: Spawner,
    /// The owned points of the agent (`api.rs`): the runner emits through it, so a test core and
    /// an app each have their own registry.
    pub points: Points,
    /// The MCP servers every backend and vault last showed (`mcp_menu.rs`).
    pub mcp: McpCache,
    /// The sign-ins to MCP servers that wait for their answer (`mcp_auth.rs`).
    pub mcp_auth: super::mcp_auth::Attempts,
    /// The program's own list command, as a port (`BackendOps::mcp_list` uses it).
    pub probe: Arc<dyn McpProbe>,
    /// The model-list probe: one at a time in the agent, released with it (`model_cache.rs`).
    pub model_probes: Probes,
    /// Live follow subscribers (`agent/follow.rs`), fed once by the wrapped session sink.
    pub follow: Arc<FollowHub>,
    /// The per-chat handoff gates (spec §3.3 step 2): a chat being handed off refuses new input
    /// and starts; other chats are unaffected.
    pub handoff_gates: Mutex<HashSet<String>>,
}

impl Shared {
    /// Which MCP servers of `backend` are on, read now; `None`: it has no switches.
    pub(crate) fn mcp_switches(&self, label: &str, backend: &Backend) -> Option<Switches> {
        let spec = backend.ops().mcp_switches()?;
        let switched = self.ports.settings().list(label, spec.setting);
        Some(Switches::new(&spec, switched))
    }

    /// Never blocks; a worker that is gone (app exit) drops the message.
    pub(crate) fn send_config(&self, msg: Msg) {
        let _ = self.config_tx.lock().send(msg);
    }
}

/// The setting that bounds the chats of a window that run a process of their own.
pub const PROCESS_LIMIT_KEY: &str = "agent.max-concurrent-chats";

/// The schema's entry for [`PROCESS_LIMIT_KEY`]: default, bounds and label (the one place they
/// are written is `features/agent/settings.schema.json`).
struct LimitDef {
    default: f64,
    min: f64,
    max: f64,
    label: String,
    category: String,
}

fn limit_def() -> &'static LimitDef {
    static DEF: std::sync::OnceLock<LimitDef> = std::sync::OnceLock::new();
    DEF.get_or_init(|| {
        let d = crate::config::settings_schema()
            .into_iter()
            .find(|d| d.key == PROCESS_LIMIT_KEY)
            .expect("the process limit is in the schema");
        LimitDef {
            default: d.default.as_f64().expect("the process limit is a number"),
            min: d.min.expect("the process limit has a minimum"),
            max: d.max.expect("the process limit has a maximum"),
            label: d.label,
            category: d.category,
        }
    })
}

/// A stored limit within the schema's bounds (whole; a value that is not a finite number is the
/// default, said once in the log).
pub fn clamp_limit(stored: Option<f64>) -> usize {
    static WARNED: std::sync::Once = std::sync::Once::new();
    let def = limit_def();
    let v = match stored {
        Some(v) if !v.is_finite() => {
            WARNED.call_once(|| {
                log::warn!(target: "agent", "agent: {PROCESS_LIMIT_KEY} is not a number, using its default");
            });
            def.default
        }
        Some(v) => v,
        None => def.default,
    };
    v.round().clamp(def.min, def.max) as usize
}

/// "1 chat is", "4 chats are".
fn chats_are(n: usize) -> String {
    if n == 1 {
        "1 chat is".to_string()
    } else {
        format!("{n} chats are")
    }
}

/// The words of a start refused at the window's limit: every chat that holds a place is in use
/// (a turn, a card, a queued message, a start or a close), since idle ones are ended to make
/// room. The way to raise the limit is named while it can be raised.
pub fn limit_text(limit: usize) -> String {
    let def = limit_def();
    let raise = if (limit as f64) < def.max {
        format!(
            ", or raise \"{}\" in Settings > {}",
            def.label, def.category
        )
    } else {
        String::new()
    };
    format!(
        "{} in use in this window, the most at once. Stop one or wait for it to finish{raise}.",
        chats_are(limit)
    )
}

/// The words of a start refused because the agent's processes are at their cap across every
/// window (`plugin_proc::MAX_PROCS`) and none of them is idle.
pub fn full_text() -> String {
    format!(
        "{} in use across Writer's windows, the most at once. Stop one to start this one.",
        chats_are(crate::plugin_proc::MAX_PROCS)
    )
}

impl Shared {
    /// The chats of window `label` that hold a place: a process of their own that is running,
    /// starting or closing (a chat on a shared server holds none).
    pub fn live_in_window(&self, label: &str) -> usize {
        let sessions: Vec<Arc<Session>> = self.sessions.lock().values().cloned().collect();
        sessions
            .iter()
            .filter(|s| s.label == label && s.is_live() && s.holds_own_process())
            .count()
    }

    /// The window's limit, read now ([`PROCESS_LIMIT_KEY`], clamped to the schema's bounds).
    pub fn process_limit(&self, label: &str) -> usize {
        clamp_limit(self.ports.settings().number(label, PROCESS_LIMIT_KEY))
    }

    /// The chats that hold a place, of window `label` or (`None`) of every window.
    fn holding(&self, label: Option<&str>) -> impl Iterator<Item = Arc<Session>> {
        let label = label.map(str::to_string);
        self.all()
            .into_iter()
            .filter(move |s| s.holds_own_process() && label.as_deref().is_none_or(|l| s.label == l))
    }

    /// Ends the least recently active idle chat that holds a place, of window `label` or (`None`)
    /// of any window (`Session::end_if_idle`, the reaper's own test and close), and returns it
    /// with the generation of the process ended; `None` when none is idle. Called under the gate;
    /// takes one chat's lock at a time.
    pub(crate) fn end_least_active_idle(&self, label: Option<&str>) -> Option<(Arc<Session>, u64)> {
        let mut idle: Vec<(Instant, Arc<Session>)> = self
            .holding(label)
            .filter_map(|s| Some((s.idle_since()?, s)))
            .collect();
        idle.sort_by_key(|(at, _)| *at);
        idle.into_iter()
            .find_map(|(_, s)| Some((Arc::clone(&s), s.end_if_idle(Duration::ZERO)?)))
    }

    /// A chat that holds a place is being stopped, so a place frees when it exits.
    pub(crate) fn any_closing(&self, label: Option<&str>) -> bool {
        self.holding(label).any(|s| s.is_closing())
    }

    pub fn remove_if_same(&self, session: &Session) {
        let mut map = self.sessions.lock();
        if map
            .get(&session.chat_id)
            .is_some_and(|s| std::ptr::eq(Arc::as_ptr(s), session))
        {
            map.remove(&session.chat_id);
        }
    }

    pub(crate) fn all(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().values().cloned().collect()
    }
}

/// Managed Tauri state of the agent pane.
pub struct AgentSessions {
    shared: Arc<Shared>,
}

/// Holds a chat's per-chat handoff gate (spec §3.3 step 2) until dropped: on failure or success
/// the gate is released. While held, `start` and any send for that chat are refused with a
/// conflict; other chats are unaffected, and `close`/`cancel` stay allowed.
pub struct HandoffGuard {
    shared: Arc<Shared>,
    chat_id: String,
}

impl Drop for HandoffGuard {
    fn drop(&mut self) {
        self.shared.handoff_gates.lock().remove(&self.chat_id);
    }
}

impl Default for AgentSessions {
    fn default() -> Self {
        Self::with_timing(Timing::default())
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StartedIds {
    pub chat_id: String,
    pub session_id: String,
}

/// A rejected call (bad input), as opposed to a spawn failure, which is an `error` event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rejected(pub String);

/// The rejections a caller tells apart (the Matrix gateway words them for a chat room), beside
/// `chat_store::handoff_in_progress_message`.
pub const AGENT_UNAVAILABLE: &str = "agent is not available";
pub const OTHER_PROJECT: &str = "this chat belongs to another project";

/// Chats of a project that run a turn or wait on a permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectBusy {
    pub chats: usize,
}

impl std::fmt::Display for ProjectBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let n = self.chats;
        write!(
            f,
            "{n} chat{} of this project {} busy: stop or finish {} first",
            if n == 1 { "" } else { "s" },
            if n == 1 { "is" } else { "are" },
            if n == 1 { "it" } else { "them" },
        )
    }
}

/// Who drives a session: the desktop window, or a host chat driven over the Matrix gateway or
/// the control channel. Carried into the shell gate so host chats get the gateway policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionOrigin {
    #[default]
    Desktop,
    HostGateway,
    HostControl,
}

pub struct StartParams {
    /// Tauri window label, the owner of the chat.
    pub label: String,
    /// Canonical vault root of the window.
    pub root: PathBuf,
    pub request: StartSessionRequest,
    pub inject_agents_md: InjectAgentsMd,
    /// The `writer` launcher (`cli_launcher`), `None` when none could be made.
    pub cli_dir: Option<Launcher>,
    /// Writer's skill bundle as written for this run (`managed_skills::Bundle::open`), `None`
    /// when there is none: the backend's adapter says how it is handed over.
    pub skills_bundle: Option<Bundle>,
    /// The chat's user skills, the folder of links the glue made from what the Skills feature
    /// answered (ADR 2026-12-02); `None` when the feature is off or no skill is on. The chat keeps
    /// it for its life.
    pub user_skills: Option<UserSkills>,
    /// The global skills a backend that loads them itself must refuse: switched off or invalid
    /// ones Writer does not hand over (`skills::user_skills_folder`'s second answer).
    pub denied_skills: Vec<String>,
    /// The window's vault index, what a project's sources resolve through (the folder walk
    /// stands in while it is `None` or not ready).
    pub sources: Option<Arc<dyn SourceIndex + Send + Sync>>,
    pub sink: Sink,
    /// The desktop or a host chat (gateway/control): the shell gate's policy carrier.
    pub origin: SessionOrigin,
    /// The start gate's answer whether the chat note exists (`Some(false)`: a new chat, so the
    /// runner skips the fresh-start replay_seed walk; `None`: unknown).
    pub note_exists: Option<bool>,
}

/// Is `name` a safe model name (the one predicate `set_model` and the spawn flags apply: no
/// leading `-`, no NUL, no newline, non-empty)?
pub fn valid_model_name(name: &str) -> bool {
    super::claude_stream::is_safe_value(name)
}

/// One message of a pane.
pub struct PaneMessage<'a> {
    /// The pane's own id: the receipt id of a line that waits or steers.
    pub id: &'a str,
    pub text: String,
    pub context: &'a [ContextRef],
    /// Its files were taken for the chat's model before (it waited behind a turn).
    pub accepted: bool,
}

impl<'a> PaneMessage<'a> {
    pub fn new(id: &'a str, text: String, context: &'a [ContextRef]) -> Self {
        Self {
            id,
            text,
            context,
            accepted: false,
        }
    }
}

/// How a pane's message enters its chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Way {
    /// The message of the next turn.
    Send,
    /// Sent while a turn runs: written to the CLI at once as a plain line, which the CLI injects
    /// after the next tool result or runs after the turn (`Session::queue_line`).
    Queue,
    /// Forced into the running turn at once (`Session::steer`).
    Steer,
}

impl AgentSessions {
    /// Over plain threads, for tests of this core (the app uses [`Self::with_spawner`]).
    pub fn with_timing(timing: Timing) -> Self {
        Self::with_probe(timing, Arc::new(CliMcpProbe))
    }

    /// The agent scope's process and thread starter: the one a one-shot `claude` call runs on.
    pub fn spawner(&self) -> Spawner {
        self.shared.spawn.clone()
    }

    /// The one-at-a-time gate of the model-list probe (`agent_list_models`).
    pub fn model_probes(&self) -> &Probes {
        &self.shared.model_probes
    }

    /// Asks the backend's program for its models and keeps the answer (`model_cache`): the one
    /// path of the desktop command and the headless host. Blocking: it runs the program. A failure
    /// is a few words for the user; its class is logged.
    pub fn list_models(
        &self,
        backend: &Backend,
        override_path: Option<&str>,
        data_dir: Option<&Path>,
        vault: Option<(&str, &Path)>,
    ) -> Result<Vec<backend::AgentModel>, String> {
        let kept = || data_dir.and_then(|dir| super::model_cache::read(dir, backend.id));
        // two callers that meet share one probe of the same program (`Probes`)
        let asked = format!("{}:{}", backend.id, override_path.unwrap_or(""));
        let listed = self.model_probes().run(&asked, kept, || {
            let spawner = self.spawner();
            let program = backend
                .ops()
                .find(&spawner, override_path)
                .ok_or_else(|| "the program was not found".to_string())?;
            let injected = self.ports().credentials().injected_env_for(backend.id);
            super::model_cache::ask_and_keep(
                backend.ops(),
                &backend::ModelsCtx {
                    spawner: &spawner,
                    program: &program,
                    vault,
                    injected_env: &injected,
                },
                data_dir,
                backend.id,
            )
            .map_err(|failure| failure.describe().to_string())
        });
        match &listed {
            Ok(models) => log::debug!(target: "agent", "agent: {} models listed", models.len()),
            Err(why) => log::warn!(target: "agent", "agent: model list failed: {why}"),
        }
        listed
    }

    /// The registry the agent emits its points through (`api.rs`).
    pub fn points(&self) -> &Points {
        &self.shared.points
    }

    /// [`Self::with_timing`] with another MCP re-check (tests).
    pub fn with_probe(timing: Timing, probe: Arc<dyn McpProbe>) -> Self {
        Self::build(timing, Spawner::detached(), probe, Points::default())
            .expect("spawn agent threads")
    }

    /// The idle reaper and the config worker start on `spawn`; an `Err` (no thread) fails the
    /// construction. Every later thread and child process of a chat starts there too.
    pub fn with_spawner(timing: Timing, spawn: Spawner, points: Points) -> Result<Self, String> {
        Self::build(timing, spawn, Arc::new(CliMcpProbe), points)
    }

    fn build(
        timing: Timing,
        spawn: Spawner,
        probe: Arc<dyn McpProbe>,
        points: Points,
    ) -> Result<Self, String> {
        let (config_tx, config_rx) = channel();
        let shared = Arc::new(Shared {
            procs: Arc::new(ProcManager::with_identity(spawn.identity())),
            ports: Arc::new(AgentPorts::default()),
            sessions: Mutex::new(HashMap::new()),
            gate: Mutex::new(()),
            exited: Condvar::new(),
            timing,
            changes: Arc::new(ChangeStore::default()),
            config_tx: Mutex::new(config_tx.clone()),
            spawn: spawn.clone(),
            points,
            mcp: McpCache::default(),
            mcp_auth: super::mcp_auth::Attempts::default(),
            probe: Arc::clone(&probe),
            model_probes: Probes::default(),
            follow: Arc::new(FollowHub::new()),
            handoff_gates: Mutex::new(HashSet::new()),
        });
        let weak: Weak<Shared> = Arc::downgrade(&shared);
        let worker = Worker {
            rx: config_rx,
            tx: config_tx,
            shared: Weak::clone(&weak),
            probe,
            timing,
            spawner: spawn.clone(),
        };
        spawn
            .spawn("agent-config", move |_| worker.run())
            .map_err(|e| e.to_string())?;
        let sleeper = spawn.clone();
        spawn
            .spawn("agent-reaper", move |_| loop {
                let every = match weak.upgrade() {
                    Some(s) => s.timing.reaper_every,
                    None => return,
                };
                if !sleeper.sleep(every) {
                    return;
                }
                let Some(s) = weak.upgrade() else { return };
                for session in s.all() {
                    session.reap_if_idle();
                }
                s.mcp_auth.reap();
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { shared })
    }

    /// The watcher's changed paths of window `label`'s vault `root` (`own`: the ones Writer wrote
    /// itself): marks the chats whose CLI read one of them stale (`config_sync`) and lists the
    /// others in the chats that have a shell command running (`changes`). Cheap and
    /// non-blocking: the watcher thread calls it for every batch.
    pub fn paths_changed(&self, label: &str, root: &Path, paths: Vec<PathBuf>, own: Vec<PathBuf>) {
        self.shared.send_config(Msg::Paths {
            label: label.to_string(),
            root: root.to_path_buf(),
            paths,
            own,
            at: Instant::now(),
        });
    }

    /// The port a backend's `mcp_list` runs its program's list command through.
    pub fn probe(&self) -> Arc<dyn McpProbe> {
        Arc::clone(&self.shared.probe)
    }

    /// The MCP servers last seen, per backend and vault: what the menu shows without a probe.
    pub fn mcp(&self) -> &McpCache {
        &self.shared.mcp
    }

    /// The sign-ins to MCP servers that wait for their answer.
    pub fn mcp_auth(&self) -> &super::mcp_auth::Attempts {
        &self.shared.mcp_auth
    }

    /// How a process of `backend` that starts now is handed the MCP servers a desktop gave this server
    /// (`McpServersPort::launch`): what a chat gets.
    pub fn given_servers(
        &self,
        label: &str,
        backend: &Backend,
    ) -> Option<(super::mcp_wiring::Launch, Vec<(String, String)>)> {
        let switches = self.shared.mcp_switches(label, backend)?;
        let port = self.shared.ports.mcp_servers();
        port.launch(backend, &|name| switches.on(name))
    }

    /// Someone signed in to `server` of `backend`, which does as `state` says now: what is known of it
    /// says so, and the chats that started without it connect to it.
    pub fn mcp_signed_in(&self, backend: &str, root: &Path, server: &str, state: McpState) {
        let seen = McpServerStatus {
            name: server.to_string(),
            status: state,
            in_process: false,
        };
        self.shared.mcp.observe(backend, root, &[seen]);
        let all = self.shared.all();
        for session in all.iter().filter(|s| s.backend().id == backend) {
            session.reconnect_mcp(server);
        }
    }

    /// The MCP switches of `backend` changed (the setting is global, so in every window): its chats
    /// are stale (they restart under `agent.auto-reload`, the one rule of `config_sync::decide`).
    pub fn mcp_switched(&self, backend: &str) {
        self.shared.send_config(Msg::Switched {
            backend: backend.to_string(),
        });
    }

    pub fn changes(&self) -> Arc<ChangeStore> {
        Arc::clone(&self.shared.changes)
    }

    /// Where lane 3 and lane 4 install their implementations.
    pub fn ports(&self) -> &AgentPorts {
        &self.shared.ports
    }

    pub fn get(&self, label: &str, chat_id: &str) -> Result<Arc<Session>, Rejected> {
        self.find(label, chat_id)?
            .ok_or_else(|| Rejected("no such chat: start it first".into()))
    }

    /// The chat's session if it has one, from one look at the map (a session that ends meanwhile
    /// cannot turn "none" into an error); another window's chat is an error.
    fn find(&self, label: &str, chat_id: &str) -> Result<Option<Arc<Session>>, Rejected> {
        let Some(s) = self.shared.sessions.lock().get(chat_id).cloned() else {
            return Ok(None);
        };
        if s.label != label {
            return Err(Rejected("this chat belongs to another window".into()));
        }
        Ok(Some(s))
    }

    /// A chat's session by its id alone: for the requests that come from the chat's own MCP
    /// server over the socket (they know the chat, not the window). `None` for a chat that has no
    /// session.
    pub fn by_chat(&self, chat_id: &str) -> Option<Arc<Session>> {
        self.shared.sessions.lock().get(chat_id).cloned()
    }

    /// The chat whose backend session is `session` (OpenCode's own id, which its plugin tool's
    /// context carries): the one with that id, on a backend that shares one server between its
    /// chats (the only one whose tools arrive that way: a chat of a per-chat backend is named by
    /// its id, and its shell never reaches another route by guessing a session). `None` when no
    /// chat has it.
    pub fn by_backend_session(&self, session: &str) -> Option<Arc<Session>> {
        self.shared
            .sessions
            .lock()
            .values()
            .find(|s| s.shares_server() && s.session_id() == session)
            .cloned()
    }

    pub fn answer_secret_run(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        answer: SecretRunAnswer,
        read_only: &[String],
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?
            .answer_secret_run(request_id, answer, read_only)
            .map_err(Rejected)?;
        self.resume_if_idle(label, chat_id);
        Ok(())
    }

    /// The user's Stop on a chat's "allowed for this chat" line (ADR 2026-12-02, addendum D7).
    pub fn revoke_chat_allow(
        &self,
        label: &str,
        chat_id: &str,
        allow_id: &str,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?
            .revoke_chat_allow(allow_id)
            .map_err(Rejected)
    }

    /// "Allow for this chat" of a skill (ADR 2026-12-09), after the user confirmed it on the skill's
    /// card: the chat's session holds `run` by `key` until it ends. `false` for a chat that is not
    /// live or unknown (the run is then approved this once).
    pub fn allow_skill_for_chat(
        &self,
        label: &str,
        chat_id: &str,
        key: &str,
        run: &crate::plugin_secrets::SkillRun,
    ) -> bool {
        self.get(label, chat_id)
            .is_ok_and(|s| s.allow_skill_for_chat(key, run))
    }

    /// "Keep these changes?" answered for this chat: the chat's allowance for the skill gets the
    /// yes, only while it is still `approving` (never an insert). `false`: nothing was changed.
    pub fn keep_skill_data_for_chat(
        &self,
        label: &str,
        chat_id: &str,
        key: &str,
        approving: &crate::plugin_secrets::SkillRun,
    ) -> bool {
        self.get(label, chat_id)
            .is_ok_and(|s| s.keep_skill_data_for_chat(key, approving))
    }

    /// A skill switched off, deleted or moved: every chat of every window drops its allowance for
    /// it (`gone` names the skills), beside the keychain entry's revoke (ADR 2026-12-09).
    pub fn revoke_skill_allowances(&self, gone: &dyn Fn(&crate::plugin_secrets::SkillRun) -> bool) {
        for s in self.shared.all() {
            s.revoke_skill_allowances(gone);
        }
    }

    /// The chats of a window that hold a place ([`Shared::live_in_window`]).
    pub fn live_count(&self, label: &str) -> usize {
        self.shared.live_in_window(label)
    }

    fn config_for(
        &self,
        backend: &Backend,
        p: &StartParams,
        cwd: &Path,
    ) -> Result<(LaunchConfig, Option<SpawnError>), String> {
        let req = &p.request;
        let mut settings = req.settings.clone();
        let override_path = settings.binary_path.clone();
        let injected = self.shared.ports.credentials().injected_env_for(backend.id);
        let mut info =
            backend
                .ops()
                .detect(&self.shared.spawn, override_path.as_deref(), &injected);
        // a probe that read no version (a slow start) is not "too old": the last version this same
        // program file gave stands (`route_memory::known_version`, decided 2026-12-15)
        if let Some(app_data) = p.cli_dir.as_ref().map(|l| l.app_data.as_path()) {
            info.version = route_memory::known_version(
                app_data,
                backend.id,
                info.path.as_deref().map(Path::new),
                info.version.take(),
            );
        }
        let project = self.shared.ports.project();
        settings.permission_mode = self.permission_mode_for(
            &p.root,
            req.project_path.as_deref(),
            settings.permission_mode,
        );
        // The chat's backend: its adapter names the tools, takes the MCP server and renders the
        // roles.
        let add_dirs = if cwd != p.root {
            vec![p.root.to_string_lossy().into_owned()]
        } else {
            Vec::new()
        };
        // Writer's own MCP server (the search and vault tools), when the launcher exists and is a
        // path the backend can be given. Built first: what the features tell every agent about
        // their tools is only true while this server serves them, and a backend with its own tool
        // route leaves the CLI skills out only while it is wired (ADR 2026-12-01, 2026-12-08).
        let mcp = p.cli_dir.as_ref().and_then(|launcher| {
            mcp_wiring::wiring_for_chat(
                backend.mcp(),
                &launcher.dir.join(super::cli_launcher::LAUNCHER_NAME),
                &p.root,
                Some(&req.chat_id),
            )
        });
        // Named only when the command is really there: the skills are installed for the spawned
        // CLI AND the launcher directory is on its PATH (spec "Writer CLI for the agent").
        // The full bundle decides this and the query-skill sentence; the skills handed to the
        // backend may be a filtered view of it.
        let writer_cli = p.cli_dir.is_some()
            && (p.skills_bundle.is_some() || backend.writer_skills_installed(&p.root));
        let mcp_view = if mcp.is_some() && backend.skills().leaves_out_cli_skills_with_mcp() {
            match p
                .skills_bundle
                .as_ref()
                .map(crate::managed_skills::mcp_skills_view)
            {
                Some(Ok(view)) => view,
                Some(Err(e)) => {
                    // a view we cannot write is no reason to lose the skills: keep the full bundle
                    log::warn!(target: "agent", "the filtered skill view failed: {e}");
                    None
                }
                None => None,
            }
        } else {
            None
        };
        let handed_bundle = mcp_view.as_ref().or(p.skills_bundle.as_ref());
        // A view without a skill cannot shadow a vault copy of that name: refuse the CLI-route
        // names too when the wired backend leaves them out, so the managed install cannot smuggle
        // them back through `.claude/skills` (ADR 2026-12-08).
        let mut denied_skills = p.denied_skills.clone();
        if mcp_view.is_some() {
            for name in crate::managed_skills::all_skills()
                .filter(|s| {
                    s.cli_route
                        && p.skills_bundle
                            .as_ref()
                            .is_some_and(|b| b.skills().iter().any(|n| n == s.name))
                })
                .map(|s| s.name)
            {
                if !denied_skills.iter().any(|n| n == name) {
                    denied_skills.push(name.to_string());
                }
            }
        }
        let query_skills = crate::managed_skills::query_skills(handed_bundle.map(|b| b.skills()));
        // Writer's skills and the chat's user skills, apart: each transport orders them (the user
        // skills first, the bundle last: OpenCode keeps the last of two names)
        let skills: Vec<_> = handed_bundle
            .map(|bundle| backend.skills().launch_bundle(bundle))
            .into_iter()
            .collect();
        let user_skills = p
            .user_skills
            .as_ref()
            .map(|u| backend.skills().launch_user_skills(u));
        // `vault` mode: the folder is built here from the confined root and project (never from
        // model input), created before the spawn; the block's memory line names where it is.
        let (memory_dir, vault_index) = if settings.memory == AgentMemory::Vault {
            let project_path = req.project_path.as_deref().filter(|p| !p.is_empty());
            let prepare = |project| {
                memory::prepare_dir(&p.root, project).map_err(|e| format!("the memory folder: {e}"))
            };
            let dir = prepare(project_path)?;
            // the vault memory is created too, and named relative to the cwd (short text)
            let vault_index = project_path
                .map(|_| {
                    prepare(None)?;
                    Ok::<_, String>(memory::vault_index_from(&p.root, cwd))
                })
                .transpose()?;
            (Some(dir), vault_index)
        } else {
            (None, None)
        };
        let memory_note = match (&memory_dir, &vault_index) {
            (None, _) => None,
            (Some(_), None) => Some(MemoryNote::Vault),
            (Some(_), Some(i)) => Some(MemoryNote::Project { vault_index: i }),
        };
        // What the features on tell every agent about their tools and the shell commands those
        // tools replace (ADR 2026-12-01), read once per session start.
        // Nothing is told of tools this backend is not offered here.
        let cut_off = crate::cli::mcp::cut_off(
            crate::features::HostKind::running(),
            backend.mcp().native_chat_bound(),
        );
        let guidance = if mcp.is_some() {
            self.shared.ports.guidance().guidance()
        } else {
            Guidance::default()
        }
        .for_agent(cut_off);
        let mcp = mcp.map(|w| {
            // the shell is the route when Claude's `init` says Writer's server is not connected:
            // the forms its note names are the tools in force now, read off any lock
            let forms = if w.chat.is_some() {
                tool_route::shell_forms(&crate::cli::Env::system())
            } else {
                Vec::new()
            };
            w.with_shell_denied(guidance.shell_patterns())
                .with_shell_forms(forms)
                .with_shell_hint(guidance.shell_route_text())
        });
        // the one decision about every shell call
        let shell_gate = super::shell_gate::ShellGate::for_agent(
            Arc::new(super::shell_gate::OriginGateSource {
                inner: self.shared.ports.shell_gate(),
                origin: p.origin,
            }),
            p.root.clone(),
            cwd.to_path_buf(),
            &guidance,
            cut_off,
        )
        // the user's saved "Always allow" rules for this chat's project (Writer's own store, both
        // backends); they are asked after the decision, never before
        .with_saved({
            let approvals = self.shared.ports.approvals();
            let project = cwd.to_path_buf();
            Arc::new(move || approvals.shell_rules(&project))
        });
        // The route the texts below are rendered for: the last one a chat's `init` settled on this
        // machine for this transport (`route_memory`), MCP when none is known, at once (ADR
        // 2026-12-15: no startup check). Only where the shell can be the route (the server is per
        // chat).
        let app_data = p.cli_dir.as_ref().map(|l| l.app_data.as_path());
        let chat_bound = mcp.as_ref().is_some_and(|w| w.chat.is_some());
        let remembered = app_data
            .zip(mcp.as_ref())
            .filter(|_| chat_bound)
            .and_then(|(d, w)| route_memory::read(d, backend.id, w.transport()))
            .map(|r| r.route);
        let route = remembered.unwrap_or_default();
        // the project's manifest is built once, for whichever routes render
        let sources = SpawnSources::new(p.sources.as_deref().map(|i| i as &dyn SourceIndex));
        let render = |route: Route| -> Result<Rendering, String> {
            // the roles the backend's adapter produces for this session (Claude: the `--agents`
            // JSON) and, from the same output, the orchestration line of the system block
            let rendered = settings.orchestrate.then(|| {
                backend.roles().render_for(
                    &RenderInput {
                        writer_cli,
                        tier_models: &settings.tier_models,
                        flags: &Flags::current(),
                    },
                    route,
                )
            });
            // the features' sentences are in the guidance, said for the route (`text_for`)
            let route_note = route
                .reason()
                .zip(mcp.as_ref())
                .map(|(reason, w)| tool_route::note(reason, &w.shell_forms, ""));
            let system_prompt = project.append_system_prompt(&SpawnContext {
                root: &p.root,
                cwd,
                project_path: req.project_path.as_deref(),
                cli_version: info.version.as_deref(),
                inject_agents_md: p.inject_agents_md,
                requested_prompt: req.append_system_prompt.as_deref(),
                writer_cli,
                orchestration: rendered.as_ref(),
                memory: memory_note,
                tools: backend.mcp(),
                skills: backend.skills(),
                query_skills: &query_skills,
                guidance: guidance.text_for(route).as_deref(),
                route,
                route_note: route_note.as_deref(),
                sources: &sources,
            })?;
            Ok(Rendering {
                route,
                system_prompt,
                agents: rendered.and_then(|r| r.config),
            })
        };
        let active = render(route)?;
        // the other route's texts, for a settle at `init` that disagrees with the memory
        let alternate = if chat_bound {
            let other = match route {
                Route::Mcp => Route::Shell(
                    remembered
                        .and_then(Route::reason)
                        .unwrap_or(tool_route::Reason::Failed),
                ),
                Route::Shell(_) => Route::Mcp,
            };
            Some(render(other)?)
        } else {
            None
        };
        let Rendering {
            system_prompt,
            agents,
            ..
        } = active;
        let routes = RouteState {
            active: route,
            other: alternate.map(Box::new),
        };
        let program = info.path.as_deref().map(PathBuf::from);
        let missing = (!info.found).then_some(SpawnError::NotFound);
        Ok((
            LaunchConfig {
                program,
                cli_version: info.version,
                system_prompt,
                routes,
                add_dirs,
                agents,
                cli_dir: p.cli_dir.clone(),
                memory_dir,
                mcp,
                skills,
                user_skills,
                denied_skills,
                mcp_servers: None,
                shell_gate: Some(shell_gate),
                origin: p.origin,
                settings,
                restart_on_config_change: backend.roles().restart_on_config_change(),
                hook_answer_wait: self.shared.timing.hook_answer_wait,
                injected_env: self.shared.ports.credentials().injected_env_for(backend.id),
            },
            missing,
        ))
    }

    /// A chat on a transport the caller builds, to test the state machine without a process: on
    /// the backend given and with the backend's own session id.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn open_on_backend(
        &self,
        backend: Arc<Backend>,
        chat_id: &str,
        label: &str,
        root: &Path,
        session_id: &str,
        sink: Sink,
        settings: AgentSettings,
        make: impl FnOnce(
            super::transport::TransportInit,
        ) -> Result<Arc<dyn super::transport::Transport>, String>,
    ) -> Result<Arc<Session>, String> {
        let config = LaunchConfig {
            program: Some(PathBuf::from("fake")),
            cli_version: None,
            system_prompt: None,
            routes: Default::default(),
            add_dirs: Vec::new(),
            agents: None,
            cli_dir: None,
            memory_dir: None,
            mcp: None,
            skills: Vec::new(),
            user_skills: None,
            denied_skills: Vec::new(),
            mcp_servers: None,
            shell_gate: None,
            origin: SessionOrigin::Desktop,
            settings,
            restart_on_config_change: false,
            hook_answer_wait: super::transport::HOOK_ANSWER_WAIT,
            injected_env: Vec::new(),
        };
        let session = Session::with_transport(
            SessionInit {
                chat_id: chat_id.into(),
                label: label.into(),
                root: root.to_path_buf(),
                cwd: root.to_path_buf(),
                project_path: None,
                session_id: session_id.into(),
                resume: false,
                note_missing: false,
                shared: Arc::downgrade(&self.shared),
                sink,
                backend,
                temp: None,
            },
            config,
            make,
        )?;
        self.shared
            .sessions
            .lock()
            .insert(chat_id.into(), Arc::clone(&session));
        Ok(session)
    }

    /// The backend a new chat asks for: the core's own (Claude, also when none is named) or the one
    /// a feature answers the `agent.backends` point with. With no answer the feature is off.
    pub fn backend_for(&self, id: Option<&str>) -> Result<Arc<Backend>, Rejected> {
        match id.filter(|i| !i.is_empty() && *i != backend::claude().id) {
            None => Ok(backend::claude_shared()),
            Some(id) => self
                .shared
                .points
                .ask(&BACKENDS, &id.to_string())
                .ok_or_else(|| {
                    Rejected(format!(
                        "the {id} {AGENT_UNAVAILABLE}: {}",
                        crate::features::HostKind::running().turn_on("it", "Features")
                    ))
                }),
        }
    }

    /// Create (or find) the chat's session and make sure its process runs. Blocking: login
    /// shell, version probe. Spawn-class failures are `error` events of the
    /// chat; only bad input is `Err`.
    /// The follow hub of this registry (`agent/follow.rs`): one hook on the session sink.
    pub fn follow_hub(&self) -> Arc<FollowHub> {
        Arc::clone(&self.shared.follow)
    }

    /// Snapshot for a live follower: `(state, events after seq, resync, host head)`. The ring
    /// trimmed or a client ahead of the host asks for a note read, never a silent gap; the head
    /// (0 when no session exists) is what a resync reports as `afterSeq`.
    pub fn follow_snapshot(
        &self,
        label: &str,
        chat_id: &str,
        after_seq: u64,
        stream: Option<&str>,
    ) -> FollowTail {
        match self.get(label, chat_id) {
            Ok(s) => s.follow_snapshot(after_seq, stream),
            Err(_) => FollowTail::none(after_seq),
        }
    }

    /// Acquire the per-chat handoff gate for `chat_id`; `None` when a handoff already holds it
    /// (the caller answers a typed `conflict` without running a second summary).
    pub fn begin_handoff(&self, chat_id: &str) -> Option<HandoffGuard> {
        let mut gates = self.shared.handoff_gates.lock();
        if !gates.insert(chat_id.to_string()) {
            return None;
        }
        Some(HandoffGuard {
            shared: Arc::clone(&self.shared),
            chat_id: chat_id.to_string(),
        })
    }

    fn handoff_held(&self, chat_id: &str) -> bool {
        self.shared.handoff_gates.lock().contains(chat_id)
    }

    pub fn start(&self, mut p: StartParams) -> Result<StartedIds, Rejected> {
        if self.handoff_held(&p.request.chat_id) {
            return Err(Rejected(
                super::chat_store::handoff_in_progress_message().into(),
            ));
        }
        // The one follow hook: every envelope leaves the pump through the existing sink, so the
        // hub sees the merged, seq-numbered stream in order.
        let base_sink = Arc::clone(&p.sink);
        let follow = Arc::clone(&self.shared.follow);
        p.sink = Arc::new(move |env| {
            follow.publish(&env);
            base_sink(env);
        });
        // C5: a pending handoff comment matching this device/epoch ignores the resume id the
        // pane sent (its local session is the old owner's), giving the new owner a fresh
        // NoSession start whose seed is the handoff summary.
        if p.request.resume_session_id.is_some()
            && self
                .shared
                .ports
                .chats()
                .handoff_pending(&p.root, &p.request.chat_id)
        {
            p.request.resume_session_id = None;
        }
        let req = &p.request;
        if !is_uuid(&req.chat_id) {
            return Err(Rejected("chat id must be a uuid".into()));
        }
        let existing = self.shared.sessions.lock().get(&req.chat_id).cloned();
        // a chat keeps its backend; a new one gets the one it asked for
        let backend = match existing.as_ref().filter(|s| !s.is_terminal()) {
            Some(s) => Arc::clone(s.backend()),
            None => self.backend_for(req.backend.as_deref())?,
        };
        if let Some(r) = &req.resume_session_id {
            if !backend.ops().session_id_ok(r) {
                return Err(Rejected("not a session id of this backend".into()));
            }
        }
        let cwd = self
            .shared
            .ports
            .project()
            .resolve_cwd(&p.root, req.project_path.as_deref())
            .map_err(Rejected)?;
        if let Some(s) = &existing {
            if s.label != p.label {
                return Err(Rejected("this chat belongs to another window".into()));
            }
            if s.project_path != req.project_path {
                return Err(Rejected(OTHER_PROJECT.into()));
            }
        }
        let existing = existing.filter(|s| !s.is_terminal());
        // the chat's temp folder (ADR 2026-12-17): the open chat's own, else a new one made now,
        // before the launch that names it; the session owns it from `session_for` on
        let made = match &existing {
            Some(_) => None,
            None => p.cli_dir.as_ref().and_then(|l| {
                crate::pysandbox::chat_tmp::ChatTemp::make(&l.app_data)
                    .inspect_err(
                        |e| log::warn!(target: "agent", "agent: no temp folder for a chat: {e}"),
                    )
                    .ok()
            }),
        };
        let (config, missing) = match self.config_for(&backend, &p, &cwd) {
            Ok(c) => c,
            Err(e) => {
                log::warn!(target: "agent", "agent: could not prepare the project context");
                // surface it on the chat; no process starts without its instructions
                let session = self.session_for(&backend, &p, &cwd, existing, None, made)?;
                session.fail(&SpawnError::Invalid(format!(
                    "Could not prepare the project context: {e}"
                )));
                return Ok(StartedIds {
                    chat_id: req.chat_id.clone(),
                    session_id: session.session_id(),
                });
            }
        };
        let session = self.session_for(&backend, &p, &cwd, existing, Some(config), made)?;
        if let Some(err) = missing {
            session.fail(&err);
        } else if let Err(err) = session.ensure_process() {
            session.fail(&err);
        }
        Ok(StartedIds {
            chat_id: req.chat_id.clone(),
            session_id: session.session_id(),
        })
    }

    fn session_for(
        &self,
        backend: &Arc<Backend>,
        p: &StartParams,
        cwd: &Path,
        existing: Option<Arc<Session>>,
        config: Option<LaunchConfig>,
        temp: Option<crate::pysandbox::chat_tmp::ChatTemp>,
    ) -> Result<Arc<Session>, Rejected> {
        if let Some(s) = existing {
            if let Some(c) = config {
                s.configure(c);
            }
            return Ok(s);
        }
        let req = &p.request;
        let config = config.unwrap_or_else(|| LaunchConfig {
            program: None,
            cli_version: None,
            system_prompt: None,
            routes: Default::default(),
            add_dirs: Vec::new(),
            agents: None,
            cli_dir: None,
            memory_dir: None,
            mcp: None,
            skills: Vec::new(),
            user_skills: None,
            denied_skills: Vec::new(),
            mcp_servers: None,
            shell_gate: None,
            origin: SessionOrigin::Desktop,
            settings: req.settings.clone(),
            restart_on_config_change: false,
            hook_answer_wait: super::transport::HOOK_ANSWER_WAIT,
            injected_env: Vec::new(),
        });
        let session = Session::new(
            SessionInit {
                chat_id: req.chat_id.clone(),
                label: p.label.clone(),
                root: p.root.clone(),
                cwd: cwd.to_path_buf(),
                project_path: req.project_path.clone(),
                session_id: req
                    .resume_session_id
                    .clone()
                    .unwrap_or_else(|| req.chat_id.clone()),
                resume: req.resume_session_id.is_some(),
                note_missing: p.note_exists == Some(false),
                shared: Arc::downgrade(&self.shared),
                sink: Arc::clone(&p.sink),
                backend: Arc::clone(backend),
                temp,
            },
            config,
        )
        .map_err(Rejected)?;
        self.shared
            .sessions
            .lock()
            .insert(req.chat_id.clone(), Arc::clone(&session));
        if let Some(project) = req.project_path.as_deref().filter(|p| !p.is_empty()) {
            self.shared
                .ports
                .project()
                .touch_last_used(&p.root, project);
        }
        Ok(session)
    }

    /// A message of the pane, into the chat the `way` it says. `Err`: nothing was sent.
    pub fn deliver(
        &self,
        label: &str,
        chat_id: &str,
        message: PaneMessage<'_>,
        way: Way,
    ) -> Result<HandOff, Rejected> {
        let PaneMessage {
            id,
            text,
            context,
            accepted,
        } = message;
        let (s, files) = self.load_files(label, chat_id, context, accepted)?;
        match way {
            Way::Send => self.send_loaded(s, id, text, files),
            Way::Queue => self.queue_loaded(s, id, text, files),
            Way::Steer => {
                let (out, notes) = Self::outgoing(&s, id, text, files);
                s.steer(out, id).map_err(|e| {
                    s.restore_secret_notes(notes);
                    Rejected(format!("cannot send: {e:?}"))
                })
            }
        }
    }

    #[cfg(test)]
    pub fn send(
        &self,
        label: &str,
        chat_id: &str,
        message_id: &str,
        text: String,
        context: &[ContextRef],
    ) -> Result<HandOff, Rejected> {
        let message = PaneMessage::new(message_id, text, context);
        self.deliver(label, chat_id, message, Way::Send)
    }

    #[cfg(test)]
    pub fn queue_line(
        &self,
        label: &str,
        chat_id: &str,
        message_id: &str,
        text: String,
        context: &[ContextRef],
    ) -> Result<HandOff, Rejected> {
        let message = PaneMessage::new(message_id, text, context);
        self.deliver(label, chat_id, message, Way::Queue)
    }

    #[cfg(test)]
    pub fn steer(
        &self,
        label: &str,
        chat_id: &str,
        message_id: &str,
        text: String,
        context: &[ContextRef],
    ) -> Result<HandOff, Rejected> {
        let message = PaneMessage::new(message_id, text, context);
        self.deliver(label, chat_id, message, Way::Steer)
    }

    /// [`Way::Send`] of a message whose files were checked and loaded before (`HostChats`, which
    /// must refuse one before it writes the note).
    pub fn send_ready(
        &self,
        label: &str,
        chat_id: &str,
        message_id: &str,
        text: String,
        files: Vec<FilePart>,
    ) -> Result<HandOff, Rejected> {
        self.refuse_in_handoff(chat_id)?;
        self.send_loaded(self.get(label, chat_id)?, message_id, text, files)
    }

    fn send_loaded(
        &self,
        s: Arc<Session>,
        message_id: &str,
        text: String,
        files: Vec<FilePart>,
    ) -> Result<HandOff, Rejected> {
        let (out, notes) = Self::outgoing(&s, message_id, text, files);
        s.send(out).map_err(|e| {
            s.restore_secret_notes(notes);
            Rejected(format!("cannot send: {e:?}"))
        })
    }

    /// [`Way::Queue`] of a message whose files were checked and loaded before.
    pub fn queue_line_ready(
        &self,
        label: &str,
        chat_id: &str,
        message_id: &str,
        text: String,
        files: Vec<FilePart>,
    ) -> Result<HandOff, Rejected> {
        self.refuse_in_handoff(chat_id)?;
        self.queue_loaded(self.get(label, chat_id)?, message_id, text, files)
    }

    fn queue_loaded(
        &self,
        s: Arc<Session>,
        message_id: &str,
        text: String,
        files: Vec<FilePart>,
    ) -> Result<HandOff, Rejected> {
        let (out, notes) = Self::outgoing(&s, message_id, text, files);
        s.queue_line(out, message_id).map_err(|e| {
            s.restore_secret_notes(notes);
            Rejected(format!("cannot send: {e:?}"))
        })
    }

    /// Takes a message written by `queue_line` back before the CLI took it: `true` when it was
    /// still waiting and is gone, `false` when the CLI already took it (see `Session::unqueue`).
    pub fn unqueue(&self, label: &str, chat_id: &str, message_id: &str) -> Result<bool, Rejected> {
        self.get(label, chat_id)?
            .unqueue(message_id)
            .map_err(|e| Rejected(format!("cannot remove: {e:?}")))
    }

    fn refuse_in_handoff(&self, chat_id: &str) -> Result<(), Rejected> {
        if self.handoff_held(chat_id) {
            return Err(Rejected(
                super::chat_store::handoff_in_progress_message().into(),
            ));
        }
        Ok(())
    }

    /// The chat's session and the files a message of these refs carries, checked: inside the vault,
    /// of a kind the chat's model reads (one that was `accepted` is not asked about again: a model
    /// chosen since does not take the message back), within the limits.
    fn load_files(
        &self,
        label: &str,
        chat_id: &str,
        context: &[ContextRef],
        accepted: bool,
    ) -> Result<(Arc<Session>, Vec<FilePart>), Rejected> {
        self.refuse_in_handoff(chat_id)?;
        let s = self.get(label, chat_id)?;
        validate_context(&s.root, context).map_err(Rejected)?;
        if files::kinds_of(context).next().is_none() {
            return Ok((s, Vec::new()));
        }
        super::chat_store::attached(&s.root, chat_id, files::paths_of(context));
        let known = if accepted {
            Vec::new()
        } else {
            self.ports().settings().known_models(s.backend().id)
        };
        let files = files::refuse_unreadable(
            &known,
            s.model().as_deref(),
            files::kinds_of(context),
        )
        .and_then(|()| files::load_parts(&s.root, context))
        .map_err(|e| {
            log::info!(target: "agent", "agent: a message with files was refused ({})", e.class());
            Rejected(e.to_string())
        })?;
        Ok((s, files))
    }

    /// The message of a send or a steer, and the secret notes it carries (claimed here, given back by
    /// the caller if the message does not go).
    fn outgoing(
        s: &Session,
        message_id: &str,
        text: String,
        files: Vec<FilePart>,
    ) -> (Outgoing, Vec<String>) {
        // what the user answered to a request for a secret since the last message, as short lines
        // that name no value (ADR 2026-12-02): the agent learns it with this message
        let notes = s.claim_secret_notes();
        let text = if notes.is_empty() {
            text
        } else if text.trim().is_empty() {
            format!("[Writer] {}", notes.join(" "))
        } else {
            format!("[Writer] {}\n\n{text}", notes.join(" "))
        };
        let out = Outgoing {
            text,
            files,
            message_id: Some(message_id.to_string()),
            receipt: None,
            start: None,
            notes: notes.clone(),
        };
        (out, notes)
    }

    /// After the user answered a card on a chat whose turn has ended, the agent must hear it: the
    /// note goes as a message of its own, so the agent retries the call that was waiting. A turn
    /// still running keeps the note: it goes when that turn ends (`Session::on_mapped`).
    fn resume_if_idle(&self, label: &str, chat_id: &str) {
        if let Ok(s) = self.get(label, chat_id) {
            if !s.turn_running() {
                s.resume_with_notes();
            }
        }
    }

    /// A feature's review `card` in this chat was answered (the Skills review card): a call waiting
    /// on it takes the answer; else the agent is told, by the one path of the other cards' answers (`CardNote`, `resume_if_idle`): a message of
    /// its own on an idle chat, with the next message while a turn runs. `true` when the chat is live
    /// and the note was queued for it, `false` when nobody will hear it (the chat ended). The message also lets
    /// the deferred automatic reload run, first (`Session::send` restarts a stale idle chat
    /// before it writes). Nothing for an unknown chat.
    pub fn review_closed(&self, label: &str, chat_id: &str, card: &str, note: &CardNote) -> bool {
        self.review_told(label, chat_id, card, note) != super::card_note::Told::Gone
    }

    /// [`Self::review_closed`], saying who heard the answer: a waiting call (it does the work), or
    /// the agent's next message.
    pub fn review_told(
        &self,
        label: &str,
        chat_id: &str,
        card: &str,
        note: &CardNote,
    ) -> super::card_note::Told {
        use super::card_note::Told;
        let Ok(s) = self.get(label, chat_id) else {
            return Told::Gone;
        };
        let told = s.note_card_told(card, note);
        if told != Told::Gone {
            self.resume_if_idle(label, chat_id);
        }
        told
    }

    /// The name of an open row of a secret request, checked against the window the card is in.
    pub fn open_secret_row(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        name: &str,
    ) -> Result<String, Rejected> {
        self.get(label, chat_id)?
            .open_secret_row(request_id, name)
            .map_err(Rejected)
    }

    /// The name of an open row "Grant" may answer (not an update row: that is already granted).
    pub fn grantable_secret_row(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        name: &str,
    ) -> Result<String, Rejected> {
        self.get(label, chat_id)?
            .grantable_secret_row(request_id, name)
            .map_err(Rejected)
    }

    /// The project folder (canonical) a chat works in: what a secret granted from its card is
    /// limited to.
    pub fn project_of(&self, label: &str, chat_id: &str) -> Result<PathBuf, Rejected> {
        Ok(self.get(label, chat_id)?.project_dir().to_path_buf())
    }

    /// The answer to an open card from a place that is not this app's pane (`cards.rs`): the one
    /// path of a Matrix room and of a desktop that follows a server's chat. The card is taken before
    /// anything is done, so a second answer hears [`cards::ALREADY_ANSWERED`]. Blocking.
    pub fn answer_card(
        &self,
        label: &str,
        chat_id: &str,
        card_id: &str,
        reply: &CardReply,
        place: CardPlace,
    ) -> Result<CardEnd, Rejected> {
        let session = self.get(label, chat_id)?;
        let claim = CardClaim::take(Arc::clone(&session.log), card_id, place).map_err(Rejected)?;
        let cx = CardCx {
            sessions: self,
            label,
            session: &session,
        };
        match cards::give(&cx, &claim, reply) {
            Ok(end) => {
                claim.answered(end.clone());
                Ok(end)
            }
            Err(why) => {
                drop(claim);
                // what the kind's own function says of a card that ended meanwhile is for a log
                Err(Rejected(if self.card(&session, card_id).is_none() {
                    cards::ALREADY_ANSWERED.into()
                } else {
                    why
                }))
            }
        }
    }

    /// The card `id` of a chat as it is shown now; `None` when it no longer waits for the user.
    fn card(&self, session: &Session, id: &str) -> Option<OpenCard> {
        let event = session.log.open_card(id)?;
        self.shown(session, &event)
    }

    fn shown(&self, session: &Session, event: &AgentEvent) -> Option<OpenCard> {
        let (kind, _) = cards::opening(event)?;
        let card = (kind.open)(
            &CardCx {
                sessions: self,
                label: &session.label,
                session,
            },
            event,
        )?;
        Some(OpenCard {
            view: card.view.marked(),
            ..card
        })
    }

    /// What an open card shows. Blocking.
    pub fn card_view(&self, label: &str, chat_id: &str, card_id: &str) -> Option<CardView> {
        let session = self.get(label, chat_id).ok()?;
        self.card(&session, card_id).map(|c| c.view)
    }

    /// The cards of a chat that wait for the user now, each with the event that opened it: what a
    /// follower that joins late is told. Blocking.
    pub fn open_cards(&self, label: &str, chat_id: &str) -> Vec<(AgentEvent, OpenCard)> {
        let Ok(session) = self.get(label, chat_id) else {
            return Vec::new();
        };
        session
            .log
            .open_cards()
            .into_iter()
            .filter_map(|event| {
                let (_, id) = cards::opening(&event)?;
                let card = self.card(&session, id)?;
                Some((event, card))
            })
            .collect()
    }

    /// The card `event` of a chat opened, for who hears the chat's events.
    pub fn card_opened(&self, chat_id: &str, event: &AgentEvent) -> Option<OpenCard> {
        cards::opening(event)?;
        self.shown(&*self.by_chat(chat_id)?, event)
    }

    /// The card `event` of a chat closed. A feature's card says nothing itself when its call stops
    /// waiting: it is looked at again, and stays when it still waits for the user.
    pub fn card_closed(&self, chat_id: &str, event: &AgentEvent) -> Option<ClosedCard> {
        if let AgentEvent::CardAnswered {
            card_id,
            end,
            place,
        } = event
        {
            return Some(ClosedCard {
                id: card_id.clone(),
                end: end.clone(),
                place: Some(place.clone()),
            });
        }
        let ended = |id: &str, end| {
            Some(ClosedCard {
                id: id.to_string(),
                end,
                place: None,
            })
        };
        if let Some((id, end)) = cards::closing(event) {
            return ended(id, end);
        }
        let AgentEvent::CardWaiting {
            card_id,
            waiting: false,
            ..
        } = event
        else {
            return None;
        };
        let Some(session) = self.by_chat(chat_id) else {
            return ended(card_id, CardEnd::Gone);
        };
        let Some(opened) = session.log.open_card(card_id) else {
            // no row: closed before, or the chat ended since it was looked up
            let gone = self.by_chat(chat_id).is_none();
            return gone.then(|| ended(card_id, CardEnd::Gone)).flatten();
        };
        let look = cards::look(&session, &opened)?;
        let CardLook::Ended(end) = look else {
            return None;
        };
        session.log.forget_card(card_id);
        ended(card_id, end)
    }

    /// The cards that wait for the user now, by chat and id, without those of `skip`. Only a
    /// feature's card is asked about: its row outlives it. Blocking.
    pub fn waiting_cards(
        &self,
        skip: &std::collections::BTreeSet<(String, String)>,
    ) -> Vec<(String, String)> {
        let mut out = Vec::new();
        for session in self.shared.all() {
            for event in session.log.open_cards() {
                let Some((_, id)) = cards::opening(&event) else {
                    continue;
                };
                let key = (session.chat_id.clone(), id.to_string());
                if skip.contains(&key) {
                    continue;
                }
                if !matches!(cards::look(&session, &event), Some(CardLook::Ended(_))) {
                    out.push(key);
                }
            }
        }
        out
    }

    /// The chats with cards that wait for the user now, each with its cards. Blocking.
    pub fn waiting_chats(&self) -> Vec<(Arc<Session>, Vec<OpenCard>)> {
        self.shared
            .all()
            .into_iter()
            .filter_map(|s| {
                let cards: Vec<OpenCard> = self
                    .open_cards(&s.label, &s.chat_id)
                    .into_iter()
                    .map(|(_, card)| card)
                    .collect();
                (!cards.is_empty()).then_some((s, cards))
            })
            .collect()
    }

    /// The secrets that open cards of the host's chats need and do not have (names only), each with
    /// its chat, its card and the project it is for: what a paired desktop is asked to enter.
    /// Blocking.
    pub fn wanted_secrets(&self) -> Vec<WantedSecret> {
        let mut wanted: Vec<WantedSecret> = self
            .waiting_chats()
            .into_iter()
            .flat_map(|(s, cards)| {
                let s = &s;
                cards
                    .into_iter()
                    .flat_map(|card| {
                        let (id, asks) = (card.id, card.kind == CardKind::Secret);
                        card.view.wants.into_iter().map(move |name| WantedSecret {
                            name,
                            label: s.label.clone(),
                            chat_id: s.chat_id.clone(),
                            card_id: id.clone(),
                            project: s.project_dir().to_string_lossy().into_owned(),
                            asks,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        wanted.sort();
        wanted.dedup();
        wanted
    }

    /// The value of `name` is stored for every card that wants it: the requests for it hear so. A
    /// card that only names it is not answered by that. `false` when no card wants it any more.
    pub fn secret_entered(&self, name: &str) -> bool {
        let wanted: Vec<WantedSecret> = self
            .wanted_secrets()
            .into_iter()
            .filter(|w| w.name == name)
            .collect();
        for w in wanted.iter().filter(|w| w.asks) {
            let _ = self.finish_secret_row(
                &w.label,
                &w.chat_id,
                &w.card_id,
                name,
                SecretOutcome::Saved,
            );
        }
        !wanted.is_empty()
    }

    /// "Grant" on a row of an open request whose secret is stored: the agent may use it in this
    /// chat's project (confirmed by who installed the approvals), and the row is done.
    pub fn grant_secret_row(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        name: &str,
    ) -> Result<(), Rejected> {
        let name = self.grantable_secret_row(label, chat_id, request_id, name)?;
        let project = self.project_of(label, chat_id)?;
        self.ports()
            .approvals()
            .grant_secret(&project, &name)
            .map_err(Rejected)?;
        self.finish_secret_row(label, chat_id, request_id, &name, SecretOutcome::Granted)
    }

    /// "Not now" on an open request: every row still open is declined.
    pub fn decline_secrets(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?.decline_secrets(request_id);
        self.resume_if_idle(label, chat_id);
        Ok(())
    }

    /// "Don't ask again in this chat" on an open request.
    pub fn mute_secret_asks(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?.mute_secret_asks(request_id);
        self.resume_if_idle(label, chat_id);
        Ok(())
    }

    /// One row of an open request is stored or granted.
    pub fn finish_secret_row(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        name: &str,
        outcome: SecretOutcome,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?
            .finish_secret_row(request_id, name, outcome);
        self.resume_if_idle(label, chat_id);
        Ok(())
    }

    /// Stop: whether a turn was there to stop and what was dropped (`Session::cancel`).
    /// A chat with no session yet (its send is still before the start) has no turn to stop:
    /// the empty answer, as `close` gives; another window's chat stays an error.
    pub fn cancel(&self, label: &str, chat_id: &str) -> Result<HandOff, Rejected> {
        Ok(self
            .find(label, chat_id)?
            .map(|s| s.cancel())
            .unwrap_or_default())
    }

    /// Stop the chat's turn and wait until it has ended and its last event has left through the
    /// sink (the note's writer has the partial answer), for at most the time after which an
    /// interrupt with no answer kills the process. The one quiesce of a handoff, on both sides.
    /// The messages that waited for the turn are told undelivered on the same stream, so the note
    /// keeps them as not sent. `true`: a turn was stopped.
    pub fn quiesce(&self, label: &str, chat_id: &str) -> bool {
        self.quiesce_all(label, &[chat_id])
    }

    /// [`Self::quiesce`] for several chats of a window under one deadline: all are interrupted, then
    /// all are waited for. Whether a turn ran in one of them.
    pub fn quiesce_all<S: AsRef<str>>(&self, label: &str, chat_ids: &[S]) -> bool {
        let chats: Vec<Arc<Session>> = chat_ids
            .iter()
            .filter_map(|id| self.find(label, id.as_ref()).ok().flatten())
            .collect();
        let mut stopped = false;
        for session in &chats {
            let answer = session.cancel();
            session.report_dropped(answer.dropped);
            stopped |= answer.stopped;
        }
        let until = Instant::now() + self.shared.timing.cancel_grace + Duration::from_secs(1);
        for session in &chats {
            while (session.is_working() || !session.log.delivered()) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
        stopped
    }

    /// The ids of a window's chats that have a session.
    pub fn chats_of(&self, label: &str) -> Vec<String> {
        self.shared
            .all()
            .iter()
            .filter(|s| s.label == label)
            .map(|s| s.chat_id.clone())
            .collect()
    }

    #[allow(clippy::too_many_arguments)] // the IPC command's flat arguments, one line each
    pub fn permission(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        decision: PermissionDecision,
        persist: Option<PermissionPersist>,
        rules: Option<Vec<String>>,
        message: Option<String>,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?
            .permission(request_id, decision, persist, rules, message)
            .map_err(Rejected)
    }

    pub fn answer_question(
        &self,
        label: &str,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?
            .answer_question(request_id, answers)
            .map_err(Rejected)
    }

    /// The mode a chat of `project_path` runs with when the setting says `mode`: a project's own
    /// mode applies while the setting is `Manual`.
    pub fn permission_mode_for(
        &self,
        root: &std::path::Path,
        project_path: Option<&str>,
        mode: AgentPermissionMode,
    ) -> AgentPermissionMode {
        if mode != AgentPermissionMode::Manual {
            return mode;
        }
        self.shared
            .ports
            .project()
            .project_permission_mode(root, project_path)
            .unwrap_or(mode)
    }

    pub fn set_permission_mode(
        &self,
        label: &str,
        chat_id: &str,
        mode: AgentPermissionMode,
    ) -> Result<(), Rejected> {
        self.get(label, chat_id)?.set_permission_mode(mode);
        Ok(())
    }

    pub fn set_model(
        &self,
        label: &str,
        chat_id: &str,
        model: Option<String>,
        effort: Option<Effort>,
    ) -> Result<(), Rejected> {
        if let Some(m) = model.as_deref().filter(|m| !m.is_empty()) {
            if !valid_model_name(m) {
                return Err(Rejected("invalid model name".into()));
            }
        }
        self.get(label, chat_id)?.set_model(model, effort);
        Ok(())
    }

    pub fn reload(&self, label: &str, chat_id: &str) -> Result<ReloadOutcome, Rejected> {
        self.get(label, chat_id)?
            .reload()
            .map_err(|e| Rejected(format!("cannot reload: {e:?}")))
    }

    pub fn close(&self, label: &str, chat_id: &str) -> Result<HandOff, Rejected> {
        // a chat that never started is already closed
        Ok(self
            .get(label, chat_id)
            .map(|s| s.close())
            .unwrap_or_default())
    }

    pub fn resume(&self, label: &str, chat_id: &str, session_id: &str) -> Result<(), Rejected> {
        let session = self.get(label, chat_id)?;
        if !session.backend().ops().session_id_ok(session_id) {
            return Err(Rejected("not a session id of this backend".into()));
        }
        session.rebind(session_id.to_string());
        Ok(())
    }

    /// `(state, events after seq)`; an unknown chat is `ended` with no events.
    pub fn snapshot(
        &self,
        label: &str,
        chat_id: &str,
        after_seq: u64,
    ) -> (AgentSessionState, Vec<AgentEventEnvelope>) {
        match self.get(label, chat_id) {
            Ok(s) => s.snapshot(after_seq),
            Err(_) => (AgentSessionState::Ended, Vec::new()),
        }
    }

    /// The chat's "Allow for this chat" list, `[]` for an unknown chat (see [`Session::allowances`]).
    pub fn allowances(&self, label: &str, chat_id: &str) -> Vec<ChatAllowance> {
        self.get(label, chat_id)
            .map(|s| s.allowances())
            .unwrap_or_default()
    }

    /// The cards a running call waits on in the chat, `[]` for an unknown chat.
    pub fn card_waits(&self, label: &str, chat_id: &str) -> Vec<CardWaitRow> {
        self.get(label, chat_id)
            .map(|s| s.card_waits())
            .unwrap_or_default()
    }

    /// The runs the chat has in flight, `0` for an unknown chat (see [`Session::runs_in_flight`]).
    pub fn runs_in_flight(&self, label: &str, chat_id: &str) -> usize {
        self.get(label, chat_id)
            .map(|s| s.runs_in_flight())
            .unwrap_or_default()
    }

    /// Before a project folder is moved: close the idle chats whose working directory is inside
    /// `folder` (canonical, absolute) and return how many. `Err` (nothing closed) when any chat
    /// of it runs a turn or waits on a permission: a move must never cut a turn short.
    pub fn stop_idle_in(&self, folder: &Path) -> Result<usize, ProjectBusy> {
        let inside: Vec<Arc<Session>> = self
            .shared
            .all()
            .into_iter()
            // a chat already closing (terminal, waiting for its process) is not stopped again
            .filter(|s| s.cwd.starts_with(folder) && !s.is_terminal())
            .collect();
        let busy = inside.iter().filter(|s| s.is_working()).count();
        if busy > 0 {
            return Err(ProjectBusy { chats: busy });
        }
        // a turn may have started since the check: the close itself re-checks under the lock
        let mut closed = 0;
        for s in &inside {
            if !s.close_if_idle() {
                return Err(ProjectBusy { chats: 1 });
            }
            closed += 1;
        }
        Ok(closed)
    }

    fn kill_where(&self, pred: impl Fn(&Session) -> bool) {
        let victims: Vec<Arc<Session>> =
            self.shared.all().into_iter().filter(|s| pred(s)).collect();
        for s in victims {
            s.shutdown();
        }
    }

    /// The window closed or left its vault.
    pub fn kill_window(&self, label: &str) {
        self.kill_where(|s| s.label == label);
    }

    /// Trust revoked or the vault was left: everything that vault started.
    pub fn kill_root(&self, root: &Path) {
        self.kill_where(|s| s.root == root);
    }

    /// App exit, or the feature stopping.
    pub fn kill_all(&self) {
        self.kill_where(|_| true);
    }

    /// The feature stops: every chat's process dies, the config worker is told to end and the
    /// processes the agent's manager still holds are killed. Threads end through the host's token.
    pub fn stop(&self) {
        self.shared.mcp_auth.clear(None);
        self.kill_all();
        self.shared.procs.kill_all();
        self.shared.send_config(Msg::Stop);
    }

    /// Chats in the middle of a turn (starting, running, waiting for a permission, cancelling or
    /// reconnecting): what turning the agent off would cut short. An idle chat is not counted.
    pub fn working_total(&self) -> usize {
        let all = self.shared.all();
        all.iter().filter(|s| in_a_turn(s.state())).count()
    }

    /// How many chats of `backend` are in the middle of a turn, or about to be: a process that starts
    /// or a message that waits counts too.
    pub fn working_on(&self, backend: &str) -> usize {
        let works = |s: &Arc<Session>| in_a_turn(s.state()) || s.is_working();
        let of_it = |s: &&Arc<Session>| s.backend().id == backend && works(s);
        self.shared.all().iter().filter(of_it).count()
    }

    /// Processes the agent's own manager holds (the census of a stopped feature must read zero).
    pub fn process_count(&self) -> usize {
        self.shared.procs.active()
    }
}

fn in_a_turn(state: AgentSessionState) -> bool {
    use AgentSessionState::{AwaitingPermission, Cancelling, Reconnecting, Running, Starting};
    matches!(
        state,
        Starting | Running | AwaitingPermission | Cancelling | Reconnecting
    )
}

// ------------------------------------------------------------------------ context refs

fn path_inside(root: &Path, p: &str) -> bool {
    let path = Path::new(p);
    if p.is_empty()
        || p.contains('\0')
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    match (full.canonicalize(), root.canonicalize()) {
        (Ok(f), Ok(r)) => f.starts_with(r),
        // not on disk (a note about to be created, a deleted one): lexical check only
        (Err(_), Ok(r)) => full.starts_with(&r) || full.starts_with(root),
        _ => false,
    }
}

/// `ContextRef` paths come from the page: every one must resolve inside the vault.
pub fn validate_context(root: &Path, refs: &[ContextRef]) -> Result<(), String> {
    for r in refs {
        let path = match r {
            ContextRef::ActiveNote { path, .. }
            | ContextRef::Selection { path, .. }
            | ContextRef::Note { path }
            | ContextRef::Folder { path }
            | ContextRef::Image { path }
            | ContextRef::Document { path }
            | ContextRef::ProjectInstructions { path } => Some(path.as_str()),
            ContextRef::ProjectSource {
                source: ProjectSource::Folder { path, .. } | ProjectSource::Note { path, .. },
            } => Some(path.as_str()),
            _ => None,
        };
        if let Some(p) = path {
            if !path_inside(root, p) {
                return Err("a context path is outside the vault".into());
            }
        }
    }
    Ok(())
}

/// A log whose pump is inside the sink with the first event: what is pushed from then on stays in
/// the outbox until [`Self::release`], however the threads are scheduled.
#[cfg(test)]
pub(crate) struct HeldLog {
    pub log: Arc<EventLog>,
    pub sent: std::sync::mpsc::Receiver<AgentEventEnvelope>,
    go: Sender<()>,
}

#[cfg(test)]
impl HeldLog {
    pub fn new(chat_id: &str, first: AgentEvent) -> Self {
        let (entered_tx, entered) = channel();
        let (go, wait) = channel();
        let (out, sent) = channel();
        let held = Mutex::new(Some(wait));
        let sink: Sink = Arc::new(move |e| {
            if let Some(wait) = held.lock().take() {
                let _ = entered_tx.send(());
                let _ = wait.recv();
            }
            let _ = out.send(e);
        });
        let log = EventLog::new(chat_id.into(), sink, &Spawner::detached()).unwrap();
        log.push(first);
        entered
            .recv_timeout(Duration::from_secs(20))
            .expect("the pump took the first event");
        Self { log, sent, go }
    }

    pub fn release(&self) {
        let _ = self.go.send(());
    }

    pub fn next(&self) -> AgentEventEnvelope {
        self.sent
            .recv_timeout(Duration::from_secs(20))
            .expect("a published event")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn collect_log() -> (Arc<EventLog>, mpsc::Receiver<AgentEventEnvelope>) {
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |e| {
            let _ = tx.lock().send(e);
        });
        (
            EventLog::new("c".into(), sink, &Spawner::detached()).unwrap(),
            rx,
        )
    }

    /// Everything delivered until the pump has been quiet for a moment (the sink keeps the
    /// channel's sender alive, so `iter()` would never end).
    fn collect<T>(rx: &mpsc::Receiver<T>) -> Vec<T> {
        let mut out = Vec::new();
        while let Ok(e) = rx.recv_timeout(Duration::from_millis(400)) {
            out.push(e);
        }
        out
    }

    fn delta(m: &str, b: u32, t: &str) -> AgentEvent {
        AgentEvent::TextDelta {
            message_id: m.into(),
            block_index: b,
            text: t.into(),
        }
    }

    #[test]
    fn seq_is_monotonic_from_one_and_never_reordered() {
        let (log, rx) = collect_log();
        for i in 0..50 {
            log.push(AgentEvent::Text {
                message_id: "m".into(),
                block_index: 0,
                text: i.to_string(),
            });
        }
        log.close();
        let got = collect(&rx);
        assert_eq!(got.len(), 50);
        assert!(got.iter().enumerate().all(|(i, e)| e.seq == i as u64 + 1));
    }

    #[test]
    fn pending_text_deltas_of_one_block_merge() {
        let held = HeldLog::new("c", delta("m", 0, "x")); // with the pump: not merged into
        let log = &held.log;
        log.push(delta("m", 0, "a"));
        log.push(delta("m", 0, "b"));
        log.push(delta("m", 1, "c")); // other block: no merge
        log.push(AgentEvent::Text {
            message_id: "m".into(),
            block_index: 0,
            text: "ab".into(),
        });
        log.push(delta("m", 0, "d")); // after a non-delta: no merge across it
        held.release();
        log.close();
        let got: Vec<_> = (0..5).map(|_| held.next()).collect();
        let texts: Vec<String> = got
            .iter()
            .map(|e| match &e.event {
                AgentEvent::TextDelta {
                    text, block_index, ..
                } => format!("d{block_index}:{text}"),
                AgentEvent::Text { text, .. } => format!("t:{text}"),
                _ => "?".into(),
            })
            .collect();
        assert_eq!(texts, vec!["d0:x", "d0:ab", "d1:c", "t:ab", "d0:d"]);
        assert!(
            got.windows(2).all(|w| w[1].seq == w[0].seq + 1),
            "no seq gaps"
        );
    }

    #[test]
    fn ring_keeps_the_last_events_and_snapshot_filters_by_seq() {
        let (log, rx) = collect_log();
        for i in 0..(RING_CAP + 10) {
            log.push(AgentEvent::Text {
                message_id: "m".into(),
                block_index: 0,
                text: i.to_string(),
            });
        }
        log.close();
        assert_eq!(collect(&rx).len(), RING_CAP + 10);
        let all = log.snapshot(0);
        assert_eq!(all.len(), RING_CAP);
        assert_eq!(all[0].seq, 11);
        let tail = log.snapshot(RING_CAP as u64 + 5);
        assert_eq!(
            tail.iter().map(|e| e.seq).collect::<Vec<_>>(),
            (2006..=2010).collect::<Vec<u64>>()
        );
    }

    struct BackendScopedCredentials;

    impl crate::agent::ports::CredentialsPort for BackendScopedCredentials {
        fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
            if backend == crate::agent::api::BACKEND_CLAUDE {
                vec![(
                    "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                    "sentinel-claude-only".to_string(),
                )]
            } else {
                Vec::new()
            }
        }
    }

    type SeenInjected = Vec<Vec<(String, String)>>;

    struct RecordingOps {
        seen: Arc<Mutex<SeenInjected>>,
    }

    impl crate::agent::backend::BackendOps for RecordingOps {
        fn label(&self) -> &'static str {
            "A test"
        }

        fn setting_keys(&self) -> &'static crate::agent::backend::SettingKeys {
            crate::agent::backend::SettingKeys::of_a_test()
        }
        fn find(&self, _: &crate::features::scope::Spawner, _: Option<&str>) -> Option<PathBuf> {
            None
        }
        fn detect(
            &self,
            _: &crate::features::scope::Spawner,
            _: Option<&str>,
            injected: &[(String, String)],
        ) -> crate::agent::binary::AgentBinaryInfo {
            self.seen.lock().push(injected.to_vec());
            crate::agent::binary::AgentBinaryInfo {
                found: false,
                path: None,
                version: None,
                source: None,
                searched: vec![],
                authenticated: None,
                account: None,
                supported: None,
                min_version: None,
            }
        }
        fn skills_installed(&self, _: &Path) -> bool {
            false
        }
        fn session_id_ok(&self, _: &str) -> bool {
            false
        }
        fn mcp_switches(&self) -> Option<crate::agent::mcp_menu::SwitchSpec> {
            None
        }
        fn mcp_list(
            &self,
            _: &crate::agent::backend::HelperCtx<'_>,
            _: &dyn crate::agent::config_sync::McpProbe,
        ) -> Result<Vec<crate::agent::events::McpServerStatus>, String> {
            Ok(Vec::new())
        }
        fn connect(
            &self,
            _: crate::agent::transport::TransportInit,
        ) -> Result<Arc<dyn crate::agent::transport::Transport>, String> {
            Err("the recording backend does not connect".into())
        }
        fn titler<'a>(
            &self,
            _: &crate::agent::backend::HelperCtx<'a>,
        ) -> Option<Box<dyn crate::agent::title::TitleAsker + 'a>> {
            None
        }
    }

    #[test]
    fn config_for_asks_credentials_for_the_chats_backend() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sessions = AgentSessions::with_timing(Timing::default());
        sessions
            .ports()
            .set_credentials(Arc::new(BackendScopedCredentials));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let params = |chat_id: &str| StartParams {
            label: "main".into(),
            root: root.clone(),
            request: StartSessionRequest {
                chat_id: chat_id.into(),
                project_path: None,
                resume_session_id: None,
                settings: AgentSettings {
                    binary_path: None,
                    model: None,
                    effort: None,
                    permission_mode: AgentPermissionMode::Manual,
                    allowed_tools: Vec::new(),
                    disallowed_tools: Vec::new(),
                    orchestrate: false,
                    show_thinking: false,
                    auto_reload: false,
                    memory: AgentMemory::Default,
                    tier_models: Default::default(),
                },
                append_system_prompt: None,
                backend: None,
            },
            inject_agents_md: InjectAgentsMd::Auto,
            cli_dir: None,
            skills_bundle: None,
            user_skills: None,
            denied_skills: Vec::new(),
            sources: None,
            sink: Arc::new(|_| {}),
            origin: SessionOrigin::Desktop,
            note_exists: None,
        };
        let claude = crate::agent::backend::claude();
        let (claude_config, _) = sessions
            .config_for(
                claude,
                &params("5328964b-5fe4-4e06-8843-5cf92bdc9e7c"),
                &root,
            )
            .unwrap();
        assert_eq!(claude_config.injected_env.len(), 1);
        let ops = RecordingOps {
            seen: Arc::clone(&seen),
        };
        let other = Backend::new(
            "other",
            &crate::agent::claude_adapter::ClaudeAdapter,
            Arc::new(ops),
        );
        let (other_config, _) = sessions
            .config_for(
                &other,
                &params("6328964b-5fe4-4e06-8843-5cf92bdc9e7c"),
                &root,
            )
            .unwrap();
        assert!(other_config.injected_env.is_empty());
        let calls = seen.lock();
        assert_eq!(calls.len(), 1);
        assert!(
            calls[0].is_empty(),
            "the other backend's detect got {:?}",
            calls[0]
        );
    }

    #[test]
    fn context_paths_must_stay_inside_the_vault() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.md"), "x").unwrap();
        let note = |p: &str| ContextRef::Note { path: p.into() };
        assert!(validate_context(&root, &[note("a.md"), note("new/not-yet.md")]).is_ok());
        assert!(validate_context(&root, &[ContextRef::Tag { tag: "x".into() }]).is_ok());
        assert!(validate_context(&root, &[note("../a.md")]).is_err());
        assert!(validate_context(&root, &[note("/etc/passwd")]).is_err());
        let abs = root.join("a.md");
        assert!(validate_context(&root, &[note(abs.to_str().unwrap())]).is_ok());
        assert!(validate_context(
            &root,
            &[ContextRef::ProjectSource {
                source: ProjectSource::Folder {
                    path: "../x".into(),
                    raw: "../x".into()
                }
            }]
        )
        .is_err());
    }
}
