//! One chat's state machine: the queue, steer and cancel, busy, restarts, sub-agents, changes and
//! the title, the permission round trip, crash handling and resume. Spec:
//! `SPECs/native-agent-spec.md` sections 2, 6, 8, 11, 13 (lane 1).
//!
//! The backend it runs on is a [`Transport`] (`transport.rs`; Claude: `stdio_transport.rs`, the
//! spawn, the pipes, the stream-json protocol): the `Session` calls it and reads what it says from
//! one inbound channel in a single event loop thread, so everything that mutates a chat goes
//! through `Session::inner` (one lock) in the order the backend said it. Events go to the
//! [`EventLog`], which numbers, rings and emits them. No lock of `inner` is ever held across a
//! call into a port, the login shell or `Transport::start`.
//!
//! Never logged: user text, assistant text, tool input/output, note paths, the system prompt,
//! environment values (spec section 8).

use super::api;
use super::backend::Backend;
use super::call_changes::CallChanges;
use super::card_note::{CardNote, ReviewOutcome};
use super::changes::{ChangeStore, ClosedTurn};
use super::chat_store::{self, id8};
use super::config_sync::{self, Decision, McpWatch, Msg, Reason, StaleView};
use super::events::*;
use super::files::Outgoing;
use super::kept_rules::{KeptRules, Request};
use super::permission_update::{self, allow_rules, tool_rules, updated_permissions, Offered};
use super::ports::{AgentPorts, ChatSessionInfo, FreshStart};
use super::route_memory;
use super::session::{EventLog, Shared, Sink, Timing};
use super::sub_tracker::{Author, Decided, SubTracker};
use super::subagents::resolve_launch;
use super::tool_route::{self, Route};
use super::transport::{
    Close, Delivery, Ended, Inbound, LaunchConfig, LiveChange, Mapped, Message, ModelChange,
    Outbound, PermissionReply, Phrases, SpawnError, StartRequest, Transport, TransportInit,
};
use crate::features::points::Points;
use crate::features::scope::{CancelToken, Spawner};
use crate::ipc::card_wait::CardSignal;
use crate::ipc::{Approval, CardAnswer, CardWaiter};
use crate::pysandbox::grants::{self, Folder};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Respawns after an unexpected exit, reset by the next finished turn.
const MAX_RESPAWNS: u8 = 2;
const DENY_MESSAGE: &str = "The user denied this action";

impl SpawnError {
    /// The words of a start refused for want of a place (`Busy`, `Full`), `None` otherwise.
    pub fn no_room_text(&self) -> Option<String> {
        match self {
            Self::Busy { limit } => Some(super::session::limit_text(*limit)),
            Self::Full => Some(super::session::full_text()),
            _ => None,
        }
    }

    /// The `error` event a failed start becomes, in the words of the chat's transport.
    pub fn to_event(&self, phrases: &Phrases) -> AgentEvent {
        if let Some(message) = self.no_room_text() {
            return AgentEvent::Error {
                kind: AgentErrorKind::SpawnFailed,
                message,
                retryable: true,
            };
        }
        let (kind, message, retryable) = match self {
            Self::NotFound => (
                AgentErrorKind::BinaryNotFound,
                phrases.not_found.to_string(),
                false,
            ),
            Self::Busy { .. } | Self::Full => unreachable!("no_room_text"),
            Self::Invalid(m) => (AgentErrorKind::SpawnFailed, m.clone(), false),
            Self::Failed {
                kind,
                message,
                retryable,
            } => (*kind, message.clone(), *retryable),
            Self::Ended => (
                AgentErrorKind::Unknown,
                "This chat was closed".to_string(),
                false,
            ),
            Self::Gone => (
                AgentErrorKind::SpawnFailed,
                "This chat's agent was stopped: send again to start it".to_string(),
                true,
            ),
        };
        AgentEvent::Error {
            kind,
            message,
            retryable,
        }
    }
}

pub(crate) struct SessionInit {
    pub chat_id: String,
    pub label: String,
    pub root: PathBuf,
    pub cwd: PathBuf,
    pub project_path: Option<String>,
    pub session_id: String,
    /// The first spawn resumes `session_id` instead of creating it.
    pub resume: bool,
    /// The note does not exist yet (a new chat): no fresh-start seed can exist, skip the walk.
    pub note_missing: bool,
    pub shared: Weak<Shared>,
    pub sink: Sink,
    /// The agent this chat runs on.
    pub backend: Arc<Backend>,
    /// The chat's temp folder (ADR 2026-12-17), made before the first launch names it; the session
    /// owns it from here. `None` where none could be made (the chat's runs keep their own temp).
    pub temp: Option<crate::pysandbox::chat_tmp::ChatTemp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Closing {
    /// The user closed the chat (graceful close).
    Closed,
    /// Window closed, vault switched, trust revoked, app exit.
    Shutdown,
    /// The cancel watchdog killed a process that ignored the interrupt, or the process exited by
    /// itself under a Stop (`settle_exit`).
    Killed,
    /// Writer restarts the process itself (permission-mode fallback): silent.
    Restart,
    /// Idle for too long: silent, resumed by the next message.
    Idle,
}

/// Why the next restart happens (`Inner::reload_pending`).
enum ReloadWhy {
    /// The user's "Reload session".
    Manual,
    /// A watched file changed or an MCP server came back (`Reason::describe`).
    Config(String),
}

impl ReloadWhy {
    fn text(self) -> Option<String> {
        match self {
            Self::Manual => None,
            Self::Config(t) => Some(t),
        }
    }
}

/// How a message was written while a turn runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LineKind {
    /// `priority:"now"`: the CLI aborts the running step and starts this message's turn (3.13).
    Steer,
    /// A plain line: the CLI injects it after the next tool result, or runs it after the turn.
    Queued,
}

/// A message written to the running process: its receipt id and the message, kept until the CLI
/// echoes it (`MapOutput::user_echo`).
struct Unechoed {
    uuid: String,
    out: Outgoing,
    kind: LineKind,
    /// The receipt watchdog runs (`Session::watch_receipt`). A steer's starts at the write; a
    /// queued line's when the turn ended without taking it (it may wait as long as a tool runs).
    watching: bool,
    /// The CLI said it accepted the line (`MapOutput::command_queued`). It will run it, but a
    /// steer waits for the running sub-agents' tool calls to end, so the echo can be far later
    /// than `Timing::steer_ack`: an accepted line is never reported undelivered by the watchdog.
    accepted: bool,
}

/// The receipt id of a message: its id when that is a uuid (the id the UI keys the card by), else
/// a fresh one.
fn receipt_id(message_id: &str) -> String {
    if uuid::Uuid::parse_str(message_id).is_ok() {
        message_id.to_string()
    } else {
        uuid::Uuid::new_v4().to_string()
    }
}

/// The models a turn's sub-agents ran on, in launch order, one per run: the model the run
/// reported on its own messages (`subagent-model`, what really ran), else the tier's model it was
/// launched with. The one list `agent.turn-finished` (the Git history's `Writer-Model` trailer)
/// reads.
#[derive(Default)]
struct SubModels {
    runs: Vec<(String, Option<String>, Option<String>)>,
}

impl SubModels {
    fn run(&mut self, call: &str) -> &mut (String, Option<String>, Option<String>) {
        if let Some(i) = self.runs.iter().position(|r| r.0 == call) {
            return &mut self.runs[i];
        }
        self.runs.push((call.to_string(), None, None));
        self.runs.last_mut().unwrap()
    }

    /// The tier's model, the fallback.
    fn tier(&mut self, call: &str, model: &str) {
        self.run(call).1 = Some(model.to_string());
    }

    /// The model the run reported (the latest one after a resume).
    fn reported(&mut self, call: &str, model: &str) {
        self.run(call).2 = Some(model.to_string());
    }

    /// One model per run, distinct, first run first.
    fn models(self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (_, tier, reported) in self.runs {
            if let Some(m) = reported.or(tier) {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        out
    }
}

struct PendingPerm {
    tool: String,
    input: Value,
    suggestions: Vec<Value>,
    /// A `Bash` call waiting for approval: it is not running yet, so its command window
    /// (`command_windows.rs`) is shut until the user allows it.
    command_call: Option<String>,
    /// The request is the shell tool's: its "Always allow" is Writer's own saved rule, on every
    /// backend, never the backend's persisted rule.
    shell: bool,
    /// An open question card (`AskUserQuestion`): the call it belongs to. It is answered by
    /// [`Session::answer_question`], never by a permission decision, and is as busy as a card.
    question: Option<QuestionPending>,
}

/// How long an "Allow once" ticket lives: the agent's retry follows the answer, not a day later.
pub(crate) const TICKET_TTL: Duration = Duration::from_secs(600);

/// An online run's secrets waiting for the user: the names and the digest of the call (script and
/// arguments) the answer is for.
struct OpenRun {
    request_id: String,
    names: Vec<String>,
    /// The folders of the home folder the run reads (the real folder and its mode, sorted, ADR
    /// 2026-12-04) and whether it has the network: what the card shows and an allowance is keyed on.
    folders: Vec<Folder>,
    online: bool,
    digest: String,
    /// The call came by the agent's shell: no standing approval covers it.
    via_shell: bool,
}

/// "Allow once": good for one call with these secrets and this digest, until `expires`.
struct Ticket {
    key: String,
    expires: Instant,
    /// The real folders the user made read-only on the card (stricter than the request): the run
    /// that consumes the ticket gets them as read-only.
    read_only: Vec<String>,
    /// The real folders that had unix sockets allowed when the user answered (after the native
    /// dialog of "Allow sockets"): the snapshot a run under the ticket is held to.
    sockets: Vec<String>,
    /// A live call that waited on the card took the approval: the ticket is that call's to spend
    /// (its continuation or its second pass), and a retry of the same request is told so instead
    /// of spending it ([`Approval::Held`]). Released when no call took the answer.
    held: bool,
}

/// What the card says when an approval could not be remembered, and the log's kind for it (which
/// refusal, never its words). A declined dialog and the refusals that are the user's to act on
/// (a rule over the limit, the saved-rules budgets, no store yet) say themselves; only a real
/// store write failure says the keychain, never in its own words, which can name a path.
pub(crate) fn approval_refusal(e: &str) -> (&'static str, String) {
    use crate::plugin_secrets::{Refusal, NEEDS_SKILL};
    use crate::secret_confirm::{DECLINED, UNAVAILABLE};
    if e == DECLINED {
        (
            "declined",
            "Not confirmed in the dialog; nothing was saved".into(),
        )
    } else if e == NEEDS_SKILL {
        (
            "needs-skill",
            "A run that uses a secret is allowed once at a time; make it a skill to allow it every time"
                .into(),
        )
    } else if e == UNAVAILABLE {
        ("unavailable", UNAVAILABLE.into())
    } else if let Some(refusal) = Refusal::from_error(e) {
        (refusal.kind(), refusal.sentence())
    } else {
        (
            "store",
            "Writer could not save the approval in the system keychain".into(),
        )
    }
}

/// The error of a failed approval for `choice` ("always" or "chat") over `items` (the shell rules
/// or the secret names it was for): the card's sentence, with one `warn` line of the kind and the
/// counts and longest length only, never a rule, a name, a path or the store's words.
fn approval_error<'a>(
    choice: &'static str,
    items: &'a [String],
) -> impl FnOnce(String) -> String + 'a {
    move |e| {
        let (kind, text) = approval_refusal(&e);
        log::warn!(target: "agent", "{}", approval_log_line(choice, kind, items));
        text
    }
}

/// The `warn` line of a failed approval: counts and the longest length, never the items.
pub(crate) fn approval_log_line(choice: &str, kind: &str, items: &[String]) -> String {
    let longest = items.iter().map(|i| i.chars().count()).max().unwrap_or(0);
    format!(
        "agent: approval not saved: choice={choice} kind={kind} items={} longest={longest}",
        items.len()
    )
}

/// The key a ticket and an open request are matched by: the secret set (order and repeats do not
/// matter) and the digest of the call.
fn run_key(names: &[String], digest: &str) -> String {
    format!("{}\u{0}{digest}", sorted_names(names).join(","))
}

/// Consumes the ticket for `key` when one is there and not expired (its read-only folders are the
/// answer); expired ones are dropped.
fn take_ticket(
    tickets: &mut Vec<Ticket>,
    key: &str,
    now: Instant,
) -> Option<(Vec<String>, Vec<String>)> {
    tickets.retain(|t| t.expires > now);
    let i = tickets.iter().position(|t| t.key == key)?;
    let t = tickets.remove(i);
    Some((t.read_only, t.sockets))
}

/// What one "For this chat" allows.
enum AllowKind {
    /// A run (any code): its secrets and folders, covered while the request is the same.
    Run(RunAllow),
    /// A shell rule (`bash_rules::covered_by`), read by the chat's gate.
    Shell(String),
    /// A skill's script run (ADR 2026-12-09): the record of the skill's approval (its content hash,
    /// secrets and folders), held in memory by `key`. The skills feature reads it
    /// ([`Session::skill_chat_allowance`]) and treats it like the keychain's entry.
    Skill(SkillAllow),
}

/// What "Allow for this chat" holds of a skill: its key (vault and folder, hashed) and the approval
/// record, equal to what the keychain would hold for "Allow for this project".
struct SkillAllow {
    key: String,
    run: crate::plugin_secrets::SkillRun,
}

/// The request a run's "For this chat" covers: `names` and `folders` sorted and without repeats,
/// with the network the run had (an allowance of a run's folders offline never covers the same run
/// online). The folders are the agent's request ([`approved_folders`]), never the user's choices.
struct RunAllow {
    names: Vec<String>,
    /// [`approved_folders`]: the real folders and the modes asked for, no display name.
    folders: Vec<Folder>,
    /// The real folders the user made read-only when they allowed it: the allowance covers the
    /// request, and a run under it gets these as read-only.
    read_only: Vec<String>,
    /// The folders that had sockets allowed when the user allowed it: the snapshot.
    sockets: Vec<String>,
    online: bool,
}

/// One "For this chat" (a run's secrets and folders, or a shell rule): `id` is what its Stop
/// revokes by. The one list, one event and one revoke for both kinds.
struct ChatAllow {
    id: String,
    kind: AllowKind,
}

impl ChatAllow {
    fn run(&self) -> Option<&RunAllow> {
        match &self.kind {
            AllowKind::Run(r) => Some(r),
            AllowKind::Shell(_) | AllowKind::Skill(_) => None,
        }
    }

    fn covers(&self, names: &[String], folders: &[Folder], online: bool) -> Option<&RunAllow> {
        self.run()
            .filter(|r| r.names == names && r.folders == folders && r.online == online)
    }
}

/// The folders of a run sorted by key, one per folder (the display name kept: the card shows it).
fn sorted_folders(rows: &[Folder]) -> Vec<Folder> {
    let mut v = rows.to_vec();
    v.sort_by_key(Folder::key);
    v.dedup_by_key(|f| f.key());
    v
}

/// What an allowance is compared by: the real folders and the modes the agent asked for. A link
/// re-pointed since the allowance is another folder, so another card.
fn approved_folders(rows: &[Folder]) -> Vec<Folder> {
    sorted_folders(rows).iter().map(Folder::approved).collect()
}

/// The sorted, de-duplicated names of a run: what an allowance is compared by (the same
/// normalisation as [`run_key`]).
fn sorted_names(names: &[String]) -> Vec<String> {
    let mut sorted = names.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

/// How many requests for a secret the agent may make: in one turn, and in one chat (ADR
/// 2026-12-02, addendum 3). A card is a prompt to the user; an agent must not be able to nag.
pub(crate) const MAX_SECRET_ASKS_PER_TURN: u32 = 3;
pub(crate) const MAX_SECRET_ASKS_PER_CHAT: u32 = 10;

/// What the agent reads when the user chose "Don't ask again in this chat".
pub(crate) const MUTED_MESSAGE: &str = "The user chose not to be asked for secrets in this chat. Do not ask again: tell them which secret you need and that they can add it in Settings > Secrets";

/// What a call waiting on a card is told when a newer card took the card's place.
fn replaced() -> CardAnswer {
    CardAnswer::Said {
        text: "A newer request took this one's place; the user will answer that one".into(),
        ok: false,
    }
}

/// The calls waiting on one card, and what the pane needs to tell which tool row they are (kept
/// so a resync can say it again).
#[derive(Default)]
struct CardWaits {
    command: Option<String>,
    tool_call: Option<String>,
    signals: Vec<CardSignal>,
}

/// What a second call waiting on a card that was approved is told: the first one does the work.
fn took_over() -> CardAnswer {
    CardAnswer::Said {
        text: "The user approved; another call of yours on the same request does the work. Do not repeat this one.".into(),
        ok: false,
    }
}

/// The request card for secrets that waits for the user's answer: one row per secret, in the
/// card's order.
struct OpenSecret {
    request_id: String,
    rows: Vec<OpenRow>,
    /// What was asked (name, reason, hint, stored, of each row): a call that asks the
    /// same again while this card is open joins it and counts nothing more.
    asked: Vec<AskedRow>,
}

/// A row of a request as the agent wrote it, with whether a secret of that name is stored and
/// whether it is an update request (the card shows both): a request asked again after either
/// changed is a new card.
type AskedRow = (String, String, Option<String>, bool, bool);

/// The identity of a request: its rows as the agent wrote them and as the card shows them.
fn asked_key(rows: &[SecretRow]) -> Vec<AskedRow> {
    rows.iter()
        .map(|r| {
            (
                r.name.clone(),
                r.reason.clone(),
                r.hint.clone(),
                r.exists,
                r.update,
            )
        })
        .collect()
}

struct OpenRow {
    name: String,
    /// Stored, or an existing secret granted.
    stored: bool,
    /// The agent asked for this secret's stored value to be replaced (an update request).
    update: bool,
}

impl OpenSecret {
    /// What the agent is told when the card closes: the rows added, the rows updated and the
    /// ones that were neither.
    fn note(&self, muted: bool) -> CardNote {
        let names = |stored: bool, update: bool| {
            self.rows
                .iter()
                .filter(|r| r.stored == stored && r.update == update)
                .map(|r| r.name.clone())
                .collect::<Vec<_>>()
        };
        CardNote::Secrets {
            added: names(true, false),
            updated: names(true, true),
            not_added: names(false, false),
            not_updated: names(false, true),
            muted,
        }
    }
}

struct QuestionPending {
    tool_call_id: Option<String>,
}

struct Inner {
    /// What the next start is given, refreshed by `configure`.
    launch: LaunchConfig,
    /// A file the running process read at start changed (first cause kept); cleared when the next
    /// process starts. See `config_sync.rs`.
    stale: Option<Reason>,
    /// MCP servers the latest `init` reported as not connected, and the ones that already caused
    /// an automatic restart (each at most once per chat: a server that connects for the probe but
    /// fails inside the session must not loop).
    mcp_failing: BTreeSet<String>,
    mcp_restarted: BTreeSet<String>,

    session_id: String,
    /// A later spawn must `--resume` (init seen, or the request asked to resume).
    resume_next: bool,
    terminal: bool,
    closing: Option<Closing>,

    // one process generation
    gen: u64,
    live_gen: Option<u64>,
    /// `live_gen` is set and the process id is stored: lines may be written.
    ready: bool,
    spawning: bool,
    used_resume: bool,
    init_seen: bool,
    pid: Option<u32>,

    state: AgentSessionState,
    /// Tool name by call id for the current turn: `tool-call-input` carries only the id.
    tool_names: HashMap<String, String>,
    /// Who made each call and which sub-agents are still working (see `sub_tracker.rs`).
    subs: SubTracker,
    /// The tier model settings the running process was started with (what its `--agents` JSON
    /// holds), and the model its `init` reported: what the `subagent-started` event resolves a
    /// launch's model from.
    agent_tiers: BTreeMap<String, Option<String>>,
    session_model: Option<String>,
    /// The first `turn-finished` came while a sub-agent still worked (a background task is a
    /// child of the CLI process, woken later by its `task_notification`): the Changes card stays
    /// open (late sub-agent edits join it) until a later `turn-finished` finds none working, or
    /// the process ends. Also part of [`Session::is_busy`], the one "busy" fact of every planned
    /// restart: the process must not be replaced while it holds a running sub-agent or the turn
    /// that reports it.
    background_open: bool,
    /// The last `session-changes` event sent, so an unchanged list is not sent again.
    last_session: Option<SessionChangesSummary>,
    pending: HashMap<String, PendingPerm>,
    /// The one open request for secrets of this chat (`ask_user_for_secret`): in memory only, the
    /// names, never a value.
    secret_open: Option<OpenSecret>,
    /// Requests for a secret made in this turn and in this chat (counted when one is accepted), and
    /// whether the user chose "Don't ask again in this chat". In memory only.
    secret_asks_turn: u32,
    secret_asks_chat: u32,
    secrets_muted: bool,
    /// The one open approval of an online run's secrets (Writer's own card): in memory only.
    run_open: Option<OpenRun>,
    /// One-shot tickets minted by "Allow once", consumed by the retried call.
    tickets: Vec<Ticket>,
    /// The "Allow for this chat" of runs' secrets (ADR 2026-12-02, addendum D7): each the exact
    /// sorted set of names, for any code, in memory only. Kept across a respawn or reload (this
    /// struct is the chat's, not the process's); ended with the chat (`finish_terminal`, which a
    /// project move, the exit and Writer's quit all reach) or by the user's Stop. The session's
    /// project never changes, so neither does the project each name was granted for.
    chat_allows: Vec<ChatAllow>,
    /// What the user answered to requests since the last message: told to the agent, as short
    /// lines naming no value, with the next message.
    secret_notes: Vec<String>,
    /// The calls that wait on a card (ADR 2026-12-02, addendum D8), by the card's id: the ends of
    /// their waits. The one card-answer path signals them (`settle_card`), Stop and the chat's end
    /// release them; nothing polls and no thread is held per call.
    card_waits: HashMap<String, CardWaits>,
    turn_active: bool,
    /// The model the last usage report named for this turn (handed to `agent.turn-finished`).
    turn_model: Option<String>,
    /// The models the turn's sub-agents run on, handed to `agent.turn-finished` after the main
    /// model.
    sub_models: SubModels,
    /// This chat is between "an idle send decided to start a turn" and "its message is queued":
    /// a second concurrent send sees it and does not announce the same turn again.
    turn_starting: bool,
    /// A turn `agent.turn-started` named whose message is still queued (the announcing `send`, or
    /// the replay of a message a dead process never took): its flush starts the turn under this
    /// number (`flush_queue`), and dropping it burns the number and finishes it (`take_owed`), so
    /// every announced turn is finished once and no other turn gets its number.
    owed_turn: Option<u64>,
    /// A resume found no conversation and the new session's history is not read yet: the queue
    /// holds, so the replay never goes out without it (`respawn`).
    reseeding: bool,
    /// The chat's turn sequence: advanced every time a message starts a turn of the CLI
    /// (`flush_queue`), also one that no `agent.turn-started` announces (a message queued during a
    /// turn). A contributor of `agent.turn-baseline` answers only for the turn it recorded. It
    /// starts at the session's own base (`next_turn_seq_base`), so a later session of the chat
    /// never reuses a number an earlier one gave out: whoever compares them per chat (the Git
    /// cadence) can tell a late finish of the old session from the new session's turn.
    turn_seq: u64,
    queue: VecDeque<Outgoing>,
    inflight: Vec<Outgoing>,
    /// Messages written mid-turn (steers and queued lines) that the CLI has not acknowledged yet:
    /// it echoes a user message back (`MapOutput::user_echo`) when it takes it, at a tool boundary
    /// inside the running turn or as the start of the next one. While any is unacknowledged, a
    /// normal end of turn is not the end of the work: the CLI starts that message's turn by itself.
    /// Each keeps its message: a planned restart (reload, resume) that kills the process before
    /// the receipt arrives re-sends it to the new process (`on_exit`), so a reload never loses it.
    unechoed: Vec<Unechoed>,
    /// The first turn ended while a message was unacknowledged: `turn_active` is held for it.
    echo_hold: bool,
    seed: Option<String>,
    /// The fresh-start seed was already asked of the chat port and its fresh session was
    /// established (`SessionStarted`); a start that ends before init leaves it false so the next
    /// `NoSession` start asks again.
    fresh_seed_done: bool,
    /// The note did not exist when the chat started (new chat): the first `session_started`
    /// chat-port write is skipped (no note to update; the pane/host writer saves the session
    /// id from the event), avoiding another vault walk (C8).
    note_missing: bool,
    /// Why the shell is the route of Writer's tools in this chat: Claude's `init` said Writer's
    /// MCP server is not connected (`tool_route`, ADR 2026-12-02). `None` while MCP is the route,
    /// and the one answer to "may a `writer <tool>` command be served from the shell" (the app
    /// refuses it while this is `None`).
    shell_route: Option<tool_route::Reason>,
    /// What the agent is told about the shell route, held until the next message goes out (the
    /// system prompt is fixed at spawn, before `init`).
    route_note: Option<String>,
    /// The chat was told once: a respawn does not tell it, or the person, again.
    route_told: bool,
    /// The route the live process's texts (system block, sub-agents) were rendered for: what it
    /// read, set at each spawn; `launch.routes.active` is what the next one reads.
    live_route: Route,
    /// The agent was told the tools are commands after its process read MCP names (a note went
    /// out or is held), so a return to MCP says so.
    shell_noted: bool,
    /// MCP was opened in this process (`open_mcp_route` works once per process).
    server_proven: bool,
    /// The names of the tools Writer's in-process server listed to the live process, as the
    /// backend names them (the table's server prefix and the tool): set when Writer answered its MCP `initialize`
    /// and `tools/list` (`Message::ServerListed`), `None` before. The one answer to "is this a tool
    /// of Writer's" (ADR 2026-12-15, decided with the maintainer: only Writer's own listed tools).
    writer_tools: Option<HashSet<String>>,
    /// `init`'s entry for a server named `writer`, of the live process: what is read when no
    /// handshake was seen, and what says another such server is configured when one was.
    init_writer: Option<McpServerStatus>,
    /// The chat was told once that another server named `writer` is configured.
    collision_told: bool,
    /// When a Writer server that `init` left undecided (still connecting, or a `writer` reported
    /// connected that Writer never answered for) stops being given the benefit of the doubt
    /// (`Timing::route_grace`). Cleared by Writer's own handshake or a later settle.
    route_pending_until: Option<Instant>,
    respawns: u8,
    fallback_used: bool,
    cancel_token: u64,
    /// Advanced by every Stop (`cancel`): a send whose hook was running when it advanced was
    /// stopped with it and is not written.
    stops: u64,
    restart_after_turn: bool,
    /// The process is being stopped to be replaced: the restart that follows respawns although no
    /// message waits, then reports `session-reloaded`.
    reload_pending: Option<ReloadWhy>,
    /// The `session-reloaded` notice of a restart: set by `on_exit` under the lock that takes
    /// `reload_pending`, bound to the generation
    /// `launch` starts (`Some(gen)`), shown once that start succeeded or at the first thing its
    /// process says, whichever comes first (`show_reload_notice`), and dropped when the start
    /// fails.
    reload_notice: Option<(Option<u64>, AgentEvent)>,
    last_activity: Instant,
}

impl Inner {
    /// One prompt for a secret's value counts against the chat: every request card and every
    /// entry window a skill's review card opens takes one slot, and a muted chat takes none
    /// ("Don't ask again in this chat"). The same three limits for both, so the agent cannot get
    /// around them through a tool whose card opens a window instead of a request.
    fn take_secret_prompt(&mut self) -> Result<(), String> {
        if self.secrets_muted {
            return Err(MUTED_MESSAGE.into());
        }
        if self.secret_asks_turn >= MAX_SECRET_ASKS_PER_TURN {
            return Err(format!("You already asked the user for {MAX_SECRET_ASKS_PER_TURN} secrets in this turn. Wait for their answer before asking again"));
        }
        if self.secret_asks_chat >= MAX_SECRET_ASKS_PER_CHAT {
            return Err(format!("You already asked the user for {MAX_SECRET_ASKS_PER_CHAT} secrets in this chat; do not ask again. Tell them which secret you need and that they can add it in Settings > Secrets"));
        }
        self.secret_asks_turn += 1;
        self.secret_asks_chat += 1;
        Ok(())
    }
}

/// The chat's state lock. Test builds also count, per thread, the guards the thread holds
/// (`Session::lock_is_held`).
struct StateLock(Mutex<Inner>);

struct StateGuard<'a>(parking_lot::MutexGuard<'a, Inner>);

#[cfg(test)]
thread_local! {
    static HELD: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

impl StateLock {
    fn new(inner: Inner) -> Self {
        Self(Mutex::new(inner))
    }

    fn lock(&self) -> StateGuard<'_> {
        let guard = self.0.lock();
        #[cfg(test)]
        HELD.with(|h| h.set(h.get() + 1));
        StateGuard(guard)
    }
}

impl std::ops::Deref for StateGuard<'_> {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl std::ops::DerefMut for StateGuard<'_> {
    fn deref_mut(&mut self) -> &mut Inner {
        &mut self.0
    }
}

#[cfg(test)]
impl Drop for StateGuard<'_> {
    fn drop(&mut self) {
        HELD.with(|h| h.set(h.get() - 1));
    }
}

/// Where a re-check of a chat's MCP servers runs (`Session::probe_target`).
pub(crate) struct RecheckTarget {
    pub backend: Arc<Backend>,
    pub program: PathBuf,
    pub cwd: PathBuf,
    pub root: PathBuf,
    pub label: String,
    pub injected_env: Vec<(String, String)>,
}

/// Turn numbers of one session are `base + 1, base + 2, ...`; this many per session, so the
/// numbers of every session of the process are disjoint and grow with the session's creation.
const TURNS_PER_SESSION_BITS: u32 = 32;

/// The base of a new session's turn sequence: one step of a process-wide counter, so a session
/// created later always numbers its turns above every turn of the sessions before it (the first
/// one of the process counts from 1).
fn next_turn_seq_base() -> u64 {
    static SESSIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SESSIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) << TURNS_PER_SESSION_BITS
}

/// What [`Session::drop_queue`] took from the queue.
struct Emptied {
    /// The pane's ids of the messages dropped.
    ids: Vec<String>,
    /// The announced turn that goes with them ([`Session::take_owed`]).
    owed: Option<u64>,
}

/// A restart an exit asks for (`Session::settle_exit`), run by `Session::respawn`.
pub(super) struct Respawn {
    pub(super) replaced_from: Option<String>,
    pub(super) user_reload: bool,
}

/// A turn's number within its session (1 for the first), the base taken off: what the logs and the
/// tests read (the whole number is very large).
pub(super) fn turn_in_session(turn: u64) -> u64 {
    turn & ((1 << TURNS_PER_SESSION_BITS) - 1)
}

pub struct Session {
    pub(crate) chat_id: String,
    pub(crate) label: String,
    pub(crate) root: PathBuf,
    pub(crate) cwd: PathBuf,
    pub(crate) project_path: Option<String>,
    me: Weak<Session>,
    shared: Weak<Shared>,
    /// The agent this chat runs on: its tool table, adapters and transport.
    backend: Arc<Backend>,
    /// How the backend carries the chat (`transport.rs`): called outside `inner`'s critical
    /// sections where it can block, and the only way anything reaches the backend.
    transport: Arc<dyn Transport>,
    /// The host's threads: the helper threads below run on it and end with it.
    spawner: Spawner,
    ports: Arc<AgentPorts>,
    changes: Arc<ChangeStore>,
    /// The agent's owned points (`api.rs`): `turn-started` and `turn-finished` go through it.
    points: Points,
    timing: Timing,
    /// A `turn-started` hook of this chat is running (it may outlive the send that waited for it).
    hook_running: Arc<AtomicUsize>,
    pub(crate) log: Arc<EventLog>,
    /// The chat has a process (or connection) from its start to its exit: what
    /// `Shared::live_in_window` counts, for a chat that holds its own process, toward
    /// `agent.max-concurrent-chats` (set under `Shared::gate`).
    live: AtomicBool,
    /// The route memory's writes of this chat (`remember_route`).
    route_writes: Arc<RouteWrites>,
    /// The chat's temp folder (ADR 2026-12-17). The session owns it because the session is what
    /// lives as long as the chat is open in this app run: a restart of its process (a reload, the
    /// idle end and the next message) keeps the session, and so the folder; every end of the chat
    /// deletes it ([`Self::shutdown`], [`Self::finish_terminal`], the drop as a backstop).
    temp: Option<crate::pysandbox::chat_tmp::ChatTemp>,
    /// Fired when the chat ends, never before (an idle end of its process or a reload is not its
    /// end): every token in [`Self::runs`] is its child.
    ended: CancelToken,
    /// What the chat's Python runs in flight watch (`ChatHandle::run_token`): a child of
    /// [`Self::ended`], fired and renewed by a Stop (the maintainer's decision, 2026-12-17: Stop
    /// stops everything, the turn's runs and any late run still going), so the chat keeps working
    /// and its next run gets the new one.
    runs: Mutex<CancelToken>,
    /// The runs in flight, counted and limited (`live_runs`): their places are leases.
    live_runs: Arc<super::live_runs::LiveRuns>,
    inner: StateLock,
}

/// A chat's writes of the route memory, in the order of its settles: a shell settle and the
/// handshake that closes it a moment later each start a helper, and the last settle is the one
/// that stays written, whichever helper runs first.
#[derive(Default)]
struct RouteWrites {
    /// The last settled route, not written yet.
    latest: Mutex<Option<tool_route::Route>>,
    /// One write at a time.
    file: Mutex<()>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.log.close();
    }
}

/// The chat's single event loop: what the transport says, one message at a time, in order. Ends
/// with the host, the chat or the transport.
fn inbound_loop(rx: Receiver<Inbound>, session: Weak<Session>, token: CancelToken) {
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(message) => {
                let Some(s) = session.upgrade() else {
                    return;
                };
                s.on_inbound(message);
            }
            Err(RecvTimeoutError::Timeout) if !token.is_cancelled() => {
                if session.strong_count() == 0 {
                    return;
                }
            }
            Err(_) => return,
        }
    }
}

/// `config` with the chat's own shell rules (its "For this chat" allowances of kind `Shell`) given
/// to its gate, read at each ask.
fn with_chat_rules(mut config: LaunchConfig, chat: Weak<Session>) -> LaunchConfig {
    config.shell_gate = config.shell_gate.map(|gate| {
        let chat = chat.clone();
        gate.with_chat_rules(Arc::new(move || {
            chat.upgrade().map(|s| s.shell_rules()).unwrap_or_default()
        }))
    });
    config
}

impl Session {
    /// An `Err` is a thread the host refused (the feature is stopping): the chat is not created.
    pub(crate) fn new(init: SessionInit, config: LaunchConfig) -> Result<Arc<Session>, String> {
        let backend = Arc::clone(&init.backend);
        Self::with_transport(init, config, |t| backend.connect(t))
    }

    /// [`Session::new`] on the transport `make` builds (tests bring their own).
    pub(crate) fn with_transport(
        init: SessionInit,
        config: LaunchConfig,
        make: impl FnOnce(TransportInit) -> Result<Arc<dyn Transport>, String>,
    ) -> Result<Arc<Session>, String> {
        let shared = init.shared.upgrade().ok_or("the agent has stopped")?;
        let spawner = shared.spawn.clone();
        let (inbound_tx, inbound_rx) = channel();
        let transport = make(TransportInit {
            procs: Arc::clone(&shared.procs),
            label: init.label.clone(),
            root: init.root.clone(),
            cwd: init.cwd.clone(),
            project_path: init.project_path.clone(),
            spawner: spawner.clone(),
            inbound: inbound_tx,
            app_link: shared.ports.app_link(),
            approvals: shared.ports.approvals(),
        })?;
        let log =
            EventLog::new(init.chat_id.clone(), init.sink, &spawner).map_err(|e| e.to_string())?;
        let tools = init.backend.tools();
        let ended = CancelToken::default();
        let session = Arc::new_cyclic(|me| Session {
            me: me.clone(),
            chat_id: init.chat_id,
            label: init.label,
            root: init.root,
            cwd: init.cwd,
            project_path: init.project_path,
            shared: init.shared,
            backend: init.backend,
            transport,
            spawner: spawner.clone(),
            ports: Arc::clone(&shared.ports),
            changes: Arc::clone(&shared.changes),
            points: shared.points.clone(),
            timing: shared.timing,
            hook_running: Arc::default(),
            live_runs: super::live_runs::LiveRuns::new(Arc::clone(&log)),
            log,
            live: AtomicBool::new(false),
            route_writes: Arc::default(),
            temp: init.temp,
            runs: Mutex::new(ended.child()),
            ended,
            inner: StateLock::new(Inner {
                launch: with_chat_rules(config, me.clone()),
                agent_tiers: BTreeMap::new(),
                session_model: None,
                stale: None,
                mcp_failing: BTreeSet::new(),
                mcp_restarted: BTreeSet::new(),
                session_id: init.session_id,
                resume_next: init.resume,
                terminal: false,
                closing: None,
                gen: 0,
                live_gen: None,
                ready: false,
                spawning: false,
                used_resume: false,
                init_seen: false,
                pid: None,
                state: AgentSessionState::Idle,
                tool_names: HashMap::new(),
                subs: SubTracker::new(tools),
                background_open: false,
                last_session: None,
                pending: HashMap::new(),
                secret_open: None,
                card_waits: HashMap::new(),
                secret_asks_turn: 0,
                secret_asks_chat: 0,
                secrets_muted: false,
                run_open: None,
                tickets: Vec::new(),
                chat_allows: Vec::new(),
                secret_notes: Vec::new(),
                turn_active: false,
                turn_model: None,
                sub_models: SubModels::default(),
                turn_starting: false,
                turn_seq: next_turn_seq_base(),
                owed_turn: None,
                reseeding: false,
                queue: VecDeque::new(),
                inflight: Vec::new(),
                unechoed: Vec::new(),
                echo_hold: false,
                seed: None,
                fresh_seed_done: init.note_missing,
                note_missing: init.note_missing,
                shell_route: None,
                route_note: None,
                route_told: false,
                live_route: Route::Mcp,
                shell_noted: false,
                server_proven: false,
                writer_tools: None,
                init_writer: None,
                collision_told: false,
                route_pending_until: None,
                respawns: 0,
                fallback_used: false,
                cancel_token: 0,
                stops: 0,
                restart_after_turn: false,
                reload_pending: None,
                reload_notice: None,
                last_activity: Instant::now(),
            }),
        });
        let weak = Arc::downgrade(&session);
        spawner
            .spawn("agent-inbound", move |token| {
                inbound_loop(inbound_rx, weak, token)
            })
            .map_err(|e| e.to_string())?;
        Ok(session)
    }

    /// The one line format of a chat's life in the log (`agent: chat <id8> <what>`, info): ids,
    /// states, counts and milliseconds only, never a message, a path or a note.
    fn trace(&self, what: std::fmt::Arguments<'_>) {
        log::info!(target: "agent", "agent: chat {} {what}", id8(&self.chat_id));
    }

    /// The one place a chat's state changes: `from -> to` and the step that did it, at info, only
    /// when it changed. The line that tells a stuck chat's story.
    fn set_state(&self, g: &mut Inner, to: AgentSessionState, why: &str) {
        if g.state != to {
            self.trace(format_args!("state {:?} -> {to:?} ({why})", g.state));
            g.state = to;
        }
    }

    /// A helper thread of this chat (a watchdog, the respawn) on the host's scope: it gets the
    /// spawner to sleep on (a stopped host wakes it) and is refused once the host has stopped.
    fn spawn_helper(&self, name: &'static str, f: impl FnOnce(&Spawner) + Send + 'static) {
        let sp = self.spawner.clone();
        if let Err(e) = self.spawner.spawn(name, move |_| f(&sp)) {
            log::warn!(target: "agent", "agent: no {name} thread: {e}");
        }
    }

    // ---------------------------------------------------------------- queries

    pub(crate) fn backend(&self) -> &Arc<Backend> {
        &self.backend
    }

    pub fn is_live(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }

    /// Someone signed in to `server`, an MCP server of this chat's backend ([`Transport::reconnect_mcp`]).
    pub(crate) fn reconnect_mcp(&self, server: &str) {
        if self.is_live() {
            self.transport.reconnect_mcp(server);
        }
    }

    /// The chat runs a process of its own, counted against the window's limit
    /// (`Transport::holds_own_process`).
    pub(crate) fn holds_own_process(&self) -> bool {
        self.transport.holds_own_process()
    }

    pub fn state(&self) -> AgentSessionState {
        self.inner.lock().state
    }

    pub fn session_id(&self) -> String {
        self.inner.lock().session_id.clone()
    }

    /// The folder where this chat's backend saves its large tool results for the chat's current
    /// session ([`super::backend::BackendOps::saved_results`]), under `home`; `None` for a backend
    /// that saves none or a session id it would not take.
    pub fn saved_results(&self, home: &std::path::Path) -> Option<std::path::PathBuf> {
        let id = self.session_id();
        let ops = self.backend.ops();
        ops.session_id_ok(&id)
            .then(|| ops.saved_results(home, self.project_dir(), &id))
            .flatten()
    }

    /// The chat's temp folder (ADR 2026-12-17), the same path for the chat's whole life; `None`
    /// once the chat has ended (the folder is gone) or when none could be made.
    pub fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
        if self.is_terminal() {
            return None;
        }
        self.temp.as_ref().map(|t| t.root().clone())
    }

    /// Ends the chat's temp folder: from this call nothing is inside it for any gate
    /// (`ChatTemp::end`), and its files are removed off the calling thread (`TempRoot::reap`, no
    /// link followed; up to 2 GiB must not hold a vault switch or a window's close, the way
    /// `finish_terminal` never waited on it). With no thread to do it (the host stopped), here.
    /// Every end of the chat calls it; the drop of the session and the next start's sweep are the
    /// backstops.
    fn delete_temp(&self) {
        let Some(temp) = &self.temp else { return };
        if !temp.end() {
            return;
        }
        let root = temp.root().clone();
        if self
            .spawner
            .spawn("agent-temp-delete", move |_| root.reap())
            .is_err()
        {
            temp.delete();
        }
    }

    /// Whether the calling thread holds a chat's state lock; `transport_tests` uses it to prove
    /// the `Session` calls `start` and `unqueue` without the lock (another thread holding it, the
    /// reaper or the inbound loop, is no business of the transport).
    #[cfg(test)]
    pub(crate) fn lock_is_held(&self) -> bool {
        HELD.with(|h| h.get() > 0)
    }

    pub fn is_terminal(&self) -> bool {
        self.inner.lock().terminal
    }

    pub fn pid(&self) -> Option<u32> {
        self.inner.lock().pid
    }

    /// What a one-shot helper call (the chat title) may run: the program and the confined cwd of
    /// a chat that has one. `None` before that, or once ended.
    pub fn helper_target(&self) -> Option<(PathBuf, PathBuf)> {
        let g = self.inner.lock();
        if g.terminal {
            return None;
        }
        Some((g.launch.program.clone()?, self.cwd.clone()))
    }

    // ---------------------------------------------------------------- start

    /// Refresh the next spawn's configuration. A running process keeps its own, except for the
    /// model and effort: a live start (a retry after a refused model) applies the new selection
    /// through the same live switch the chip uses (`set_model`).
    pub(crate) fn configure(&self, config: LaunchConfig) {
        let config = with_chat_rules(config, self.me.clone());
        let model = config.settings.model.clone().filter(|m| !m.is_empty());
        let effort = config.settings.effort;
        let live_change = {
            let mut g = self.inner.lock();
            // read live by the config watch: a running chat follows the setting too
            g.launch.settings.auto_reload = config.settings.auto_reload;
            g.launch.restart_on_config_change = config.restart_on_config_change;
            if g.live_gen.is_some() || g.spawning {
                (g.live_gen.is_some()
                    && g.ready
                    && (g.launch.settings.model != model || g.launch.settings.effort != effort))
                    .then_some((model, effort))
            } else {
                g.launch = config;
                None
            }
        };
        if let Some((model, effort)) = live_change {
            self.set_model(model, effort);
        }
    }

    /// The shell gate the next start carries (tests).
    #[cfg(test)]
    pub(crate) fn launch_gate(&self) -> Option<super::shell_gate::ShellGate> {
        self.inner.lock().launch.shell_gate.clone()
    }

    /// Report a failure that happened before any process existed.
    pub(crate) fn fail(&self, err: &SpawnError) {
        let mut g = self.inner.lock();
        if !g.terminal {
            self.set_state(&mut g, AgentSessionState::Error, "fail");
        }
        self.log.push(err.to_event(self.transport.phrases()));
    }

    /// Make sure a process is running. Starting `claude` needs no per-vault question: turning the
    /// agent feature on is the approval (ADR 2026-11-17); what the agent may DO is the CLI's
    /// permission card.
    pub(crate) fn ensure_process(self: &Arc<Self>) -> Result<(), SpawnError> {
        self.ensure_process_for(true)
    }

    /// [`Self::ensure_process`]; `for_message`: the start is for a message (the user's, or one a
    /// restart replays), so it is activity and may end an idle chat to make room. A restart with
    /// nothing to send (an idle config reload) is neither.
    fn ensure_process_for(self: &Arc<Self>, for_message: bool) -> Result<(), SpawnError> {
        self.ensure_inner(for_message)
    }

    fn ensure_inner(self: &Arc<Self>, for_message: bool) -> Result<(), SpawnError> {
        let (launch, session_id, used_resume) = {
            let mut g = self.inner.lock();
            if g.terminal {
                return Err(SpawnError::Ended);
            }
            if g.live_gen.is_some() || g.spawning {
                return Ok(());
            }
            g.agent_tiers = g.launch.settings.tier_models.clone();
            g.spawning = true;
            if g.state != AgentSessionState::Reconnecting {
                self.set_state(&mut g, AgentSessionState::Starting, "ensure_inner");
            }
            (g.launch.clone(), g.session_id.clone(), g.resume_next)
        };
        self.launch(&launch, &session_id, used_resume, for_message)
    }

    /// Takes this chat's place in its window. A chat without a process of its own
    /// (`Transport::holds_own_process`) takes none. Otherwise the places are counted and taken
    /// under the one gate. At the window's limit (`agent.max-concurrent-chats`, read now) a start
    /// for a message ends the least recently active idle chat of the window as the reaper ends
    /// it, or, with none idle, waits for a chat that is closing; either way it waits for an exit
    /// ([`Shared::exited`], the gate released while it waits), then counts again. A closing
    /// process still holds its place, so the count never runs past the limit. `Busy` when no chat
    /// is idle or closing, or nothing exits in time; `live` is then left unset.
    fn take_place(&self, shared: &Shared, for_message: bool) -> Result<(), SpawnError> {
        if !self.transport.holds_own_process() {
            self.live.store(true, Ordering::SeqCst);
            return Ok(());
        }
        let limit = shared.process_limit(&self.label);
        let mut deadline = Instant::now() + self.exit_wait();
        // the chat this start ended: a second one is ended only once that one's process is gone
        let mut mine: Option<(Arc<Session>, u64)> = None;
        let mut gate = shared.gate.lock();
        loop {
            // (a process exits without the gate: read before the count, so one that exits between
            // the two is never counted as held and then taken for gone)
            let mine_runs = mine.as_ref().is_some_and(|(s, gen)| s.runs(*gen));
            if shared.live_in_window(&self.label) < limit {
                self.live.store(true, Ordering::SeqCst);
                return Ok(());
            }
            if !for_message {
                return Err(SpawnError::Busy { limit });
            }
            if !mine_runs {
                mine = shared.end_least_active_idle(Some(&self.label));
                self.trace(format_args!(
                    "start needs room (limit {limit}): ended another chat = {}, one closing = {}",
                    mine.as_ref()
                        .map_or("none".to_string(), |(s, _)| id8(&s.chat_id)),
                    shared.any_closing(Some(&self.label))
                ));
                if mine.is_some() {
                    // each chat ended has its own time to exit (a lowered limit ends several)
                    deadline = Instant::now() + self.exit_wait();
                } else if !shared.any_closing(Some(&self.label)) {
                    if shared.live_in_window(&self.label) < limit {
                        continue; // the one that was closing has exited since the count
                    }
                    return Err(SpawnError::Busy { limit });
                }
            }
            self.trace(format_args!(
                "waits for room: {} live in the window, limit {limit}, {}ms at most",
                shared.live_in_window(&self.label),
                crate::close::left(deadline).as_millis()
            ));
            if shared.exited.wait_until(&mut gate, deadline).timed_out()
                && shared.live_in_window(&self.label) >= limit
            {
                self.trace(format_args!("no process exited in time to make room"));
                log::warn!(target: "agent", "agent: no process exited in time to make room");
                return Err(SpawnError::Busy { limit });
            }
        }
    }

    /// The longest a start waits for a closing process to exit: a graceful close, then SIGTERM,
    /// then SIGKILL after `term_to_kill`, with a margin.
    fn exit_wait(&self) -> Duration {
        self.timing.close_grace + self.timing.term_to_kill * 2 + Duration::from_secs(1)
    }

    /// The process manager is full across every window (`SpawnError::Full`): end the least
    /// recently active idle chat of any window and wait for its exit. `false` when none is idle or
    /// it does not exit in time.
    fn make_room_anywhere(&self, shared: &Shared) -> bool {
        let deadline = Instant::now() + self.exit_wait();
        let mut gate = shared.gate.lock();
        let Some((victim, gen)) = shared.end_least_active_idle(None) else {
            return false;
        };
        while victim.runs(gen) {
            if shared.exited.wait_until(&mut gate, deadline).timed_out() {
                return !victim.runs(gen);
            }
        }
        true
    }

    /// The process of generation `gen` is still this chat's.
    fn runs(&self, gen: u64) -> bool {
        self.inner.lock().live_gen == Some(gen)
    }

    /// A process of this chat is being stopped (it holds its place until it exits).
    pub(crate) fn is_closing(&self) -> bool {
        let g = self.inner.lock();
        g.live_gen.is_some() && g.closing.is_some()
    }

    fn launch(
        self: &Arc<Self>,
        launch: &LaunchConfig,
        session_id: &str,
        used_resume: bool,
        for_message: bool,
    ) -> Result<(), SpawnError> {
        // `spawning` (set by `ensure_inner`): a start's own returns clear it here, on every way
        // out; `on_spawn_error` clears it for a start that failed after `launch` returned
        let Some(shared) = self.shared.upgrade() else {
            self.inner.lock().spawning = false;
            return Err(SpawnError::Ended);
        };
        if let Err(e) = self.take_place(&shared, for_message) {
            self.inner.lock().spawning = false;
            return Err(e);
        }
        // A fresh start (no resume) asks the chat port once for the seed (a handoff summary on a
        // new owner, or nothing); the call runs outside the session lock.
        let fresh_seed = if used_resume {
            None
        } else {
            let needed = !self.inner.lock().fresh_seed_done;
            if needed {
                Some(self.ports.chats().replay_seed(
                    &self.root,
                    &self.chat_id,
                    FreshStart::NoSession,
                ))
            } else {
                None
            }
        };
        let gen = {
            let mut g = self.inner.lock();
            if g.terminal {
                g.spawning = false;
                self.live.store(false, Ordering::SeqCst);
                drop(g);
                self.place_freed();
                return Err(SpawnError::Ended);
            }
            g.gen += 1;
            let gen = g.gen;
            g.live_gen = Some(gen);
            // a restart's notice waits for this start to succeed
            if let Some((bound, _)) = g.reload_notice.as_mut() {
                *bound = Some(gen);
            }
            g.ready = false;
            g.used_resume = used_resume;
            g.init_seen = false;
            g.pid = None;
            if let Some(seed) = fresh_seed {
                if !g.fresh_seed_done {
                    g.seed = seed;
                }
            }
            // a start for a message is activity; a restart Writer makes itself with nothing to
            // send (an idle config reload) is not: it keeps the idle deadline
            if for_message {
                g.last_activity = Instant::now();
            }
            // the new process reads everything fresh
            g.stale = None;
            g.live_route = launch.routes.active;
            Self::reset_process_route(&mut g);
            gen
        };
        // each attempt reads the switches: one turned off while a start waited for room is denied
        let start = || {
            self.transport.start(&StartRequest {
                gen,
                session_id,
                resume: used_resume,
                launch: &self.with_mcp_servers(launch, &shared),
            })
        };
        let mut res = start();
        // full across every window: an idle chat anywhere makes room, then one more try, unless
        // the chat was shut down or closed meanwhile (a process would start in a workspace that
        // is gone). A chat only stopping keeps its try: the `Ok` arm applies the stop
        if res == Err(SpawnError::Full) && for_message && self.make_room_anywhere(&shared) {
            res = if self.inner.lock().terminal {
                Err(SpawnError::Ended)
            } else {
                start()
            };
        }
        let mut g = self.inner.lock();
        match res {
            Ok(()) => {
                // a failure to run the program is `Err`; `Ok` means a process (or connection) is
                // there, or that a later `StartFailed` will say it is not
                g.spawning = false;
                if g.live_gen != Some(gen) {
                    return Ok(());
                }
                self.show_reload_notice(&mut g, gen);
                if let Some(closing) = g.closing {
                    // a stop that landed while `start` ran found nothing to signal: apply it now
                    match closing {
                        Closing::Shutdown | Closing::Killed => self.signal(&g, Close::Kill),
                        Closing::Restart | Closing::Idle => self.terminate(&g),
                        Closing::Closed => self.signal(&g, Close::Graceful),
                    }
                } else {
                    g.ready = true;
                    self.flush_queue(&mut g);
                }
                Ok(())
            }
            Err(e) => {
                g.live_gen = None;
                g.spawning = false;
                self.live.store(false, Ordering::SeqCst);
                if e == SpawnError::Gone {
                    // terminal: the chat says why, the session ends, and the next start of the
                    // chat resolves its backend again (the callers' own error is then dropped)
                    self.log.push(e.to_event(self.transport.phrases()));
                    self.finish_terminal(&mut g, SessionEndReason::Closed, None, None);
                } else if let Some(reason) = match g.closing {
                    // closed while this start ran: no process will exit to end the chat, so it
                    // ends here (its log closes: the callers' error is dropped)
                    Some(Closing::Closed) => Some(SessionEndReason::Closed),
                    Some(Closing::Shutdown) => Some(SessionEndReason::VaultSwitched),
                    _ => None,
                } {
                    g.closing = None;
                    self.finish_terminal(&mut g, reason, None, None);
                }
                drop(g);
                self.place_freed();
                Err(e)
            }
        }
    }

    /// The `session-reloaded` notice bound to `gen`, once: the start succeeded or its process
    /// said something, so the notice precedes every event of the new process.
    fn show_reload_notice(&self, g: &mut Inner, gen: u64) {
        if matches!(g.reload_notice, Some((Some(bound), _)) if bound == gen) {
            if let Some((_, notice)) = g.reload_notice.take() {
                self.log.push(notice);
            }
        }
    }

    /// The secret notes of messages that were not written go back to the chat, ahead of any claimed
    /// since: the next message carries them.
    fn give_back_notes(g: &mut Inner, dropped: impl IntoIterator<Item = Outgoing>) {
        let mut notes: Vec<String> = dropped.into_iter().flat_map(|o| o.notes).collect();
        notes.append(&mut g.secret_notes);
        g.secret_notes = notes;
    }

    /// The number the next turn of the chat takes: the owed one, else the one after the last.
    fn next_turn(g: &Inner) -> u64 {
        g.owed_turn.unwrap_or(g.turn_seq + 1)
    }

    /// `turn` is used up, whether it ran or not: a late finish of it never names a newer turn.
    fn burn(g: &mut Inner, turn: u64) {
        g.turn_seq = g.turn_seq.max(turn);
    }

    /// The announced turn nobody will run, taken from the chat: the caller finishes it, by the
    /// number returned.
    fn take_owed(g: &mut Inner) -> Option<u64> {
        let turn = g.owed_turn.take()?;
        Self::burn(g, turn);
        Some(turn)
    }

    /// The messages a process that ended was given and never took go back to the head of the
    /// queue, so `drop_queue` stays the one way out of it for them too.
    fn requeue(g: &mut Inner, replay: Vec<Outgoing>) {
        for out in replay.into_iter().rev() {
            g.queue.push_front(out);
        }
    }

    /// The process ended under the chat's turn. With messages to replay the turn is owed to them,
    /// under its number; with none it is over there, and the answer is the number to finish: the
    /// next message never runs under it (a baseline recorded for it would answer for that one).
    fn requeue_turn(g: &mut Inner, replay: Vec<Outgoing>) -> Option<u64> {
        let active = std::mem::take(&mut g.turn_active);
        if replay.is_empty() {
            return active.then_some(g.turn_seq);
        }
        if active {
            g.owed_turn = Some(g.turn_seq);
        }
        Self::requeue(g, replay);
        None
    }

    /// `agent.turn-finished` for `turn` on a thread of its own: it reads the chat's note and runs
    /// the contributors, which the caller (a Stop, a close, a holder of the chat's lock) must not
    /// wait for.
    fn finish_later(&self, turn: Option<u64>) {
        if let (Some(turn), Some(me)) = (turn, self.me.upgrade()) {
            self.spawn_helper("agent-turn-finished", move |_| {
                me.emit_turn_finished_for(turn, None, Vec::new())
            });
        }
    }

    /// A turn that is owed its `agent.turn-finished` while no process runs it and nothing is
    /// queued.
    fn finish_owed_later(&self, g: &mut Inner) {
        let owed = Self::take_owed(g);
        self.finish_later(owed);
    }

    /// The one way the queue is emptied: every message in it goes unwritten, its secret notes back
    /// to the chat. The caller answers the ids (`HandOff`) or reports them (`report_dropped`), and
    /// finishes the turn owed, if one was.
    fn drop_queue(&self, g: &mut Inner) -> Emptied {
        let queued = std::mem::take(&mut g.queue);
        let count = queued.len();
        let ids = queued.iter().filter_map(|o| o.message_id.clone()).collect();
        Self::give_back_notes(g, queued);
        let owed = Self::take_owed(g);
        if count > 0 || owed.is_some() {
            self.trace(format_args!(
                "dropped {count} queued message(s), announced turn={}",
                owed.is_some()
            ));
        }
        Emptied { ids, owed }
    }

    /// Tells the pane of messages dropped with no command to answer.
    pub(crate) fn report_dropped(&self, ids: Vec<String>) {
        for message_id in ids {
            self.log.push(AgentEvent::SteerUndelivered { message_id });
        }
    }

    /// This chat's counted place is free (its process exited or its start failed): a start
    /// waiting for room counts again. Called with the chat's lock released (the gate is never
    /// taken under it); the gate is taken first, so a waiter between its count and its wait
    /// cannot miss the notice.
    pub(super) fn place_freed(&self) {
        #[cfg(test)]
        assert!(
            !self.lock_is_held(),
            "the gate is never taken under the chat's lock"
        );
        if let Some(shared) = self.shared.upgrade() {
            drop(shared.gate.lock());
            shared.exited.notify_all();
        }
    }

    /// `launch` with the MCP servers the user switched off denied: read from the settings at each
    /// spawn (a restart included), appended after the user's own `agent.disallowed-tools`. Nothing
    /// is added while the list is empty, so the argv stays what it was. On a Writer server, the ones a
    /// desktop gave it are added, less those that are off: a denied server would still start. Their
    /// values are in this start's environment and in no other child's (`Session::injected_env` is the
    /// login alone).
    fn with_mcp_servers<'a>(
        &self,
        launch: &'a LaunchConfig,
        shared: &Shared,
    ) -> std::borrow::Cow<'a, LaunchConfig> {
        let Some(switches) = shared.mcp_switches(&self.label, &self.backend) else {
            return std::borrow::Cow::Borrowed(launch);
        };
        let denied = switches.denied();
        let port = shared.ports.mcp_servers();
        // the chat starts without them where that fails: the port says so in the log
        let given = port.launch(&self.backend, &|name| switches.on(name));
        let given = given.unwrap_or_default();
        if denied.is_empty() && given.is_none() {
            return std::borrow::Cow::Borrowed(launch);
        }
        let mut with = launch.clone();
        if let Some((servers, env)) = given {
            with.mcp_servers = Some(servers);
            with.injected_env.extend(env);
        }
        with.settings
            .disallowed_tools
            .extend(denied.iter().map(|k| self.backend.mcp().deny_server(k)));
        std::borrow::Cow::Owned(with)
    }

    // ------------------------------------------------------------ inbound

    /// One thing the transport said, on the chat's event loop.
    fn on_inbound(self: &Arc<Self>, inbound: Inbound) {
        let gen = inbound.gen;
        if !matches!(inbound.message, Message::StartFailed { .. }) {
            // the new process speaks before `launch` saw its start succeed: the notice first
            self.show_reload_notice(&mut self.inner.lock(), gen);
        }
        match inbound.message {
            Message::Started { pid } => self.on_spawn(gen, pid),
            Message::Mapped(out) => self.on_mapped(gen, out),
            Message::ServerListed { tools } => self.on_server_listed(gen, tools),
            Message::Refused => {
                let mut g = self.inner.lock();
                if g.live_gen == Some(gen) {
                    self.restart_when_idle(&mut g);
                }
            }
            Message::Unqueued { receipt } => {
                let mut g = self.inner.lock();
                if g.live_gen == Some(gen) {
                    g.unechoed.retain(|u| u.uuid != receipt);
                    g.inflight
                        .retain(|o| o.receipt.as_deref() != Some(receipt.as_str()));
                    self.release_hold(&mut g);
                }
            }
            Message::StartFailed {
                kind,
                message,
                retryable,
            } => self.on_spawn_error(gen, kind, message, retryable),
            Message::Ended(ended) => self.on_exit(gen, ended),
        }
    }

    /// What the route knows of the live process, forgotten for a new one: Writer's handshake and
    /// its tools, `init`'s `writer`, the grace, the proof and the note. Per process, not per
    /// generation: a refused hook replaces the process within the same generation (`on_spawn`).
    fn reset_process_route(g: &mut Inner) {
        g.route_pending_until = None;
        g.shell_noted = false;
        g.server_proven = false;
        g.writer_tools = None;
        g.init_writer = None;
    }

    /// A process of the live generation started (`Message::Started` comes once per process).
    fn on_spawn(&self, gen: u64, pid: Option<u32>) {
        let mut g = self.inner.lock();
        if g.live_gen == Some(gen) {
            Self::reset_process_route(&mut g);
            g.pid = pid;
            if let Some(pid) = pid {
                log::info!(target: "agent", "agent: started pid {pid}");
            }
        }
    }

    fn on_spawn_error(&self, gen: u64, kind: AgentErrorKind, message: String, retryable: bool) {
        let mut g = self.inner.lock();
        if g.live_gen != Some(gen) {
            return;
        }
        g.live_gen = None;
        g.ready = false;
        g.spawning = false;
        // written for a process that never took it (a replacement that could not start): its turn
        // is over, and the message was not delivered
        let running = std::mem::take(&mut g.turn_active).then_some(g.turn_seq);
        let lost = std::mem::take(&mut g.inflight);
        g.unechoed.clear();
        g.echo_hold = false;
        g.reload_notice = None;
        self.live.store(false, Ordering::SeqCst);
        self.set_state(&mut g, AgentSessionState::Error, "on_spawn_error");
        log::warn!(target: "agent", "agent: could not start the program");
        self.log.push(AgentEvent::Error {
            kind,
            message,
            retryable,
        });
        self.report_dropped(lost.iter().filter_map(|o| o.message_id.clone()).collect());
        Self::give_back_notes(&mut g, lost);
        let emptied = self.drop_queue(&mut g);
        self.report_dropped(emptied.ids);
        self.finish_later(emptied.owed.or(running));
        drop(g);
        self.place_freed();
    }

    fn on_mapped(self: &Arc<Self>, gen: u64, out: Mapped) {
        let tools = self.backend.tools();
        let mut started: Option<ChatSessionInfo> = None;
        // snapshots to take and the turn to finish happen after the lock is released (file IO)
        let mut captures: Vec<(String, Value, Option<Author>)> = Vec::new();
        let mut closed: Option<ClosedTurn> = None;
        // a turn ended on this line (the model of its usage report, if any): `agent.turn-finished`
        let mut turn_over: Option<Vec<String>> = None;
        let mut finished_turn = 0;
        // an edit call ended: the session's counts may have changed
        let mut edit_ended = false;
        // an answer to a card came while the turn ran: the agent hears it now that the turn ended
        let mut resume = false;
        // requests a kept rule answers, with no card (after the snapshots: the tool runs then)
        let covered = self.covered_by_kept_rules(&out.events);
        let mut answers: Vec<(String, Value)> = Vec::new();
        {
            let mut g = self.inner.lock();
            if g.live_gen != Some(gen) {
                return;
            }
            // what the process says is activity while the chat is in use or when it says
            // something to the chat; its own housekeeping (the answer to `initialize`, the MCP
            // handshake of a new process) is not
            if g.turn_active
                || g.background_open
                || !g.pending.is_empty()
                || !g.unechoed.is_empty()
                || !out.events.is_empty()
            {
                g.last_activity = Instant::now();
            }
            if let Some(uuid) = &out.accepted {
                if let Some(u) = g.unechoed.iter_mut().find(|u| u.uuid == *uuid) {
                    u.accepted = true;
                }
            }
            if let Some(uuid) = &out.taken {
                // the receipt: the CLI took the message (at a tool boundary or as its next turn)
                if let Some(i) = g.unechoed.iter().position(|u| u.uuid == *uuid) {
                    if g.unechoed.remove(i).kind == LineKind::Queued {
                        self.log.push(AgentEvent::MessageReceived {
                            message_id: uuid.clone(),
                        });
                    }
                }
            }
            // the lifecycle of the sub-agents, decided by the tracker alone
            let task_events: Vec<AgentEvent> =
                out.tasks.iter().flat_map(|s| g.subs.on_task(s)).collect();
            for mut ev in task_events.into_iter().chain(out.events) {
                self.mark_foreign(&g, &mut ev);
                // runner-originated events that follow `ev`
                // on a line the gate rewrote, the card offers rules for the rest of the line only,
                // never one that would match the segment Writer generated
                if let AgentEvent::PermissionRequest {
                    tool,
                    input,
                    suggestions,
                    ..
                } = &mut ev
                {
                    if tools.is_shell(tool) {
                        super::bash_rules::drop_writer_rules(suggestions);
                        if let Some(rest) = tools
                            .primary_arg(tool, input)
                            .and_then(super::shell_gate::rest_of_rewritten_line)
                        {
                            let key = tools.primary_keys(tool).first().cloned();
                            let shown = key.map(|k| serde_json::json!({ k: rest }));
                            *suggestions = shown
                                .map(|i| {
                                    super::bash_rules::with_proposals(tools, tool, &i, Vec::new())
                                })
                                .unwrap_or_default();
                        }
                    }
                }
                let Decided {
                    before: resumes,
                    after: mut extra,
                } = g.subs.observe(&ev);
                match &ev {
                    AgentEvent::ToolCallStarted {
                        tool_call_id, tool, ..
                    } => {
                        g.tool_names.insert(tool_call_id.clone(), tool.clone());
                        // the permission request can come first: then it waits for the user
                        let waiting = g
                            .pending
                            .values()
                            .any(|p| p.command_call.as_deref() == Some(tool_call_id));
                        if self.changes_unseen(&g, tool) && !waiting {
                            let by = g.subs.author_of(Some(tool_call_id));
                            self.changes.command_started(
                                &self.chat_id,
                                &self.root,
                                tool_call_id,
                                by.as_ref(),
                                Instant::now(),
                            );
                        }
                    }
                    AgentEvent::ToolCallInput {
                        tool_call_id,
                        input,
                        ..
                    } => {
                        if g.tool_names
                            .get(tool_call_id)
                            .is_some_and(|t| tools.is_launch(t))
                        {
                            let inherited =
                                g.session_model
                                    .as_deref()
                                    .or(g.launch.settings.model.as_deref());
                            if let Some(launch) =
                                resolve_launch(tools, input, &g.agent_tiers, inherited)
                            {
                                if let Some(m) = launch.model.as_ref() {
                                    g.sub_models.tier(tool_call_id, m);
                                }
                                g.subs.note_started(tool_call_id, launch.clone());
                                extra.push(AgentEvent::SubagentStarted {
                                    tool_call_id: tool_call_id.clone(),
                                    role: launch.role,
                                    name: launch.name,
                                    model: launch.model,
                                });
                            }
                        }
                        if let Some(tool) = g.tool_names.get(tool_call_id) {
                            let by = g.subs.author_of(Some(tool_call_id));
                            captures.push((tool.clone(), input.clone(), by));
                        }
                    }
                    AgentEvent::ToolCallFinished { tool_call_id, .. } => {
                        self.changes
                            .command_finished(&self.chat_id, tool_call_id, Instant::now());
                        edit_ended |= g
                            .tool_names
                            .get(tool_call_id)
                            .is_some_and(|t| tools.is_edit(t));
                    }
                    // the permission request may come first: the tool has not run yet either
                    AgentEvent::PermissionRequest {
                        tool,
                        input,
                        tool_call_id,
                        ..
                    } => {
                        let by = g.subs.author_of(tool_call_id.as_deref());
                        captures.push((tool.clone(), input.clone(), by));
                        if let Some(call) = tool_call_id
                            .as_deref()
                            .filter(|_| self.changes_unseen(&g, tool))
                        {
                            self.changes
                                .command_finished(&self.chat_id, call, Instant::now());
                        }
                    }
                    AgentEvent::SubagentModel {
                        tool_call_id,
                        model,
                    } => g.sub_models.reported(tool_call_id, model),
                    AgentEvent::Usage {
                        scope: UsageScope::Turn,
                        model,
                        ..
                    } => g.turn_model = model.clone(),
                    AgentEvent::TurnFinished { reason, .. } => {
                        // A sub-agent still working after a normal end (a background task, woken
                        // later) keeps the card open for its late edits; any other end closes it.
                        // (the tracker's rule; settled runs stay known for a later resume)
                        let (keep_open, ended) = g.subs.on_turn_finished(*reason);
                        g.background_open = keep_open;
                        resume = !keep_open
                            && matches!(reason, TurnFinishReason::Completed)
                            && !g.secret_notes.is_empty();
                        if !keep_open {
                            let main = g.turn_model.take();
                            let mut models: Vec<String> = main.into_iter().collect();
                            for m in std::mem::take(&mut g.sub_models).models() {
                                if !models.contains(&m) {
                                    models.push(m);
                                }
                            }
                            turn_over = Some(models);
                            // the turn that ends is named now: `apply` below may flush the next
                            // queued message, which advances the sequence
                            finished_turn = g.turn_seq;
                            // a run that never got its end signal ends with the last turn
                            extra.extend(ended);
                            self.changes.commands_ended(&self.chat_id, Instant::now());
                            g.tool_names.clear();
                            // taken before `apply` flushes a queued message that starts the next turn
                            closed = self.changes.close_turn(&self.chat_id);
                            // calls that began and ended in this very batch (a resync) ran long
                            // ago: what is on disk now is not what they found, and the next turn
                            // must not hold it
                            captures.clear();
                        }
                    }
                    _ => {}
                }
                // the card says which sub-agent asks
                if let AgentEvent::PermissionRequest {
                    tool_call_id, by, ..
                } = &mut ev
                {
                    *by = g.subs.author_of(tool_call_id.as_deref()).map(|a| a.label);
                }
                if let AgentEvent::QuestionRequest {
                    tool_call_id, by, ..
                } = &mut ev
                {
                    *by = g.subs.author_of(tool_call_id.as_deref()).map(|a| a.label);
                }
                // the turn's change record id pairs this TurnFinished with its TurnChanges
                if let AgentEvent::TurnFinished { turn_id, .. } = &mut ev {
                    if turn_id.is_none() {
                        *turn_id = closed
                            .as_ref()
                            .map(|c| c.turn_id().to_string())
                            .or_else(|| self.changes.open_turn_id(&self.chat_id));
                    }
                }
                // a resume goes first: it marks where in the run's calls it restarted
                for r in resumes {
                    self.apply(&mut g, r, &mut started);
                }
                match ev {
                    AgentEvent::PermissionRequest {
                        request_id, input, ..
                    } if covered.contains(&request_id) => answers.push((request_id, input)),
                    ev => self.apply(&mut g, ev, &mut started),
                }
                for ev in extra {
                    self.apply(&mut g, ev, &mut started);
                }
            }
        }
        for (tool, input, by) in captures {
            self.changes.capture_by(
                &self.chat_id,
                &self.root,
                &self.cwd,
                tools,
                &tool,
                &input,
                by.as_ref(),
            );
        }
        if !answers.is_empty() {
            let g = self.inner.lock();
            for (request_id, input) in answers.iter().filter(|_| g.live_gen == Some(gen)) {
                log::info!(target: "agent", "agent: a saved rule allowed a tool call");
                let reply = PermissionReply::Allow {
                    input,
                    persist: None,
                    rules: None,
                    suggestions: &[],
                };
                self.transport.answer_permission(request_id, reply);
            }
        }
        let ended_turn = closed.is_some();
        let mut finished_summary = None;
        if let Some(turn) = closed {
            if let Some(summary) = self.changes.finish(turn) {
                finished_summary = Some(summary.clone());
                self.log.push(AgentEvent::TurnChanges(summary));
            }
        }
        if let Some(models) = turn_over {
            self.emit_turn_finished_for(finished_turn, finished_summary.as_ref(), models);
        }
        if edit_ended || ended_turn {
            self.push_session_changes();
        }
        if let Some(info) = started {
            let skip = {
                let mut g = self.inner.lock();
                let skip = g.note_missing;
                g.note_missing = false;
                skip
            };
            if !skip {
                self.ports
                    .chats()
                    .session_started(&self.root, &self.label, &info);
            }
        }
        if resume {
            self.resume_with_notes();
        }
    }

    /// Writer's own writes in the vault (the editor's saves), as the watcher reported them: the
    /// running turn will not vouch for these files' text from before it (`changes.rs`).
    pub(crate) fn own_paths_written(&self, own: &[PathBuf]) {
        self.changes.note_own_writes(&self.chat_id, &self.root, own);
    }

    /// The watcher's changed vault paths (Writer's own writes removed), delivered at `at`: the
    /// files a running shell command of this chat changed join its changes (`changes.rs`).
    pub(crate) fn vault_paths_changed(&self, paths: &[PathBuf], at: Instant) {
        // what the turn-baseline provider (the Git history, when it is on) vouches for; no
        // contributor means no answer at once
        let turn = self.inner.lock().turn_seq;
        let baseline = |rels: &[String]| {
            self.points
                .ask(
                    &api::TURN_BASELINE,
                    &api::TurnBaseline {
                        root: self.root.clone(),
                        chat_id: self.chat_id.clone(),
                        turn,
                        paths: rels.to_vec(),
                    },
                )
                .unwrap_or_default()
        };
        if self
            .changes
            .record_command_changes(&self.chat_id, &self.root, paths, at, &baseline)
        {
            self.push_session_changes();
        }
    }

    /// Tells the features that extend `agent.turn-finished` (`api.rs`) that the turn `turn` is
    /// over. With no contributor nothing happens (not even the title read). Call it without the
    /// lock, with a number read under it: the sequence may have moved on since.
    ///
    /// A `turn-started` hook that overran its limit may still be running: the finish waits for it
    /// (off this thread, bounded), so a contributor never sees a turn end before its start has
    /// been recorded.
    fn emit_turn_finished_for(
        &self,
        turn: u64,
        summary: Option<&TurnChangesSummary>,
        models: Vec<String>,
    ) {
        if self.points.contributors(api::TURN_FINISHED.id) == 0 {
            return;
        }
        if self.hook_running.load(Ordering::SeqCst) > 0 {
            if let Some(me) = self.me.upgrade() {
                let summary = summary.cloned();
                self.spawn_helper("agent-turn-finished-wait", move |sp| {
                    let end = Instant::now() + me.timing.turn_started_limit;
                    while me.hook_running.load(Ordering::SeqCst) > 0 && Instant::now() < end {
                        if !sp.sleep(Duration::from_millis(20)) {
                            return;
                        }
                    }
                    me.emit_turn_finished_now(turn, summary.as_ref(), models);
                });
                return;
            }
        }
        self.emit_turn_finished_now(turn, summary, models);
    }

    fn emit_turn_finished_now(
        &self,
        turn: u64,
        summary: Option<&TurnChangesSummary>,
        models: Vec<String>,
    ) {
        let points = &self.points;
        let files = summary
            .map(|s| s.files.as_slice())
            .unwrap_or_default()
            .iter()
            .map(|f| {
                let (kind, from) = match f.status {
                    ChangeStatus::Added => (api::FileChangeKind::Add, None),
                    ChangeStatus::Modified => (api::FileChangeKind::Edit, None),
                    ChangeStatus::Deleted => (api::FileChangeKind::Delete, None),
                    ChangeStatus::Renamed => (api::FileChangeKind::Move, f.old_path.clone()),
                };
                api::FileChange {
                    kind,
                    path: f.path.clone(),
                    from,
                }
            })
            .collect();
        let title = chat_store::load(&self.root, &self.chat_id)
            .ok()
            .map(|(summary, _)| summary.title);
        points.emit(
            &api::TURN_FINISHED,
            &api::TurnFinished {
                root: self.root.clone(),
                chat_id: self.chat_id.clone(),
                turn,
                turn_id: summary.map(|s| s.turn_id.clone()),
                title,
                backend: self.backend.id.to_string(),
                models,
                files,
            },
        );
    }

    /// Publishes the chat's changed notes (the row above the composer) unless nothing changed
    /// since the last one. Reads files: call it without the lock.
    fn push_session_changes(&self) {
        let Some(summary) = self.changes.session_summary(&self.chat_id, &self.root) else {
            return;
        };
        {
            let mut g = self.inner.lock();
            if g.last_session.as_ref() == Some(&summary) {
                return;
            }
            g.last_session = Some(summary.clone());
        }
        self.log.push(AgentEvent::SessionChanges(summary));
    }

    /// Fold one mapped event into the state machine, then publish it.
    fn apply(&self, g: &mut Inner, mut ev: AgentEvent, started: &mut Option<ChatSessionInfo>) {
        // a shell call that is a bare `writer <command> ...` carries that command (the one reading
        // of the command text, `shell_writer`; the web side only renders it)
        if let AgentEvent::ToolCallInput {
            tool_call_id,
            input,
            writer_command,
        } = &mut ev
        {
            let tools = self.backend.tools();
            let launcher = g
                .launch
                .cli_dir
                .as_ref()
                .map(|l| l.dir.join(super::cli_launcher::LAUNCHER_NAME));
            *writer_command = g
                .tool_names
                .get(tool_call_id)
                .and_then(|t| super::shell_writer::tag(tools, t, input, launcher.as_deref()));
        }
        // the line that tells the person the shell is the route, pushed right after `init`'s own
        let mut route_notice: Option<AgentEvent> = None;
        match &ev {
            AgentEvent::SessionStarted {
                session_id,
                model,
                cli_version,
                mcp_servers,
                ..
            } => {
                g.init_writer = mcp_servers
                    .iter()
                    .find(|s| s.name == crate::cli::mcp::SERVER_NAME)
                    .cloned();
                route_notice = self.settle_route(g, mcp_servers, true);
                let (others, seen) = self.listed_servers(g, mcp_servers);
                g.mcp_failing = config_sync::failing(&others);
                // watch a failing server only when a recovery could restart this chat
                let watch = !g.mcp_failing.is_empty() && self.restarts_on_config(g);
                if let Some(shared) = self.shared.upgrade() {
                    shared.mcp.observe(self.backend.id, &self.root, &seen);
                    shared.send_config(Msg::Mcp {
                        chat_id: self.chat_id.clone(),
                        failing: watch,
                    });
                }
                g.init_seen = true;
                if !g.used_resume {
                    g.fresh_seed_done = true;
                }
                g.session_model = model.clone();
                g.resume_next = true;
                if !session_id.is_empty() {
                    g.session_id = session_id.clone();
                }
                if cli_version.is_some() {
                    g.launch.cli_version = cli_version.clone();
                    self.remember_cli_version(g);
                }
                self.mark_running(g);
                *started = Some(ChatSessionInfo {
                    chat_id: self.chat_id.clone(),
                    session_id: g.session_id.clone(),
                    cli_version: g.launch.cli_version.clone(),
                    model: model.clone(),
                });
            }
            AgentEvent::TextDelta { .. }
            | AgentEvent::Text { .. }
            | AgentEvent::Thinking { .. }
            | AgentEvent::ToolCallStarted { .. }
            | AgentEvent::ToolCallInputDelta { .. }
            | AgentEvent::ToolCallInput { .. }
            | AgentEvent::ToolCallFinished { .. } => self.mark_running(g),
            AgentEvent::PermissionRequest {
                request_id,
                tool,
                tool_call_id,
                input,
                suggestions,
                ..
            } => {
                g.pending.insert(
                    request_id.clone(),
                    PendingPerm {
                        tool: tool.clone(),
                        input: input.clone(),
                        suggestions: suggestions.clone(),
                        command_call: tool_call_id
                            .clone()
                            .filter(|_| self.changes_unseen(g, tool)),
                        shell: self.backend.tools().is_shell(tool),
                        question: None,
                    },
                );
                if g.state != AgentSessionState::Cancelling {
                    self.set_state(g, AgentSessionState::AwaitingPermission, "apply");
                }
            }
            AgentEvent::QuestionRequest {
                request_id,
                tool_call_id,
                ..
            } => {
                g.pending.insert(
                    request_id.clone(),
                    PendingPerm {
                        tool: String::new(),
                        // the mapper keeps the CLI's own input, the answer is built from it
                        input: Value::Null,
                        suggestions: vec![],
                        command_call: None,
                        shell: false,
                        question: Some(QuestionPending {
                            tool_call_id: tool_call_id.clone(),
                        }),
                    },
                );
                if g.state != AgentSessionState::Cancelling {
                    self.set_state(g, AgentSessionState::AwaitingPermission, "apply");
                }
            }
            AgentEvent::PermissionResolved { request_id, .. }
            | AgentEvent::QuestionResolved { request_id, .. } => {
                g.pending.remove(request_id);
                if g.pending.is_empty() && g.state == AgentSessionState::AwaitingPermission {
                    self.set_state(g, AgentSessionState::Running, "apply");
                }
            }
            AgentEvent::TurnFinished { reason, .. } => {
                // A steer aborts the running turn, so `interrupted` is its own doing; the user's stop
                // (`cancel`) and any failure forget what was written.
                if !matches!(
                    reason,
                    TurnFinishReason::Completed | TurnFinishReason::Interrupted
                ) {
                    self.forget_unechoed(g);
                }
                if !g.unechoed.is_empty() {
                    // The steer cut this turn short, or a queued line found no tool boundary
                    // left: the CLI starts that message's turn by itself. Still working; nothing
                    // flushes until that turn ends.
                    g.echo_hold = true;
                    g.last_activity = Instant::now();
                    self.watch_unwatched(g);
                    self.log.push(ev);
                    return;
                }
                self.end_turn(g, Some(ev));
                return;
            }
            AgentEvent::Error {
                kind: AgentErrorKind::Auth,
                ..
            } => self.set_state(g, AgentSessionState::Error, "apply"),
            // The backend kept (or fell back to) another model: never pass the refused one again.
            AgentEvent::ModelRefused { using, .. } => g.launch.settings.model = using.clone(),
            _ => {}
        }
        self.log.push(ev);
        let route_notice = route_notice.or_else(|| self.expire_pending_route(g, Instant::now()));
        if let Some(notice) = route_notice {
            self.log.push(notice);
        }
    }

    /// A server that was still connecting at `init` and has shown no sign of life (no MCP tool
    /// call, no status) for `Timing::route_grace` is not coming: the shell becomes the route, once,
    /// with the same line and note as a failure. Checked where the route is read or the chat moves
    /// (an event, a message going out, a shell call asking), so no timer thread is needed.
    fn expire_pending_route(&self, g: &mut Inner, now: Instant) -> Option<AgentEvent> {
        if !g.route_pending_until.is_some_and(|t| now >= t) {
            return None;
        }
        g.route_pending_until = None;
        self.open_shell_route(g)
    }

    /// Settles the route of Writer's tools (ADR 2026-12-02; ADR 2026-12-15, decided with the
    /// maintainer). Served in-process, Writer's own handshake decides: once it answered the live
    /// process's MCP `initialize` and `tools/list`, MCP is the route whatever a server named
    /// `writer` reports, and a configured one is named in one quiet line. Without it, `servers` (a
    /// status of the server, never the stderr text alone, which only picks the words) say: not
    /// connected opens the shell route; `pending`, or a `writer` reported connected that Writer
    /// never answered for, is undecided until the handshake or the end of the startup grace
    /// (`expire_pending_route`). A handshake after a shell settle closes the shell route again. Only
    /// where Writer handed the server over and runs the agent's shell with its chat
    /// (`McpWiring::chat`). The first time the shell becomes the route, the person gets one quiet
    /// line and the agent a note with its next message.
    fn settle_route(
        &self,
        g: &mut Inner,
        servers: &[McpServerStatus],
        complete: bool,
    ) -> Option<AgentEvent> {
        let handshake = self.handshake(g)?;
        match tool_route::settle(handshake, servers, complete) {
            tool_route::Settled::Undecided => {
                // give it its startup time; the route is read again whenever the chat moves
                if complete && g.route_pending_until.is_none() {
                    g.route_pending_until = Some(Instant::now() + self.timing.route_grace);
                }
                None
            }
            tool_route::Settled::Mcp => {
                g.route_pending_until = None;
                let back = self.open_mcp_route(g);
                // the collision line says Writer's tools are in use too: it corrects the shell's
                self.collision_notice(g).or(back)
            }
            tool_route::Settled::Shell => {
                g.route_pending_until = None;
                self.open_shell_route(g)
            }
        }
    }

    /// What Writer knows of its own server in the live process (`None`: no chat-bound server).
    fn handshake(&self, g: &Inner) -> Option<tool_route::Handshake> {
        let wiring = g.launch.mcp.as_ref().filter(|w| w.chat.is_some())?;
        Some(if !wiring.in_band() {
            tool_route::Handshake::NotInProcess
        } else if self.transport.server_withheld() {
            tool_route::Handshake::Withheld
        } else if g.writer_tools.is_some() {
            tool_route::Handshake::Answered
        } else {
            tool_route::Handshake::Missing
        })
    }

    /// Writer answered the live process's MCP `initialize` and `tools/list` (`Message::ServerListed`):
    /// its tools, by the names it listed, are this process's, and MCP is the route, closing a shell
    /// route that `init` or the grace opened.
    fn on_server_listed(&self, gen: u64, listed: HashSet<String>) {
        let mut g = self.inner.lock();
        if g.live_gen != Some(gen) {
            return;
        }
        g.writer_tools = Some(listed);
        if let Some(notice) = self.settle_route(&mut g, &[], false) {
            self.log.push(notice);
        }
        // the menu's Writer row is the handshake's word, now that it answered
        let (_, seen) = self.listed_servers(&g, &[]);
        if let Some(shared) = self.shared.upgrade() {
            shared.mcp.observe(self.backend.id, &self.root, &seen);
        }
    }

    /// `servers` as the MCP menu and the recovery watch read them for this chat
    /// (`tool_route::listed_servers`): the servers that may restart the chat when they recover, and
    /// the list the menu is told, Writer's row from the handshake where the server is in-process.
    fn listed_servers(
        &self,
        g: &Inner,
        servers: &[McpServerStatus],
    ) -> (Vec<McpServerStatus>, Vec<McpServerStatus>) {
        let handshake = self
            .handshake(g)
            .unwrap_or(tool_route::Handshake::NotInProcess);
        let (others, own) = tool_route::listed_servers(servers, handshake);
        let seen = others.iter().cloned().chain(own).collect();
        (others, seen)
    }

    /// The one quiet line, once per chat, when Writer's own tools are in use while `init` listed
    /// another server named `writer` (`tool_route::collides`). Never the names, paths or config.
    fn collision_notice(&self, g: &mut Inner) -> Option<AgentEvent> {
        if g.writer_tools.is_none()
            || !tool_route::collides(g.init_writer.as_ref())
            || std::mem::replace(&mut g.collision_told, true)
        {
            return None;
        }
        log::info!(target: "agent", "agent: another MCP server named writer is configured; Writer's own tools are in use");
        Some(AgentEvent::Notice {
            text: tool_route::COLLISION_NOTICE.into(),
            lasting: true,
        })
    }

    /// Does a call of `tool` change the vault where the app sees only the files change: the shell,
    /// or a tool of Writer's in a server process the backend starts? The watcher's reports are then
    /// the call's while it runs (`command_windows.rs`). In-process a tool says itself what it writes
    /// (`vault_writes`).
    fn changes_unseen(&self, g: &Inner, tool: &str) -> bool {
        let tools = self.backend.tools();
        let served_apart = || g.launch.mcp.as_ref().is_some_and(|w| !w.in_band());
        let writes = || {
            tool_route::server_prefix(tools)
                .and_then(|prefix| tool.strip_prefix(prefix.as_str()))
                .is_some_and(crate::cli::mcp::writes_out_of_the_app)
        };
        tools.is_shell(tool) || (served_apart() && writes())
    }

    /// Marks a call (or its permission request) of a tool named like Writer's that Writer did not
    /// list to this process: another server's, shown as any MCP tool. Only where Writer serves its
    /// server in-process, the one place it knows the names it listed.
    fn mark_foreign(&self, g: &Inner, ev: &mut AgentEvent) {
        let (AgentEvent::ToolCallStarted { tool, foreign, .. }
        | AgentEvent::PermissionRequest { tool, foreign, .. }) = ev
        else {
            return;
        };
        if !g.launch.mcp.as_ref().is_some_and(|w| w.in_band()) {
            return;
        }
        let Some(prefix) = tool_route::server_prefix(self.backend.tools()) else {
            return;
        };
        *foreign = tool_route::is_foreign(&prefix, g.writer_tools.as_ref(), tool);
    }

    /// Writer's server is up (its handshake was answered, or, not in-process, a status says so):
    /// MCP is the route. The memory says so, the next spawn is rendered for it, and an agent that was told the
    /// tools are commands (its process read the shell rendering, or got the shell note) is told
    /// they are tools, with its next message. Idempotent: it works once per process.
    fn open_mcp_route(&self, g: &mut Inner) -> Option<AgentEvent> {
        if !g.launch.mcp.as_ref().is_some_and(|w| w.chat.is_some()) {
            return None;
        }
        // the person was told the shell is the route (a lasting line): a shell route closed now
        // is said too, once, so the line never stays wrong (review F10); a later move to the
        // shell is told again
        let corrected =
            (g.shell_route.take().is_some() && std::mem::take(&mut g.route_told)).then(|| {
                AgentEvent::Notice {
                    text: tool_route::MCP_BACK_NOTICE.into(),
                    lasting: true,
                }
            });
        g.route_note = None;
        if std::mem::replace(&mut g.server_proven, true) {
            return corrected;
        }
        self.remember_route(g, tool_route::Route::Mcp);
        if g.launch.routes.active.is_shell() {
            self.switch_rendering(g, None);
        }
        if g.live_route.is_shell() || std::mem::take(&mut g.shell_noted) {
            g.route_note = Some(tool_route::mcp_note(self.backend.mcp()));
        }
        corrected
    }

    /// Makes the shell the route (see [`Self::settle_route`]). The quiet line is the person's once;
    /// the note is the agent's at every move into the shell that its process did not read (it was
    /// rendered for MCP), so a server that fails, comes back and fails again is said again.
    fn open_shell_route(&self, g: &mut Inner) -> Option<AgentEvent> {
        let wiring = g.launch.mcp.as_ref().filter(|w| w.chat.is_some())?;
        let reason = tool_route::shell_reason(
            self.transport.writer_server_blocked(),
            self.handshake(g)?,
            g.init_writer.as_ref(),
        );
        let (forms, hint) = (wiring.shell_forms.clone(), wiring.shell_hint.clone());
        let was_open = g.shell_route.replace(reason).is_some();
        g.server_proven = false;
        self.remember_route(g, tool_route::Route::Shell(reason));
        if !g.launch.routes.active.is_shell() {
            // the next spawn is rendered for the shell, with the reason as it is now known
            self.switch_rendering(g, Some(reason));
        }
        if !was_open && !g.live_route.is_shell() && !g.shell_noted {
            // the process read texts that name MCP tools (nothing was known at its start): the note
            // says they do not exist, for sub-agents started with them too
            g.shell_noted = true;
            g.route_note = Some(tool_route::note_after(
                reason,
                &forms,
                &hint,
                tool_route::server_prefix(self.backend.tools()).as_deref(),
            ));
        }
        if std::mem::replace(&mut g.route_told, true) {
            return None;
        }
        log::info!(
            target: "agent",
            "agent: Writer's tools run through the shell command (server {})",
            match reason {
                tool_route::Reason::Policy => "blocked by policy",
                tool_route::Reason::Failed => "not connected",
                tool_route::Reason::Shadowed => "never listed beside another of its name",
            }
        );
        Some(AgentEvent::Notice {
            text: tool_route::notice(reason),
            lasting: true,
        })
    }

    /// Remembers the settled route for the next spawn (`route_memory`): a small file in the app
    /// data folder, read and written off the chat's lock, written only when it changes, and the
    /// last settle's route the one that stays (`RouteWrites`).
    /// The version the live process reported in `init` is the one of its program file from now on
    /// (`route_memory::known_version`, review #5): a later start whose probe reads nothing uses it,
    /// and an `init` older than the probe said is believed (the next spawn of this chat is rendered
    /// for it already, `g.launch.cli_version`). Off the chat's lock.
    fn remember_cli_version(&self, g: &Inner) {
        let (Some(dir), Some(program), Some(version)) = (
            g.launch.cli_dir.as_ref().map(|l| l.app_data.clone()),
            g.launch.program.clone(),
            g.launch.cli_version.clone(),
        ) else {
            return;
        };
        let backend = self.backend.id;
        self.spawn_helper("agent-cli-version", move |_| {
            route_memory::known_version(&dir, backend, Some(&program), Some(version));
        });
    }

    fn remember_route(&self, g: &Inner, route: tool_route::Route) {
        // Writer's server that did not start for this chat says nothing of the machine (review #1)
        if route.is_shell() && self.transport.server_failed() {
            return;
        }
        let Some((dir, transport)) = g
            .launch
            .cli_dir
            .as_ref()
            .map(|l| l.app_data.clone())
            .zip(g.launch.mcp.as_ref().map(|w| w.transport()))
        else {
            return;
        };
        let backend = self.backend.id;
        *self.route_writes.latest.lock() = Some(route);
        let writes = Arc::clone(&self.route_writes);
        self.spawn_helper("agent-route-memory", move |_| {
            let _one = writes.file.lock();
            // a later settle's helper may have written it already
            let Some(route) = writes.latest.lock().take() else {
                return;
            };
            if route_memory::read(&dir, backend, transport).is_some_and(|r| r.route == route) {
                return;
            }
            if let Err(e) =
                route_memory::write(&dir, backend, transport, route, route_memory::now())
            {
                log::warn!(target: "agent", "agent: could not remember the tool route: {e}");
            }
        });
    }

    /// Makes the other rendering of the launch the one the next spawn uses (the route settled to
    /// something else than the texts were rendered for). `reason` is the shell's, when it is now
    /// known: the words of the rendered note follow it.
    fn switch_rendering(&self, g: &mut Inner, reason: Option<tool_route::Reason>) {
        let launch = &mut g.launch;
        let Some(alt) = launch.routes.other.take() else {
            return;
        };
        let current = tool_route::Rendering {
            route: launch.routes.active,
            system_prompt: launch.system_prompt.take(),
            agents: launch.agents.take(),
        };
        let mut alt = *alt;
        if let (Some(reason), Route::Shell(rendered)) = (reason, alt.route) {
            if rendered != reason {
                alt.route = Route::Shell(reason);
                alt.system_prompt = alt
                    .system_prompt
                    .map(|t| t.replace(rendered.words(), reason.words()));
            }
        }
        launch.routes.active = alt.route;
        launch.system_prompt = alt.system_prompt;
        launch.agents = alt.agents;
        launch.routes.other = Some(Box::new(current));
    }

    /// The route a key opens, from the transport (`Transport::tool_route`).
    pub(crate) fn tool_route(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.transport.tool_route(key)
    }

    /// The pid of the chat's backend process: the root of the process tree its tool calls must come
    /// from (`ipc::peer`, ADR 2026-12-02 D5). Claude: its own process, from the spawn. OpenCode:
    /// the one server of the window and vault. `None` while there is no live process.
    pub(crate) fn backend_pid(&self) -> Option<u32> {
        let g = self.inner.lock();
        g.live_gen?;
        self.transport.shared_backend_pid().or(g.pid)
    }

    /// How deep below the backend process its tool process may sit (`Transport::agent_levels`).
    pub(crate) fn agent_levels(&self) -> usize {
        self.transport.agent_levels()
    }

    /// May this plugin tool call be served (see `ChatHandle::serve_plugin_call`)? The transport
    /// holds what its backend's event stream showed.
    pub(crate) fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        self.transport
            .serve_plugin_call(session, call, tool, digest)
    }

    /// Waits for the backend's stream to show the plugin call (`Transport::plugin_call_ready`).
    pub(crate) fn plugin_call_ready<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> crate::ipc::BoxFuture<'a, ()> {
        self.transport.plugin_call_ready(session, call, presented)
    }

    /// Is the Writer server still given the benefit of the doubt (`init` left it undecided, inside
    /// the grace)? A shell call is then told to wait, not to call a tool that is about to appear.
    pub(crate) fn tools_starting(&self) -> bool {
        let mut g = self.inner.lock();
        if let Some(notice) = self.expire_pending_route(&mut g, Instant::now()) {
            self.log.push(notice);
        }
        g.route_pending_until.is_some()
    }

    /// May a `writer <tool>` command typed in this chat's shell be served? Only while Writer's MCP
    /// server is not connected: a tool has one route at a time.
    pub(crate) fn shell_route_open(&self) -> bool {
        self.shell_route_open_at(Instant::now())
    }

    pub(crate) fn shell_route_open_at(&self, now: Instant) -> bool {
        let mut g = self.inner.lock();
        if let Some(notice) = self.expire_pending_route(&mut g, now) {
            self.log.push(notice);
        }
        g.shell_route.is_some()
    }

    fn mark_running(&self, g: &mut Inner) {
        if g.turn_active
            && matches!(
                g.state,
                AgentSessionState::Starting | AgentSessionState::Idle
            )
        {
            self.set_state(g, AgentSessionState::Running, "mark_running");
        }
    }

    /// Restart with `--resume` now, or once the running turn (and any background sub-agent and
    /// the turn that reports it) has finished and no card waits (the next message, which the
    /// card's answer always sends, runs it first: `send`).
    fn restart_when_idle(&self, g: &mut Inner) {
        if g.turn_active || g.background_open || self.cards_open(g) {
            g.restart_after_turn = true;
        } else {
            g.closing = Some(Closing::Restart);
            self.terminate(g);
        }
    }

    fn on_exit(self: &Arc<Self>, gen: u64, ended: Ended) {
        if let Some(Respawn {
            replaced_from,
            user_reload,
        }) = self.settle_exit(gen, ended)
        {
            let me = Arc::clone(self);
            self.spawn_helper("agent-respawn", move |_| {
                me.respawn(replaced_from, user_reload)
            });
        }
    }

    /// What the end of the process of generation `gen` settles (the state, the events, the turn's
    /// finish), and the restart it asks for, if any: the caller runs it. (`pub(super)`: the
    /// transport tests drive the gap between an exit and its respawn.)
    pub(super) fn settle_exit(self: &Arc<Self>, gen: u64, ended: Ended) -> Option<Respawn> {
        let Ended {
            code,
            signal,
            session_unknown,
        } = ended;
        // the restart to run, with the session a new one replaces
        let mut respawn: Option<Option<String>> = None;
        let mut closed: Option<ClosedTurn> = None;
        let mut user_reload = false;
        // the turn that is over with this process (dropped with the queue, or not resumed), by
        // the number read under the lock: it is finished below
        let mut finish = None;
        {
            let mut g = self.inner.lock();
            if g.live_gen != Some(gen) {
                return None;
            }
            let had_turn = g.turn_active || g.background_open;
            // no command of this chat runs once its process is gone
            self.changes.commands_ended(&self.chat_id, Instant::now());
            // a sub-agent is a child of the process: its card ends with it (stopped, not running)
            for ev in g.subs.end_running(SubagentRunStatus::Interrupted) {
                self.log.push(ev);
            }
            // a card kept open for a sub-agent ends with the process: nothing more can arrive
            // the process is gone: so is everything it knew of its runs
            g.subs.clear();
            if std::mem::take(&mut g.background_open) {
                g.tool_names.clear();
                closed = self.changes.close_turn(&self.chat_id);
            }
            g.live_gen = None;
            g.ready = false;
            g.pid = None;
            // written, never acknowledged: a planned restart sends them again (below)
            let unacked = std::mem::take(&mut g.unechoed);
            g.echo_hold = false;
            self.live.store(false, Ordering::SeqCst);
            // a process that dies by itself under a Stop is the kill it was about to become:
            // nothing it was given runs again
            let closing = g
                .closing
                .take()
                .or_else(|| (g.state == AgentSessionState::Cancelling).then_some(Closing::Killed));
            let mid_turn = g.turn_active || !g.pending.is_empty();
            let init_seen = g.init_seen;
            let clean = code == Some(0) && signal.is_none();
            let resume_missing = closing.is_none()
                && !init_seen
                && g.used_resume
                && !g.fallback_used
                && (session_unknown || !clean);
            // What the next process is given again, decided first: a planned restart sends what
            // was never acknowledged; a death before `init` took nothing of what it was given.
            let mut inflight = std::mem::take(&mut g.inflight);
            let mut replay: Vec<Outgoing> = Vec::new();
            // stopped before `init`: never taken and never replayed, so it is reported
            let mut untaken: Vec<Outgoing> = Vec::new();
            match closing {
                Some(Closing::Restart) | Some(Closing::Idle) => {
                    replay = unacked.iter().map(|u| u.out.clone()).collect()
                }
                Some(Closing::Killed) if !init_seen => {
                    // the written lines among them are reported below, by their receipt ids
                    inflight.retain(|o| !unacked.iter().any(|u| u.out == *o));
                    untaken = inflight;
                }
                None if resume_missing || (mid_turn && !init_seen) => replay = inflight,
                _ => {}
            }
            // every other unacknowledged line is lost with the process: the pane hears it
            for u in unacked.iter().filter(|u| !replay.contains(&u.out)) {
                self.report_unechoed(&mut g, u);
            }
            g.restart_after_turn = false;
            let reloaded = g.reload_pending.take();
            self.drop_pending(&mut g);
            log::info!(
                target: "agent",
                "agent: chat {} exited (code {:?}, signal {:?}, closing {closing:?}, mid-turn {mid_turn}, queue {}, announced {}, gen {gen})",
                id8(&self.chat_id),
                code,
                signal,
                g.queue.len(),
                g.owed_turn.is_some()
            );
            match closing {
                Some(Closing::Closed) => {
                    self.finish_terminal(&mut g, SessionEndReason::Closed, code, signal)
                }
                Some(Closing::Shutdown) => {
                    self.finish_terminal(&mut g, SessionEndReason::VaultSwitched, code, signal)
                }
                Some(Closing::Killed) => {
                    g.turn_active = false;
                    self.report_dropped(
                        untaken
                            .iter()
                            .filter_map(|o| o.message_id.clone())
                            .collect(),
                    );
                    Self::give_back_notes(&mut g, untaken);
                    let emptied = self.drop_queue(&mut g);
                    self.report_dropped(emptied.ids);
                    finish = emptied.owed;
                    self.set_state(&mut g, AgentSessionState::Idle, "on_exit");
                    self.log.push(AgentEvent::SessionEnded {
                        reason: SessionEndReason::Killed,
                        exit_code: code,
                        signal,
                    });
                }
                Some(Closing::Restart) | Some(Closing::Idle) => {
                    g.turn_active = false;
                    self.set_state(&mut g, AgentSessionState::Idle, "on_exit");
                    // The restart is Writer's own doing, so a message the process never acknowledged
                    // goes to the new one, once (the same echo that settles it decides; a queued
                    // line keeps its receipt id, so its chip still resolves).
                    // A message may also be waiting, or a reload asked for the new process.
                    Self::requeue(&mut g, replay);
                    if !g.queue.is_empty() || reloaded.is_some() {
                        respawn = Some(None);
                    }
                    // under this lock, so whichever start comes next binds the notice
                    user_reload = matches!(reloaded, Some(ReloadWhy::Manual));
                    g.reload_notice = reloaded
                        .map(|why| (None, AgentEvent::SessionReloaded { reason: why.text() }));
                }
                None => {
                    if resume_missing {
                        // The CLI does not know this conversation: continue in a NEW session
                        // seeded from the chat note (spec 9).
                        g.fallback_used = true;
                        let old =
                            std::mem::replace(&mut g.session_id, uuid::Uuid::new_v4().to_string());
                        g.resume_next = false;
                        finish = Self::requeue_turn(&mut g, replay);
                        g.reseeding = true;
                        log::info!(target: "agent", "agent: resume found no conversation, starting a new session");
                        self.set_state(&mut g, AgentSessionState::Starting, "on_exit");
                        respawn = Some(Some(old));
                    } else if !mid_turn {
                        self.set_state(&mut g, AgentSessionState::Idle, "on_exit");
                        if !clean {
                            self.log.push(AgentEvent::Error {
                                kind: AgentErrorKind::ProcessExited,
                                message: self.transport.phrases().exited_idle.into(),
                                retryable: true,
                            });
                        }
                        if !g.queue.is_empty() {
                            respawn = Some(None);
                        }
                    } else {
                        finish = Self::requeue_turn(&mut g, replay);
                        if g.respawns < MAX_RESPAWNS {
                            g.respawns += 1;
                            self.set_state(&mut g, AgentSessionState::Reconnecting, "on_exit");
                            self.log.push(AgentEvent::Error {
                                kind: AgentErrorKind::ProcessExited,
                                message: self.transport.phrases().connection_lost.into(),
                                retryable: true,
                            });
                            if init_seen {
                                // the interrupted turn is over for the transcript
                                let turn_id = self.changes.open_turn_id(&self.chat_id);
                                self.log.push(AgentEvent::TurnFinished {
                                    reason: TurnFinishReason::Error,
                                    duration_ms: 0,
                                    api_duration_ms: None,
                                    num_turns: None,
                                    is_error: true,
                                    result: None,
                                    session_id: Some(g.session_id.clone()),
                                    errors: vec![self.transport.phrases().ended_in_turn.into()],
                                    turn_id,
                                });
                            }
                            respawn = Some(None);
                        } else {
                            self.set_state(&mut g, AgentSessionState::Error, "on_exit");
                            let emptied = self.drop_queue(&mut g);
                            self.report_dropped(emptied.ids);
                            finish = emptied.owed.or(finish);
                            self.log.push(AgentEvent::Error {
                                kind: AgentErrorKind::ProcessExited,
                                message: self.transport.phrases().keeps_exiting.into(),
                                retryable: true,
                            });
                            self.log.push(AgentEvent::SessionEnded {
                                reason: SessionEndReason::Exit,
                                exit_code: code,
                                signal,
                            });
                        }
                    }
                }
            }
            // the process died under a turn that is not resumed: it is over
            if had_turn && respawn.is_none() {
                finish = finish.or(Some(g.turn_seq));
            }
            // a turn that ends here (none owed to a replay) takes its change record with it: the
            // next turn's card never holds its files, nor its Undo a later edit
            if finish.is_some() && closed.is_none() {
                closed = self.changes.close_turn(&self.chat_id);
            }
        }
        let ended_card = closed.is_some();
        let summary = closed.and_then(|turn| self.changes.finish(turn));
        if let Some(summary) = &summary {
            self.log.push(AgentEvent::TurnChanges(summary.clone()));
        }
        if let Some(turn) = finish {
            self.emit_turn_finished_for(turn, summary.as_ref(), Vec::new());
        }
        if ended_card {
            self.push_session_changes();
        }
        self.place_freed();
        respawn.map(|replaced_from| Respawn {
            replaced_from,
            user_reload,
        })
    }

    /// (`pub(super)`: the transport tests drive the gap between an exit and this start.)
    pub(super) fn respawn(self: &Arc<Self>, replaced_from: Option<String>, user_reload: bool) {
        if let Some(old) = replaced_from {
            let new = self.session_id();
            let chats = self.ports.chats();
            chats.session_replaced(&self.root, &self.label, &self.chat_id, &old, &new);
            let seed = chats.replay_seed(&self.root, &self.chat_id, FreshStart::ReplacedMissing);
            let mut g = self.inner.lock();
            g.seed = seed;
            g.reseeding = false;
            g.fresh_seed_done = true;
            // a process a later send started meanwhile is waiting for this
            if !g.queue.is_empty() {
                self.flush_queue(&mut g);
            }
        }
        // a restart with nothing to send ends no other chat for room. Writer's own (an idle
        // config reload) then stays down quietly, and its next message starts it; the user's
        // "Reload session" says why it could not start
        let mut for_message = !self.inner.lock().queue.is_empty();
        loop {
            let result = self.ensure_process_for(for_message);
            let mut g = self.inner.lock();
            match result {
                Ok(()) => {
                    if g.queue.is_empty()
                        && !g.turn_active
                        && matches!(
                            g.state,
                            AgentSessionState::Reconnecting | AgentSessionState::Starting
                        )
                        && g.ready
                    {
                        self.set_state(&mut g, AgentSessionState::Idle, "respawn");
                        self.finish_owed_later(&mut g);
                    }
                }
                Err(SpawnError::Busy { .. } | SpawnError::Full) if !for_message => {
                    // a message sent while this start ran was queued for it: start for it now
                    // (decided under the lock: a later send finds no process and starts its own)
                    if !g.terminal && !g.queue.is_empty() {
                        for_message = true;
                        continue;
                    }
                    g.reload_notice = None;
                    if !g.terminal {
                        self.set_state(&mut g, AgentSessionState::Idle, "respawn");
                    }
                    // a turn the death cut is finished, the chat has no room to resume it
                    self.finish_owed_later(&mut g);
                    if user_reload {
                        // not a send error: Retry would send the last message again. The chat
                        // says why the reload did not happen, and its next message starts it
                        let text = result.expect_err("refused").no_room_text();
                        self.log.push(AgentEvent::Notice {
                            text: text.expect("a refusal for want of a place"),
                            lasting: true,
                        });
                    }
                }
                Err(e) => {
                    g.reload_notice = None;
                    g.turn_active = false;
                    g.inflight.clear();
                    if !g.terminal {
                        self.set_state(&mut g, AgentSessionState::Error, "respawn");
                    }
                    self.log.push(e.to_event(self.transport.phrases()));
                    let emptied = self.drop_queue(&mut g);
                    self.report_dropped(emptied.ids);
                    self.finish_later(emptied.owed);
                }
            }
            return;
        }
    }

    /// Registers a call's wait on `card` and tells the pane a call waits on it. Made in the same
    /// step as the card (or its lookup), so an answer can never land between the two.
    fn register_wait(
        &self,
        g: &mut Inner,
        card: &str,
        command: Option<String>,
        tool_call: Option<String>,
    ) -> CardWaiter {
        let me = self.me.clone();
        let id = card.to_string();
        let (tx, waiter) = CardWaiter::new(Box::new(move || {
            if let Some(s) = me.upgrade() {
                s.wait_gone(&id);
            }
        }));
        let waits = g.card_waits.entry(card.to_string()).or_default();
        waits.signals.push(tx);
        waits.command = command.clone().or(waits.command.take());
        waits.tool_call = tool_call.clone().or(waits.tool_call.take());
        self.log.push(AgentEvent::CardWaiting {
            card_id: card.to_string(),
            waiting: true,
            command,
            tool_call_id: tool_call,
        });
        waiter
    }

    /// A call stopped waiting on `card` without an answer (its bound passed, or the call ended):
    /// the card no longer says an agent waits, unless another call still does. Takes the state
    /// lock: never called with it held (a waiter is dropped by its caller).
    fn wait_gone(&self, card: &str) {
        let mut g = self.inner.lock();
        let Some(waits) = g.card_waits.get_mut(card) else {
            return;
        };
        waits.signals.retain(|t| !t.is_closed());
        if waits.signals.is_empty() {
            g.card_waits.remove(card);
            self.log.push(AgentEvent::CardWaiting {
                card_id: card.to_string(),
                waiting: false,
                command: None,
                tool_call_id: None,
            });
        }
    }

    /// The one place a card's answer reaches the calls waiting on it. `true` when a waiting call
    /// took it: that call's answer is what the agent learns, so no note is sent for the card.
    /// An approval goes to exactly one live call (the first): it does the work, so a second call
    /// on the same card must not do it again, and is told so.
    fn settle_card(&self, g: &mut Inner, card: &str, answer: &CardAnswer) -> bool {
        let Some(waits) = g.card_waits.remove(card) else {
            return false;
        };
        let mut taken = false;
        for signal in waits.signals {
            let mine = if taken && *answer == CardAnswer::Approved {
                took_over()
            } else {
                answer.clone()
            };
            taken |= signal.send(mine).is_ok();
        }
        if taken {
            self.log.push(AgentEvent::CardWaiting {
                card_id: card.to_string(),
                waiting: false,
                command: None,
                tool_call_id: None,
            });
        }
        taken
    }

    /// A card was answered: a waiting call takes the answer, or (none waits, the call gave up or
    /// never came) the agent is told with its next message.
    fn answered(&self, g: &mut Inner, card: &str, note: &CardNote) -> bool {
        let taken = self.settle_card(g, card, &note.answer());
        if !taken {
            g.secret_notes.push(note.text());
        }
        taken
    }

    /// Asks a point of the agent (`api.rs`) for this chat. Never with the state lock held, unless the
    /// point says so.
    pub(crate) fn ask<A: 'static, T: 'static>(
        &self,
        provider: &crate::features::points::Provider<A, T>,
        args: &A,
    ) -> Option<T> {
        self.points.ask(provider, args)
    }

    fn cards_ask(&self) -> api::CardsAsk {
        api::CardsAsk {
            root: self.root.clone(),
            chat_id: self.chat_id.clone(),
        }
    }

    /// Every waiting call is answered `text` (Stop, the chat's end): none is left holding a wait.
    fn release_waits(&self, g: &mut Inner, text: &str) {
        for (card, waits) in std::mem::take(&mut g.card_waits) {
            let mut released = false;
            for signal in waits.signals {
                released |= signal
                    .send(CardAnswer::Said {
                        text: text.to_string(),
                        ok: false,
                    })
                    .is_ok();
            }
            if released {
                self.log.push(AgentEvent::CardWaiting {
                    card_id: card,
                    waiting: false,
                    command: None,
                    tool_call_id: None,
                });
            }
        }
    }

    fn drop_pending(&self, g: &mut Inner) {
        let all: Vec<(String, PendingPerm)> = g.pending.drain().collect();
        for (id, p) in all {
            self.log.push(match p.question {
                Some(q) => AgentEvent::QuestionResolved {
                    request_id: id,
                    tool_call_id: q.tool_call_id,
                    resolution: QuestionResolution::Cancelled,
                    answers: vec![],
                },
                None => AgentEvent::PermissionResolved {
                    request_id: id,
                    resolution: PermissionResolution::Cancelled,
                },
            });
        }
    }

    /// Stop or the chat's end closes a request for a secret and an approval of a run: the waiting
    /// calls hear `text`, and both cards resolve as declined, so they say why they are closed
    /// instead of waiting for ever.
    fn close_own_cards(&self, g: &mut Inner, text: &str) {
        self.release_waits(g, text);
        let ids = [
            g.secret_open.take().map(|o| o.request_id),
            g.run_open.take().map(|o| o.request_id),
        ];
        for request_id in ids.into_iter().flatten() {
            self.log.push(AgentEvent::SecretResolved {
                request_id,
                outcome: SecretOutcome::Declined,
            });
        }
    }

    fn drop_open_cards(&self, g: &mut Inner) {
        self.close_own_cards(g, crate::ipc::CHAT_ENDED_TEXT);
        // the chat's allowances end with it (addendum D7), and the line says so
        if !g.chat_allows.is_empty() {
            g.chat_allows.clear();
            self.push_allowances(g);
        }
    }

    /// The chat's allowances as the one event the line shows (the whole list each time).
    fn push_allowances(&self, g: &Inner) {
        self.log.push(AgentEvent::ChatSecretAllowances {
            allowances: Self::allowance_rows(g),
        });
    }

    fn allowance_rows(g: &Inner) -> Vec<ChatAllowance> {
        g.chat_allows
            .iter()
            .map(|a| match &a.kind {
                AllowKind::Run(r) => ChatAllowance {
                    id: a.id.clone(),
                    secrets: r.names.clone(),
                    folders: grants::with_read_only(&r.folders, &r.read_only),
                    shell: None,
                    skill: None,
                },
                AllowKind::Shell(rule) => ChatAllowance {
                    id: a.id.clone(),
                    secrets: Vec::new(),
                    folders: Vec::new(),
                    shell: Some(rule.clone()),
                    skill: None,
                },
                AllowKind::Skill(k) => ChatAllowance {
                    id: a.id.clone(),
                    secrets: k.run.secrets.clone(),
                    folders: k.run.folders.iter().map(|f| Folder::from_key(f)).collect(),
                    shell: None,
                    skill: Some(k.run.skill_name().to_string()),
                },
            })
            .collect()
    }

    /// The shell rules the user allowed for this chat: what its gate reads.
    pub(crate) fn shell_rules(&self) -> Vec<String> {
        self.inner
            .lock()
            .chat_allows
            .iter()
            .filter_map(|a| match &a.kind {
                AllowKind::Shell(r) => Some(r.clone()),
                AllowKind::Run(_) | AllowKind::Skill(_) => None,
            })
            .collect()
    }

    fn finish_terminal(
        &self,
        g: &mut Inner,
        reason: SessionEndReason,
        code: Option<i32>,
        signal: Option<String>,
    ) {
        g.terminal = true;
        g.turn_active = false;
        // (a close or a shutdown emptied the queue already: what is left has no one else to tell)
        let emptied = self.drop_queue(g);
        self.report_dropped(emptied.ids);
        self.finish_later(emptied.owed);
        self.set_state(g, AgentSessionState::Ended, "finish_terminal");
        // however the chat ended: a run it asked for has nowhere to answer
        self.stop_runs();
        // the runs give their places back after the log closes: the pane hears "none" now
        self.live_runs.end();
        self.drop_pending(g);
        // a feature's cards first, so the end of their wait finds them gone (as Stop does)
        self.points.emit(
            &api::CHAT_ENDED,
            &api::ChatEnded {
                root: self.root.clone(),
                chat_id: self.chat_id.clone(),
            },
        );
        self.drop_open_cards(g);
        // the chat has ended: so has its temp folder (its process is gone, or never was), removed
        // off the chat's lock
        self.delete_temp();
        // Leave the shared map before saying so: whoever acts on `SessionEnded` (a second stop,
        // a new start) must not find this session still listed.
        if let Some(shared) = self.shared.upgrade() {
            shared.remove_if_same(self);
        }
        self.log.push(AgentEvent::SessionEnded {
            reason,
            exit_code: code,
            signal,
        });
        self.log.close();
    }

    // ---------------------------------------------------------------- outbound

    /// Hand the next queued user message to the backend when it is ready and no turn is running.
    fn flush_queue(&self, g: &mut Inner) {
        // a process that is being stopped gets nothing: the respawn sends the queue. While a
        // `turn-started` hook runs, its contributors still read the vault: nothing is written,
        // and the `send` that announced flushes, its own message first
        let announcing = g.turn_starting && !g.queue.is_empty();
        if !g.ready
            || g.turn_active
            || g.terminal
            || g.closing.is_some()
            || announcing
            || g.reseeding
        {
            if !g.queue.is_empty() {
                self.trace(format_args!(
                    "flush: holds {} message(s): ready={} turn_active={} terminal={} closing={} announcing={announcing} reseeding={}",
                    g.queue.len(),
                    g.ready,
                    g.turn_active,
                    g.terminal,
                    g.closing.is_some(),
                    g.reseeding
                ));
            }
            return;
        }
        let Some(mut out) = g.queue.pop_front() else {
            if matches!(
                g.state,
                AgentSessionState::Starting | AgentSessionState::Reconnecting
            ) {
                self.set_state(g, AgentSessionState::Idle, "flush_queue");
                self.finish_owed_later(g);
            }
            return;
        };
        if out.receipt.is_none() {
            out.start
                .get_or_insert_with(|| uuid::Uuid::new_v4().to_string());
        }
        g.inflight.push(out.clone());
        // what the agent must know first: a restart's replayed history, the shell route's note
        if let Some(notice) = self.expire_pending_route(g, Instant::now()) {
            self.log.push(notice);
        }
        let sent = [g.seed.take(), g.route_note.take()]
            .into_iter()
            .flatten()
            .chain(std::iter::once(out.text.clone()))
            .collect::<Vec<_>>()
            .join("\n\n");
        g.turn_active = true;
        g.secret_asks_turn = 0;
        let turn = Self::next_turn(g);
        g.owed_turn = None;
        Self::burn(g, turn);
        self.trace(format_args!(
            "flush: wrote 1 message to gen {:?}, turn {}, {} still queued",
            g.live_gen,
            turn_in_session(g.turn_seq),
            g.queue.len()
        ));
        self.changes.begin_turn(&self.chat_id, turn);
        g.last_activity = Instant::now();
        if g.state == AgentSessionState::Idle || g.state == AgentSessionState::Reconnecting {
            self.set_state(g, AgentSessionState::Running, "flush_queue");
        }
        match &out.receipt {
            // a queued line sent again (a restart replay, or no turn to join): the echo is its
            // receipt, so it is tracked like a line written mid-turn
            Some(uuid) => {
                g.unechoed.push(Unechoed {
                    uuid: uuid.clone(),
                    out: out.clone(),
                    kind: LineKind::Queued,
                    watching: true,
                    accepted: false,
                });
                self.watch_receipt(g.live_gen, uuid);
                self.transport.send(&Outbound {
                    text: &sent,
                    files: &out.files,
                    delivery: Delivery::Queued { receipt: uuid },
                });
            }
            None => {
                self.transport.send(&Outbound {
                    text: &sent,
                    files: &out.files,
                    delivery: Delivery::Start {
                        receipt: out.start.as_deref().unwrap_or_default(),
                    },
                });
            }
        }
    }

    // -------------------------------------------------------------- commands

    /// Queue the user's message; it is written now when idle, after the running turn
    /// otherwise, and the process is started first when there is none.
    pub(crate) fn send(self: &Arc<Self>, out: Outgoing) -> Result<HandOff, SpawnError> {
        let began = Instant::now();
        let own = out.message_id.clone();
        // an idle chat's message starts a turn: `agent.turn-started` (may block, no lock held).
        // The decision is made and recorded under the lock, so of two concurrent sends to an
        // idle chat exactly one announces the turn.
        let (starts_turn, turn, stops) = {
            let mut g = self.inner.lock();
            let idle = !g.terminal && !self.in_motion(&g);
            self.trace(format_args!(
                "send: announces={idle} turn={} queue={} live={} state={:?}",
                turn_in_session(Self::next_turn(&g)),
                g.queue.len(),
                g.live_gen.is_some(),
                g.state
            ));
            // another message's hook runs: this one only joins the queue behind it, and that
            // send does the rest
            if g.turn_starting && !g.terminal {
                g.queue.push_back(out);
                return Ok(HandOff::default());
            }
            g.turn_starting |= idle;
            // the number the turn takes when its message is flushed
            (idle, Self::next_turn(&g), g.stops)
        };
        if starts_turn {
            self.announce_turn(turn);
        }
        let mut answer = HandOff::default();
        let need_process = {
            let mut g = self.inner.lock();
            // from here the message is in the queue (or refused), so the chat reads as busy
            g.turn_starting &= !starts_turn;
            if g.terminal {
                self.trace(format_args!("send: refused, the chat has ended"));
                if starts_turn {
                    Self::burn(&mut g, turn);
                    drop(g);
                    self.emit_turn_finished_for(turn, None, Vec::new());
                }
                return Err(SpawnError::Ended);
            }
            let mut out = Some(out);
            if starts_turn && g.stops != stops {
                // Stop came while the hook ran: the message it stopped is not written (the pane
                // was told by `cancel`), and its claimed secret notes go back to the chat
                self.trace(format_args!(
                    "send: stopped during the hook after {}ms, not written",
                    began.elapsed().as_millis()
                ));
                Self::give_back_notes(&mut g, out.take());
                answer.dropped.extend(own.clone());
                // messages sent since the Stop wait in the queue for this hook: the announce is
                // theirs, and they go now. With none, the announced turn is over
                if g.queue.is_empty() {
                    Self::burn(&mut g, turn);
                    drop(g);
                    self.emit_turn_finished_for(turn, None, Vec::new());
                    return Ok(answer);
                }
            }
            g.respawns = 0;
            // the turn just announced is the chat's to finish from here (`owed_turn`)
            if starts_turn {
                g.owed_turn = Some(turn);
            }
            // what joined the queue while the hook ran goes after the message that announced
            let joined = if starts_turn {
                std::mem::take(&mut g.queue)
            } else {
                VecDeque::new()
            };
            // stale (or a model, effort or mode change waiting for its restart) and idle: restart
            // first, then send (the respawn writes the queue)
            let idle_now = !self.is_busy(&g);
            let restart_first = g.stale.is_some()
                && config_sync::decide(self.stale_view(&g, !idle_now)) == Decision::RestartNow;
            let planned_first = g.restart_after_turn && idle_now;
            g.queue.extend(out);
            g.queue.extend(joined);
            let (branch, spawn) = if g.live_gen.is_none() && !g.spawning {
                ("spawn", true)
            } else if restart_first {
                let why = self.config_why(&g);
                self.begin_reload(&mut g, why);
                ("restart first", false)
            } else if planned_first {
                g.restart_after_turn = false;
                g.closing = Some(Closing::Restart);
                self.terminate(&g);
                ("planned restart first", false)
            } else {
                self.flush_queue(&mut g);
                ("flush", false)
            };
            self.trace(format_args!(
                "send: queued after {}ms, branch={branch} queue={} announced={}",
                began.elapsed().as_millis(),
                g.queue.len(),
                g.owed_turn.is_some()
            ));
            spawn
        };
        if need_process {
            if let Err(e) = self.ensure_process() {
                let mut g = self.inner.lock();
                g.reload_notice = None;
                if !g.terminal {
                    self.set_state(&mut g, AgentSessionState::Error, "send");
                }
                self.log.push(e.to_event(self.transport.phrases()));
                let emptied = self.drop_queue(&mut g);
                self.finish_later(emptied.owed);
                // this message's id is answered; any other has no command left to answer
                let (mine, others): (Vec<_>, Vec<_>) = emptied
                    .ids
                    .into_iter()
                    .partition(|id| Some(id) == own.as_ref());
                self.report_dropped(others);
                answer.dropped.extend(mine);
            }
        }
        Ok(answer)
    }

    /// `agent.turn-started`, bounded: a contributor that does not return within
    /// `Timing::turn_started_limit` is left to finish on its own thread (WARN) and the message
    /// goes on, so a hook can never hold a chat's send (and Stop with it) for good. The contributors
    /// bound their own work by [`api::TURN_STARTED_BUDGET`]; this is the backstop.
    fn announce_turn(&self, turn: u64) {
        let started = Instant::now();
        let (points, args) = (
            self.points.clone(),
            api::TurnStarted {
                root: self.root.clone(),
                chat_id: self.chat_id.clone(),
                turn,
            },
        );
        let running = Arc::clone(&self.hook_running);
        running.fetch_add(1, Ordering::SeqCst);
        let in_time = crate::bounded::run_for(
            "writer-turn-started-hook".into(),
            self.timing.turn_started_limit,
            move || {
                // cleared however the contributors end (a panic included)
                struct Done(Arc<AtomicUsize>);
                impl Drop for Done {
                    fn drop(&mut self) {
                        self.0.fetch_sub(1, Ordering::SeqCst);
                    }
                }
                let _done = Done(running);
                points.emit(&api::TURN_STARTED, &args);
            },
        );
        let ms = started.elapsed().as_millis();
        if in_time {
            self.trace(format_args!(
                "turn-started hook returned in {ms}ms (turn {})",
                turn_in_session(turn)
            ));
        } else {
            log::warn!(
                target: "agent",
                "agent: chat {} turn-started hook did not return within {ms}ms (turn {}); sending anyway",
                id8(&self.chat_id),
                turn_in_session(turn)
            );
        }
    }

    /// A steer: write the message to the CLI now, into the running turn, never held in Writer's
    /// queue. It carries `priority:"now"`: the CLI aborts the running tool or text, ends that turn
    /// and starts this message's turn at once. `message_id` (the UI's card key, a uuid) is the
    /// receipt id: the CLI echoes it, and a steer not echoed within `Timing::steer_ack` is
    /// reported undelivered. With no running turn on a live process it is an ordinary send.
    pub(crate) fn steer(
        self: &Arc<Self>,
        out: Outgoing,
        message_id: &str,
    ) -> Result<HandOff, SpawnError> {
        let Some((gen, uuid)) = self.write_mid_turn(out.clone(), message_id, LineKind::Steer)?
        else {
            return self.send(out);
        };
        self.watch_receipt(gen, &uuid);
        Ok(HandOff::default())
    }

    /// A message sent with Enter while a turn runs: write it to the CLI now as a plain line (no
    /// `priority`), never held in Writer's queue. The CLI injects it after the next tool result of
    /// the running turn, or runs it right after the turn; its echo (`message-received`) says which
    /// and where. `message_id` is the receipt id. Where no turn can take it (idle, starting,
    /// cancelling) it is an ordinary send that keeps the id, so the echo still resolves it.
    pub(crate) fn queue_line(
        self: &Arc<Self>,
        mut out: Outgoing,
        message_id: &str,
    ) -> Result<HandOff, SpawnError> {
        // `unqueue` finds the line by the same id, so it must be one the CLI can echo
        if uuid::Uuid::parse_str(message_id).is_err() {
            return Err(SpawnError::Invalid("the message id must be a uuid".into()));
        }
        out.receipt = Some(message_id.to_string());
        let written = self.write_mid_turn(out.clone(), message_id, LineKind::Queued)?;
        if written.is_none() {
            return self.send(out);
        }
        Ok(HandOff::default())
    }

    /// Writes `out` into the running turn and tracks it until echoed. `None`: nothing was written
    /// (no turn runs on a live process, or it is being stopped); otherwise the process generation
    /// and the receipt id.
    fn write_mid_turn(
        &self,
        mut out: Outgoing,
        message_id: &str,
        kind: LineKind,
    ) -> Result<Option<(Option<u64>, String)>, SpawnError> {
        let mut g = self.inner.lock();
        if g.terminal {
            return Err(SpawnError::Ended);
        }
        if !(g.ready
            && g.turn_active
            && g.closing.is_none()
            && g.state != AgentSessionState::Cancelling)
        {
            return Ok(None);
        }
        let uuid = receipt_id(message_id);
        if kind == LineKind::Queued {
            out.receipt = Some(uuid.clone());
        }
        g.unechoed.push(Unechoed {
            uuid: uuid.clone(),
            out: out.clone(),
            kind,
            watching: kind == LineKind::Steer,
            accepted: false,
        });
        g.inflight.push(out.clone());
        g.last_activity = Instant::now();
        self.transport.send(&Outbound {
            text: &out.text,
            files: &out.files,
            delivery: match kind {
                LineKind::Steer => Delivery::Steer { receipt: &uuid },
                LineKind::Queued => Delivery::Queued { receipt: &uuid },
            },
        });
        Ok(Some((g.live_gen, uuid)))
    }

    /// Takes a queued line back before the backend took it: `true` when it was still waiting and
    /// is gone (the backend never runs it), `false` when it already took it (its receipt is
    /// coming or came). Blocks for the backend's answer. An error means no answer came; the line
    /// stays tracked.
    pub(crate) fn unqueue(&self, message_id: &str) -> Result<bool, SpawnError> {
        let uuid = message_id.to_string();
        {
            let mut g = self.inner.lock();
            if g.terminal {
                return Err(SpawnError::Ended);
            }
            // still in Writer's own queue (no process yet): drop it there
            if let Some(i) = g
                .queue
                .iter()
                .position(|o| o.receipt.as_deref() == Some(uuid.as_str()))
            {
                g.queue.remove(i);
                return Ok(true);
            }
            let waiting = g
                .unechoed
                .iter()
                .any(|u| u.uuid == uuid && u.kind == LineKind::Queued);
            if !waiting || !g.ready {
                return Ok(false);
            }
        }
        match self.transport.unqueue(&uuid, self.timing.unqueue_ack) {
            // a confirmed cancel was already forgotten, in order, through `Message::Unqueued`
            Ok(cancelled) => Ok(cancelled),
            Err(_) => Err(SpawnError::Invalid(
                self.transport.phrases().no_answer.into(),
            )),
        }
    }

    /// Gives up on a written line the CLI never acknowledged: it leaves `inflight`, so no replay
    /// sends what the pane is told is not delivered (`HandOff`). The id the pane knows it by.
    fn withdraw(g: &mut Inner, line: &Unechoed) -> String {
        if let Some(i) = g.inflight.iter().rposition(|o| *o == line.out) {
            g.inflight.remove(i);
        }
        line.uuid.clone()
    }

    /// The report of one withdrawn line with no command to answer.
    fn report_unechoed(&self, g: &mut Inner, line: &Unechoed) {
        self.report_dropped(vec![Self::withdraw(g, line)]);
    }

    /// Withdraws every written line not acknowledged, each taken out of the CLI's queue too (best
    /// effort, no answer awaited). The caller answers or reports the ids.
    fn take_unechoed(&self, g: &mut Inner) -> Vec<String> {
        std::mem::take(&mut g.unechoed)
            .into_iter()
            .map(|u| {
                if g.ready {
                    self.transport.discard(&u.uuid);
                }
                Self::withdraw(g, &u)
            })
            .collect()
    }

    /// Forget every written message (the user's stop, a failed turn): each one, steer or queued
    /// line, is withdrawn and reported (`steer-undelivered`), so the pane marks its card or chip.
    fn forget_unechoed(&self, g: &mut Inner) {
        let ids = self.take_unechoed(g);
        self.report_dropped(ids);
    }

    /// Starts the receipt watchdog of every written message that has none yet.
    fn watch_unwatched(&self, g: &mut Inner) {
        let gen = g.live_gen;
        for u in g.unechoed.iter_mut().filter(|u| !u.watching) {
            u.watching = true;
            self.watch_receipt(gen, &u.uuid);
        }
    }

    /// A thread (the shape of the cancel watchdog) that reports `uuid` undelivered when the CLI
    /// has not echoed it within `Timing::steer_ack`.
    fn watch_receipt(&self, gen: Option<u64>, uuid: &str) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let wait = self.timing.steer_ack;
        let uuid = uuid.to_string();
        self.spawn_helper("agent-steer-ack", move |sp| {
            if sp.sleep(wait) {
                me.receipt_overdue(gen, &uuid);
            }
        });
    }

    /// The receipt time is up: unless it arrived, report it and, when it was what kept the
    /// session working, let the session go idle.
    fn receipt_overdue(&self, gen: Option<u64>, uuid: &str) {
        let mut g = self.inner.lock();
        if g.live_gen != gen {
            return;
        }
        if g.closing.is_some() {
            // its exit settles every line: a restart sends it to the new process, any other end
            // reports it (`settle_exit`)
            return;
        }
        let Some(i) = g.unechoed.iter().position(|u| u.uuid == uuid) else {
            return;
        };
        if g.unechoed[i].accepted {
            // the CLI has it and will run it when its running tool calls end: keep waiting
            // (a stop, a failed turn or the process ending forgets it)
            return;
        }
        let late = g.unechoed.remove(i);
        log::warn!(target: "agent", "agent: a message was not acknowledged by the backend");
        if late.kind == LineKind::Queued && g.ready {
            // it must not run later, behind the chip that is about to send it again
            self.transport.discard(&late.uuid);
        }
        self.report_unechoed(&mut g, &late);
        self.release_hold(&mut g);
    }

    /// Nothing written is waiting for an echo any more: a turn that was held for it is over.
    fn release_hold(&self, g: &mut Inner) {
        if g.unechoed.is_empty() && g.echo_hold {
            self.end_turn(g, None);
        }
    }

    /// The one tail of a turn (its `turn-finished`, or the release of one held for an echo):
    /// idle again, then whatever waited for this moment, a restart first and else the queue.
    /// `finished` is the event to log between the two (none when it was logged at the hold).
    fn end_turn(&self, g: &mut Inner, finished: Option<AgentEvent>) {
        g.echo_hold = false;
        g.turn_active = false;
        g.inflight.clear();
        g.respawns = 0;
        g.cancel_token += 1;
        self.set_state(g, AgentSessionState::Idle, "end_turn");
        if let Some(ev) = finished {
            self.log.push(ev);
        }
        // stale: restart right after the turn (a waiting message is sent after it)
        // (not while a background sub-agent runs or its report turn is still to come)
        // (nor while a card waits: a turn can end with one open, and the reload would dismiss it)
        let stale_restart = g.stale.is_some()
            && config_sync::decide(self.stale_view(g, g.background_open || self.cards_open(g)))
                == Decision::RestartNow;
        if stale_restart {
            g.restart_after_turn = false;
            let why = self.config_why(g);
            self.begin_reload(g, why);
        } else if g.restart_after_turn && !g.background_open && !self.cards_open(g) {
            g.restart_after_turn = false;
            g.closing = Some(Closing::Restart);
            self.terminate(g);
        } else {
            self.flush_queue(g);
        }
    }

    /// "Reload session": replace an idle process by a new one (`--resume`, same argv otherwise) so
    /// it re-reads skills, MCP servers, settings and instruction files. Refused (`Busy`) while a
    /// turn runs, a permission card is open or a process is starting, never queued: a restart
    /// that fires later, behind the user's back, would cut nothing short but would be invisible.
    /// With no process (never started, or ended when idle) there is nothing to stop: the next
    /// message already starts a fresh one, so only the notice is reported.
    pub(crate) fn reload(self: &Arc<Self>) -> Result<ReloadOutcome, SpawnError> {
        let mut g = self.inner.lock();
        if g.terminal {
            return Err(SpawnError::Ended);
        }
        if self.is_busy(&g) {
            return Ok(ReloadOutcome::Busy);
        }
        if g.live_gen.is_none() {
            drop(g);
            self.log.push(AgentEvent::SessionReloaded { reason: None });
            return Ok(ReloadOutcome::Started);
        }
        log::info!(target: "agent", "agent: reloading the session");
        self.begin_reload(&mut g, ReloadWhy::Manual);
        Ok(ReloadOutcome::Started)
    }

    // ----------------------------------------------------------- config change (config_sync)

    /// What [`Self::in_motion`] saw, for the log: a restart decision can be told from it alone.
    fn motion_facts(&self, g: &Inner) -> String {
        format!(
            "turn_active={} turn_starting={} pending={} queue={} spawning={} closing={} background={} cards={} state={:?}",
            g.turn_active,
            g.turn_starting,
            g.pending.len(),
            g.queue.len(),
            g.spawning,
            g.closing.is_some(),
            g.background_open,
            self.cards_open(g),
            g.state
        )
    }

    /// A turn runs, a background sub-agent still works (or the turn that reports it is to come),
    /// a card waits for the user (see [`Self::cards_open`]), a process is starting or being
    /// replaced, or a message waits: a restart must not cut into it. The one fact behind the
    /// manual reload, the config sync and the project move.
    fn is_busy(&self, g: &Inner) -> bool {
        self.in_motion(g) || self.cards_open(g)
    }

    /// What [`Self::is_busy`] holds but Writer's own and features' cards (`cards_open`): a turn, a
    /// sub-agent, a permission card, a start or replacement, a queued message. A new message
    /// starts a turn exactly when this is false: a card of those does not make the chat busy for
    /// it.
    fn in_motion(&self, g: &Inner) -> bool {
        g.turn_active
            || g.turn_starting
            || g.background_open
            || !g.pending.is_empty()
            || g.spawning
            || !g.queue.is_empty()
            || g.closing.is_some()
            || matches!(
                g.state,
                AgentSessionState::Starting
                    | AgentSessionState::Reconnecting
                    | AgentSessionState::Cancelling
            )
    }

    /// A card of Writer's own waits for the user (a request for a secret, the approval of an online
    /// run) or one a feature raised (`agent.cards-open`, the Skills reviews); a permission card
    /// is `pending`, counted by [`Self::in_motion`]. A turn may be over while one waits, so this
    /// is not implied by `turn_active`. Closing the last one lets a deferred restart run.
    fn cards_open(&self, g: &Inner) -> bool {
        g.secret_open.is_some()
            || g.run_open.is_some()
            || self
                .points
                .ask(&api::CARDS_OPEN, &self.cards_ask())
                .unwrap_or(false)
    }

    /// The setting is on and the backend needs the restart (`RoleAdapter::restart_on_config_change`).
    fn restarts_on_config(&self, g: &Inner) -> bool {
        g.launch.settings.auto_reload && g.launch.restart_on_config_change
    }

    fn stale_view(&self, g: &Inner, busy: bool) -> StaleView {
        StaleView {
            auto_reload: g.launch.settings.auto_reload,
            backend_restarts: g.launch.restart_on_config_change,
            live: g.live_gen.is_some(),
            busy,
        }
    }

    fn config_why(&self, g: &Inner) -> ReloadWhy {
        g.stale
            .as_ref()
            .map_or(ReloadWhy::Manual, |r| ReloadWhy::Config(r.describe()))
    }

    /// Stops the connection so that the restart path starts a fresh one (`--resume`, same argv).
    fn begin_reload(&self, g: &mut Inner, why: ReloadWhy) {
        self.trace(format_args!(
            "reload: why={} {}",
            match &why {
                ReloadWhy::Manual => "manual",
                ReloadWhy::Config(_) => "config",
            },
            self.motion_facts(g)
        ));
        g.reload_pending = Some(why);
        g.closing = Some(Closing::Restart);
        self.stop(g, |t| t.reload());
    }

    #[cfg(test)]
    pub(crate) fn set_restart_on_config_change_for_test(&self, on: bool) {
        self.inner.lock().launch.restart_on_config_change = on;
    }

    /// A watched file changed: `true` when this chat's process is now stale (the worker then
    /// arms the debounce). Nothing for a chat without a process, with the setting off, or on a
    /// backend that reloads itself.
    pub(crate) fn config_changed(&self, reason: Reason) -> bool {
        let mut g = self.inner.lock();
        if g.terminal || g.live_gen.is_none() || !self.restarts_on_config(&g) {
            return false;
        }
        if g.stale.is_none() {
            g.stale = Some(reason);
        }
        true
    }

    /// Writer's in-process server listed its tools to the live process (tests wait on the
    /// handshake of a new process with it).
    #[cfg(test)]
    pub(crate) fn server_listed(&self) -> bool {
        self.inner.lock().writer_tools.is_some()
    }

    /// The reason the chat is stale for, if it is (tests wait on it instead of on the clock).
    #[cfg(test)]
    pub(crate) fn stale_reason(&self) -> Option<Reason> {
        self.inner.lock().stale.clone()
    }

    /// The change burst is over: apply [`config_sync::decide`]. Busy chats (a turn, a waiting
    /// card) are left stale; the end of the turn restarts them (`end_turn`), and the answer of a
    /// card on an idle chat is followed by a message (`resume_with_notes`) that restarts first
    /// (`send`).
    pub(crate) fn settle(&self) {
        let mut g = self.inner.lock();
        if g.stale.is_none() || g.terminal {
            return;
        }
        match config_sync::decide(self.stale_view(&g, self.is_busy(&g))) {
            Decision::RestartNow => {
                self.trace(format_args!(
                    "config changed, restarting the idle process ({})",
                    self.motion_facts(&g)
                ));
                let why = self.config_why(&g);
                self.begin_reload(&mut g, why);
            }
            Decision::AfterTurn => self.trace(format_args!(
                "config changed, restart waits for the turn ({})",
                self.motion_facts(&g)
            )),
            Decision::Ignore | Decision::Forget => g.stale = None,
        }
    }

    /// What the MCP re-check asks, `None` when there is no process (or the chat ended): the chat's
    /// backend lists its own servers (`BackendOps::mcp_list`), in the chat's own folder.
    pub(crate) fn probe_target(&self) -> Option<RecheckTarget> {
        let (program, injected_env) = {
            let g = self.inner.lock();
            if g.terminal || g.live_gen.is_none() {
                return None;
            }
            (g.launch.program.clone()?, g.launch.injected_env.clone())
        };
        Some(RecheckTarget {
            backend: Arc::clone(&self.backend),
            program,
            cwd: self.cwd.clone(),
            root: self.root.clone(),
            label: self.label.clone(),
            injected_env,
        })
    }

    /// The result of an MCP re-check. A server that was failing and connects now makes the chat
    /// stale (once per server and chat), reason "MCP server <name> connected".
    pub(crate) fn mcp_checked(&self, probed: &[McpServerStatus]) -> McpWatch {
        let mut g = self.inner.lock();
        if g.terminal || g.live_gen.is_none() || !self.restarts_on_config(&g) {
            return McpWatch::Stop;
        }
        let (others, seen) = self.listed_servers(&g, probed);
        if let Some(shared) = self.shared.upgrade() {
            shared.mcp.observe(self.backend.id, &self.root, &seen);
        }
        // a re-check that lists Writer's server settles the route, as `init` did (a pending server
        // that came up closes the shell route; one that failed after all opens it). Not for one
        // served in-process: a re-check never lists it (ADR 2026-12-15, K3b), so a `writer` there
        // is another server, and the handshake alone speaks for Writer's
        if !g.launch.mcp.as_ref().is_some_and(|w| w.in_band()) {
            if let Some(notice) = self.settle_route(&mut g, probed, false) {
                self.log.push(notice);
            }
        }
        let check = config_sync::check(&g.mcp_failing, &others);
        g.mcp_failing = check.still_failing;
        let fresh = check
            .recovered
            .into_iter()
            .find(|n| !g.mcp_restarted.contains(n));
        if let Some(name) = fresh {
            g.mcp_restarted.insert(name.clone());
            if g.stale.is_none() {
                g.stale = Some(Reason::McpServer(name));
            }
            return McpWatch::Recovered;
        }
        if g.mcp_failing.is_empty() {
            McpWatch::Stop
        } else {
            McpWatch::Keep
        }
    }

    /// Stop. `HandOff::stopped`: it found a turn to stop (running, announced, or starting: the
    /// pane hears the turn end); not set: nothing to stop, so the caller (the pane) settles its
    /// own "Stopping". `HandOff::dropped`: the messages Writer held and will never write.
    pub(crate) fn cancel(self: &Arc<Self>) -> HandOff {
        // Stop stops everything: the runs of this turn and any late run still going
        self.stop_turn_runs();
        // Stop ends every card: a feature's first, so the end of its wait finds it gone
        self.points.emit(&api::CARDS_STOPPED, &self.cards_ask());
        let mut g = self.inner.lock();
        self.close_own_cards(&mut g, crate::ipc::STOPPED_TEXT);
        // a feature's card whose call went away before has no wait to end: it is said here
        for card_id in self.log.stop_cards() {
            self.log.push(AgentEvent::CardWaiting {
                card_id,
                waiting: false,
                command: None,
                tool_call_id: None,
            });
        }
        g.stops += 1;
        let queued = g.queue.len();
        let Emptied { ids, owed } = self.drop_queue(&mut g);
        let announced = owed.is_some();
        self.finish_later(owed);
        self.forget_unechoed(&mut g);
        let answer = |stopped| HandOff {
            stopped,
            dropped: ids,
        };
        self.trace(format_args!(
            "stop: turn_active={} turn_starting={} pending={} queued={queued} announced={announced} live={} state={:?}",
            g.turn_active,
            g.turn_starting,
            g.pending.len(),
            g.live_gen.is_some(),
            g.state
        ));
        if g.live_gen.is_none() || (!g.turn_active && g.pending.is_empty()) {
            // nothing runs to interrupt. A turn the pane may show all the same (announced, its
            // hook still running, or a start or a stop in progress) is over: the pane hears it and
            // leaves "Stopping…". With none, nothing is said: a turn that never ran is not marked
            // interrupted in the transcript or the note.
            let shown = announced
                || g.turn_starting
                || matches!(
                    g.state,
                    AgentSessionState::Starting
                        | AgentSessionState::Reconnecting
                        | AgentSessionState::Cancelling
                );
            g.turn_active = false;
            if g.background_open || !shown {
                // a background sub-agent still runs, or no turn was shown: the pane keeps what it has
                // no event for the pane and no interrupt: nothing was stopped
                return answer(false);
            }
            if !g.terminal {
                self.set_state(&mut g, AgentSessionState::Idle, "cancel");
            }
            let turn_id = self.changes.open_turn_id(&self.chat_id);
            self.log.push(AgentEvent::TurnFinished {
                reason: TurnFinishReason::Interrupted,
                duration_ms: 0,
                api_duration_ms: None,
                num_turns: None,
                is_error: false,
                result: None,
                session_id: Some(g.session_id.clone()),
                errors: Vec::new(),
                turn_id,
            });
            return answer(true);
        }
        self.set_state(&mut g, AgentSessionState::Cancelling, "cancel");
        self.transport.interrupt();
        let (token, gen) = (g.cancel_token, g.live_gen);
        drop(g);
        let me = Arc::clone(self);
        let grace = self.timing.cancel_grace;
        self.spawn_helper("agent-cancel", move |sp| {
            if !sp.sleep(grace) {
                return;
            }
            let mut g = me.inner.lock();
            if g.live_gen == gen && g.cancel_token == token && g.turn_active {
                log::warn!(target: "agent", "agent: no turn-finished after the interrupt, killing the process");
                g.closing = Some(Closing::Killed);
                me.signal(&g, Close::Kill);
            }
        });
        answer(true)
    }

    /// The rules Writer keeps for this project (`kept_rules`), `None` on the desktop. Reads the store
    /// and what it decides reads the disk, so not under the session's lock.
    fn kept_rules(&self) -> Option<KeptRules<'_>> {
        let mode = self.inner.lock().launch.settings.permission_mode;
        let approvals = self.ports.approvals();
        let tools = self.backend.tools();
        KeptRules::of(&*approvals, tools, &self.root, &self.cwd, mode)
    }

    /// The requests of `events` that those rules answer.
    fn covered_by_kept_rules(&self, events: &[AgentEvent]) -> HashSet<String> {
        let tools = self.backend.tools();
        let mut asks = events
            .iter()
            .filter_map(|ev| match ev {
                AgentEvent::PermissionRequest {
                    request_id,
                    tool,
                    input,
                    suggestions,
                    ..
                } if !tools.is_shell(tool) => Some((
                    request_id,
                    Request {
                        tool,
                        input,
                        suggestions,
                    },
                )),
                _ => None,
            })
            .peekable();
        let Some(kept) = asks.peek().is_some().then(|| self.kept_rules()).flatten() else {
            return HashSet::new();
        };
        asks.filter(|(_, ask)| kept.answers(ask))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// A rule was saved: the requests that were open already and that it answers are answered too.
    fn answer_covered(&self) {
        let open: Vec<(String, String, Value, Vec<Value>)> = {
            let g = self.inner.lock();
            let asks = g.pending.iter();
            asks.filter(|(_, p)| !p.shell && p.question.is_none())
                .map(|(id, p)| {
                    let (input, suggestions) = (p.input.clone(), p.suggestions.clone());
                    (id.clone(), p.tool.clone(), input, suggestions)
                })
                .collect()
        };
        let Some(kept) = (!open.is_empty()).then(|| self.kept_rules()).flatten() else {
            return;
        };
        for (id, tool, input, suggestions) in &open {
            let ask = Request {
                tool,
                input,
                suggestions,
            };
            if kept.answers(&ask) {
                // one that ended or was answered meanwhile is over: nothing is left to do
                let _ = self.permission(id, PermissionDecision::Allow, None, None, None);
            }
        }
    }

    /// The lasting answers a card of this chat offers for a request.
    pub(crate) fn offered(&self, ask: &Request<'_>) -> Offered {
        let tools = self.backend.tools();
        match self.kept_rules() {
            Some(kept) => kept.offered(ask),
            None => permission_update::offered(ask.suggestions, &|t| tools.is_shell(t)),
        }
    }

    pub(crate) fn permission(
        &self,
        request_id: &str,
        decision: PermissionDecision,
        persist: Option<PermissionPersist>,
        rules: Option<Vec<String>>,
        message: Option<String>,
    ) -> Result<(), String> {
        // on a server every tool's "Always allow" is Writer's own, not the shell's alone
        let keeps_all = persist == Some(PermissionPersist::Project)
            && self.ports.approvals().tool_rules(&self.cwd).is_some();
        let mut g = self.inner.lock();
        if g.live_gen.is_none() {
            return Err("this chat has no running process".into());
        }
        if g.pending
            .get(request_id)
            .is_some_and(|p| p.question.is_some())
        {
            return Err("this request is a question; answer it with the question command".into());
        }
        let Some(pending) = g.pending.get(request_id) else {
            return Err("unknown or already resolved permission request".into());
        };
        let perms = updated_permissions(&pending.suggestions, persist, rules.as_deref());
        if decision == PermissionDecision::Allow && rules.is_some() && perms.is_empty() {
            // the request stays open: the card can answer again
            return Err("none of the chosen rules was offered for this request".into());
        }
        // "Always allow" and "For this chat" of a shell command are Writer's own rules on every
        // backend (ADR 2026-12-02, point 3): kept in Writer's store (per project) or in the chat's
        // memory, matched by Writer's one matcher, the command answered once. Neither Claude's
        // settings file, nor its session rules, nor OpenCode's saved rules hold them, and a later
        // call still meets the gate first. The store is written outside the lock; one that cannot
        // be written leaves the card open. On a server the same holds for the "Always allow" of every
        // other tool: what the backend would keep it in is a file its agents can write.
        let shell = pending.shell;
        let own_rule = decision == PermissionDecision::Allow
            && match persist {
                Some(PermissionPersist::Project) => shell || keeps_all,
                Some(PermissionPersist::Session) => shell,
                _ => false,
            };
        if own_rule && !shell {
            let tools = self.backend.tools();
            let saved = tool_rules(&perms, &|t| tools.is_shell(t));
            drop(g);
            self.ports
                .approvals()
                .allow_tools(&self.cwd, &saved)
                .map_err(approval_error("always", &saved))?;
            log::info!(target: "agent", "agent: saved {} tool rule(s) for a project", saved.len());
            g = self.live_request(request_id)?;
        } else if own_rule {
            let tools = self.backend.tools();
            // only rules of the shell tool (a suggestion may carry another's)
            let saved: Vec<String> = allow_rules(&perms)
                .into_iter()
                .filter(|r| {
                    tools.is_shell(&r.action) && !super::bash_rules::is_writer_rule(&r.resource)
                })
                .map(|r| r.resource)
                .collect();
            drop(g);
            // confirmed in the native dialog (a plugin can reach this command), then kept
            if !saved.is_empty() {
                let approvals = self.ports.approvals();
                if persist == Some(PermissionPersist::Session) {
                    approvals
                        .confirm_shell_chat(&saved)
                        .map_err(approval_error("chat", &saved))?;
                } else {
                    approvals
                        .allow_shell(&self.cwd, &saved)
                        .map_err(approval_error("always", &saved))?;
                    log::info!(target: "agent", "agent: saved {} shell rule(s) for a project", saved.len());
                }
            }
            g = self.live_request(request_id)?;
            if persist == Some(PermissionPersist::Session) {
                let mut added = false;
                for rule in saved {
                    let known = g
                        .chat_allows
                        .iter()
                        .any(|a| matches!(&a.kind, AllowKind::Shell(r) if *r == rule));
                    if !known {
                        g.chat_allows.push(ChatAllow {
                            id: uuid::Uuid::new_v4().to_string(),
                            kind: AllowKind::Shell(rule),
                        });
                        added = true;
                    }
                }
                if added {
                    self.push_allowances(&g);
                }
            }
        }
        let (persist, rules) = if own_rule {
            (None, None)
        } else {
            (persist, rules)
        };
        let p = g.pending.remove(request_id).expect("checked above");
        let (reply, resolution) = match decision {
            PermissionDecision::Allow => (
                PermissionReply::Allow {
                    input: &p.input,
                    persist,
                    rules: rules.as_deref(),
                    suggestions: &p.suggestions,
                },
                PermissionResolution::Allowed,
            ),
            PermissionDecision::Deny => (
                PermissionReply::Deny {
                    message: message
                        .as_deref()
                        .map(str::trim)
                        .filter(|m| !m.is_empty())
                        .unwrap_or(DENY_MESSAGE),
                },
                PermissionResolution::Denied,
            ),
        };
        g.last_activity = Instant::now();
        if let (PermissionResolution::Allowed, Some(call)) = (resolution, &p.command_call) {
            // the command runs from now
            let by = g.subs.author_of(Some(call));
            self.changes.command_started(
                &self.chat_id,
                &self.root,
                call,
                by.as_ref(),
                Instant::now(),
            );
        }
        self.transport.answer_permission(request_id, reply);
        self.log.push(AgentEvent::PermissionResolved {
            request_id: request_id.to_string(),
            resolution,
        });
        if g.pending.is_empty() && g.state == AgentSessionState::AwaitingPermission {
            self.set_state(&mut g, AgentSessionState::Running, "permission");
        }
        drop(g);
        if own_rule && !shell {
            self.answer_covered();
        }
        Ok(())
    }

    /// The session with the request `request_id` still open, after its rule was saved off the lock.
    fn live_request(&self, request_id: &str) -> Result<StateGuard<'_>, String> {
        let g = self.inner.lock();
        if g.live_gen.is_none() {
            return Err("this chat has no running process".into());
        }
        if !g.pending.contains_key(request_id) {
            return Err("unknown or already resolved permission request".into());
        }
        Ok(g)
    }

    /// Answers an open question card: `answers` `None` declines it. The reply is the transport's
    /// (the backend's shape), the card's end is the `question-resolved` event.
    pub(crate) fn answer_question(
        &self,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), String> {
        let mut g = self.inner.lock();
        if g.live_gen.is_none() {
            return Err("this chat has no running process".into());
        }
        let Some(q) = g
            .pending
            .get(request_id)
            .and_then(|p| p.question.as_ref())
            .map(|q| q.tool_call_id.clone())
        else {
            return Err("unknown or already resolved question".into());
        };
        if !self
            .transport
            .answer_question(request_id, answers.as_deref())
        {
            return Err("unknown or already resolved question".into());
        }
        g.pending.remove(request_id);
        g.last_activity = Instant::now();
        let skipped = answers.is_none();
        self.log.push(AgentEvent::QuestionResolved {
            request_id: request_id.to_string(),
            tool_call_id: q,
            resolution: if skipped {
                QuestionResolution::Skipped
            } else {
                QuestionResolution::Answered
            },
            answers: answers.unwrap_or_default(),
        });
        if g.pending.is_empty() && g.state == AgentSessionState::AwaitingPermission {
            self.set_state(&mut g, AgentSessionState::Running, "answer_question");
        }
        Ok(())
    }

    /// The agent asks the user to store secrets (one card, one row each). At most one request is
    /// open: a new one replaces the old (which resolves as declined). Refused when the chat has no
    /// live process, so a request for a gone chat opens nothing, and when the request is empty or
    /// repeats a name. A card takes one slot of each limit, whatever its rows. Returns the
    /// request's id.
    pub(crate) fn ask_secrets(&self, rows: &[SecretRow]) -> Result<(String, CardWaiter), String> {
        let mut g = self.inner.lock();
        if g.terminal || g.live_gen.is_none() {
            let why = if g.terminal {
                "the chat is closed"
            } else {
                "the chat has no live process"
            };
            return Err(crate::ipc::no_running_agent(why));
        }
        if rows.is_empty() {
            return Err("no secret named".into());
        }
        // the same request again while its card is open (the agent repeats it, or two calls ask
        // at once): it waits on that card and takes no slot of the limits, as a repeated approval
        // of a run keeps one card
        let asked = asked_key(rows);
        if let Some(open) = g
            .secret_open
            .as_ref()
            .filter(|o| o.asked == asked)
            .map(|o| o.request_id.clone())
        {
            let waiter = self.register_wait(&mut g, &open, None, None);
            return Ok((open, waiter));
        }
        // limits first: a refused request opens nothing and replaces nothing
        g.take_secret_prompt()?;
        if let Some(old) = g.secret_open.take() {
            self.settle_card(&mut g, &old.request_id, &replaced());
            self.log.push(AgentEvent::SecretResolved {
                request_id: old.request_id,
                outcome: SecretOutcome::Declined,
            });
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        g.secret_open = Some(OpenSecret {
            request_id: request_id.clone(),
            rows: rows
                .iter()
                .map(|r| OpenRow {
                    name: r.name.clone(),
                    stored: false,
                    update: r.update,
                })
                .collect(),
            asked,
        });
        log::info!(target: "agent", "agent: asked the user for {} secret(s)", rows.len());
        self.log.push(AgentEvent::SecretRequest {
            request_id: request_id.clone(),
            secrets: rows.to_vec(),
        });
        let waiter = self.register_wait(&mut g, &request_id, None, None);
        Ok((request_id, waiter))
    }

    /// Writer's own approval of an online run that uses `names` (none: an online run with no secret), for the call whose script and
    /// arguments hash to `digest`. `Ok(true)`: the call may have the values now (a one-shot ticket
    /// for exactly this call was consumed; no standing approval covers a run that names a secret). `Ok(false)`: a card is open (or was just opened) and the call must wait;
    /// no value is handed over. Decided here, in the app: the backend's permission mode is never
    /// consulted, so no mode can skip it. Refused when the chat has no live agent.
    #[cfg(test)]
    pub(crate) fn approve_run(
        &self,
        names: &[String],
        digest: &str,
        input: Value,
    ) -> Result<bool, String> {
        self.approve_run_for(crate::ipc::ToolRoute::Agent, names, digest, input)
    }

    /// [`Session::approve_run`] for a call that came by `route`. No standing approval covers a run
    /// that names a secret, on any route; `route` is a second guard (ADR 2026-12-02, D4: the
    /// shell's key is readable by every process of the agent) and tells the card where the call
    /// came from. A one-shot ticket for this exact call still counts.
    #[cfg(test)]
    pub(crate) fn approve_run_for(
        &self,
        route: crate::ipc::ToolRoute,
        names: &[String],
        digest: &str,
        input: Value,
    ) -> Result<bool, String> {
        self.approve_run_at(route, names, digest, input, Instant::now())
    }

    #[cfg(test)]
    pub(crate) fn approve_run_at(
        &self,
        route: crate::ipc::ToolRoute,
        names: &[String],
        digest: &str,
        input: Value,
        now: Instant,
    ) -> Result<bool, String> {
        self.approve_run_call(route, names, &[], true, digest, input, None, now)
            .map(|a| matches!(a, Approval::Granted { .. }))
    }

    /// [`Session::approve_run_at`] for a call whose tool call id the route knows (`tool_call`):
    /// granted, or a wait on the card (made in the same step as the card, or found open for this
    /// same call: ADR 2026-12-02, addendum D8).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn approve_run_call(
        &self,
        route: crate::ipc::ToolRoute,
        names: &[String],
        folders: &[Folder],
        online: bool,
        digest: &str,
        input: Value,
        tool_call: Option<String>,
        now: Instant,
    ) -> Result<Approval, String> {
        self.approve_run_as(
            route,
            names,
            folders,
            online,
            digest,
            input,
            tool_call,
            now,
            false,
            grants::InfoRows::default(),
        )
    }

    /// [`Session::approve_run_call`] for the call that owns the approval it waited for (`owner`:
    /// its second pass or its continuation): only it may spend a ticket a waiting call took.
    /// `info`: what the run is also given (decided 2026-12-17: this chat's saved tool results, its
    /// temp folder): a card shows each as one fixed row, never part of what is approved or
    /// remembered.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn approve_run_as(
        &self,
        route: crate::ipc::ToolRoute,
        names: &[String],
        folders: &[Folder],
        online: bool,
        digest: &str,
        input: Value,
        tool_call: Option<String>,
        now: Instant,
        owner: bool,
        info: grants::InfoRows,
    ) -> Result<Approval, String> {
        // a chat that is not live is refused before any approval is looked at: a remembered
        // "Always allow" never lets a dead session's call through
        if !self.is_live() {
            return Err(crate::ipc::no_running_agent("the chat is not live"));
        }
        // A run that names a secret is allowed once at a time: no "Always allow" covers it (only a
        // skill's script, bound to its hash, is allowed for good: `skill_run`), whatever the store
        // holds, and none covers the shell route. The store itself refuses to say yes for a name.
        // (nor one that reads folders of the home folder: those are allowed once, or for this chat)
        if route == crate::ipc::ToolRoute::Agent
            && names.is_empty()
            && folders.is_empty()
            && self.ports.approvals().approved(&self.cwd, names)
        {
            return Ok(Approval::Granted {
                read_only: vec![],
                sockets: vec![],
            });
        }
        let key = run_key(names, digest);
        let mut g = self.inner.lock();
        if g.terminal || g.live_gen.is_none() {
            let why = if g.terminal {
                "the chat is closed"
            } else {
                "the chat has no live process"
            };
            return Err(crate::ipc::no_running_agent(why));
        }
        if !owner
            && g.tickets
                .iter()
                .any(|t| t.key == key && t.held && t.expires > now)
        {
            return Ok(Approval::Held);
        }
        if let Some((read_only, sockets)) = take_ticket(&mut g.tickets, &key, now) {
            return Ok(Approval::Granted { read_only, sockets });
        }
        // "Allow for this chat" (addendum D7): exactly this set of secrets, any code, either route.
        // The project's grants and the values were checked by the caller before this, every run.
        let sorted = sorted_names(names);
        let shown = sorted_folders(folders);
        let allowed = approved_folders(folders);
        let covering = (!sorted.is_empty() || !allowed.is_empty())
            .then(|| {
                g.chat_allows
                    .iter()
                    .find_map(|a| a.covers(&sorted, &allowed, online))
                    .map(|r| (r.read_only.clone(), r.sockets.clone()))
            })
            .flatten();
        if let Some((read_only, sockets)) = covering {
            self.log.push(AgentEvent::SecretRunCovered {
                secrets: sorted,
                tool_call_id: tool_call,
            });
            return Ok(Approval::Granted { read_only, sockets });
        }
        let same = g
            .run_open
            .as_ref()
            .filter(|o| run_key(&o.names, &o.digest) == key)
            .map(|o| o.request_id.clone());
        if let Some(open) = same {
            // the same call again while its card is open: it waits on that card too
            return Ok(Approval::Waiting(
                self.register_wait(&mut g, &open, None, tool_call),
            ));
        }
        if let Some(old) = g.run_open.take() {
            self.settle_card(&mut g, &old.request_id, &replaced());
            self.log.push(AgentEvent::SecretResolved {
                request_id: old.request_id,
                outcome: SecretOutcome::Declined,
            });
        }
        let request_id = uuid::Uuid::new_v4().to_string();
        g.run_open = Some(OpenRun {
            request_id: request_id.clone(),
            names: names.to_vec(),
            folders: shown.clone(),
            online,
            digest: digest.to_string(),
            via_shell: route == crate::ipc::ToolRoute::Shell,
        });
        log::info!(target: "agent", "agent: asked the user to approve a run with {} secret(s)", names.len());
        // the information rows are shown, never kept with the request: no answer remembers them
        let mut shown = shown;
        shown.extend(info.rows());
        self.log.push(AgentEvent::SecretRunRequest {
            request_id: request_id.clone(),
            secrets: names.to_vec(),
            folders: shown,
            online,
            input,
            via_shell: route == crate::ipc::ToolRoute::Shell,
        });
        Ok(Approval::Waiting(self.register_wait(
            &mut g,
            &request_id,
            None,
            tool_call,
        )))
    }

    /// The user's answer to the open run approval. "Allow once" mints the one-shot ticket (this
    /// chat, this secret set, this call's digest, ten minutes); "Deny" mints nothing. The agent
    /// hears the answer as a short line with its next message.
    pub(crate) fn answer_secret_run(
        &self,
        request_id: &str,
        answer: SecretRunAnswer,
        read_only: &[String],
    ) -> Result<(), String> {
        let (names, folders, online, digest, via_shell) = {
            let g = self.inner.lock();
            let open = g
                .run_open
                .as_ref()
                .filter(|o| o.request_id == request_id)
                .ok_or_else(|| "unknown or already answered request".to_string())?;
            (
                open.names.clone(),
                open.folders.clone(),
                open.online,
                open.digest.clone(),
                open.via_shell,
            )
        };
        // what the user made read-only: only rows of this request that asked to write
        let read_only = grants::chosen_read_only(&folders, read_only);
        // the folders that have sockets allowed now, read after the native dialog of "Allow
        // sockets" (so Allow sockets then Allow is one card): what this approval covers
        let sockets = grants::sockets_among(&self.ports.approvals().folder_choices(), &folders);
        // "Always allow" is for a run that names no secret, on the agent's own route: the project's
        // approval goes to the secrets store, outside the session lock; a store that cannot be
        // written leaves the card open and remembers nothing
        if answer == SecretRunAnswer::ForChat {
            if names.is_empty() && folders.is_empty() {
                return Err(
                    "only a run that names secrets or folders can be allowed for this chat".into(),
                );
            }
            // confirmed in the native dialog (a plugin can reach the command): declined, the card
            // stays open and no allowance is made
            self.ports
                .approvals()
                .approve_for_chat(
                    &sorted_names(&names),
                    &grants::with_sockets(&grants::with_read_only(&folders, &read_only), &sockets),
                    online,
                )
                .map_err(approval_error("chat", &names))?;
        }
        if answer == SecretRunAnswer::Always {
            if !names.is_empty() || !folders.is_empty() || via_shell {
                return Err("this run cannot be allowed for good".into());
            }
            self.ports
                .approvals()
                .approve(&self.cwd, &names)
                .map_err(approval_error("always", &names))?;
            log::info!(target: "agent", "agent: approved online runs without secrets for a project");
        }
        let mut g = self.inner.lock();
        if g.run_open.take_if(|o| o.request_id == request_id).is_none() {
            return Err("unknown or already answered request".into());
        }
        let outcome = match answer {
            SecretRunAnswer::Once | SecretRunAnswer::Always => {
                g.tickets.push(Ticket {
                    key: run_key(&names, &digest),
                    expires: Instant::now() + TICKET_TTL,
                    read_only: read_only.clone(),
                    sockets: sockets.clone(),
                    held: true,
                });
                SecretOutcome::Approved
            }
            SecretRunAnswer::ForChat => {
                let sorted = sorted_names(&names);
                let allowed = approved_folders(&folders);
                // the same request allowed again keeps its allowance, with the latest choice of modes
                let same = g.chat_allows.iter_mut().find_map(|a| match &mut a.kind {
                    AllowKind::Run(r)
                        if r.names == sorted && r.folders == allowed && r.online == online =>
                    {
                        Some(r)
                    }
                    _ => None,
                });
                match same {
                    Some(r) if r.read_only == read_only && r.sockets == sockets => {}
                    Some(r) => {
                        r.read_only = read_only.clone();
                        r.sockets = sockets.clone();
                        self.push_allowances(&g);
                    }
                    None => {
                        g.chat_allows.push(ChatAllow {
                            id: uuid::Uuid::new_v4().to_string(),
                            kind: AllowKind::Run(RunAllow {
                                names: sorted,
                                folders: allowed,
                                read_only: read_only.clone(),
                                sockets: sockets.clone(),
                                online,
                            }),
                        });
                        self.push_allowances(&g);
                    }
                }
                log::info!(target: "agent", "agent: allowed a run's {} secret(s) and {} folder(s) for this chat", names.len(), folders.len());
                SecretOutcome::Approved
            }
            SecretRunAnswer::Deny => SecretOutcome::Denied,
        };
        let note = match answer {
            SecretRunAnswer::ForChat => CardNote::RunForChat {
                secrets: sorted_names(&names),
                folders: crate::pysandbox::grants::keys(&grants::with_read_only(
                    &folders, &read_only,
                )),
            },
            _ => CardNote::Run {
                with_secrets: !names.is_empty(),
                outcome: if outcome == SecretOutcome::Denied {
                    ReviewOutcome::Denied
                } else {
                    ReviewOutcome::Approved
                },
            },
        };
        // a call waiting on the card takes the answer (and does the run in the same call); none
        // waits, the agent is told with its next message
        let taken = self.answered(&mut g, request_id, &note);
        if !taken {
            // nobody waits: the agent's own retry spends the ticket
            let key = run_key(&names, &digest);
            for t in g.tickets.iter_mut().filter(|t| t.key == key) {
                t.held = false;
            }
        }
        self.log.push(AgentEvent::SecretResolved {
            request_id: request_id.to_string(),
            outcome,
        });
        Ok(())
    }

    /// "Allow for this chat" of a skill (ADR 2026-12-09): the chat holds `run`, the record of the
    /// approval, by the skill's `key`, in memory until the chat ends. The skill's earlier allowance
    /// is replaced (a changed skill is another approval). `false` when the chat is not live.
    pub(crate) fn allow_skill_for_chat(
        &self,
        key: &str,
        run: &crate::plugin_secrets::SkillRun,
    ) -> bool {
        let mut g = self.inner.lock();
        if g.terminal || g.live_gen.is_none() {
            return false;
        }
        g.chat_allows
            .retain(|a| !matches!(&a.kind, AllowKind::Skill(k) if k.key == key));
        g.chat_allows.push(ChatAllow {
            id: uuid::Uuid::new_v4().to_string(),
            kind: AllowKind::Skill(SkillAllow {
                key: key.to_string(),
                run: run.clone(),
            }),
        });
        self.push_allowances(&g);
        log::info!(target: "agent", "agent: allowed a skill's run for this chat");
        true
    }

    /// "Keep these changes?" answered for this chat: the allowance at `key` gets `data_writes`, only
    /// while it is still `approving` (`SkillRun::add_data_writes`); none is ever inserted.
    pub(crate) fn keep_skill_data_for_chat(
        &self,
        key: &str,
        approving: &crate::plugin_secrets::SkillRun,
    ) -> bool {
        let mut g = self.inner.lock();
        let set = g.chat_allows.iter_mut().any(|a| match &mut a.kind {
            AllowKind::Skill(k) if k.key == key => k.run.add_data_writes(approving),
            _ => false,
        });
        if set {
            self.push_allowances(&g);
        }
        set
    }

    /// Drops the chat's allowances of skills that `gone` names (a skill switched off, deleted or
    /// moved: its allowance ends with it, like the keychain's entry). The line is told when any went.
    pub(crate) fn revoke_skill_allowances(
        &self,
        gone: &dyn Fn(&crate::plugin_secrets::SkillRun) -> bool,
    ) {
        let mut g = self.inner.lock();
        let before = g.chat_allows.len();
        g.chat_allows
            .retain(|a| !matches!(&a.kind, AllowKind::Skill(k) if gone(&k.run)));
        if g.chat_allows.len() != before {
            self.push_allowances(&g);
        }
    }

    /// The record this chat holds for the skill at `key`, if the user allowed it for the chat.
    pub(crate) fn skill_chat_allowance(
        &self,
        key: &str,
    ) -> Option<crate::plugin_secrets::SkillRun> {
        self.inner
            .lock()
            .chat_allows
            .iter()
            .find_map(|a| match &a.kind {
                AllowKind::Skill(k) if k.key == key => Some(k.run.clone()),
                _ => None,
            })
    }

    /// The user's Stop on an allowance line (addendum D7): the next run that names those secrets
    /// asks again. An unknown id (already stopped, or the chat ended) is an error.
    pub(crate) fn revoke_chat_allow(&self, allow_id: &str) -> Result<(), String> {
        let mut g = self.inner.lock();
        let before = g.chat_allows.len();
        g.chat_allows.retain(|a| a.id != allow_id);
        if g.chat_allows.len() == before {
            return Err("unknown or already stopped allowance".into());
        }
        self.push_allowances(&g);
        Ok(())
    }

    /// Does a turn run right now? What the routing of a shared server's requests reads.
    pub(crate) fn turn_running(&self) -> bool {
        self.inner.lock().turn_active
    }

    /// Does the backend run one server for every chat of a vault (so a request carries no chat id)?
    pub(crate) fn shares_server(&self) -> bool {
        !self.backend.mcp().server_per_chat()
    }

    pub(crate) fn root_dir(&self) -> &std::path::Path {
        &self.root
    }

    /// The name of a row of the open request `request_id` that is not stored yet: what the card
    /// saves under (never a name the card sends that the request did not ask for).
    pub(crate) fn open_secret_row(&self, request_id: &str, name: &str) -> Result<String, String> {
        self.inner
            .lock()
            .secret_open
            .as_ref()
            .filter(|o| o.request_id == request_id)
            .and_then(|o| o.rows.iter().find(|r| r.name == name && !r.stored))
            .map(|r| r.name.clone())
            .ok_or_else(|| "unknown or already answered request".to_string())
    }

    /// The name of an open row that "Grant" may answer: a row asking for an existing secret to
    /// be granted. An update row is for a secret the agent is already granted in this project,
    /// so it offers only Replace…; refusing here keeps a command call from granting one.
    pub(crate) fn grantable_secret_row(
        &self,
        request_id: &str,
        name: &str,
    ) -> Result<String, String> {
        let g = self.inner.lock();
        let Some(open) = g
            .secret_open
            .as_ref()
            .filter(|o| o.request_id == request_id)
        else {
            return Err("unknown or already answered request".into());
        };
        let Some(row) = open.rows.iter().find(|r| r.name == name && !r.stored) else {
            return Err("unknown or already answered request".into());
        };
        if row.update {
            return Err(format!(
                "{name} is already granted to the agent in this project: it can only be replaced, not granted"
            ));
        }
        Ok(row.name.clone())
    }

    /// A prompt for a secret's value that is not a request card (the entry window a skill's review
    /// card opens): refused like a request when the chat is muted or over its limits.
    pub(crate) fn take_entry_prompt(&self) -> Result<(), String> {
        self.inner.lock().take_secret_prompt()
    }

    /// Closes the open request: the card resolves (`outcome` for the card), the agent is told
    /// once what was and was not stored. `None` when `request_id` is not the open one.
    fn close_secret_card(
        &self,
        g: &mut Inner,
        request_id: &str,
        outcome: SecretOutcome,
        muted: bool,
    ) -> Option<()> {
        let open = g.secret_open.take_if(|o| o.request_id == request_id)?;
        if muted {
            g.secrets_muted = true;
        }
        self.answered(g, request_id, &open.note(muted));
        self.log.push(AgentEvent::SecretResolved {
            request_id: request_id.to_string(),
            outcome,
        });
        Some(())
    }

    /// "Not now": every row still open is declined and the card closes.
    pub(crate) fn decline_secrets(&self, request_id: &str) {
        let mut g = self.inner.lock();
        self.close_secret_card(&mut g, request_id, SecretOutcome::Declined, false);
    }

    /// "Don't ask again in this chat": the open request is declined, and every later request of
    /// this chat is refused with a message to the agent. In memory: a restarted app asks again.
    pub(crate) fn mute_secret_asks(&self, request_id: &str) {
        let mut g = self.inner.lock();
        self.close_secret_card(&mut g, request_id, SecretOutcome::Declined, true);
    }

    /// One row of the request is answered (the value, if any, is already in the store): the card
    /// shows it stored. The last row stored closes the card, with one line for the agent's next
    /// message. A row that is not open (stored already, or not asked for) changes nothing.
    pub(crate) fn finish_secret_row(&self, request_id: &str, name: &str, outcome: SecretOutcome) {
        let mut g = self.inner.lock();
        let Some(open) = g
            .secret_open
            .as_mut()
            .filter(|o| o.request_id == request_id)
        else {
            return;
        };
        let Some(row) = open.rows.iter_mut().find(|r| r.name == name && !r.stored) else {
            return;
        };
        row.stored = true;
        let all = open.rows.iter().all(|r| r.stored);
        self.log.push(AgentEvent::SecretRowStored {
            request_id: request_id.to_string(),
            name: name.to_string(),
        });
        if all {
            self.close_secret_card(&mut g, request_id, outcome, false);
        }
    }

    /// The lines for the agent that the user's answers left since its last message; empties them.
    /// Takes the notes in one step: two sends can never both carry them. A send that fails gives
    /// them back ([`Session::restore_secret_notes`]), so a note is lost only by being delivered.
    pub(crate) fn claim_secret_notes(&self) -> Vec<String> {
        std::mem::take(&mut self.inner.lock().secret_notes)
    }

    pub(crate) fn restore_secret_notes(&self, mut notes: Vec<String>) {
        let mut g = self.inner.lock();
        notes.append(&mut g.secret_notes);
        g.secret_notes = notes;
    }

    /// The id of the open secret request, if any (a test reads that a refusal replaced nothing).
    #[cfg(test)]
    pub(crate) fn open_secret_id_any(&self) -> Option<String> {
        self.inner
            .lock()
            .secret_open
            .as_ref()
            .map(|o| o.request_id.clone())
    }

    #[cfg(test)]
    pub(crate) fn secret_note_count(&self) -> usize {
        self.inner.lock().secret_notes.len()
    }

    /// A feature's review `card` was answered in this chat: a call waiting on it takes the answer
    /// (and no note is kept), else the agent hears it with its next message, or as a message of its
    /// own on an idle chat (the caller then calls [`Self::resume_with_notes`]). `false` for a chat
    /// that has ended: nobody will hear it, so nothing is kept.
    #[cfg(test)]
    pub(crate) fn note_card(&self, card: &str, note: &CardNote) -> bool {
        self.note_card_told(card, note) != super::card_note::Told::Gone
    }

    /// [`Self::note_card`], saying who heard the answer.
    pub(crate) fn note_card_told(&self, card: &str, note: &CardNote) -> super::card_note::Told {
        use super::card_note::Told;
        let mut g = self.inner.lock();
        if g.terminal {
            return Told::Gone;
        }
        if self.answered(&mut g, card, note) {
            Told::Waiter
        } else {
            Told::Note
        }
    }

    /// The agent hears `note` (no card: nothing waits on it) with its next message. `false` for a
    /// chat that has ended.
    pub(crate) fn note_lost_run(&self) -> bool {
        let mut g = self.inner.lock();
        if g.terminal {
            return false;
        }
        g.secret_notes.push(CardNote::RunLost.text());
        true
    }

    /// Of `rels`, the files Undo could not bring back once they are changed: a script's copy-back
    /// (ADR 2026-12-10) leaves those alone.
    pub(crate) fn without_undo(&self, rels: &[String]) -> Vec<String> {
        self.changes
            .without_undo(&self.chat_id, self.root_dir(), rels)
    }

    /// The turn a call that starts now is made in.
    pub(crate) fn turn_of_call(&self) -> u64 {
        self.changes.turn_of(&self.chat_id)
    }

    /// Hears what a call made in the turn `turn` changes in the vault.
    pub(crate) fn call_changes(self: &Arc<Self>, turn: u64) -> CallChanges {
        let me = Arc::clone(self);
        CallChanges::new(
            Arc::clone(&self.changes),
            &self.chat_id,
            self.root_dir().to_path_buf(),
            turn,
            move |summary| me.late_changes(turn, summary),
        )
    }

    /// What a call of turn `turn` changed after that turn was over: a record of its own, under the
    /// chat's name.
    fn late_changes(&self, turn: u64, summary: TurnChangesSummary) {
        log::info!(target: "agent", "agent: {} file(s) changed after their turn was over", summary.files.len());
        self.log.push(AgentEvent::TurnChanges(summary.clone()));
        self.emit_turn_finished_for(turn, Some(&summary), Vec::new());
        self.push_session_changes();
    }

    /// The outcome of a call that answered "still waiting" (`ipc::finish_later`): the agent hears
    /// it as a message of its own on an idle chat, or with the next message of a turn that runs.
    /// `false` for a chat that has ended.
    pub(crate) fn note_late(self: &Arc<Self>, text: String) -> bool {
        {
            let mut g = self.inner.lock();
            if g.terminal {
                return false;
            }
            g.secret_notes.push(text);
        }
        if !self.turn_running() {
            self.resume_with_notes();
        }
        true
    }

    /// A call of a feature waits on its card `card` (a skill's review): registered now, and the
    /// pane told which card the running call waits on. The answer reaches it through
    /// [`Self::note_card`].
    pub(crate) fn wait_card(
        &self,
        card: &str,
        command: &str,
        tool_call: Option<String>,
    ) -> CardWaiter {
        let mut g = self.inner.lock();
        if g.terminal {
            return CardWaiter::answered(CardAnswer::Said {
                text: crate::ipc::CHAT_ENDED_TEXT.into(),
                ok: false,
            });
        }
        self.register_wait(&mut g, card, Some(command.to_string()), tool_call)
    }

    /// The agent hears what the user answered (a card) as a message of its own, so it retries the
    /// call that was waiting. Called when an answer is given on an idle chat and when a turn ends
    /// with an answer pending. The notes are claimed atomically and restored if the send fails.
    pub(crate) fn resume_with_notes(self: &Arc<Self>) {
        let notes = self.claim_secret_notes();
        if notes.is_empty() {
            return;
        }
        let out = Outgoing {
            text: format!("[Writer] {}", notes.join(" ")),
            notes: notes.clone(),
            ..Outgoing::default()
        };
        if let Err(e) = self.send(out) {
            log::warn!(target: "agent", "agent: could not tell the agent about an answer: {e:?}");
            self.restore_secret_notes(notes);
        }
    }

    pub(crate) fn project_dir(&self) -> &std::path::Path {
        &self.cwd
    }

    pub(crate) fn set_permission_mode(&self, mode: AgentPermissionMode) {
        let mut g = self.inner.lock();
        // a refusal restarts with the new mode (`Message::Refused`)
        g.launch.settings.permission_mode = mode;
        if g.live_gen.is_none() || !g.ready {
            // takes effect at the next spawn
            return;
        }
        self.transport.set_permission_mode(mode);
    }

    /// The model the chat runs on (`None`: the backend's own default).
    pub(crate) fn model(&self) -> Option<String> {
        self.inner.lock().launch.settings.model.clone()
    }

    /// The session's configured effort (tests: `/model` keeps the host's `agent.effort`).
    #[cfg(test)]
    pub(crate) fn effort(&self) -> Option<Effort> {
        self.inner.lock().launch.settings.effort
    }

    /// Live model switch where the backend can do it. A changed effort is a spawn flag for the
    /// CLI, so it (or a refused or impossible request) restarts with `--resume` at the next idle
    /// moment.
    pub(crate) fn set_model(&self, model: Option<String>, effort: Option<Effort>) {
        let mut g = self.inner.lock();
        let model = model.filter(|m| !m.is_empty());
        let change = ModelChange {
            model_changed: g.launch.settings.model != model,
            effort_changed: g.launch.settings.effort != effort,
            model: model.clone(),
            effort,
        };
        g.launch.settings.model = model;
        g.launch.settings.effort = effort;
        if g.live_gen.is_none() || !g.ready {
            return; // takes effect at the next spawn
        }
        if self.transport.set_model(&change) == LiveChange::Restart {
            self.restart_when_idle(&mut g);
        }
    }

    /// Rebind the chat to another CLI session (the next spawn resumes it).
    pub(crate) fn rebind(&self, session_id: String) {
        let mut g = self.inner.lock();
        if g.session_id == session_id {
            return;
        }
        g.session_id = session_id;
        g.resume_next = true;
        g.fallback_used = false;
        if g.live_gen.is_some() {
            g.closing = Some(Closing::Restart);
            self.terminate(&g);
        }
    }

    /// Graceful close: stdin ends, then the group is signalled after the grace period.
    pub(crate) fn close(self: &Arc<Self>) -> HandOff {
        let g = self.inner.lock();
        self.close_locked(g)
    }

    /// [`Self::close`] unless a turn runs, a permission card is open, a process is starting or a
    /// message waits; then nothing is done and `false` is returned. The check and the close are
    /// one critical section, so a turn cannot slip in between. An ended session counts as closed.
    pub(crate) fn close_if_idle(self: &Arc<Self>) -> bool {
        let g = self.inner.lock();
        if !g.terminal && self.is_busy(&g) {
            return false;
        }
        // no command to answer: the pane hears of a line never acknowledged
        let answer = self.close_locked(g);
        self.report_dropped(answer.dropped);
        true
    }

    /// Is the session working (see [`Self::is_busy`]) and not already ended?
    pub(crate) fn is_working(&self) -> bool {
        let g = self.inner.lock();
        !g.terminal && self.is_busy(&g)
    }

    /// The chat ended: the Python runs it asked for that are still in flight are stopped (their
    /// token's parent fires; it only fires, so it is inside any close budget, and the run's own
    /// wait kills it). An idle end of the process or a reload is not an end of the chat and never
    /// comes here.
    fn stop_runs(&self) {
        self.ended.cancel();
    }

    /// A Stop: every run of the chat in flight is stopped (the token they watch fires) and the
    /// next run gets a new one, so the chat goes on.
    fn stop_turn_runs(&self) {
        let mut runs = self.runs.lock();
        runs.cancel();
        *runs = self.ended.child();
    }

    /// The token the chat's runs in flight watch: fired by a Stop ([`Self::stop_turn_runs`]) or the
    /// chat's end ([`Self::stop_runs`]). A run gets it with its place ([`Self::begin_run`]).
    #[cfg(test)]
    pub(crate) fn run_token(&self) -> CancelToken {
        self.runs.lock().clone()
    }

    /// A place for one more run, with the token it watches, or the refusal when the chat has
    /// [`super::live_runs::MAX_RUNS_IN_FLIGHT`] going. The token is read under the lock a Stop
    /// renews it under, so a run never holds one a Stop fired before it began and still starts.
    /// The place is given back when the lease drops.
    pub(crate) fn begin_run(&self) -> Result<crate::ipc::RunLease, String> {
        let token = self.runs.lock();
        let release = self.live_runs.take()?;
        // the chat's temp folder counts the same fact, derived from this lease and from nothing
        // else: it says "a run may be writing here" from before the run starts until its process
        // really ended (a late run, a Stop and a dropped call included), and its last end clears
        // an ended chat's folder
        let in_flight = self.temp.as_ref().map(|t| t.root().begin_run());
        Ok(crate::ipc::RunLease::new(token.clone(), move || {
            drop(in_flight);
            release();
        }))
    }

    /// The runs in flight now, for a resync (same reason as [`Self::allowances`]).
    pub(crate) fn runs_in_flight(&self) -> usize {
        self.live_runs.count()
    }

    fn close_locked(self: &Arc<Self>, mut g: StateGuard<'_>) -> HandOff {
        if g.terminal {
            return HandOff::default();
        }
        g.terminal = true;
        // Nobody hears the process once the chat is closed, so the answer also names what was
        // written and not taken, out of the state its exit reads (each id is told once): the
        // lines not acknowledged and, before `init` of the chat's own process, everything in
        // flight (a shared server may take a prompt whose session was never announced).
        let written = self.take_unechoed(&mut g);
        let mut dropped: Vec<String> = Vec::new();
        if !g.init_seen && self.transport.holds_own_process() {
            let untaken = std::mem::take(&mut g.inflight);
            dropped.extend(untaken.into_iter().filter_map(|o| o.message_id));
        }
        dropped.extend(written);
        let emptied = self.drop_queue(&mut g);
        self.finish_later(emptied.owed);
        dropped.extend(emptied.ids);
        let answer = HandOff {
            stopped: false,
            dropped,
        };
        self.stop_runs();
        if let Some(gen) = g.live_gen {
            g.closing = Some(Closing::Closed);
            self.transport.close(Close::Graceful);
            drop(g);
            let me = Arc::clone(self);
            let grace = self.timing.close_grace;
            self.spawn_helper("agent-close", move |sp| {
                if !sp.sleep(grace) {
                    return;
                }
                let g = me.inner.lock();
                if g.live_gen == Some(gen) {
                    me.terminate(&g);
                }
            });
        } else {
            self.finish_terminal(&mut g, SessionEndReason::Closed, None, None);
        }
        answer
    }

    /// Window closed, vault switched, trust revoked, feature off, app exit: kill the group at once.
    /// The chat's temp folder goes here too, off the chat's lock, whether or not the chat was
    /// already closing: the exit of the process may never be seen when the app quits. Every caller
    /// is a close step under the close budget (`close.rs`: the window's teardown, the exit hooks,
    /// the feature's stop).
    pub(crate) fn shutdown(&self) {
        let mut owed = None;
        {
            let mut g = self.inner.lock();
            if !g.terminal {
                g.terminal = true;
                // (no one is left to answer: the window or the feature is going)
                owed = self.drop_queue(&mut g).owed;
                self.stop_runs();
                if g.live_gen.is_some() {
                    g.closing = Some(Closing::Shutdown);
                    self.signal(&g, Close::Kill);
                } else {
                    self.finish_terminal(&mut g, SessionEndReason::VaultSwitched, None, None);
                }
            }
        }
        // inline: the host's threads are stopping, and the close waits for this
        if let Some(turn) = owed {
            self.emit_turn_finished_for(turn, None, Vec::new());
        }
        self.delete_temp();
    }

    /// Idle for longer than the limit: end the process quietly (the next message resumes).
    pub(crate) fn reap_if_idle(self: &Arc<Self>) {
        self.end_if_idle(self.timing.idle_after);
    }

    /// The one test of an idle chat, for the reaper and for making room at the window's limit: a
    /// process that is up and ready, nothing busy ([`Self::is_busy`]: no turn, no background
    /// work, no card, nothing queued, not starting or closing), no message being sent
    /// (`turn_starting`, part of [`Self::in_motion`]: `send` announces the turn before it queues) and no line it has not echoed.
    fn is_idle(&self, g: &Inner) -> bool {
        g.live_gen.is_some() && g.ready && !self.is_busy(g) && g.unechoed.is_empty()
    }

    /// When the chat was last active, if it is idle ([`Self::is_idle`]).
    pub(crate) fn idle_since(&self) -> Option<Instant> {
        let g = self.inner.lock();
        self.is_idle(&g).then_some(g.last_activity)
    }

    /// Ends the process quietly if the chat is idle and was last active at least `after` ago (the
    /// next message resumes it, as after any idle end). Checked and done under the chat's lock.
    /// The generation of the process ended, `None` when the chat was not ended.
    pub(crate) fn end_if_idle(self: &Arc<Self>, after: Duration) -> Option<u64> {
        let mut g = self.inner.lock();
        if !self.is_idle(&g) || g.last_activity.elapsed() < after {
            return None;
        }
        self.trace(format_args!(
            "ended as idle to make room or by the reaper: idle for {}ms, {}",
            g.last_activity.elapsed().as_millis(),
            self.motion_facts(&g)
        ));
        g.closing = Some(Closing::Idle);
        self.terminate(&g);
        g.live_gen
    }

    fn signal(&self, g: &Inner, how: Close) {
        if g.live_gen.is_some() {
            self.transport.close(how);
        }
    }

    /// SIGTERM to the group, SIGKILL after the escalation delay when it is still there.
    fn terminate(&self, g: &Inner) {
        self.stop(g, |t| t.close(Close::Terminate));
    }

    /// Asks the connection to stop (`first`), then stops it for good after the escalation delay if
    /// it is still there.
    fn stop(&self, g: &Inner, first: impl FnOnce(&dyn Transport)) {
        if g.live_gen.is_some() {
            first(&*self.transport);
        }
        let Some(gen) = g.live_gen else {
            return;
        };
        let me = self.me.clone();
        let wait = self.timing.term_to_kill;
        self.spawn_helper("agent-kill", move |sp| {
            if !sp.sleep(wait) {
                return;
            }
            if let Some(s) = me.upgrade() {
                let g = s.inner.lock();
                if g.live_gen == Some(gen) {
                    s.signal(&g, Close::Kill);
                }
            }
        });
    }

    pub(crate) fn snapshot(&self, after_seq: u64) -> (AgentSessionState, Vec<AgentEventEnvelope>) {
        let state = self.inner.lock().state;
        (state, self.log.snapshot(after_seq))
    }

    pub(crate) fn follow_snapshot(
        &self,
        after_seq: u64,
        stream: Option<&str>,
    ) -> super::session::FollowTail {
        let state = self.inner.lock().state;
        // a seq of another log says nothing about this one, however far this one has got
        let foreign = stream.is_some_and(|s| s != self.log.stream());
        let (events, gap) = if foreign {
            (Vec::new(), true)
        } else {
            self.log.snapshot_with_gap(after_seq)
        };
        super::session::FollowTail {
            state,
            events,
            gap,
            head: self.log.head(),
            stream: Some(self.log.stream().to_string()),
        }
    }

    /// Pushes `n` events of no meaning, to fill the ring past its cap.
    #[cfg(test)]
    pub(crate) fn flood_events(&self, n: usize) {
        for i in 0..n {
            self.log.push(AgentEvent::Notice {
                text: format!("{i}"),
                lasting: false,
            });
        }
    }

    /// The chat's "Allow for this chat" list: session state, so a resync after the ring dropped
    /// the event that announced it still shows it (and its Stop).
    pub(crate) fn allowances(&self) -> Vec<ChatAllowance> {
        Self::allowance_rows(&self.inner.lock())
    }

    /// The cards a running call waits on now, for a resync (same reason as [`Self::allowances`]).
    pub(crate) fn card_waits(&self) -> Vec<CardWaitRow> {
        let g = self.inner.lock();
        let mut rows: Vec<CardWaitRow> = g
            .card_waits
            .iter()
            .map(|(id, w)| CardWaitRow {
                card_id: id.clone(),
                command: w.command.clone(),
                tool_call_id: w.tool_call.clone(),
            })
            .collect();
        rows.sort_by(|a, b| a.card_id.cmp(&b.card_id));
        rows
    }
}

#[cfg(test)]
mod sub_models_tests {
    use super::SubModels;

    #[test]
    fn the_reported_model_wins_over_the_tier_and_the_tier_is_the_fallback() {
        let mut m = SubModels::default();
        m.tier("a1", "sonnet");
        m.tier("a2", "haiku");
        m.reported("a1", "claude-opus-5-5");
        m.reported("a1", "claude-opus-5-5");
        m.reported("a3", "claude-opus-5-5");
        assert_eq!(m.models(), ["claude-opus-5-5", "haiku"]);
    }
}
