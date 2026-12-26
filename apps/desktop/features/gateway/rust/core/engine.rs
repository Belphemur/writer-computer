//! The gateway state machine (SPECs/server-mode-spec.md §6): one `Engine` owns the bindings,
//! pairing room, approval/question cards, turn splitting and the Matrix policy. It is
//! synchronous and deterministic: the feature glue's worker feeds it sync events, agent
//! notifications, control calls and ticks, and tests drive it through the same methods with a
//! fake transport and fake agent.

use super::agent::{
    AgentNotification, AgentOpen, AgentPort, AgentSink, ModelAsk, OwnershipRequestResult,
    OWNERSHIP_ASK_TIMEOUT,
};
use super::commands::{self, Command, Parsed};
use super::config::{keys, GatewayConfig, SettingsWriter};
use super::policy::{
    self, WindowCounter, PAIRING_ROOM_MAX_MS, PAIR_ATTEMPTS_MAX, PAIR_ATTEMPT_WINDOW_MS,
    PAIR_JOINS_PER_SENDER, PAIR_JOIN_WINDOW_MS, USER_TURNS_PER_MINUTE, USER_TURN_WINDOW_MS,
};
use super::render::{self, ChangesBlock, MAX_MESSAGE_BYTES, TOO_LONG_SHELL};
use super::store::{self, GatewayState};
use super::transport::{
    ConnectionMode, EventId, GatewayTransport, InviteEvent, LoginInfo, LoginRequest, MessageEvent,
    ReactionEvent, RoomId, TransportError, TransportEvent, TransportStatus,
};
use crate::agent::chat_store::{
    self, ChatMeta, ChatStoreError, ExpectedWriter, ListOptions, ListScope, WindowWrites,
};
use crate::agent::events::{PermissionDecision, Question, QuestionAnswer, SecretOutcome};
use crate::control::protocol::OwnershipRefusal;
pub use crate::control::protocol::{GatewayStatusData, SasInfo};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How long after `turn-finished` the engine waits for the turn's `TurnChanges` before sending
/// its final message anyway.
pub const TURN_FLUSH_MS: u64 = 150;
/// Fallback interval for reconciling the bound chats with the vault's notes (archive/delete
/// mapping); the watcher flag triggers the same reconcile on changes and overrides this.
pub const RECONCILE_INTERVAL_MS: u64 = 30_000;
/// The one line posted when a message could not be sent after retries.
const SEND_FAILURE_LINE: &str = "That message could not be sent.";
/// How long an Error notification waits for its TurnFinished before it is posted on its own (G4).
const ERROR_FLUSH_MS: u64 = 150;
/// Retry cap and base backoff for pending archive/delete notices and pairing-room leaves
/// (G13).
const NOTICE_RETRY_MAX: u32 = 8;
const NOTICE_BACKOFF_MS: u64 = 400;
const NOTICE_BACKOFF_CAP_MS: u64 = 30_000;

fn retry_backoff_ms(attempt: u32) -> u64 {
    let shift = attempt.saturating_sub(1).min(6);
    NOTICE_BACKOFF_MS
        .saturating_mul(1u64 << shift)
        .min(NOTICE_BACKOFF_CAP_MS)
}

/// The short class-level line kept for `gateway.status` (never a Matrix body, path or secret).
fn short_error(detail: &str) -> String {
    let short: String = detail
        .chars()
        .take(120)
        .collect::<String>()
        .split(['(', '.'])
        .next()
        .unwrap_or("error")
        .trim()
        .to_string();
    if short.is_empty() {
        "error".into()
    } else {
        short
    }
}

/// What `/archive` and `/open` write as the chat note's owner helper. The gateway acts as the
/// host device id; a note owned by another device is not driven.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GatewayCounters {
    pub ignored: u64,
    pub refused_unencrypted: u64,
    pub unverified: u64,
    pub rate_limited: u64,
    pub pairing_paired: u64,
    pub pairing_refused: u64,
    pub approvals_allowed: u64,
    pub approvals_denied: u64,
    pub questions_answered: u64,
    pub sends_failed: u64,
    pub rooms_created: u64,
    pub rooms_left: u64,
    pub archived: u64,
    pub deleted: u64,
}

struct PendingApproval {
    request_id: String,
    chat_id: String,
    room_id: String,
    card_event_id: EventId,
    body: String,
    approvable: bool,
    /// A shell card stays subject to `gateway.command-approvals`: turning the setting off denies
    /// it and closes it (and an Allow reaction then refuses) — fail closed.
    shell: bool,
    expires_at: u64,
}

struct PendingQuestion {
    request_id: String,
    chat_id: String,
    room_id: String,
    card_event_id: EventId,
    body: String,
    questions: Vec<Question>,
    expires_at: u64,
}

struct PendingTurn {
    chat_id: String,
    room_id: String,
    text: String,
    /// The turn's change-record id (from `TurnFinished`), matched exactly by `TurnChanges`.
    turn_id: Option<String>,
    changes: Option<ChangesBlock>,
    excerpt: Option<Vec<String>>,
    /// The excerpt read is queued on the outbox; the tick will not flush before it lands.
    excerpt_pending: bool,
    flush_at: u64,
}

/// One open secret request of a chat: the request id and the names still to be answered.
struct PendingSecret {
    chat_id: String,
    request_id: String,
    names: Vec<String>,
    /// The chat's canonical project path (the agent consumer's grant scope).
    project: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChatNoticeKind {
    Archived,
    Deleted,
}

impl ChatNoticeKind {
    fn text(self) -> &'static str {
        match self {
            Self::Archived => "Archived.",
            Self::Deleted => "Deleted.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NoticeStage {
    Deliver,
    Leave,
}

#[derive(Debug, Clone)]
struct PendingNotice {
    chat_id: String,
    room_id: String,
    kind: ChatNoticeKind,
    stage: NoticeStage,
    in_flight: bool,
    attempts: u32,
    next_at: u64,
}

/// A pairing room the bot must leave: persisted in state until the leave succeeds and retried
/// with the notice backoff (G21).
#[derive(Debug, Clone)]
struct PendingPairingLeave {
    room: String,
    attempts: u32,
    next_at: u64,
    in_flight: bool,
}

/// What a delivery's result means for the engine state (the one action type for every send).
#[derive(Debug, Clone)]
pub(crate) enum DeliverHook {
    Plain,
    Notice {
        chat_id: String,
        room_id: String,
        kind: ChatNoticeKind,
    },
    ApprovalCard {
        chat_id: String,
        request_id: String,
        body: String,
        approvable: bool,
        shell: bool,
    },
    QuestionCard {
        chat_id: String,
        request_id: String,
        body: String,
        questions: Vec<Question>,
    },
    /// A short failure line replying to a failed settings write: its delivery must not clear
    /// `last_error` (the setting failure stays visible in `gateway.status`).
    Failure,
}

#[derive(Debug, Clone)]
pub(crate) enum CreateHook {
    New {
        control_room: String,
        project_name: Option<String>,
        project_path: Option<String>,
        backend: String,
        model: Option<String>,
        /// The project's `writer-project-agent` was unknown or stale; the reply says so.
        project_agent_ignored: bool,
    },
    Open {
        control_room: String,
        chat_id: String,
        meta: Box<ChatMeta>,
    },
}

/// What follows a settings write once its result is known (delivered only after the write
/// succeeds, so the success reply never lies about the host settings).
#[derive(Debug, Clone)]
pub(crate) enum SettingFollow {
    /// A regular command reply: `ok` on success, `err` on failure (no clear of last_error).
    Reply {
        room: String,
        ok: String,
        err: String,
    },
    /// `/pair`: bind the control room on success; on failure keep the code and pairing room
    /// live and reply one failure line.
    Pair {
        room_id: String,
        sender: String,
        /// The device that sent the code: it may read the bot's messages from now on.
        sender_device: Option<String>,
        is_direct: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct OpenHook {
    pub control_room: String,
    pub sender: String,
    pub chat_id: String,
    pub meta: Box<ChatMeta>,
}

#[derive(Debug, Clone)]
pub(crate) enum JoinHook {
    Control {
        room_id: String,
        sender: String,
        is_direct: bool,
    },
    Pairing {
        room_id: String,
        sender: String,
        is_direct: bool,
        code_expires_at: u64,
    },
}

impl JoinHook {
    /// The user an invite flagged direct names, while the room could become their control room.
    fn direct_with(&self) -> Option<&str> {
        match self {
            Self::Control {
                sender, is_direct, ..
            }
            | Self::Pairing {
                sender, is_direct, ..
            } => is_direct.then_some(sender),
        }
    }
}

/// A joined room's first messages, and whether it is a one-to-one room with its inviter.
#[derive(Debug)]
pub(crate) struct JoinedRoom {
    messages: Vec<MessageEvent>,
    is_direct: bool,
}

/// One I/O action the engine queues while holding its lock; the caller executes it without the
/// lock (transport, agent and settings I/O) and applies the result under the lock.
#[derive(Debug, Clone)]
pub(crate) enum EngineAction {
    Deliver {
        room: String,
        text: String,
        hook: DeliverHook,
    },
    EditCard {
        room: String,
        event_id: String,
        body: String,
    },
    CreateRoom {
        name: String,
        invite: String,
        hook: Box<CreateHook>,
    },
    JoinRoom {
        room: String,
        hook: JoinHook,
    },
    LeaveRoom {
        room: String,
        notice: Option<String>,
    },
    /// Ask the transport whether `user` is a joined member of `room` (for `/open` reuse).
    CheckJoined {
        room: String,
        user: String,
        hook: OpenHook,
    },
    DeclineInvite {
        room: String,
    },
    /// Share room keys with the device that paired (see `GatewayTransport`).
    TrustPairingDevice {
        user: String,
        device: String,
    },
    SetRoomTag {
        room: String,
        tag: String,
        on: bool,
    },
    Permission {
        chat_id: String,
        request_id: String,
        decision: PermissionDecision,
    },
    AnswerQuestion {
        chat_id: String,
        request_id: String,
        answers: Option<Vec<QuestionAnswer>>,
    },
    FinishSecretRow {
        chat_id: String,
        request_id: String,
        name: String,
        outcome: SecretOutcome,
    },
    CancelAgent {
        chat_id: String,
        error_room: Option<String>,
    },
    SendAgent {
        chat_id: String,
        text: String,
        error_room: String,
    },
    CloseChat {
        chat_id: String,
    },
    SetModel {
        chat_id: String,
        model: Option<String>,
        room: String,
        ok_text: String,
    },
    SettingString {
        key: String,
        value: String,
        rollback: Option<Box<GatewayConfig>>,
        follow: SettingFollow,
    },
    SettingStrings {
        entries: Vec<(String, String)>,
        rollback: Option<Box<GatewayConfig>>,
        follow: SettingFollow,
    },
    SettingList {
        key: String,
        values: Vec<String>,
        rollback: Option<Box<GatewayConfig>>,
        follow: SettingFollow,
    },
    FetchExcerpt {
        chat_id: String,
        turn_id: String,
    },
    /// Ask a paired desktop owner to hand `chat_id` to the host (Matrix `/take`).
    TakeOverRequest {
        chat_id: String,
        room_id: String,
        host_device_id: String,
        owner_device_id: String,
    },
    /// Adopt the exact note the desktop handed back for `/take`.
    AdoptTakenOver {
        chat_id: String,
        room_id: String,
        markdown: String,
        epoch: u32,
    },
}

/// The handles the caller uses to execute an [`EngineAction`] outside the engine lock.
#[derive(Clone)]
pub(crate) struct EngineIo {
    transport: Arc<dyn GatewayTransport>,
    agent: Arc<dyn AgentPort>,
    settings: Option<Arc<dyn SettingsWriter>>,
    root: std::path::PathBuf,
    device_id: String,
    writes: crate::agent::chat_store::WindowWrites,
}

#[derive(Debug)]
pub(crate) enum ActionResult {
    Unit,
    Deliver {
        ok: bool,
        first_event: Option<EventId>,
        failed_class: Option<String>,
    },
    Room(Result<RoomId, TransportError>),
    Joined(Result<JoinedRoom, TransportError>),
    Trusted(Result<(), TransportError>),
    Edit(Result<(), TransportError>),
    Leave(Result<(), TransportError>),
    Agent(Result<(), String>),
    Setting(Result<(), String>),
    Excerpt(Option<Vec<String>>),
    Membership(Result<bool, TransportError>),
    OwnershipStarted,
    Adopted(Result<(), String>),
}

impl EngineIo {
    pub(crate) fn execute(&self, action: &EngineAction) -> ActionResult {
        match action {
            EngineAction::Deliver { room, text, .. } => {
                execute_deliver(&*self.transport, room, text)
            }
            EngineAction::EditCard {
                room,
                event_id,
                body,
            } => ActionResult::Edit(self.transport.edit_message(room, event_id, body)),
            EngineAction::CreateRoom { name, invite, .. } => {
                ActionResult::Room(self.transport.create_encrypted_room(name, invite))
            }
            EngineAction::JoinRoom { room, hook } => {
                ActionResult::Joined(execute_join(&*self.transport, room, hook))
            }
            EngineAction::TrustPairingDevice { user, device } => {
                ActionResult::Trusted(self.transport.trust_pairing_device(user, device))
            }
            EngineAction::LeaveRoom { room, .. } => {
                ActionResult::Leave(self.transport.leave_room(room))
            }
            EngineAction::CheckJoined { room, user, .. } => {
                ActionResult::Membership(self.transport.is_joined(room, user))
            }
            EngineAction::DeclineInvite { room } => {
                let _ = self.transport.decline_invite(room);
                ActionResult::Unit
            }
            EngineAction::SetRoomTag { room, tag, on } => {
                let _ = self.transport.set_room_tag(room, tag, *on);
                ActionResult::Unit
            }
            EngineAction::Permission {
                chat_id,
                request_id,
                decision,
            } => ActionResult::Agent(self.agent.permission(chat_id, request_id, *decision)),
            EngineAction::AnswerQuestion {
                chat_id,
                request_id,
                answers,
            } => ActionResult::Agent(self.agent.answer_question(
                chat_id,
                request_id,
                answers.clone(),
            )),
            EngineAction::FinishSecretRow {
                chat_id,
                request_id,
                name,
                outcome,
            } => ActionResult::Agent(
                self.agent
                    .finish_secret_row(chat_id, request_id, name, *outcome),
            ),
            EngineAction::CancelAgent { chat_id, .. } => {
                ActionResult::Agent(self.agent.cancel(chat_id))
            }
            EngineAction::SendAgent { chat_id, text, .. } => {
                ActionResult::Agent(self.agent.send(chat_id, text))
            }
            EngineAction::CloseChat { chat_id } => {
                self.agent.close_chat(chat_id);
                ActionResult::Unit
            }
            EngineAction::SetModel { chat_id, model, .. } => {
                ActionResult::Agent(self.agent.set_model(chat_id, model.as_deref()))
            }
            EngineAction::SettingString { key, value, .. } => match &self.settings {
                Some(w) => {
                    let written = w.set_string(key, value);
                    if written.is_ok() && key == keys::PERMISSION_MODE {
                        self.agent.apply_permission_mode();
                    }
                    ActionResult::Setting(written)
                }
                None => ActionResult::Setting(Ok(())),
            },
            EngineAction::SettingStrings { entries, .. } => match &self.settings {
                Some(w) => {
                    let pairs: Vec<(&str, &str)> = entries
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    ActionResult::Setting(w.set_strings(&pairs))
                }
                None => ActionResult::Setting(Ok(())),
            },
            EngineAction::SettingList { key, values, .. } => match &self.settings {
                Some(w) => ActionResult::Setting(w.set_list(key, values)),
                None => ActionResult::Setting(Ok(())),
            },
            EngineAction::FetchExcerpt { chat_id, turn_id } => {
                ActionResult::Excerpt(self.agent.changes_excerpt(chat_id, turn_id))
            }
            // the ask can wait on a paired desktop for minutes: it runs off the pump (see
            // `apply_action`), and the answer comes back as an agent notification
            EngineAction::TakeOverRequest { .. } => ActionResult::OwnershipStarted,
            EngineAction::AdoptTakenOver {
                chat_id,
                markdown,
                epoch,
                ..
            } => ActionResult::Adopted(
                crate::agent::chat_store::adopt_owned_handoff(
                    &self.root,
                    chat_id,
                    &self.device_id,
                    markdown,
                    *epoch,
                    &self.writes,
                )
                .map(|_| ())
                .map_err(|e| format!("{e:?}")),
            ),
        }
    }
}

/// Join, then look at who is really in a room its inviter flagged direct: only a room with
/// nobody else may become a control room. A check that cannot be made fails the join (the room is
/// left and the user can invite again) rather than trusting the flag.
fn execute_join(
    transport: &dyn GatewayTransport,
    room: &str,
    hook: &JoinHook,
) -> Result<JoinedRoom, TransportError> {
    let messages = transport.join_room(room)?;
    let is_direct = match hook.direct_with() {
        Some(user) => transport
            .is_private_with(room, user)
            .or_else(|_| transport.is_private_with(room, user))?,
        None => false,
    };
    Ok(JoinedRoom {
        messages,
        is_direct,
    })
}

/// The one delivery execution (outside the engine lock): split into parts, retry each part twice
/// under the part's one transaction id, then post one failure line. Returns the first part's
/// event id on success.
fn execute_deliver(transport: &dyn GatewayTransport, room: &str, text: &str) -> ActionResult {
    if text.is_empty() {
        return ActionResult::Deliver {
            ok: true,
            first_event: None,
            failed_class: None,
        };
    }
    let parts = render::split_message(text, MAX_MESSAGE_BYTES);
    let mut first = None;
    for part in parts {
        let mut sent = None;
        let mut last = None;
        let txn_id = new_txn_id();
        for attempt in 0..3 {
            match transport.send_message(room, &part, &txn_id) {
                Ok(id) => {
                    sent = Some(id);
                    break;
                }
                Err(e) => {
                    let refused = e.kind == super::transport::TransportErrorKind::Refused;
                    last = Some(e);
                    if attempt < 2 && !refused {
                        continue;
                    }
                }
            }
        }
        match sent {
            Some(id) => {
                if first.is_none() {
                    first = Some(id);
                }
            }
            None => {
                let failed_class = last.map(|e| e.kind.class().to_string());
                let _ = transport.send_message(room, SEND_FAILURE_LINE, &new_txn_id());
                return ActionResult::Deliver {
                    ok: false,
                    first_event: None,
                    failed_class,
                };
            }
        }
    }
    ActionResult::Deliver {
        ok: true,
        first_event: first,
        failed_class: None,
    }
}

const ATTACHMENT_LINE_WINDOW_MS: u64 = 10_000;

/// One message's transaction id. Random, never derived from the text: the same words sent twice
/// are two messages.
fn new_txn_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

#[derive(Clone)]
struct LivePairingRoom {
    room_id: RoomId,
    user_id: String,
    timeout_at: u64,
    /// Only a direct (one-to-one) pairing room becomes the user's control room.
    is_direct: bool,
}

/// What one `/pair` attempt did.
enum PairOutcome {
    Paired,
    /// Wrong or expired code: the caller leaves the pairing room (once per batch).
    Wrong,
    /// Over the per-sender throttle: dropped with no leave and no reply.
    Throttled,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomKind {
    Pairing,
    Chat,
    Control,
}

pub struct Engine {
    config: GatewayConfig,
    gateway_dir: PathBuf,
    root: PathBuf,
    label: String,
    device_id: String,
    host_name: String,
    transport: Arc<dyn GatewayTransport>,
    agent: Arc<dyn AgentPort>,
    settings: Option<Arc<dyn SettingsWriter>>,
    on_write: Arc<dyn Fn(&Path) + Send + Sync>,
    notify: Arc<dyn Fn(String, AgentNotification) + Send + Sync>,
    state: GatewayState,
    mode: ConnectionMode,
    pairing_live: Option<LivePairingRoom>,
    pairing_leave: Option<PendingPairingLeave>,
    /// A `/pair` setting write is queued; a second `/pair` message in the same batch is ignored
    /// until it applies.
    pairing_pending: bool,
    pair_attempts: WindowCounter,
    pair_joins: WindowCounter,
    turn_rate: WindowCounter,
    /// An album is many events: its room gets one "only text" line, not one per photo.
    attachment_lines: WindowCounter,
    pending_approvals: HashMap<String, PendingApproval>,
    card_approvals: HashMap<(String, String), String>,
    pending_questions: HashMap<String, PendingQuestion>,
    pending_secrets: HashMap<String, PendingSecret>,
    /// Pending archive/delete notices by chat: the chat's active room is not reusable until the
    /// notice finishes (a new `/open` room binds beside it).
    pending_notices: HashMap<String, PendingNotice>,
    /// Short-lived threads of this feature (the off-pump `/take` ask).
    spawner: crate::features::scope::Spawner,
    /// Users a `MembershipEvent` showed as having left a bound room (local fail-closed memory; the
    /// transport query is the second check).
    membership_left: HashSet<(String, String)>,
    /// Bounded replay guard on message event ids (a replayed event id never runs twice; the
    /// adapter additionally keeps the on-disk ciphertext-hash replay set, issue #121 G3).
    seen_events: HashSet<(String, String)>,
    seen_event_order: VecDeque<(String, String)>,
    turn_text: HashMap<String, Vec<String>>,
    turn_error: HashMap<String, String>,
    /// Unacknowledged Error notifications (text, deadline) posted if no TurnFinished follows (G4).
    error_pending: HashMap<String, (String, u64)>,
    /// Requests resolved before their card delivery was applied (G20): request id -> allowed.
    resolved_approvals: HashMap<String, bool>,
    resolved_questions: HashMap<String, bool>,
    pending_turns: HashMap<String, VecDeque<PendingTurn>>,
    /// Open chats by id to their canonical project path (the agent's grant scope).
    opened: HashMap<String, String>,
    outbox: VecDeque<EngineAction>,
    pending_control_joins: HashSet<String>,
    /// Chats with a `/take` waiting for their owner, and when that ask is over at the latest.
    takes: HashMap<String, u64>,
    pub counters: GatewayCounters,
    logged_counters: GatewayCounters,
    last_error: Option<String>,
    /// A failed host settings write stays visible in `gateway.status` until a later settings
    /// write succeeds (independent of transport/sync errors, which clear on a good sync).
    settings_error: Option<String>,
    last_reconcile: u64,
    /// Has a sync pass succeeded since the session started (status: connecting vs connected)?
    synced: bool,
    #[cfg(test)]
    reconcile_calls: u64,
}

/// One-line refusal for a chat note this host does not own (empty owner = legacy/unowned).
fn not_owned_message(owner: Option<&str>) -> String {
    match owner {
        Some(owner) => {
            format!("Owned by {owner} — send /take to request it here, or open it on that device.")
        }
        None => "This chat has no owner — open it on a device to claim it.".to_string(),
    }
}

impl Engine {
    /// Build the engine, create `<data-dir>/gateway/` (0700) and load `state.json`.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        config: GatewayConfig,
        data_dir: &Path,
        root: PathBuf,
        label: String,
        device_id: String,
        host_name: String,
        transport: Arc<dyn GatewayTransport>,
        agent: Arc<dyn AgentPort>,
        settings: Option<Arc<dyn SettingsWriter>>,
        on_write: Arc<dyn Fn(&Path) + Send + Sync>,
        notify: Arc<dyn Fn(String, AgentNotification) + Send + Sync>,
    ) -> Result<Self, String> {
        let gateway_dir = data_dir.join("gateway");
        store::ensure_gateway_dir(&gateway_dir)?;
        let state = GatewayState::load(&gateway_dir)?;
        transport.set_allowlist(&config.allowlist);
        let mut outbox = VecDeque::new();
        // a restart mid-pairing keeps the room id persisted until its leave succeeds (G21).
        // Logged out there is nothing to leave with, so arm it without burning an attempt: a
        // later login re-arms/retries it.
        let logged_in = transport.status().logged_in;
        let pairing_leave = state.pairing_room.clone().map(|room| {
            if logged_in {
                outbox.push_back(EngineAction::LeaveRoom {
                    room: room.clone(),
                    notice: None,
                });
            }
            PendingPairingLeave {
                room,
                attempts: if logged_in { 1 } else { 0 },
                next_at: 0,
                in_flight: logged_in,
            }
        });
        let engine = Self {
            config,
            gateway_dir,
            root,
            label,
            device_id,
            host_name,
            transport,
            agent,
            settings,
            on_write,
            notify,
            state,
            mode: ConnectionMode::Idle,
            pairing_live: None,
            pairing_leave,
            pairing_pending: false,
            pair_attempts: WindowCounter::default(),
            pair_joins: WindowCounter::default(),
            turn_rate: WindowCounter::default(),
            attachment_lines: WindowCounter::default(),
            spawner: crate::features::scope::Spawner::detached(),
            pending_approvals: HashMap::new(),
            card_approvals: HashMap::new(),
            pending_questions: HashMap::new(),
            pending_secrets: HashMap::new(),
            pending_notices: HashMap::new(),
            membership_left: HashSet::new(),
            seen_events: HashSet::new(),
            seen_event_order: VecDeque::new(),
            turn_text: HashMap::new(),
            turn_error: HashMap::new(),
            error_pending: HashMap::new(),
            resolved_approvals: HashMap::new(),
            resolved_questions: HashMap::new(),
            pending_turns: HashMap::new(),
            opened: HashMap::new(),
            outbox,
            pending_control_joins: HashSet::new(),
            takes: HashMap::new(),
            counters: GatewayCounters::default(),
            logged_counters: GatewayCounters::default(),
            last_error: None,
            settings_error: None,
            last_reconcile: 0,
            synced: false,
            #[cfg(test)]
            reconcile_calls: 0,
        };
        Ok(engine)
    }

    #[cfg(test)]
    pub fn config(&self) -> &GatewayConfig {
        &self.config
    }

    /// The transport handle, for the caller to do network I/O outside the engine lock.
    pub fn transport(&self) -> Arc<dyn GatewayTransport> {
        Arc::clone(&self.transport)
    }

    /// The feature's spawner for the short-lived off-pump threads (the `/take` ask).
    pub fn set_spawner(&mut self, spawner: crate::features::scope::Spawner) {
        self.spawner = spawner;
    }

    /// The chat's agent slot was closed elsewhere (desktop take-over through the neutral
    /// `close_host_chat` seam): drop the cached open entry and every per-chat gateway state
    /// (pending cards, requested secrets, queued turns/text/error and pending error posts) so
    /// nothing from the chat the host no longer owns can resolve or be delivered.
    pub fn forget_chat(&mut self, chat_id: &str) {
        self.opened.remove(chat_id);
        self.reset_chat_state(chat_id);
    }

    #[cfg(test)]
    pub fn gateway_dir(&self) -> &Path {
        &self.gateway_dir
    }

    #[cfg(test)]
    pub fn state(&self) -> &GatewayState {
        &self.state
    }

    #[cfg(test)]
    pub fn pairing_live_room(&self) -> Option<&str> {
        self.pairing_live.as_ref().map(|p| p.room_id.as_str())
    }

    #[cfg(test)]
    pub fn pair_attempt_count(&mut self, user: &str, now: u64) -> usize {
        self.pair_attempts.count(user, now, PAIR_ATTEMPT_WINDOW_MS)
    }

    /// Does the engine have work for its worker thread: a logged-in connection whose desired
    /// mode is not Idle, or pending cards/turns/pairing state? Unconfigured or logged-out with
    /// nothing pending is `false` (no worker, no timers).
    pub fn wants_worker(&mut self, now: u64) -> bool {
        // without a session nothing can sync: persisted pending state (pairing leave, notices,
        // turns) stays armed for a later login but never spins the worker or reads pairing.json
        if !self.transport.status().logged_in {
            return !self.outbox.is_empty();
        }
        let desired = self.desired_mode(now);
        self.apply_mode(desired);
        self.mode != ConnectionMode::Idle
            || desired != ConnectionMode::Idle
            || self.has_live_state()
            || !self.outbox.is_empty()
    }

    /// The one masked failure: only the class goes to status and logs, never a Matrix body,
    /// path, title or secret.
    fn fail(&mut self, detail: impl Into<String>) {
        let detail = detail.into();
        log::warn!(target: "gateway", "gateway: {}", detail);
        self.last_error = Some(short_error(&detail));
    }

    /// A settings write failure keeps its own error provenance so a successful sync or plain
    /// delivery cannot erase it; only a later successful settings write clears it.
    fn fail_setting(&mut self, detail: impl Into<String>) {
        let detail = detail.into();
        log::warn!(target: "gateway", "gateway: {}", detail);
        self.settings_error = Some(short_error(&detail));
    }

    fn clear_error(&mut self) {
        self.last_error = None;
    }

    fn writes(&self) -> WindowWrites {
        WindowWrites::new(self.label.clone(), Arc::clone(&self.on_write))
    }

    fn save_state(&mut self) {
        if let Err(e) = self.state.save(&self.gateway_dir) {
            self.fail(e);
        }
    }

    fn set_setting_string(
        &mut self,
        key: &str,
        value: &str,
        rollback: Option<GatewayConfig>,
        follow: SettingFollow,
    ) {
        self.outbox.push_back(EngineAction::SettingString {
            key: key.to_string(),
            value: value.to_string(),
            rollback: rollback.map(Box::new),
            follow,
        });
    }

    fn set_setting_list(
        &mut self,
        key: &str,
        values: &[String],
        rollback: Option<GatewayConfig>,
        follow: SettingFollow,
    ) {
        self.outbox.push_back(EngineAction::SettingList {
            key: key.to_string(),
            values: values.to_vec(),
            rollback: rollback.map(Box::new),
            follow,
        });
    }

    /// The one mapping from a persisted gateway string setting to the in-memory config copy,
    /// applied only after the host write succeeded (the field table lives in `config::GatewayConfig`).
    fn apply_setting_string_ok(&mut self, key: &str, value: &str, now: u64) {
        if self.config.apply_setting_string(key, value)
            && matches!(key, keys::HOMESERVER | keys::BOT_USER)
        {
            let _ = self.sync_mode(now);
        }
    }

    /// [`Self::apply_setting_string_ok`] for a list setting (`gateway.allowlist`).
    fn apply_setting_list_ok(&mut self, key: &str, values: &[String], now: u64) {
        if self.config.apply_setting_list(key, values) {
            self.transport.set_allowlist(&self.config.allowlist);
            let _ = self.sync_mode(now);
        }
    }

    fn finish_setting_ok(&mut self, follow: SettingFollow, now: u64) {
        match follow {
            SettingFollow::Reply { room, ok, .. } => self.deliver(&room, &ok),
            SettingFollow::Pair {
                room_id,
                sender,
                sender_device,
                is_direct,
            } => {
                self.pairing_pending = false;
                self.counters.pairing_paired += 1;
                if let Err(e) = store::clear_pairing(&self.gateway_dir) {
                    self.fail(e);
                }
                self.pairing_live = None;
                if is_direct {
                    self.state.pairing_room = None;
                    self.state.bind_control(&sender, &room_id);
                    self.outbox.push_back(EngineAction::SetRoomTag {
                        room: room_id.clone(),
                        tag: "writer.control".into(),
                        on: true,
                    });
                }
                self.save_state();
                // before the reply: the reply and the bot's side of the verification in this room
                // are encrypted, and an unverified device otherwise gets no key for them
                if let Some(device) = sender_device {
                    self.outbox.push_back(EngineAction::TrustPairingDevice {
                        user: sender,
                        device,
                    });
                }
                self.deliver(&room_id, "Paired.");
                if !is_direct {
                    // only a direct room becomes the control room; the group pairing room is left
                    self.request_pairing_leave(&room_id);
                }
                let _ = self.sync_mode(now);
            }
        }
    }

    fn finish_setting_fail(&mut self, follow: SettingFollow) {
        match follow {
            SettingFollow::Reply { room, err, .. } => self.queue_error_line(&room, &err),
            SettingFollow::Pair { room_id, .. } => {
                // the code and pairing room stay live so the user can try `/pair` again
                self.pairing_pending = false;
                self.queue_error_line(&room_id, "Could not pair.");
            }
        }
    }

    fn queue_error_line(&mut self, room: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        self.outbox.push_back(EngineAction::Deliver {
            room: room.to_string(),
            text: text.to_string(),
            hook: DeliverHook::Failure,
        });
    }

    /// The handles to execute queued actions outside the engine lock.
    pub(crate) fn io(&self) -> EngineIo {
        EngineIo {
            transport: Arc::clone(&self.transport),
            agent: Arc::clone(&self.agent),
            settings: self.settings.clone(),
            root: self.root.clone(),
            device_id: self.device_id.clone(),
            writes: self.writes(),
        }
    }

    /// Take the next queued I/O action (the caller runs it outside the lock, then calls
    /// [`Engine::apply_action`] under the lock).
    pub(crate) fn pop_action(&mut self) -> Option<EngineAction> {
        self.outbox.pop_front()
    }

    /// Run all queued actions synchronously against the engine's own handles (tests drive the
    /// engine without a mutex). Real threads use [`pop_action`]/[`apply_action`] with the lock
    /// released around `EngineIo::execute`.
    #[cfg(test)]
    pub fn pump_local(&mut self, now: u64) {
        let io = self.io();
        while let Some(action) = self.pop_action() {
            let result = io.execute(&action);
            self.apply_action(action, result, now);
        }
    }

    fn queue_deliver(&mut self, room: &str, text: &str) {
        if text.is_empty() {
            return;
        }
        self.outbox.push_back(EngineAction::Deliver {
            room: room.to_string(),
            text: text.to_string(),
            hook: DeliverHook::Plain,
        });
    }

    fn queue_permission(&mut self, chat_id: &str, request_id: &str, decision: PermissionDecision) {
        self.outbox.push_back(EngineAction::Permission {
            chat_id: chat_id.to_string(),
            request_id: request_id.to_string(),
            decision,
        });
    }

    fn queue_answer_question(
        &mut self,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) {
        self.outbox.push_back(EngineAction::AnswerQuestion {
            chat_id: chat_id.to_string(),
            request_id: request_id.to_string(),
            answers,
        });
    }

    fn queue_leave(&mut self, room: &str) {
        self.outbox.push_back(EngineAction::LeaveRoom {
            room: room.to_string(),
            notice: None,
        });
    }

    /// Leave a pairing room while keeping it in persisted state until the leave succeeds, with the
    /// notice backoff retry (G21).
    fn request_pairing_leave(&mut self, room: &str) {
        if self.state.pairing_room.as_deref() != Some(room) {
            self.state.pairing_room = Some(room.to_string());
            self.save_state();
        }
        self.pairing_leave = Some(PendingPairingLeave {
            room: room.to_string(),
            attempts: 1,
            next_at: 0,
            in_flight: true,
        });
        self.queue_leave(room);
    }

    fn queue_notice_leave(&mut self, chat_id: &str, room: &str) {
        self.outbox.push_back(EngineAction::LeaveRoom {
            room: room.to_string(),
            notice: Some(chat_id.to_string()),
        });
    }

    fn queue_decline(&mut self, room: &str) {
        self.outbox.push_back(EngineAction::DeclineInvite {
            room: room.to_string(),
        });
    }

    fn queue_edit_card(&mut self, room: &str, event_id: &str, original: &str, status: &str) {
        let body = render::card_edit_body(original, status);
        self.outbox.push_back(EngineAction::EditCard {
            room: room.to_string(),
            event_id: event_id.to_string(),
            body,
        });
    }

    fn queue_finish_secret_row(
        &mut self,
        chat_id: &str,
        request_id: &str,
        name: &str,
        outcome: SecretOutcome,
    ) {
        self.outbox.push_back(EngineAction::FinishSecretRow {
            chat_id: chat_id.to_string(),
            request_id: request_id.to_string(),
            name: name.to_string(),
            outcome,
        });
    }

    /// The names the agent asked for on this host and that are still unanswered (names only).
    pub fn pending_secret_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self
            .pending_secrets
            .values()
            .flat_map(|p| p.names.iter().cloned())
            .collect();
        names.sort();
        names.dedup();
        names
    }

    /// Every pending request of a chat that asked for `name`: `(chat_id, request_id, project)`
    /// in deterministic order (sorted by chat id then request id). All of them must be answered
    /// by the one host secret entry.
    pub fn pending_secret_targets(&self, name: &str) -> Vec<(String, String, Option<String>)> {
        let mut targets: Vec<(String, String, Option<String>)> = self
            .pending_secrets
            .values()
            .filter(|p| p.names.iter().any(|n| n == name))
            .map(|p| {
                (
                    p.chat_id.clone(),
                    p.request_id.clone(),
                    Some(p.project.clone()),
                )
            })
            .collect();
        targets.sort();
        targets.dedup();
        targets
    }

    /// Queue the answer of every pending secret row for `name`: true when at least one pending
    /// request asked for it. The caller stores the value first, then pumps the actions.
    pub fn request_answer_secret(&mut self, name: &str) -> bool {
        let targets = self.pending_secret_targets(name);
        if targets.is_empty() {
            return false;
        }
        for (chat_id, request_id, _) in targets {
            self.queue_finish_secret_row(&chat_id, &request_id, name, SecretOutcome::Saved);
        }
        true
    }

    fn log_counter_deltas(&mut self) {
        let cur = &self.counters;
        let prev = &self.logged_counters;
        let d = |a: u64, b: u64| a.saturating_sub(b);
        let rows = [
            ("ignored", d(cur.ignored, prev.ignored)),
            ("unverified", d(cur.unverified, prev.unverified)),
            (
                "refused",
                d(cur.refused_unencrypted, prev.refused_unencrypted),
            ),
            ("rate_limited", d(cur.rate_limited, prev.rate_limited)),
            ("pairing_paired", d(cur.pairing_paired, prev.pairing_paired)),
            (
                "pairing_refused",
                d(cur.pairing_refused, prev.pairing_refused),
            ),
            (
                "approvals_allowed",
                d(cur.approvals_allowed, prev.approvals_allowed),
            ),
            (
                "approvals_denied",
                d(cur.approvals_denied, prev.approvals_denied),
            ),
            (
                "questions_answered",
                d(cur.questions_answered, prev.questions_answered),
            ),
            ("sends_failed", d(cur.sends_failed, prev.sends_failed)),
            ("rooms_created", d(cur.rooms_created, prev.rooms_created)),
            ("rooms_left", d(cur.rooms_left, prev.rooms_left)),
            ("archived", d(cur.archived, prev.archived)),
            ("deleted", d(cur.deleted, prev.deleted)),
        ];
        if rows.iter().all(|(_, n)| *n == 0) {
            return;
        }
        let summary: String = rows
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(k, n)| format!("{k}={n}"))
            .collect::<Vec<_>>()
            .join(" ");
        log::info!(target: "gateway", "gateway: counts {summary}");
        self.logged_counters = cur.clone();
    }

    fn bounded_rooms(&self) -> usize {
        self.state
            .chats
            .values()
            .filter(|b| b.active_room.is_some())
            .count()
            + self.state.users.len()
    }

    /// Apply one executed action's result under the engine lock. Actions can queue follow-ups;
    /// the caller pumps them in order until the outbox is empty.
    pub(crate) fn apply_action(&mut self, action: EngineAction, result: ActionResult, now: u64) {
        match (action, result) {
            (
                EngineAction::Deliver { room, hook, .. },
                ActionResult::Deliver {
                    ok,
                    first_event,
                    failed_class,
                },
            ) => self.apply_deliver_result(room, hook, ok, first_event, failed_class, now),
            (EngineAction::EditCard { .. }, ActionResult::Edit(Err(e))) => {
                log::warn!(target: "gateway", "gateway: card edit failed ({})", e.kind.class());
            }
            (EngineAction::EditCard { .. }, _) => {}
            (EngineAction::LeaveRoom { room, notice }, ActionResult::Leave(result)) => {
                match (notice, result) {
                    (Some(chat_id), Ok(())) => {
                        self.counters.rooms_left += 1;
                        let matched = self
                            .pending_notices
                            .get(&chat_id)
                            .is_some_and(|p| p.room_id == room && p.stage == NoticeStage::Leave);
                        if matched {
                            if let Some(p) = self.pending_notices.remove(&chat_id) {
                                match p.kind {
                                    ChatNoticeKind::Archived => {
                                        if self.state.active_room_of(&chat_id)
                                            == Some(room.as_str())
                                        {
                                            self.state.archive_active_room(&chat_id);
                                        } else if let Some(binding) =
                                            self.state.chats.get_mut(&chat_id)
                                        {
                                            // the chat was reopened in a new room while the
                                            // leave was pending: record the old room only
                                            if !binding.archived_rooms.contains(&room) {
                                                binding.archived_rooms.push(room.clone());
                                            }
                                        }
                                        self.counters.archived += 1;
                                    }
                                    ChatNoticeKind::Deleted => {
                                        if self.state.active_room_of(&chat_id)
                                            == Some(room.as_str())
                                        {
                                            self.state.remove_chat(&chat_id);
                                        }
                                        self.counters.deleted += 1;
                                    }
                                }
                                self.save_state();
                                self.log_counter_deltas();
                            }
                        }
                    }
                    (Some(chat_id), Err(e)) => {
                        self.last_error = Some(e.kind.class().to_string());
                        log::warn!(
                            target: "gateway",
                            "gateway: notice leave failed ({})",
                            e.kind.class()
                        );
                        if let Some(p) = self.pending_notices.get_mut(&chat_id) {
                            if p.room_id == room && p.stage == NoticeStage::Leave {
                                p.in_flight = false;
                            }
                        }
                    }
                    (None, Ok(())) => {
                        self.counters.rooms_left += 1;
                        if self.pairing_leave.as_ref().is_some_and(|p| p.room == room) {
                            self.pairing_leave = None;
                            if self.state.pairing_room.as_deref() == Some(room.as_str()) {
                                self.state.pairing_room = None;
                                self.save_state();
                            }
                        }
                    }
                    (None, Err(e)) => {
                        if self.pairing_leave.as_ref().is_some_and(|p| p.room == room) {
                            self.last_error = Some(e.kind.class().to_string());
                            log::warn!(
                                target: "gateway",
                                "gateway: pairing room leave failed ({})",
                                e.kind.class()
                            );
                            let exhausted = self
                                .pairing_leave
                                .as_ref()
                                .is_some_and(|p| p.attempts >= NOTICE_RETRY_MAX);
                            if exhausted {
                                // the persisted room id stays for the next start
                                self.pairing_leave = None;
                                log::warn!(
                                    target: "gateway",
                                    "gateway: pairing room leave retries exhausted"
                                );
                            } else if let Some(p) = self.pairing_leave.as_mut() {
                                p.in_flight = false;
                                p.next_at = now.saturating_add(retry_backoff_ms(p.attempts));
                            }
                        }
                    }
                }
            }
            (EngineAction::TrustPairingDevice { .. }, ActionResult::Trusted(Err(e))) => {
                let class = e.kind.class();
                self.fail(format!("pairing device not trusted ({class})"));
            }
            (EngineAction::DeclineInvite { .. }, _)
            | (EngineAction::SetRoomTag { .. }, _)
            | (EngineAction::TrustPairingDevice { .. }, _) => {}
            (EngineAction::CheckJoined { room, hook, .. }, ActionResult::Membership(result)) => {
                let reuse = matches!(&result, Ok(true))
                    && self.state.active_room_of(&hook.chat_id) == Some(room.as_str())
                    && !self.pending_notices.contains_key(&hook.chat_id);
                if reuse {
                    self.ensure_agent_open(&hook.chat_id, &hook.meta);
                    self.deliver(&hook.control_room, &format!("https://matrix.to/#/{room}"));
                } else {
                    if let Err(e) = &result {
                        log::warn!(
                            target: "gateway",
                            "gateway: membership check failed ({})",
                            e.kind.class()
                        );
                    }
                    self.queue_leave(&room);
                    self.queue_open_room(
                        &hook.control_room,
                        &hook.sender,
                        &hook.chat_id,
                        &hook.meta,
                    );
                }
            }
            (EngineAction::CreateRoom { hook, .. }, ActionResult::Room(result)) => {
                self.apply_create_result(*hook, result, now)
            }
            (EngineAction::JoinRoom { room, hook }, ActionResult::Joined(result)) => {
                self.apply_join_result(room, hook, result, now)
            }
            (EngineAction::Permission { .. }, ActionResult::Agent(Err(e))) => {
                log::warn!(target: "gateway", "gateway: permission answer failed ({e})");
            }
            (EngineAction::Permission { .. }, ActionResult::Agent(Ok(()))) => {}
            (EngineAction::AnswerQuestion { .. }, ActionResult::Agent(_)) => {}
            (
                EngineAction::FinishSecretRow {
                    chat_id,
                    request_id,
                    name,
                    ..
                },
                ActionResult::Agent(result),
            ) => {
                if result.is_ok() {
                    if let Some(p) = self.pending_secrets.get_mut(&request_id) {
                        p.names.retain(|n| n != &name);
                    }
                    if self
                        .pending_secrets
                        .get(&request_id)
                        .is_some_and(|p| p.names.is_empty())
                    {
                        self.pending_secrets.remove(&request_id);
                    }
                } else {
                    log::warn!(target: "gateway", "gateway: secret answer failed");
                }
                let _ = chat_id;
            }
            (
                EngineAction::CancelAgent {
                    error_room: Some(room),
                    ..
                },
                ActionResult::Agent(Err(_)),
            ) => {
                self.queue_deliver(&room, "Could not stop the turn.");
            }
            (EngineAction::CancelAgent { .. }, _) => {}
            (EngineAction::SendAgent { error_room, .. }, ActionResult::Agent(Err(_))) => {
                self.queue_deliver(&error_room, "Could not send the message.");
            }
            (EngineAction::SendAgent { .. }, _) => {}
            (EngineAction::CloseChat { .. }, _) => {}
            (EngineAction::SetModel { room, ok_text, .. }, ActionResult::Agent(result)) => {
                match result {
                    Ok(()) => self.queue_deliver(&room, &ok_text),
                    Err(_) => self.queue_deliver(&room, "Could not set the model."),
                }
            }
            (
                EngineAction::SettingString {
                    key, value, follow, ..
                },
                ActionResult::Setting(Ok(())),
            ) => {
                self.settings_error = None;
                self.apply_setting_string_ok(&key, &value, now);
                self.finish_setting_ok(follow, now);
            }
            (
                EngineAction::SettingStrings {
                    entries, follow, ..
                },
                ActionResult::Setting(Ok(())),
            ) => {
                self.settings_error = None;
                for (key, value) in &entries {
                    self.apply_setting_string_ok(key, value, now);
                }
                self.finish_setting_ok(follow, now);
            }
            (
                EngineAction::SettingList {
                    key,
                    values,
                    follow,
                    ..
                },
                ActionResult::Setting(Ok(())),
            ) => {
                self.settings_error = None;
                self.apply_setting_list_ok(&key, &values, now);
                self.finish_setting_ok(follow, now);
            }
            (
                EngineAction::SettingString {
                    rollback, follow, ..
                },
                ActionResult::Setting(Err(e)),
            )
            | (
                EngineAction::SettingStrings {
                    rollback, follow, ..
                },
                ActionResult::Setting(Err(e)),
            )
            | (
                EngineAction::SettingList {
                    rollback, follow, ..
                },
                ActionResult::Setting(Err(e)),
            ) => {
                if let Some(prev) = rollback {
                    self.config = *prev;
                    self.transport.set_allowlist(&self.config.allowlist);
                    let _ = self.sync_mode(now);
                }
                self.fail_setting(e);
                self.finish_setting_fail(follow);
            }
            (EngineAction::SettingString { .. }, _)
            | (EngineAction::SettingStrings { .. }, _)
            | (EngineAction::SettingList { .. }, _) => {}
            (EngineAction::FetchExcerpt { chat_id, turn_id }, ActionResult::Excerpt(excerpt)) => {
                let matched = self.pending_turns.get_mut(&chat_id).and_then(|turns| {
                    turns
                        .iter_mut()
                        .find(|turn| turn.changes.as_ref().is_some_and(|c| c.turn_id == turn_id))
                });
                if let Some(turn) = matched {
                    turn.excerpt = excerpt;
                    turn.excerpt_pending = false;
                    self.flush_turn(&chat_id);
                }
            }
            (EngineAction::Deliver { .. }, _) => {}
            (EngineAction::LeaveRoom { .. }, _) => {}
            (EngineAction::CheckJoined { .. }, _) => {}
            (EngineAction::CreateRoom { .. }, _) => {}
            (EngineAction::JoinRoom { .. }, _) => {}
            (EngineAction::Permission { .. }, _) => {}
            (EngineAction::AnswerQuestion { .. }, _) => {}
            (EngineAction::FinishSecretRow { .. }, _) => {}
            (EngineAction::SetModel { .. }, _) => {}
            (EngineAction::FetchExcerpt { .. }, _) => {}
            (
                EngineAction::TakeOverRequest {
                    chat_id,
                    room_id,
                    host_device_id,
                    owner_device_id,
                },
                ActionResult::OwnershipStarted,
            ) => {
                let agent = Arc::clone(&self.agent);
                let notify = Arc::clone(&self.notify);
                let task_chat = chat_id.clone();
                let task_room = room_id.clone();
                let task_owner = owner_device_id.clone();
                let spawned = self.spawner.spawn("gateway-takeover", move |token| {
                    let result =
                        agent.request_ownership(&task_chat, &host_device_id, &task_owner, &token);
                    notify(
                        task_chat.clone(),
                        AgentNotification::OwnershipAnswered {
                            room_id: task_room,
                            owner_device_id: task_owner,
                            result,
                        },
                    );
                });
                if let Err(e) = spawned {
                    log::warn!(target: "gateway", "gateway: take-over ask did not start ({e})");
                    self.takes.remove(&chat_id);
                    self.deliver(&room_id, "Could not reach that chat's device.");
                }
            }
            (
                EngineAction::AdoptTakenOver {
                    chat_id, room_id, ..
                },
                ActionResult::Adopted(Ok(())),
            ) => {
                self.opened.remove(&chat_id);
                self.deliver(&room_id, "Taken over.");
            }
            (EngineAction::AdoptTakenOver { room_id, .. }, ActionResult::Adopted(Err(_))) => {
                self.deliver(&room_id, "Could not take over the chat.");
            }
            (EngineAction::TakeOverRequest { .. }, _)
            | (EngineAction::AdoptTakenOver { .. }, _) => {}
        }
        self.log_counter_deltas();
    }

    fn apply_deliver_result(
        &mut self,
        room: String,
        hook: DeliverHook,
        ok: bool,
        first_event: Option<EventId>,
        failed_class: Option<String>,
        now: u64,
    ) {
        if ok {
            if !matches!(hook, DeliverHook::Failure) {
                self.clear_error();
            }
            match hook {
                DeliverHook::Plain | DeliverHook::Failure => {}
                DeliverHook::Notice {
                    chat_id,
                    room_id,
                    kind,
                } => {
                    let matched = self.pending_notices.get(&chat_id).is_some_and(|p| {
                        p.room_id == room_id && p.kind == kind && p.stage == NoticeStage::Deliver
                    });
                    if matched {
                        if let Some(p) = self.pending_notices.get_mut(&chat_id) {
                            p.stage = NoticeStage::Leave;
                            p.in_flight = true;
                        }
                        self.queue_notice_leave(&chat_id, &room_id);
                    }
                }
                DeliverHook::ApprovalCard {
                    chat_id,
                    request_id,
                    body,
                    approvable,
                    shell,
                } => {
                    if shell && !self.config.command_approvals {
                        // the switch went off while the card was in flight: deny and close it
                        self.queue_permission(&chat_id, &request_id, PermissionDecision::Deny);
                        self.counters.approvals_denied += 1;
                        if let Some(card_event_id) = first_event {
                            self.queue_edit_card(&room, &card_event_id, &body, "Denied");
                        }
                    } else if let Some(allowed) = self.resolved_approvals.remove(&request_id) {
                        // the request resolved before its card was sent (G20): close it
                        if let Some(card_event_id) = first_event {
                            self.queue_edit_card(
                                &room,
                                &card_event_id,
                                &body,
                                if allowed { "Allowed" } else { "Denied" },
                            );
                        }
                    } else if let Some(card_event_id) = first_event {
                        self.card_approvals
                            .insert((room.clone(), card_event_id.clone()), request_id.clone());
                        self.pending_approvals.insert(
                            request_id.clone(),
                            PendingApproval {
                                request_id,
                                chat_id,
                                room_id: room,
                                card_event_id,
                                body,
                                approvable,
                                shell,
                                expires_at: now.saturating_add(self.config.approval_timeout_ms()),
                            },
                        );
                    } else {
                        self.queue_permission(&chat_id, &request_id, PermissionDecision::Deny);
                        self.counters.approvals_denied += 1;
                    }
                }
                DeliverHook::QuestionCard {
                    chat_id,
                    request_id,
                    body,
                    questions,
                } => {
                    if let Some(answered) = self.resolved_questions.remove(&request_id) {
                        if let Some(card_event_id) = first_event {
                            self.queue_edit_card(
                                &room,
                                &card_event_id,
                                &body,
                                if answered { "Answered" } else { "Skipped" },
                            );
                        }
                    } else if let Some(card_event_id) = first_event {
                        self.pending_questions.insert(
                            request_id.clone(),
                            PendingQuestion {
                                request_id,
                                chat_id,
                                room_id: room,
                                card_event_id,
                                body,
                                questions,
                                expires_at: now.saturating_add(self.config.approval_timeout_ms()),
                            },
                        );
                    } else {
                        self.queue_answer_question(&chat_id, &request_id, None);
                    }
                }
            }
        } else {
            if let Some(class) = failed_class {
                log::warn!(target: "gateway", "gateway: send failed ({class})");
                self.last_error = Some(class);
            }
            self.counters.sends_failed += 1;
            match hook {
                DeliverHook::Plain | DeliverHook::Failure => {}
                DeliverHook::Notice {
                    chat_id,
                    room_id,
                    kind,
                } => {
                    if let Some(p) = self.pending_notices.get_mut(&chat_id) {
                        if p.room_id == room_id && p.kind == kind && p.stage == NoticeStage::Deliver
                        {
                            p.in_flight = false;
                        }
                    }
                }
                DeliverHook::ApprovalCard {
                    chat_id,
                    request_id,
                    ..
                } => {
                    self.queue_permission(&chat_id, &request_id, PermissionDecision::Deny);
                    self.counters.approvals_denied += 1;
                }
                DeliverHook::QuestionCard {
                    chat_id,
                    request_id,
                    ..
                } => {
                    self.queue_answer_question(&chat_id, &request_id, None);
                }
            }
        }
    }

    fn apply_create_result(
        &mut self,
        hook: CreateHook,
        result: Result<RoomId, TransportError>,
        now: u64,
    ) {
        match result {
            Ok(room) => {
                self.counters.rooms_created += 1;
                match hook {
                    CreateHook::New {
                        control_room,
                        project_name,
                        project_path,
                        backend,
                        model,
                        project_agent_ignored,
                    } => {
                        let chat_id = uuid::Uuid::new_v4().to_string();
                        let created = self.create_chat_note(
                            &chat_id,
                            Some(backend.as_str()),
                            project_name.as_deref(),
                            project_path.as_deref(),
                            model.as_deref(),
                            now,
                        );
                        match created {
                            Ok(meta) => {
                                self.state.bind_chat(&chat_id, &room);
                                let user = self
                                    .state
                                    .control_user_of(&control_room)
                                    .map(str::to_string);
                                self.state.set_chat_user(&chat_id, user);
                                self.save_state();
                                self.ensure_agent_open(&chat_id, &meta);
                                self.queue_deliver(
                                    &control_room,
                                    &if project_agent_ignored {
                                        format!("Unknown project agent ignored; using {backend}")
                                    } else {
                                        format!("Agent: {backend}")
                                    },
                                );
                                self.queue_deliver(
                                    &control_room,
                                    &format!("https://matrix.to/#/{room}"),
                                );
                            }
                            Err(_) => {
                                self.queue_leave(&room);
                                self.queue_deliver(&control_room, "Could not create the chat.");
                            }
                        }
                    }
                    CreateHook::Open {
                        control_room,
                        chat_id,
                        meta,
                    } => {
                        self.state.bind_chat(&chat_id, &room);
                        let user = self
                            .state
                            .control_user_of(&control_room)
                            .map(str::to_string);
                        self.state.set_chat_user(&chat_id, user);
                        self.save_state();
                        self.ensure_agent_open(&chat_id, &meta);
                        self.queue_deliver(&control_room, &format!("https://matrix.to/#/{room}"));
                    }
                }
            }
            Err(e) => {
                log::warn!(
                    target: "gateway",
                    "gateway: room create failed ({})",
                    e.kind.class()
                );
                self.last_error = Some(e.kind.class().to_string());
                let control_room = match hook {
                    CreateHook::New { control_room, .. }
                    | CreateHook::Open { control_room, .. } => control_room,
                };
                self.queue_deliver(&control_room, "Could not create the room.");
            }
        }
    }

    fn apply_join_result(
        &mut self,
        room: String,
        hook: JoinHook,
        result: Result<JoinedRoom, TransportError>,
        now: u64,
    ) {
        match hook {
            JoinHook::Control {
                room_id, sender, ..
            } => {
                self.pending_control_joins.remove(&sender);
                match result {
                    Ok(JoinedRoom {
                        messages,
                        is_direct,
                    }) => {
                        if !is_direct {
                            // other people are in it: a group room is declined, as its invite is
                            self.counters.ignored += 1;
                            self.queue_decline(&room_id);
                        } else {
                            // a new DM replaces the old control room: bind it, leave the
                            // old one, and feed the invite's first messages (G5, G19)
                            let previous = self
                                .state
                                .control_room_of(&sender)
                                .filter(|old| *old != room_id)
                                .map(str::to_string);
                            self.state.bind_control(&sender, &room_id);
                            self.save_state();
                            if let Some(old) = previous {
                                self.queue_leave(&old);
                            }
                            for msg in messages {
                                self.handle_message(msg, now);
                            }
                        }
                    }
                    Err(e) => {
                        self.last_error = Some(e.kind.class().to_string());
                        self.queue_decline(&room_id);
                    }
                }
            }
            JoinHook::Pairing {
                room_id,
                sender,
                code_expires_at,
                ..
            } => match result {
                Ok(JoinedRoom {
                    messages,
                    is_direct,
                }) => {
                    let timeout_at = now.saturating_add(PAIRING_ROOM_MAX_MS).min(code_expires_at);
                    if let Some(live) = self.pairing_live.as_mut() {
                        if live.room_id == room_id {
                            live.timeout_at = timeout_at;
                            live.is_direct = is_direct;
                        }
                    }
                    let mut wrong = false;
                    let mut paired = false;
                    for msg in messages.into_iter().take(10) {
                        if msg.sender != sender || msg.room_id != room_id || !msg.encrypted {
                            continue;
                        }
                        let Parsed::Command(Ok(Command::Pair { code })) =
                            commands::parse(&msg.body)
                        else {
                            continue;
                        };
                        match self.try_pair(&msg, &code, now) {
                            PairOutcome::Paired => {
                                paired = true;
                                break;
                            }
                            PairOutcome::Wrong => wrong = true,
                            PairOutcome::Throttled => {}
                        }
                    }
                    if wrong && !paired && !self.pairing_pending && self.pairing_live.is_some() {
                        self.pairing_live = None;
                        self.request_pairing_leave(&room_id);
                        let _ = self.sync_mode(now);
                    }
                }
                Err(e) => {
                    self.last_error = Some(e.kind.class().to_string());
                    self.counters.ignored += 1;
                    if self
                        .pairing_live
                        .as_ref()
                        .is_some_and(|p| p.room_id == room)
                    {
                        self.pairing_live = None;
                        self.state.pairing_room = None;
                        self.save_state();
                    }
                    self.queue_decline(&room_id);
                }
            },
        }
        let _ = room;
    }

    /// Replace the configuration (a host settings write) and recompute the connection mode.
    /// Removing a user from the allowlist cancels their chats' turns, denies open cards and
    /// detaches their rooms so no further output is delivered (issue #121 G9).
    pub fn set_config(&mut self, config: GatewayConfig, now: u64) {
        self.config = config;
        // a confirmed host settings write resolves an earlier settings-write failure
        self.settings_error = None;
        self.transport.set_allowlist(&self.config.allowlist);
        let removed: Vec<String> = self
            .state
            .chats
            .iter()
            .filter_map(|(chat_id, binding)| {
                let user = binding.user_id.as_deref()?;
                (!self.config.allowed(user) && binding.active_room.is_some())
                    .then(|| chat_id.clone())
            })
            .collect();
        for chat_id in removed {
            self.reset_chat_state(&chat_id);
            self.outbox.push_back(EngineAction::CancelAgent {
                chat_id: chat_id.clone(),
                error_room: None,
            });
            self.opened.remove(&chat_id);
            self.pending_notices.remove(&chat_id);
            self.state.detach_chat_room(&chat_id);
        }
        // fail closed: turning command approvals off revokes every pending shell card (its Allow
        // reaction can no longer run a shell command)
        if !self.config.command_approvals {
            let shell_ids: Vec<String> = self
                .pending_approvals
                .iter()
                .filter(|(_, p)| p.shell)
                .map(|(id, _)| id.clone())
                .collect();
            for id in shell_ids {
                if let Some(p) = self.pending_approvals.remove(&id) {
                    self.card_approvals
                        .remove(&(p.room_id.clone(), p.card_event_id.clone()));
                    self.queue_permission(&p.chat_id, &p.request_id, PermissionDecision::Deny);
                    self.edit_card(&p.room_id, &p.card_event_id, &p.body, "Denied");
                    self.counters.approvals_denied += 1;
                }
            }
        }
        if !self.state.chats.is_empty() {
            self.save_state();
        }
        self.sync_mode(now);
    }

    // ---- connection mode / pairing code ------------------------------------------------

    /// The mode the current configuration and pairing code call for.
    pub fn desired_mode(&mut self, now: u64) -> ConnectionMode {
        if !self.config.is_configured() {
            return ConnectionMode::Idle;
        }
        // Full mode never depends on the pairing store: no disk read on the worker's tick
        if !self.config.allowlist.is_empty() {
            return ConnectionMode::Full;
        }
        let pairing = match store::outstanding_pairing(&self.gateway_dir, now) {
            Ok(p) => p,
            Err(e) => {
                self.fail(e);
                None
            }
        };
        if pairing.is_some() {
            ConnectionMode::PairingOnly
        } else {
            ConnectionMode::Idle
        }
    }

    /// Ask the transport to match an already computed desired mode; records a failure class.
    fn apply_mode(&mut self, mode: ConnectionMode) {
        if mode != self.mode {
            match self.transport.set_mode(mode) {
                Ok(()) => self.mode = mode,
                Err(e) => {
                    log::warn!(target: "gateway", "gateway: transport mode {} failed", e.kind.class());
                    self.last_error = Some(e.kind.class().to_string());
                }
            }
        }
        if self.mode != ConnectionMode::Idle {
            self.rearm_pairing_leave();
        }
    }

    /// Re-arm a persisted pairing-room leave that earlier retries gave up on, once a session can
    /// actually leave the room. Never touches one already armed; the attempt cap still bounds
    /// genuine network failures while logged in.
    fn rearm_pairing_leave(&mut self) {
        if self.pairing_leave.is_some() || !self.transport.status().logged_in {
            return;
        }
        if let Some(room) = self.state.pairing_room.clone() {
            // the live pairing room is persisted while pairing is in progress; only an orphaned
            // room (no live pairing bound to it) needs a leave re-armed
            if self
                .pairing_live
                .as_ref()
                .is_some_and(|live| live.room_id == room)
            {
                return;
            }
            self.pairing_leave = Some(PendingPairingLeave {
                room,
                attempts: 0,
                next_at: 0,
                in_flight: false,
            });
        }
    }

    /// Ask the transport to match the desired mode; records the class of a failure.
    pub fn sync_mode(&mut self, now: u64) -> ConnectionMode {
        let mode = self.desired_mode(now);
        self.apply_mode(mode);
        mode
    }

    /// Issue a one-time pairing code (`gateway.pairing.code`). Replaces any outstanding code and
    /// closes a live pairing room bound to the old one.
    #[cfg(test)]
    pub fn issue_pairing_code(&mut self, now: u64) -> Result<store::IssuedPairingCode, String> {
        if self.begin_pairing_code().is_some() {
            self.pump_local(now);
        }
        self.finish_pairing_code(now)
    }

    /// Take the live pairing room (if any); replacing a code queues the old room's leave through
    /// the retried pairing-leave path, keeping it persisted until the leave succeeds.
    pub fn begin_pairing_code(&mut self) -> Option<RoomId> {
        let live = self.pairing_live.take().map(|live| live.room_id);
        if let Some(room) = &live {
            self.request_pairing_leave(room);
        }
        live
    }

    /// Issue the new pairing code and apply the connection mode.
    pub fn finish_pairing_code(&mut self, now: u64) -> Result<store::IssuedPairingCode, String> {
        let issued = store::issue_pairing(&self.gateway_dir, now)?;
        self.sync_mode(now);
        Ok(issued)
    }

    /// Log the bot in (`gateway.login`). The password/token is passed to the transport only and
    /// never stored or logged; the session lives in the SDK sqlite store.
    #[cfg(test)]
    pub fn login(&mut self, request: LoginRequest, now: u64) -> Result<LoginInfo, String> {
        let (request, transport) = self.prepare_login(request)?;
        let result = transport.login(request.clone());
        let info = match result {
            Ok(info) => info,
            Err(e) => return Err(self.record_login_failure(e)),
        };
        let entries = self.login_setting_entries(&info, &request);
        if !entries.is_empty() {
            let written = match self.settings.clone() {
                Some(writer) => {
                    let pairs: Vec<(&str, &str)> = entries
                        .iter()
                        .map(|(k, v)| (k.as_str(), v.as_str()))
                        .collect();
                    writer.set_strings(&pairs)
                }
                None => Ok(()),
            };
            if let Err(e) = written {
                let _ = transport.rollback_login();
                self.fail_login_settings(e);
                return Err("settings".into());
            }
        }
        transport.confirm_login();
        self.finish_login(&info, &entries, now);
        Ok(info)
    }

    /// Validate and normalise the login request. Nothing in the config, settings or session is
    /// touched here: the transport login runs outside the engine lock and only a successful
    /// answer writes the homeserver/user through [`Engine::finish_login`].
    pub fn prepare_login(
        &mut self,
        request: LoginRequest,
    ) -> Result<(LoginRequest, Arc<dyn GatewayTransport>), String> {
        let request = LoginRequest {
            homeserver: request.homeserver.trim().to_string(),
            user: request.user.trim().to_string(),
            password: request.password.filter(|p| !p.is_empty()),
            access_token: request.access_token.filter(|t| !t.is_empty()),
        };
        if request.homeserver.is_empty() || request.user.is_empty() {
            return Err("homeserver and user are required".into());
        }
        if request.password.is_none() && request.access_token.is_none() {
            return Err("password or access token is required".into());
        }
        Ok((request, self.transport()))
    }

    /// The host settings entries a successful login changes (`gateway.homeserver` /
    /// `gateway.bot-user`), written as one atomic host mutation.
    pub fn login_setting_entries(
        &self,
        info: &LoginInfo,
        request: &LoginRequest,
    ) -> Vec<(String, String)> {
        let mut entries = Vec::new();
        if request.homeserver != self.config.homeserver {
            entries.push((keys::HOMESERVER.into(), request.homeserver.clone()));
        }
        if info.user_id != self.config.bot_user {
            entries.push((keys::BOT_USER.into(), info.user_id.clone()));
        }
        entries
    }

    /// The host settings writer the login settings write goes through (outside the engine lock).
    pub fn login_settings_writer(&self) -> Option<Arc<dyn SettingsWriter>> {
        self.settings.clone()
    }

    /// Record a class-only transport login failure and return its class.
    pub fn record_login_failure(&mut self, e: TransportError) -> String {
        let class = e.kind.class();
        log::warn!(target: "gateway", "gateway: login failed ({class})");
        self.last_error = Some(class.to_string());
        class.to_string()
    }

    /// Record a failed login settings write (the transport was rolled back).
    pub fn fail_login_settings(&mut self, detail: impl Into<String>) {
        self.fail_setting(detail);
    }

    /// Record a failed host settings write from a control command (`gateway.config.set`).
    pub fn fail_settings_write(&mut self, detail: impl Into<String>) {
        self.fail_setting(detail);
    }

    /// Confirm a successful host settings write from a control command.
    pub fn confirm_settings_written(&mut self) {
        self.settings_error = None;
    }

    /// Commit a successful login whose host settings are already saved: apply the entries to the
    /// in-memory config and recompute the connection mode.
    pub fn finish_login(&mut self, info: &LoginInfo, entries: &[(String, String)], now: u64) {
        let _ = info;
        for (key, value) in entries {
            self.apply_setting_string_ok(key, value, now);
        }
        // a login that wrote no settings has not resolved an earlier settings write failure
        if !entries.is_empty() {
            self.settings_error = None;
        }
        self.clear_error();
        self.synced = false;
        self.sync_mode(now);
        self.rearm_pairing_leave();
        self.retry_pairing_leave(now);
    }

    /// Record a class-only transport failure on the `gateway.status` error field.
    pub fn record_error_class(&mut self, class: &str) {
        self.last_error = Some(class.to_string());
    }

    #[cfg(test)]
    pub fn reconcile_calls(&self) -> u64 {
        self.reconcile_calls
    }

    #[cfg(test)]
    pub fn status(&mut self, now: u64) -> GatewayStatusData {
        let transport = self.transport();
        let transport_status = transport.status();
        let sas = transport.pending_sas();
        self.status_with(now, transport_status, sas)
    }

    /// The status facts from transport reads the caller already made outside the engine lock.
    pub fn status_with(
        &mut self,
        now: u64,
        transport_status: TransportStatus,
        sas: Option<SasInfo>,
    ) -> GatewayStatusData {
        let _ = now;
        let state = if !self.config.is_configured() {
            "unconfigured"
        } else {
            match self.mode {
                ConnectionMode::Idle => "off",
                ConnectionMode::PairingOnly => "pairing",
                ConnectionMode::Full => {
                    if !transport_status.logged_in {
                        "off"
                    } else if self.synced {
                        "connected"
                    } else {
                        "connecting"
                    }
                }
            }
        };
        GatewayStatusData {
            state: state.to_string(),
            sas,
            allowlist: self.config.allowlist.clone(),
            rooms: self.bounded_rooms(),
            last_error: self
                .settings_error
                .clone()
                .or_else(|| self.last_error.clone())
                .or(transport_status.last_error),
        }
    }

    // ---- the worker's one sync pass ----------------------------------------------------

    /// One sync pass: apply the mode, pull transport events (full or pairing-only, never idle),
    /// feed them in order, then tick. Every failure is recorded by class only.
    /// One sync pass, returning `false` when the transport call failed (the worker's reconnect
    /// backoff). Idle/logged-out passes are `true` (no error).
    #[cfg(test)]
    pub fn sync(&mut self, now: u64) -> bool {
        if !self.prepare_sync(now) {
            self.tick(now);
            self.pump_local(now);
            return true;
        }
        let transport = self.transport();
        let result = transport.sync_once();
        let synced = self.apply_sync(result, now);
        self.pump_local(now);
        synced
    }

    /// Decide whether a sync pass is needed (mode applied, logged in); the transport call itself
    /// is the caller's, outside the engine lock.
    pub fn prepare_sync(&mut self, now: u64) -> bool {
        self.sync_mode(now);
        if self.mode == ConnectionMode::Idle {
            return false;
        }
        self.transport.status().logged_in
    }

    /// Apply one sync pass's events (or class-only failure) and run the time-driven work.
    pub fn apply_sync(
        &mut self,
        result: Result<Vec<TransportEvent>, TransportError>,
        now: u64,
    ) -> bool {
        let ok = match result {
            Ok(events) => {
                for event in events {
                    self.handle_transport_event(event, now);
                }
                self.synced = true;
                self.clear_error();
                true
            }
            Err(e) => {
                log::warn!(target: "gateway", "gateway: sync failed ({})", e.kind.class());
                self.last_error = Some(e.kind.class().to_string());
                self.synced = false;
                false
            }
        };
        self.tick(now);
        self.log_counter_deltas();
        ok
    }

    /// Time-driven work: pairing-room/code timeout, approval/question timeouts, pending turn
    /// flush, and the note reconcile (archive/delete).
    pub fn tick(&mut self, now: u64) {
        let _ = self.sync_mode(now);
        self.retry_pairing_leave(now);
        self.retry_pending_notices(now);
        // an Error that no TurnFinished followed is posted on its own (G4)
        let errors: Vec<(String, String)> = self
            .error_pending
            .iter()
            .filter(|(_, (_, at))| now >= *at)
            .map(|(chat, (text, _))| (chat.clone(), text.clone()))
            .collect();
        for (chat_id, text) in errors {
            self.error_pending.remove(&chat_id);
            self.turn_error.remove(&chat_id);
            if let Some(room) = self.state.active_room_of(&chat_id).map(str::to_string) {
                self.deliver(&room, &text);
            }
        }
        // pairing room timeout or code expiry
        if let Some(live) = &self.pairing_live {
            let expired = now >= live.timeout_at
                || matches!(store::outstanding_pairing(&self.gateway_dir, now), Ok(None));
            if expired {
                let room = live.room_id.clone();
                self.pairing_live = None;
                self.request_pairing_leave(&room);
            }
        }
        // approval timeouts resolve as Deny
        let expired: Vec<String> = self
            .pending_approvals
            .iter()
            .filter(|(_, p)| now >= p.expires_at)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(p) = self.pending_approvals.remove(&id) {
                self.card_approvals
                    .remove(&(p.room_id.clone(), p.card_event_id.clone()));
                self.queue_permission(&p.chat_id, &p.request_id, PermissionDecision::Deny);
                self.queue_edit_card(&p.room_id, &p.card_event_id, &p.body, "Denied");
                self.counters.approvals_denied += 1;
            }
        }
        // question timeouts resolve as skipped/denied
        let expired: Vec<String> = self
            .pending_questions
            .iter()
            .filter(|(_, p)| now >= p.expires_at)
            .map(|(id, _)| id.clone())
            .collect();
        for id in expired {
            if let Some(p) = self.pending_questions.remove(&id) {
                self.queue_answer_question(&p.chat_id, &p.request_id, None);
                self.queue_edit_card(&p.room_id, &p.card_event_id, &p.body, "Skipped");
            }
        }
        // pending turns whose TurnChanges did not arrive in time
        let due: Vec<String> = self
            .pending_turns
            .iter()
            .filter(|(_, turns)| {
                turns
                    .front()
                    .is_some_and(|p| !p.excerpt_pending && now >= p.flush_at)
            })
            .map(|(c, _)| c.clone())
            .collect();
        for chat_id in due {
            self.flush_turn(&chat_id);
        }
        if now.saturating_sub(self.last_reconcile) >= RECONCILE_INTERVAL_MS {
            self.last_reconcile = now;
            self.reconcile_chats(now);
        }
        self.log_counter_deltas();
    }

    // ---- message delivery --------------------------------------------------------------

    /// Send one message to a room (queued; `execute_deliver` splits at 16 KiB, retries each part
    /// twice then posts one failure line). The action runs outside the engine lock.
    fn deliver(&mut self, room_id: &str, text: &str) {
        self.queue_deliver(room_id, text);
    }

    fn edit_card(&mut self, room_id: &str, event_id: &str, original: &str, status: &str) {
        self.queue_edit_card(room_id, event_id, original, status);
    }

    // ---- transport events --------------------------------------------------------------

    pub fn handle_transport_event(&mut self, event: TransportEvent, now: u64) {
        match event {
            TransportEvent::Message(m) => self.handle_message(m, now),
            TransportEvent::Attachment(m) => self.handle_attachment(m, now),
            TransportEvent::Reaction(r) => self.handle_reaction(r, now),
            TransportEvent::Membership(m) => self.handle_membership(m),
            TransportEvent::Invite(i) => self.handle_invite(i, now),
            TransportEvent::Ignored => {
                self.counters.ignored += 1;
            }
        }
        self.log_counter_deltas();
    }

    fn room_kind(&self, room_id: &str) -> Option<RoomKind> {
        if self
            .pairing_live
            .as_ref()
            .is_some_and(|p| p.room_id == room_id)
        {
            return Some(RoomKind::Pairing);
        }
        if self.state.chat_of_room(room_id).is_some() {
            return Some(RoomKind::Chat);
        }
        if self.state.control_user_of(room_id).is_some() {
            return Some(RoomKind::Control);
        }
        None
    }

    fn authorized(&mut self, sender: &str, device: Option<&str>, verified: bool) -> bool {
        if policy::sender_allowed(&self.config, sender, device, verified) {
            true
        } else {
            self.counters.unverified += 1;
            self.counters.ignored += 1;
            false
        }
    }

    fn turn_rate_ok(&mut self, user: &str, now: u64) -> bool {
        if self
            .turn_rate
            .allow(user, now, USER_TURNS_PER_MINUTE, USER_TURN_WINDOW_MS)
        {
            true
        } else {
            self.counters.rate_limited += 1;
            false
        }
    }

    /// A photo, file, voice note or video in a bound room from someone the bot answers: one line
    /// that it cannot read it. Anyone else gets the silence every other event gets.
    fn handle_attachment(&mut self, m: MessageEvent, now: u64) {
        let Some(kind) = self.admit(&m) else {
            return;
        };
        if kind != RoomKind::Pairing
            && self.may_drive(kind, &m)
            && self
                .attachment_lines
                .allow(&m.room_id, now, 1, ATTACHMENT_LINE_WINDOW_MS)
        {
            self.deliver(&m.room_id, "Only text messages work here.");
        }
    }

    /// The checks every incoming room event passes first: not seen before, encrypted, and in a
    /// room the gateway knows.
    fn admit(&mut self, m: &MessageEvent) -> Option<RoomKind> {
        if !m.event_id.is_empty() {
            let key = (m.room_id.clone(), m.event_id.clone());
            if !self.seen_events.insert(key.clone()) {
                self.counters.ignored += 1;
                return None;
            }
            self.seen_event_order.push_back(key);
            if self.seen_event_order.len() > 4096 {
                if let Some(old) = self.seen_event_order.pop_front() {
                    self.seen_events.remove(&old);
                }
            }
        }
        if !m.encrypted {
            self.counters.refused_unencrypted += 1;
            self.counters.ignored += 1;
            return None;
        }
        let kind = self.room_kind(&m.room_id);
        if kind.is_none() {
            self.counters.ignored += 1;
        }
        kind
    }

    /// May the sender of `m` drive this bound room: an allowlisted user's verified device, and in
    /// a control room its own user?
    fn may_drive(&mut self, kind: RoomKind, m: &MessageEvent) -> bool {
        let owner_ok = kind != RoomKind::Control
            || self.state.control_user_of(&m.room_id) == Some(m.sender.as_str());
        if !owner_ok {
            self.counters.ignored += 1;
            return false;
        }
        self.authorized(&m.sender, m.sender_device.as_deref(), m.device_verified)
    }

    fn handle_message(&mut self, m: MessageEvent, now: u64) {
        let Some(kind) = self.admit(&m) else {
            return;
        };
        match kind {
            RoomKind::Pairing => self.handle_pairing_message(&m, now),
            RoomKind::Chat => {
                let Some(chat_id) = self.state.chat_of_room(&m.room_id).map(str::to_string) else {
                    return;
                };
                if self.may_drive(kind, &m) {
                    self.handle_chat_message(&chat_id, &m, now);
                }
            }
            RoomKind::Control => {
                if self.may_drive(kind, &m) {
                    self.handle_control_message(&m, now);
                }
            }
        }
    }

    fn handle_pairing_message(&mut self, m: &MessageEvent, now: u64) {
        let Some(live) = &self.pairing_live else {
            return;
        };
        if live.room_id != m.room_id || live.user_id != m.sender {
            self.counters.ignored += 1;
            return;
        }
        let Parsed::Command(Ok(Command::Pair { code })) = commands::parse(&m.body) else {
            self.counters.ignored += 1;
            return;
        };
        if matches!(self.try_pair(m, &code, now), PairOutcome::Wrong) {
            // wrong or expired code: leave the room, allowlist unchanged, no reply
            if let Some(live) = self.pairing_live.take() {
                self.request_pairing_leave(&live.room_id);
                let _ = self.sync_mode(now);
            }
        }
    }

    fn try_pair(&mut self, m: &MessageEvent, code: &str, now: u64) -> PairOutcome {
        if self.pairing_pending {
            return PairOutcome::Throttled;
        }
        let Some(live) = self.pairing_live.clone() else {
            return PairOutcome::Throttled;
        };
        if live.user_id != m.sender || live.room_id != m.room_id {
            return PairOutcome::Throttled;
        }
        if !self
            .pair_attempts
            .allow(&m.sender, now, PAIR_ATTEMPTS_MAX, PAIR_ATTEMPT_WINDOW_MS)
        {
            self.counters.ignored += 1;
            return PairOutcome::Throttled;
        }
        // verify without consuming: the code and the pairing room stay live until the
        // allowlist write succeeds
        let verified = match store::verify_pairing(&self.gateway_dir, code, now) {
            Ok(v) => v,
            Err(e) => {
                self.fail(e);
                false
            }
        };
        if !verified {
            self.counters.pairing_refused += 1;
            return PairOutcome::Wrong;
        }
        self.pairing_pending = true;
        let rollback = self.config.clone();
        self.config.allow_once(&m.sender);
        self.transport.set_allowlist(&self.config.allowlist);
        let allowlist = self.config.allowlist.clone();
        self.set_setting_list(
            keys::ALLOWLIST,
            &allowlist,
            Some(rollback),
            SettingFollow::Pair {
                room_id: live.room_id.clone(),
                sender: m.sender.clone(),
                sender_device: m.sender_device.clone(),
                is_direct: live.is_direct,
            },
        );
        PairOutcome::Paired
    }

    fn handle_invite(&mut self, invite: InviteEvent, now: u64) {
        if !invite.encrypted {
            self.counters.refused_unencrypted += 1;
            self.counters.ignored += 1;
            self.queue_decline(&invite.room_id);
            return;
        }
        if self.config.allowed(&invite.sender) {
            // an allowlisted user's encrypted direct (DM) invite joins as their control room
            // when they have none yet and there is no join in flight; any other invite (including
            // an encrypted non-direct group room) is declined without joining
            if self.state.control_room_of(&invite.sender) == Some(invite.room_id.as_str())
                || self.pending_control_joins.contains(&invite.sender)
                || !invite.is_direct
            {
                self.queue_decline(&invite.room_id);
                return;
            }
            self.pending_control_joins.insert(invite.sender.clone());
            let room_id = invite.room_id.clone();
            self.outbox.push_back(EngineAction::JoinRoom {
                room: invite.room_id.clone(),
                hook: JoinHook::Control {
                    room_id,
                    sender: invite.sender.clone(),
                    is_direct: invite.is_direct,
                },
            });
            return;
        }
        // unlisted sender: only a pairing room with an outstanding unexpired code
        let pairing = match store::outstanding_pairing(&self.gateway_dir, now) {
            Ok(p) => p,
            Err(e) => {
                self.fail(e);
                None
            }
        };
        let Some(code) = pairing else {
            self.counters.ignored += 1;
            self.queue_decline(&invite.room_id);
            return;
        };
        if self.pairing_live.is_some() {
            // one live pairing room per outstanding code
            self.counters.ignored += 1;
            self.queue_decline(&invite.room_id);
            return;
        }
        if !self.pair_joins.allow(
            &invite.sender,
            now,
            PAIR_JOINS_PER_SENDER,
            PAIR_JOIN_WINDOW_MS,
        ) {
            self.counters.ignored += 1;
            self.queue_decline(&invite.room_id);
            return;
        }
        let timeout_at = now
            .saturating_add(PAIRING_ROOM_MAX_MS)
            .min(code.expires_at_ms);
        // reserve the live pairing room before the join executes (so a second invite in the
        // same batch declines); the apply step refreshes the timeout on success and clears it
        // on failure
        self.pairing_live = Some(LivePairingRoom {
            room_id: invite.room_id.clone(),
            user_id: invite.sender.clone(),
            timeout_at,
            is_direct: invite.is_direct,
        });
        self.state.pairing_room = Some(invite.room_id.clone());
        self.save_state();
        self.outbox.push_back(EngineAction::JoinRoom {
            room: invite.room_id.clone(),
            hook: JoinHook::Pairing {
                room_id: invite.room_id.clone(),
                sender: invite.sender.clone(),
                is_direct: invite.is_direct,
                code_expires_at: code.expires_at_ms,
            },
        });
    }

    fn handle_membership(&mut self, m: super::transport::MembershipEvent) {
        // A user's own leave is not an archive (SPEC §6.9): the chat stays active and the bot
        // stays. Unknown/unencrypted membership events are ignored (counts only). Remember a
        // leave or join of a bound room so `/open` does not hand back a room the user left.
        if !m.encrypted {
            self.counters.refused_unencrypted += 1;
            self.counters.ignored += 1;
            return;
        }
        self.counters.ignored += 1;
        let mut state_changed = false;
        if m.left {
            // the control user (or the bot being removed) unbinds the control room so a new DM
            // invite is accepted again (issue #121 G5)
            if self.state.control_room_of(&m.user_id) == Some(m.room_id.as_str()) {
                self.state.unbind_control(&m.user_id);
                state_changed = true;
            }
            if m.user_id == self.config.bot_user {
                if let Some(user) = self.state.control_user_of(&m.room_id).map(str::to_string) {
                    self.state.unbind_control(&user);
                    state_changed = true;
                }
            }
        }
        if state_changed {
            self.save_state();
        }
        if self.state.chat_of_room(&m.room_id).is_some()
            || self.state.control_user_of(&m.room_id).is_some()
        {
            let key = (m.room_id, m.user_id);
            if m.left {
                self.membership_left.insert(key);
            } else {
                self.membership_left.remove(&key);
            }
        }
    }

    fn handle_reaction(&mut self, r: ReactionEvent, now: u64) {
        // Reactions are Matrix plaintext (never encrypted) and carry no device proof. The owner
        // ruling (issue #121 G1) keeps them as the approval gesture: inside a bound chat room a
        // reaction from an allowlisted user id is honoured, for a pending card targeted at that
        // event id in that room, and only ✅/❌; nothing in the body is parsed as data. A chat no
        // longer owned by this host (handoff) never resolves a stale card.
        let Some(chat_id) = self.state.chat_of_room(&r.room_id).map(str::to_string) else {
            self.counters.ignored += 1;
            return;
        };
        if !self.chat_owned_by_host(&chat_id) {
            self.counters.ignored += 1;
            return;
        }
        if !self.config.allowed(&r.sender) {
            self.counters.unverified += 1;
            self.counters.ignored += 1;
            return;
        }
        // a reaction only answers the chat's own bound user (when the binding names one)
        let bound_user = self
            .state
            .chats
            .get(&chat_id)
            .and_then(|b| b.user_id.as_deref());
        if bound_user.is_some_and(|user| user != r.sender) {
            self.counters.ignored += 1;
            return;
        }
        let Some(decision) = policy::approval_reaction(&r.key) else {
            self.counters.ignored += 1;
            return;
        };
        let key = (r.room_id.clone(), r.target_event_id.clone());
        let Some(request_id) = self.card_approvals.get(&key).cloned() else {
            self.counters.ignored += 1;
            return;
        };
        let Some(pending) = self.pending_approvals.get(&request_id) else {
            self.card_approvals.remove(&key);
            return;
        };
        if pending.chat_id != chat_id || pending.room_id != r.room_id {
            self.counters.ignored += 1;
            return;
        }
        if decision == PermissionDecision::Allow
            && (!pending.approvable || (pending.shell && !self.config.command_approvals))
        {
            // truncated cards take no approve reaction; a shell card whose policy was turned off
            // is never allowed by a stale reaction
            self.counters.ignored += 1;
            return;
        }
        let Some(p) = self.pending_approvals.remove(&request_id) else {
            return;
        };
        self.card_approvals.remove(&key);
        self.queue_permission(&chat_id, &p.request_id, decision);
        let status = match decision {
            PermissionDecision::Allow => {
                self.counters.approvals_allowed += 1;
                "Allowed"
            }
            PermissionDecision::Deny => {
                self.counters.approvals_denied += 1;
                "Denied"
            }
        };
        self.edit_card(&p.room_id, &p.card_event_id, &p.body, status);
        let _ = now;
    }

    // ---- chat room ---------------------------------------------------------------------

    /// Is `chat_id`'s note still present and owned by this host? Reads only the note head.
    fn chat_owned_by_host(&self, chat_id: &str) -> bool {
        let Ok((_, text)) = chat_store::load(&self.root, chat_id) else {
            return false;
        };
        let Ok(Some(meta)) = chat_store::meta_from_text(&text) else {
            return false;
        };
        meta.owner.as_deref() == Some(self.device_id.as_str())
    }

    /// Check the chat note exists and is owned by this host. `None` when a reply was already sent
    /// (deleted or owned elsewhere); `Some(meta)` when it is ours to drive.
    fn chat_note_gate(&mut self, chat_id: &str, room_id: &str, now: u64) -> Option<ChatMeta> {
        let text = match chat_store::load(&self.root, chat_id) {
            Ok((_, text)) => text,
            Err(ChatStoreError::NotFound(_)) => {
                self.deleted_chat(chat_id, room_id);
                return None;
            }
            Err(_) => {
                self.deliver(room_id, "That chat's note could not be read.");
                return None;
            }
        };
        let meta = match chat_store::meta_from_text(&text) {
            Ok(Some(meta)) => meta,
            _ => {
                self.deliver(room_id, "That chat's note could not be read.");
                return None;
            }
        };
        if meta.owner.as_deref() != Some(self.device_id.as_str()) {
            self.deliver(room_id, &not_owned_message(meta.owner.as_deref()));
            return None;
        }
        if meta.archived_at.is_some() {
            // an archived chat is not driven: run the archive notice (once) instead (G12b)
            self.archive_chat(chat_id, room_id);
            return None;
        }
        let _ = now;
        Some(meta)
    }

    fn ensure_agent_open(&mut self, chat_id: &str, meta: &ChatMeta) {
        if self.opened.contains_key(chat_id) && self.agent.is_open(chat_id) {
            return;
        }
        let notify = Arc::clone(&self.notify);
        let chat = chat_id.to_string();
        let sink: AgentSink = Arc::new(move |n| notify(chat.clone(), n));
        self.agent.open(
            AgentOpen {
                root: self.root.clone(),
                label: self.label.clone(),
                chat_id: chat_id.to_string(),
                project_path: meta.project_path.clone(),
                backend: meta.backend.clone(),
                model: meta.model.clone(),
            },
            sink,
        );
        let project = crate::agent::project::resolve_cwd(&self.root, meta.project_path.as_deref())
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| self.root.to_string_lossy().into_owned());
        self.opened.insert(chat_id.to_string(), project);
    }

    fn handle_chat_message(&mut self, chat_id: &str, m: &MessageEvent, now: u64) {
        let parsed = commands::parse(&m.body);
        if matches!(parsed, Parsed::NotCommand) {
            // an open question card takes a plain reply as the answer
            if self.pending_question_for_chat(chat_id).is_some() {
                self.answer_pending_question(chat_id, &m.room_id, &m.body);
                return;
            }
            if !self.turn_rate_ok(&m.sender, now) {
                self.deliver(&m.room_id, "Too many messages; wait a minute.");
                return;
            }
            let Some(meta) = self.chat_note_gate(chat_id, &m.room_id, now) else {
                return;
            };
            self.ensure_agent_open(chat_id, &meta);
            // flush any finished turn waiting for its changes before starting a new one
            self.flush_turn(chat_id);
            self.outbox.push_back(EngineAction::SendAgent {
                chat_id: chat_id.to_string(),
                text: m.body.clone(),
                error_room: m.room_id.clone(),
            });
            return;
        }
        let Parsed::Command(parsed) = parsed else {
            return;
        };
        let command = match parsed {
            Ok(c) => c,
            Err(msg) => {
                self.deliver(&m.room_id, &msg);
                return;
            }
        };
        match command {
            Command::Help => {
                let text = commands::help_text(false);
                self.deliver(&m.room_id, &text);
            }
            Command::Stop => {
                let Some(_) = self.chat_note_gate(chat_id, &m.room_id, now) else {
                    return;
                };
                self.reset_chat_state(chat_id);
                self.outbox.push_back(EngineAction::CancelAgent {
                    chat_id: chat_id.to_string(),
                    error_room: Some(m.room_id.clone()),
                });
            }
            Command::Model { id } => {
                let Some(meta) = self.chat_note_gate(chat_id, &m.room_id, now) else {
                    return;
                };
                // validate the shared safe-model predicate before opening the agent or touching
                // the note/state; an invalid or empty name answers at once with nothing queued
                if let Some(id) = &id {
                    let trimmed = id.trim();
                    if trimmed.is_empty()
                        || (!trimmed.eq_ignore_ascii_case("default")
                            && !crate::agent::session::valid_model_name(trimmed))
                    {
                        self.deliver(&m.room_id, "Could not set the model.");
                        return;
                    }
                }
                self.ensure_agent_open(chat_id, &meta);
                match id {
                    Some(id) if id.trim().eq_ignore_ascii_case("default") => {
                        self.outbox.push_back(EngineAction::SetModel {
                            chat_id: chat_id.to_string(),
                            model: None,
                            room: m.room_id.clone(),
                            ok_text: "Model reset to the agent default.".into(),
                        });
                    }
                    choose => {
                        let backend = meta
                            .backend
                            .clone()
                            .unwrap_or_else(|| self.agent.default_agent());
                        self.ask_models(ModelAsk {
                            room_id: m.room_id.clone(),
                            backend,
                            chat_id: Some(chat_id.to_string()),
                            choose: choose.map(|id| id.trim().to_string()),
                        });
                    }
                }
            }
            Command::Archive => {
                let Some(meta) = self.chat_note_gate(chat_id, &m.room_id, now) else {
                    return;
                };
                let expected = ExpectedWriter::from_meta(&meta);
                let writes = self.writes();
                let res = chat_store::action_with(
                    &self.root,
                    chat_id,
                    chat_store::ChatAction::Archive,
                    None,
                    true,
                    &expected,
                    Some(&self.device_id),
                    &writes,
                );
                match res {
                    Ok(Some(_)) => {
                        self.archive_chat(chat_id, &m.room_id);
                    }
                    Ok(None) => {
                        self.deleted_chat(chat_id, &m.room_id);
                    }
                    Err(_) => {
                        self.deliver(&m.room_id, "Could not archive the chat.");
                    }
                }
            }
            Command::Take => {
                let text = match chat_store::load(&self.root, chat_id) {
                    Ok((_, text)) => text,
                    Err(ChatStoreError::NotFound(_)) => {
                        self.deleted_chat(chat_id, &m.room_id);
                        return;
                    }
                    Err(_) => {
                        self.deliver(&m.room_id, "That chat's note could not be read.");
                        return;
                    }
                };
                let meta = match chat_store::meta_from_text(&text) {
                    Ok(Some(meta)) => meta,
                    _ => {
                        self.deliver(&m.room_id, "That chat's note could not be read.");
                        return;
                    }
                };
                match meta.owner.as_deref() {
                    Some(owner) if owner == self.device_id => {
                        self.deliver(&m.room_id, "This chat is already here.");
                    }
                    Some(_) if self.takes.get(chat_id).is_some_and(|until| now < *until) => {
                        self.deliver(&m.room_id, "Already asking.");
                    }
                    Some(owner) => {
                        // the owner writes a summary first, which can take minutes: say so now
                        let name = self.device_label(owner);
                        self.deliver(&m.room_id, &format!("Asking {name}…"));
                        let ends = OWNERSHIP_ASK_TIMEOUT.as_millis() as u64;
                        self.takes
                            .insert(chat_id.to_string(), now.saturating_add(ends));
                        let host_device_id = self.device_id.clone();
                        let owner_device_id = owner.to_string();
                        self.outbox.push_back(EngineAction::TakeOverRequest {
                            chat_id: chat_id.to_string(),
                            room_id: m.room_id.clone(),
                            host_device_id,
                            owner_device_id,
                        });
                    }
                    None => {
                        self.deliver(&m.room_id, "This chat has no owner.");
                    }
                }
            }
            Command::Pair { .. } => {
                // never answered outside a pairing room
                self.counters.ignored += 1;
            }
            Command::New { .. }
            | Command::Chats
            | Command::Open { .. }
            | Command::Project { .. }
            | Command::Agent { .. }
            | Command::Mode { .. } => {
                self.deliver(&m.room_id, "That command works in the control room.");
            }
            Command::Unknown { .. } => {
                // unknown commands get `/help` in the control room only; chat rooms stay silent
                self.counters.ignored += 1;
            }
        }
    }

    /// How a device is named to the user: its paired name, else "that device".
    fn device_label(&self, device_id: &str) -> String {
        self.agent
            .device_name(device_id)
            .map(|name| render::escape_md(&name))
            .unwrap_or_else(|| "that device".into())
    }

    fn pending_question_for_chat(&self, chat_id: &str) -> Option<String> {
        self.pending_questions
            .iter()
            .find(|(_, p)| p.chat_id == chat_id)
            .map(|(id, _)| id.clone())
    }

    fn answer_pending_question(&mut self, chat_id: &str, room_id: &str, body: &str) {
        let Some((request_id, pending)) = self
            .pending_questions
            .iter()
            .find(|(_, p)| p.chat_id == chat_id)
            .map(|(id, p)| (id.clone(), p.questions.clone()))
        else {
            return;
        };
        let picks = match commands::parse_answers(&pending, body) {
            Ok(p) => p,
            Err(_) => {
                self.deliver(room_id, "Reply with the option numbers shown.");
                return;
            }
        };
        let answers: Vec<QuestionAnswer> = picks
            .iter()
            .map(|(qi, opts)| QuestionAnswer {
                question: pending[*qi].question.clone(),
                answers: opts
                    .iter()
                    .filter_map(|oi| pending[*qi].options.get(*oi).map(|o| o.label.clone()))
                    .collect(),
            })
            .collect();
        let Some(p) = self.pending_questions.remove(&request_id) else {
            return;
        };
        self.queue_answer_question(&p.chat_id, &p.request_id, Some(answers));
        self.counters.questions_answered += 1;
        self.edit_card(&p.room_id, &p.card_event_id, &p.body, "Answered");
    }

    /// Drop a chat's transient gateway state: deny pending approvals, skip pending questions,
    /// forget requested secrets, queued turns, turn text/error and any pending error post (G4).
    /// One cleanup path for `/stop`, archive/delete notices and handoff (`forget_chat`).
    fn reset_chat_state(&mut self, chat_id: &str) {
        let approvals: Vec<String> = self
            .pending_approvals
            .iter()
            .filter(|(_, p)| p.chat_id == chat_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in approvals {
            if let Some(p) = self.pending_approvals.remove(&id) {
                self.card_approvals
                    .remove(&(p.room_id.clone(), p.card_event_id.clone()));
                // answer the backend permission before/with the turn cancel so the backend
                // never keeps waiting on a card the gateway already closed
                self.queue_permission(&p.chat_id, &p.request_id, PermissionDecision::Deny);
                self.edit_card(&p.room_id, &p.card_event_id, &p.body, "Denied");
                self.counters.approvals_denied += 1;
            }
        }
        let questions: Vec<String> = self
            .pending_questions
            .iter()
            .filter(|(_, p)| p.chat_id == chat_id)
            .map(|(id, _)| id.clone())
            .collect();
        for id in questions {
            if let Some(p) = self.pending_questions.remove(&id) {
                self.queue_answer_question(&p.chat_id, &p.request_id, None);
                self.edit_card(&p.room_id, &p.card_event_id, &p.body, "Skipped");
            }
        }
        self.pending_secrets.retain(|_, p| p.chat_id != chat_id);
        self.pending_turns.remove(chat_id);
        self.turn_text.remove(chat_id);
        self.turn_error.remove(chat_id);
        self.error_pending.remove(chat_id);
    }

    /// Queue the one notice and, once delivered and left, advance the room binding. A failed
    /// delivery or leave keeps the pending notice (and binding) to be retried on the next tick or
    /// reconcile.
    fn request_chat_notice(&mut self, chat_id: &str, room_id: &str, kind: ChatNoticeKind) {
        if let Some(p) = self.pending_notices.get_mut(chat_id) {
            if p.room_id == room_id && p.kind == kind {
                if !p.in_flight {
                    if p.stage == NoticeStage::Deliver {
                        p.in_flight = true;
                        let text = kind.text();
                        self.outbox.push_back(EngineAction::Deliver {
                            room: room_id.to_string(),
                            text: text.to_string(),
                            hook: DeliverHook::Notice {
                                chat_id: chat_id.to_string(),
                                room_id: room_id.to_string(),
                                kind,
                            },
                        });
                    } else {
                        p.in_flight = true;
                        self.queue_notice_leave(chat_id, room_id);
                    }
                }
                return;
            }
        }
        // a pending notice for another room is abandoned: leave that room (and record it when
        // it was archived) so it is never orphaned
        if let Some(prev) = self.pending_notices.remove(chat_id) {
            if prev.room_id != room_id {
                if prev.kind == ChatNoticeKind::Archived
                    && self.state.active_room_of(chat_id) != Some(prev.room_id.as_str())
                {
                    if let Some(binding) = self.state.chats.get_mut(chat_id) {
                        if !binding.archived_rooms.contains(&prev.room_id) {
                            binding.archived_rooms.push(prev.room_id.clone());
                        }
                    }
                    self.save_state();
                }
                self.queue_leave(&prev.room_id);
            }
        }
        self.pending_notices.insert(
            chat_id.to_string(),
            PendingNotice {
                chat_id: chat_id.to_string(),
                room_id: room_id.to_string(),
                kind,
                stage: NoticeStage::Deliver,
                in_flight: true,
                attempts: 1,
                next_at: 0,
            },
        );
        let text = kind.text();
        self.outbox.push_back(EngineAction::Deliver {
            room: room_id.to_string(),
            text: text.to_string(),
            hook: DeliverHook::Notice {
                chat_id: chat_id.to_string(),
                room_id: room_id.to_string(),
                kind,
            },
        });
        self.reset_chat_state(chat_id);
        self.outbox.push_back(EngineAction::CloseChat {
            chat_id: chat_id.to_string(),
        });
        self.opened.remove(chat_id);
    }

    fn archive_chat(&mut self, chat_id: &str, room_id: &str) {
        self.request_chat_notice(chat_id, room_id, ChatNoticeKind::Archived);
    }

    fn deleted_chat(&mut self, chat_id: &str, room_id: &str) {
        self.request_chat_notice(chat_id, room_id, ChatNoticeKind::Deleted);
    }

    /// Is a pending notice still wanted? Re-read the chat note so an unarchived chat cancels a
    /// pending archive notice (and a re-created note cancels a delete) (G12b).
    fn notice_still_wanted(&mut self, chat_id: &str, kind: ChatNoticeKind) -> bool {
        let meta = chat_store::load(&self.root, chat_id)
            .ok()
            .and_then(|(_, text)| chat_store::meta_from_text(&text).ok().flatten());
        match kind {
            ChatNoticeKind::Archived => meta.is_some_and(|m| m.archived_at.is_some()),
            ChatNoticeKind::Deleted => meta.is_none(),
        }
    }

    /// Advance a notice that exhausted its retries without a leave succeeding (G13 cap).
    fn finish_notice_given_up(&mut self, chat_id: &str, room_id: &str, kind: ChatNoticeKind) {
        self.pending_notices.remove(chat_id);
        match kind {
            ChatNoticeKind::Archived => {
                if self.state.active_room_of(chat_id) == Some(room_id) {
                    self.state.archive_active_room(chat_id);
                } else if let Some(binding) = self.state.chats.get_mut(chat_id) {
                    if !binding.archived_rooms.iter().any(|r| r == room_id) {
                        binding.archived_rooms.push(room_id.to_string());
                    }
                }
                self.counters.archived += 1;
            }
            ChatNoticeKind::Deleted => {
                if self.state.active_room_of(chat_id) == Some(room_id) {
                    self.state.remove_chat(chat_id);
                }
                self.counters.deleted += 1;
            }
        }
        self.save_state();
    }

    fn retry_pairing_leave(&mut self, now: u64) {
        if !self.transport.status().logged_in {
            return;
        }
        let Some(p) = self.pairing_leave.as_ref() else {
            return;
        };
        if p.in_flight || p.attempts >= NOTICE_RETRY_MAX || now < p.next_at {
            return;
        }
        let room = p.room.clone();
        let attempt = p.attempts.saturating_add(1);
        if let Some(record) = self.pairing_leave.as_mut() {
            record.attempts = attempt;
            record.in_flight = true;
            record.next_at = now.saturating_add(retry_backoff_ms(attempt));
        }
        self.outbox
            .push_back(EngineAction::LeaveRoom { room, notice: None });
    }

    fn retry_pending_notices(&mut self, now: u64) {
        if !self.transport.status().logged_in {
            return;
        }
        let retries: Vec<(String, String, ChatNoticeKind, NoticeStage)> = self
            .pending_notices
            .values()
            .filter(|p| !p.in_flight && now >= p.next_at)
            .map(|p| (p.chat_id.clone(), p.room_id.clone(), p.kind, p.stage))
            .collect();
        for (chat_id, room_id, kind, stage) in retries {
            if !self.notice_still_wanted(&chat_id, kind) {
                self.pending_notices.remove(&chat_id);
                // the note was unarchived (or re-created): do not post the stale notice; leave
                // an orphaned old room silently when a newer room is active (G12b)
                if self.state.active_room_of(&chat_id) != Some(room_id.as_str()) {
                    self.queue_leave(&room_id);
                }
                continue;
            }
            let exhausted = {
                let Some(p) = self.pending_notices.get(&chat_id) else {
                    continue;
                };
                p.attempts >= NOTICE_RETRY_MAX
            };
            if exhausted {
                self.finish_notice_given_up(&chat_id, &room_id, kind);
                continue;
            }
            let Some(p) = self.pending_notices.get_mut(&chat_id) else {
                continue;
            };
            if p.in_flight {
                continue;
            }
            p.attempts += 1;
            p.next_at = now.saturating_add(retry_backoff_ms(p.attempts));
            p.in_flight = true;
            match stage {
                NoticeStage::Deliver => {
                    let text = kind.text();
                    self.outbox.push_back(EngineAction::Deliver {
                        room: room_id.clone(),
                        text: text.to_string(),
                        hook: DeliverHook::Notice {
                            chat_id: chat_id.clone(),
                            room_id: room_id.clone(),
                            kind,
                        },
                    });
                }
                NoticeStage::Leave => {
                    self.outbox.push_back(EngineAction::LeaveRoom {
                        room: room_id.clone(),
                        notice: Some(chat_id.clone()),
                    });
                }
            }
        }
    }

    // ---- control room ------------------------------------------------------------------

    fn handle_control_message(&mut self, m: &MessageEvent, now: u64) {
        let room = &m.room_id;
        let Parsed::Command(parsed) = commands::parse(&m.body) else {
            self.counters.ignored += 1;
            return;
        };
        let command = match parsed {
            Ok(c) => c,
            Err(msg) => {
                self.deliver(room, &msg);
                return;
            }
        };
        match command {
            Command::Help => {
                let text = commands::help_text(true);
                self.deliver(room, &text);
            }
            Command::Unknown { .. } => {
                let text = commands::help_text(true);
                self.deliver(room, &text);
            }
            Command::Pair { .. } => {
                self.counters.ignored += 1;
            }
            Command::Stop | Command::Take | Command::Archive => {
                self.deliver(room, "That command works in a chat room.");
            }
            Command::New { project, agent } => {
                self.handle_new(room, &m.sender, project, agent, now);
            }
            Command::Chats => {
                self.handle_chats(room);
            }
            Command::Open { id } => {
                self.handle_open(room, &m.sender, &id, now);
            }
            Command::Project { name } => {
                self.handle_project(room, name);
            }
            Command::Agent { id } => {
                self.handle_agent(room, id);
            }
            Command::Model { id } => {
                self.handle_control_model(room, id);
            }
            Command::Mode { name } => {
                self.handle_mode(room, name);
            }
        }
    }

    fn handle_new(
        &mut self,
        control_room: &str,
        sender: &str,
        project: Option<String>,
        agent_arg: Option<String>,
        now: u64,
    ) {
        // resolve the project (argument, then default-project, else the vault root)
        let project_choice = match project.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => match super::agent::resolve_project(&self.root, name) {
                Ok(p) => Some(p),
                Err(e) => {
                    self.deliver(control_room, &e);
                    return;
                }
            },
            None => {
                let def = self.config.default_project.trim();
                if def.is_empty() {
                    None
                } else {
                    match super::agent::resolve_project(&self.root, def) {
                        Ok(p) => Some(p),
                        Err(e) => {
                            self.deliver(control_room, &e);
                            return;
                        }
                    }
                }
            }
        };
        // resolve the agent backend: explicit argument -> the project's default agent when it
        // is registered and live -> gateway.default-agent when live -> the core default
        let mut project_agent_ignored = false;
        let backend = match agent_arg
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(name) => match self.match_agent(name) {
                Some(id) => id,
                None => {
                    self.deliver(control_room, &format!("No such agent: {name}"));
                    return;
                }
            },
            None => {
                let project_agent = project_choice.as_ref().and_then(|p| {
                    if p.unknown_agent {
                        project_agent_ignored = true;
                    }
                    match p.agent.as_deref() {
                        Some(id) => match self.match_agent(id) {
                            Some(live) => Some(live),
                            None => {
                                project_agent_ignored = true;
                                None
                            }
                        },
                        None => None,
                    }
                });
                project_agent.unwrap_or_else(|| self.default_backend())
            }
        };
        // the default model is stored with its backend and applies only when they match (G15)
        let model = (!self.config.default_model.trim().is_empty()
            && self.config.default_model_backend == backend)
            .then(|| self.config.default_model.trim().to_string());
        let project_name = project_choice.as_ref().map(|p| p.name.clone());
        let project_path = project_choice.as_ref().and_then(|p| p.path.clone());
        self.outbox.push_back(EngineAction::CreateRoom {
            name: "Writer chat".into(),
            invite: sender.to_string(),
            hook: Box::new(CreateHook::New {
                control_room: control_room.to_string(),
                project_name,
                project_path,
                backend,
                model,
                project_agent_ignored,
            }),
        });
        let _ = now;
    }

    #[allow(clippy::too_many_arguments)]
    fn create_chat_note(
        &mut self,
        chat_id: &str,
        backend: Option<&str>,
        project_name: Option<&str>,
        project_path: Option<&str>,
        model: Option<&str>,
        now: u64,
    ) -> Result<ChatMeta, String> {
        let writes = self.writes();
        chat_store::create_owned(
            &self.root,
            chat_id,
            project_name,
            project_path,
            backend,
            model,
            &self.device_id,
            now as i64,
            &writes,
        )
        .map_err(|_| "the chat note could not be created".to_string())
    }

    /// The backend `/new` and `/model` resolve when no default agent is named: the configured
    /// `gateway.default-agent` only when it is a live backend, else the agent core's default,
    /// else Claude (the core's own backend). A stale saved default never binds a model.
    pub(crate) fn default_backend(&self) -> String {
        let def = self.config.default_agent.trim();
        let candidate = if def.is_empty() {
            self.agent.default_agent()
        } else {
            match self.match_agent(def) {
                Some(id) => id,
                None => self.agent.default_agent(),
            }
        };
        self.match_agent(&candidate)
            .unwrap_or_else(|| "claude".to_string())
    }

    fn match_agent(&self, name: &str) -> Option<String> {
        let needle = name.trim().to_lowercase();
        self.agent
            .list_agents()
            .into_iter()
            .find(|id| id.to_lowercase() == needle)
    }

    fn handle_chats(&mut self, room: &str) {
        let list = chat_store::list(
            &self.root,
            &ListOptions {
                scope: ListScope::All,
                include_archived: true,
                query: None,
            },
        )
        .unwrap_or_default();
        let mut lines = Vec::new();
        for s in list.into_iter().take(10) {
            let archived = if s.archived { " (archived)" } else { "" };
            let project = s
                .project_path
                .as_deref()
                .map(|p| format!(" [{p}]"))
                .unwrap_or_default();
            let owner = match s.owner.as_deref() {
                Some(o) if o == self.device_id => " (host)",
                Some(_) => " (owned elsewhere)",
                None => "",
            };
            lines.push(format!(
                "{} {}{}{}{}",
                chat_store::id8(&s.chat_id),
                s.title,
                project,
                owner,
                archived
            ));
        }
        if lines.is_empty() {
            self.deliver(room, "No chats.");
        } else {
            self.deliver(room, &lines.join("\n"));
        }
    }

    fn handle_open(&mut self, control_room: &str, sender: &str, id: &str, _now: u64) {
        let arg = id.trim().to_ascii_lowercase();
        if arg.is_empty() {
            self.deliver(control_room, "usage: /open <id>");
            return;
        }
        let list = chat_store::list(
            &self.root,
            &ListOptions {
                scope: ListScope::All,
                include_archived: true,
                query: None,
            },
        )
        .unwrap_or_default();
        let matches: Vec<_> = list
            .into_iter()
            .filter(|s| {
                s.chat_id.to_ascii_lowercase() == arg
                    || chat_store::id8(&s.chat_id).starts_with(&arg)
            })
            .collect();
        if matches.is_empty() {
            self.deliver(control_room, "NotFound");
            return;
        }
        if matches.len() > 1 {
            self.deliver(control_room, "Ambiguous chat id.");
            return;
        }
        let summary = matches[0].clone();
        let chat_id = summary.chat_id.clone();
        let (_, text) = match chat_store::load(&self.root, &chat_id) {
            Ok(v) => v,
            Err(ChatStoreError::NotFound(_)) => {
                self.deliver(control_room, "NotFound");
                return;
            }
            Err(_) => {
                self.deliver(control_room, "That chat's note could not be read.");
                return;
            }
        };
        let meta = match chat_store::meta_from_text(&text) {
            Ok(Some(m)) => m,
            _ => {
                self.deliver(control_room, "That chat's note could not be read.");
                return;
            }
        };
        if meta.owner.as_deref() != Some(self.device_id.as_str()) {
            self.deliver(control_room, &not_owned_message(meta.owner.as_deref()));
            return;
        }
        if summary.archived || meta.archived_at.is_some() {
            let expected = ExpectedWriter::from_meta(&meta);
            let writes = self.writes();
            if chat_store::action_with(
                &self.root,
                &chat_id,
                chat_store::ChatAction::Unarchive,
                None,
                true,
                &expected,
                Some(&self.device_id),
                &writes,
            )
            .is_err()
            {
                self.deliver(control_room, "Could not unarchive the chat.");
                return;
            }
        }
        let Some(room) = self.state.active_room_of(&chat_id).map(str::to_string) else {
            self.queue_open_room(control_room, sender, &chat_id, &meta);
            return;
        };
        if self.pending_notices.contains_key(&chat_id)
            || self
                .membership_left
                .contains(&(room.clone(), sender.to_string()))
        {
            // A pending archive/delete notice still owns the old room, or the user left it
            // (rooms are invite-only): create a new room and leave the old one; the notice
            // finishes on the old room and never clears the new binding.
            if !self.pending_notices.contains_key(&chat_id) {
                self.queue_leave(&room);
            }
            self.queue_open_room(control_room, sender, &chat_id, &meta);
            return;
        }
        self.outbox.push_back(EngineAction::CheckJoined {
            room: room.clone(),
            user: sender.to_string(),
            hook: OpenHook {
                control_room: control_room.to_string(),
                sender: sender.to_string(),
                chat_id,
                meta: Box::new(meta),
            },
        });
    }

    fn queue_open_room(
        &mut self,
        control_room: &str,
        sender: &str,
        chat_id: &str,
        meta: &ChatMeta,
    ) {
        self.outbox.push_back(EngineAction::CreateRoom {
            name: "Writer chat".into(),
            invite: sender.to_string(),
            hook: Box::new(CreateHook::Open {
                control_room: control_room.to_string(),
                chat_id: chat_id.to_string(),
                meta: Box::new(meta.clone()),
            }),
        });
    }

    fn handle_project(&mut self, room: &str, name: Option<String>) {
        match name {
            None => {
                let projects = super::agent::list_projects(&self.root);
                if projects.is_empty() {
                    self.deliver(room, "No projects.");
                } else {
                    self.deliver(room, &projects.join("\n"));
                }
            }
            Some(name) => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    self.deliver(room, "usage: /project [name]");
                    return;
                }
                match super::agent::resolve_project(&self.root, trimmed) {
                    Ok(choice) => {
                        let rollback = self.config.clone();
                        self.config.default_project = choice.name.clone();
                        self.set_setting_string(
                            keys::DEFAULT_PROJECT,
                            &choice.name,
                            Some(rollback),
                            SettingFollow::Reply {
                                room: room.to_string(),
                                ok: format!("Default project: {}", choice.name),
                                err: "Could not set the default project.".into(),
                            },
                        );
                    }
                    Err(e) => {
                        self.deliver(room, &e);
                    }
                }
            }
        }
    }

    fn handle_agent(&mut self, room: &str, id: Option<String>) {
        match id {
            None => {
                let agents = self.agent.list_agents();
                if agents.is_empty() {
                    self.deliver(room, "No agents.");
                } else {
                    self.deliver(room, &agents.join("\n"));
                }
            }
            Some(id) => match self.match_agent(&id) {
                Some(canonical) => {
                    let rollback = self.config.clone();
                    self.config.default_agent = canonical.clone();
                    self.set_setting_string(
                        keys::DEFAULT_AGENT,
                        &canonical,
                        Some(rollback),
                        SettingFollow::Reply {
                            room: room.to_string(),
                            ok: format!("Default agent: {canonical}"),
                            err: "Could not set the default agent.".into(),
                        },
                    );
                }
                None => {
                    self.deliver(room, &format!("No such agent: {}", id.trim()));
                }
            },
        }
    }

    /// `/mode [name]`: the host's `agent.permission-mode`, with the agent schema's options.
    fn handle_mode(&mut self, room: &str, name: Option<String>) {
        let options = crate::config::schema_options(keys::PERMISSION_MODE).join(", ");
        let Some(name) = name else {
            let mode = self.agent.permission_mode();
            self.deliver(room, &format!("Mode: {mode}\nModes: {options}"));
            return;
        };
        let Some(mode) = super::config::permission_mode_option(&name) else {
            self.deliver(room, &format!("No such mode. Modes: {options}"));
            return;
        };
        self.set_setting_string(
            keys::PERMISSION_MODE,
            mode,
            None,
            SettingFollow::Reply {
                room: room.to_string(),
                ok: format!("Mode: {mode}"),
                err: "Could not set the mode.".into(),
            },
        );
    }

    fn handle_control_model(&mut self, room: &str, id: Option<String>) {
        let backend = self.default_backend();
        let ask = |choose: Option<String>| ModelAsk {
            room_id: room.to_string(),
            backend: backend.clone(),
            chat_id: None,
            choose,
        };
        match id {
            None => self.ask_models(ask(None)),
            Some(id) => {
                let trimmed = id.trim();
                if trimmed.eq_ignore_ascii_case("default") {
                    let rollback = self.config.clone();
                    self.config.default_model.clear();
                    self.config.default_model_backend.clear();
                    self.outbox.push_back(EngineAction::SettingStrings {
                        entries: vec![
                            (keys::DEFAULT_MODEL.into(), String::new()),
                            (keys::DEFAULT_MODEL_BACKEND.into(), String::new()),
                        ],
                        rollback: Some(Box::new(rollback)),
                        follow: SettingFollow::Reply {
                            room: room.to_string(),
                            ok: "Default model: agent default".into(),
                            err: "Could not set the model.".into(),
                        },
                    });
                    return;
                }
                if trimmed.is_empty() {
                    self.deliver(room, "usage: /model [id]");
                    return;
                }
                if !crate::agent::session::valid_model_name(trimmed) {
                    self.deliver(room, "Could not set the model.");
                    return;
                }
                self.ask_models(ask(Some(trimmed.to_string())));
            }
        }
    }

    /// `/model` of either room: answered at once from the known list. With none known (a fresh
    /// host) the backend's program is asked off the pump and the answer comes back as a
    /// notification.
    fn ask_models(&mut self, ask: ModelAsk) {
        let known = self.agent.list_models(Some(&ask.backend));
        if !known.is_empty() {
            self.answer_model_ask(ask, Ok(known));
            return;
        }
        let agent = Arc::clone(&self.agent);
        let notify = Arc::clone(&self.notify);
        let task = ask.clone();
        let spawned = self.spawner.spawn("gateway-models", move |_| {
            let models = agent.fetch_models(&task.backend);
            let chat = task.chat_id.clone().unwrap_or_default();
            notify(chat, AgentNotification::ModelsListed { ask: task, models });
        });
        if let Err(e) = spawned {
            self.answer_model_ask(ask, Err(e.to_string()));
        }
    }

    /// The one check of a model name against its backend's list. A list that cannot be read (or
    /// is empty) accepts the name and says it was not checked.
    fn answer_model_ask(&mut self, ask: ModelAsk, models: Result<Vec<String>, String>) {
        let ModelAsk {
            room_id,
            backend,
            chat_id,
            choose,
        } = ask;
        let Some(id) = choose else {
            let text = match &models {
                Ok(list) if list.is_empty() => "No models listed.".to_string(),
                Ok(list) => list.join("\n"),
                Err(_) => "Could not read the model list.".to_string(),
            };
            self.deliver(&room_id, &text);
            return;
        };
        let list = models.unwrap_or_default();
        if !list.is_empty() && !list.contains(&id) {
            self.deliver(&room_id, &format!("No such model: {id}"));
            return;
        }
        let checked = if list.is_empty() {
            " (not checked)"
        } else {
            ""
        };
        if let Some(chat_id) = chat_id {
            self.outbox.push_back(EngineAction::SetModel {
                chat_id,
                model: Some(id.clone()),
                room: room_id,
                ok_text: format!("Model set: {id}{checked}"),
            });
            return;
        }
        let rollback = self.config.clone();
        self.config.default_model = id.clone();
        self.config.default_model_backend = backend.clone();
        self.outbox.push_back(EngineAction::SettingStrings {
            entries: vec![
                (keys::DEFAULT_MODEL.into(), id.clone()),
                (keys::DEFAULT_MODEL_BACKEND.into(), backend),
            ],
            rollback: Some(Box::new(rollback)),
            follow: SettingFollow::Reply {
                room: room_id,
                ok: format!("Default model: {id}{checked}"),
                err: "Could not set the model.".into(),
            },
        });
    }

    // ---- agent notifications -----------------------------------------------------------

    /// Feed one agent notification for `chat_id`.
    pub fn on_agent_notification(
        &mut self,
        chat_id: &str,
        notification: AgentNotification,
        now: u64,
    ) {
        // late notifications from a closed or no-longer-host-owned chat (handoff, /archive or
        // close_host_chat) must not recreate pending turns or post to the old room; the internal
        // ownership answer is the one off-pump reply that still applies
        if !matches!(
            notification,
            AgentNotification::OwnershipAnswered { .. } | AgentNotification::ModelsListed { .. }
        ) && (!self.opened.contains_key(chat_id) || !self.chat_owned_by_host(chat_id))
        {
            return;
        }
        match notification {
            AgentNotification::Text { text } => {
                if !text.is_empty() {
                    if self.pending_turns.contains_key(chat_id) {
                        self.flush_turn(chat_id);
                    }
                    self.turn_text
                        .entry(chat_id.to_string())
                        .or_default()
                        .push(text);
                }
            }
            AgentNotification::TurnFinished {
                is_error,
                errors,
                result,
                turn_id,
            } => {
                self.error_pending.remove(chat_id);
                let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) else {
                    self.turn_text.remove(chat_id);
                    self.turn_error.remove(chat_id);
                    return;
                };
                // a second completion inside the flush window flushes the first pending turn
                // instead of overwriting it
                if self.pending_turns.contains_key(chat_id) {
                    self.flush_turn(chat_id);
                }
                let mut text = self
                    .turn_text
                    .remove(chat_id)
                    .unwrap_or_default()
                    .join("\n\n");
                if text.trim().is_empty() && !is_error {
                    if let Some(r) = result.as_ref().filter(|r| !r.trim().is_empty()) {
                        text = r.clone();
                    }
                }
                if is_error {
                    let stored = self.turn_error.remove(chat_id);
                    let err_text = stored
                        .filter(|e| !e.trim().is_empty())
                        .or_else(|| {
                            let joined = errors.join("\n");
                            (!joined.trim().is_empty()).then_some(joined)
                        })
                        .or_else(|| result.filter(|r| !r.trim().is_empty()))
                        .unwrap_or_else(|| "The agent reported an error.".into());
                    self.pending_turns
                        .entry(chat_id.to_string())
                        .or_default()
                        .push_back(PendingTurn {
                            chat_id: chat_id.to_string(),
                            room_id: room,
                            text: err_text,
                            turn_id: turn_id.clone(),
                            changes: None,
                            excerpt: None,
                            excerpt_pending: false,
                            flush_at: now.saturating_add(TURN_FLUSH_MS),
                        });
                } else {
                    self.turn_error.remove(chat_id);
                    self.pending_turns
                        .entry(chat_id.to_string())
                        .or_default()
                        .push_back(PendingTurn {
                            chat_id: chat_id.to_string(),
                            room_id: room,
                            text,
                            turn_id: turn_id.clone(),
                            changes: None,
                            excerpt: None,
                            excerpt_pending: false,
                            flush_at: now.saturating_add(TURN_FLUSH_MS),
                        });
                }
            }
            AgentNotification::TurnChanges { turn_id, files } => {
                let changes = ChangesBlock {
                    turn_id: turn_id.clone(),
                    files,
                };
                let total: u32 = changes
                    .files
                    .iter()
                    .map(|f| f.added.saturating_add(f.removed))
                    .sum();
                let needs_excerpt =
                    !changes.files.is_empty() && total <= render::CHANGES_EXCERPT_LIMIT;
                let matched = self.pending_turns.get_mut(chat_id).and_then(|turns| {
                    // exact turn_id match only; when the pending turn carries no id (older
                    // notifications/fakes), a single pending turn with no changes takes it
                    let exact = turns
                        .iter()
                        .position(|turn| turn.turn_id.as_deref() == Some(turn_id.as_str()));
                    // legacy notifications without a turn id: the newest pending turn still
                    // waiting for its changes takes it (real turns always carry the id)
                    let idx = exact.or_else(|| {
                        turns
                            .iter()
                            .rposition(|turn| turn.turn_id.is_none() && turn.changes.is_none())
                    });
                    idx.map(|i| &mut turns[i])
                });
                if let Some(turn) = matched {
                    turn.changes = Some(changes);
                    turn.excerpt = None;
                    turn.excerpt_pending = needs_excerpt;
                    if needs_excerpt {
                        self.outbox.push_back(EngineAction::FetchExcerpt {
                            chat_id: chat_id.to_string(),
                            turn_id,
                        });
                    } else {
                        self.flush_turn(chat_id);
                    }
                } else if let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) {
                    // the Changes block landed after its turn flushed: post it on its own (G11)
                    // ahead of newer pending turns, so its own flush never sends their reply
                    self.pending_turns
                        .entry(chat_id.to_string())
                        .or_default()
                        .push_front(PendingTurn {
                            chat_id: chat_id.to_string(),
                            room_id: room,
                            text: String::new(),
                            turn_id: Some(turn_id.clone()),
                            changes: Some(changes),
                            excerpt: None,
                            excerpt_pending: needs_excerpt,
                            flush_at: now,
                        });
                    if needs_excerpt {
                        self.outbox.push_back(EngineAction::FetchExcerpt {
                            chat_id: chat_id.to_string(),
                            turn_id,
                        });
                    } else {
                        self.flush_turn(chat_id);
                    }
                }
            }
            AgentNotification::PermissionRequest {
                request_id,
                tool,
                input,
                description,
                shell,
            } => {
                if self.pending_approvals.contains_key(&request_id)
                    || self.resolved_approvals.remove(&request_id).is_some()
                {
                    return;
                }
                // The shell gate normally denies these before any request is raised; if one
                // reaches the engine with approvals off it is denied with no card.
                if shell && !self.config.command_approvals {
                    self.queue_permission(chat_id, &request_id, PermissionDecision::Deny);
                    self.counters.approvals_denied += 1;
                    return;
                }
                if policy::touches_vault_config(&input) {
                    self.queue_permission(chat_id, &request_id, PermissionDecision::Deny);
                    self.counters.approvals_denied += 1;
                    return;
                }
                let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) else {
                    self.queue_permission(chat_id, &request_id, PermissionDecision::Deny);
                    return;
                };
                match render::approval_card(&tool, description.as_deref(), &input, shell) {
                    render::ApprovalOutcome::TooLongShell => {
                        self.deliver(&room, TOO_LONG_SHELL);
                        self.queue_permission(chat_id, &request_id, PermissionDecision::Deny);
                        self.counters.approvals_denied += 1;
                    }
                    render::ApprovalOutcome::Card(card) => {
                        self.outbox.push_back(EngineAction::Deliver {
                            room,
                            text: card.body.clone(),
                            hook: DeliverHook::ApprovalCard {
                                chat_id: chat_id.to_string(),
                                request_id,
                                body: card.body,
                                approvable: card.approvable,
                                shell,
                            },
                        });
                    }
                }
            }
            AgentNotification::PermissionResolved {
                request_id,
                allowed,
            } => {
                if let Some(p) = self.pending_approvals.remove(&request_id) {
                    self.card_approvals
                        .remove(&(p.room_id.clone(), p.card_event_id.clone()));
                    self.edit_card(
                        &p.room_id,
                        &p.card_event_id,
                        &p.body,
                        if allowed { "Allowed" } else { "Denied" },
                    );
                } else if self.resolved_approvals.len() < 1024 {
                    self.resolved_approvals.insert(request_id, allowed);
                }
            }
            AgentNotification::QuestionRequest {
                request_id,
                questions,
            } => {
                if self.pending_questions.contains_key(&request_id)
                    || self.resolved_questions.remove(&request_id).is_some()
                {
                    return;
                }
                let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) else {
                    self.queue_answer_question(chat_id, &request_id, None);
                    return;
                };
                let body = render::question_card(&questions);
                self.outbox.push_back(EngineAction::Deliver {
                    room,
                    text: body.clone(),
                    hook: DeliverHook::QuestionCard {
                        chat_id: chat_id.to_string(),
                        request_id,
                        body,
                        questions,
                    },
                });
            }
            AgentNotification::QuestionResolved {
                request_id,
                answered,
            } => {
                if let Some(p) = self.pending_questions.remove(&request_id) {
                    self.edit_card(
                        &p.room_id,
                        &p.card_event_id,
                        &p.body,
                        if answered { "Answered" } else { "Skipped" },
                    );
                } else if self.resolved_questions.len() < 1024 {
                    self.resolved_questions.insert(request_id, answered);
                }
            }
            AgentNotification::SecretRequest { request_id, names } => {
                let project = self
                    .opened
                    .get(chat_id)
                    .cloned()
                    .unwrap_or_else(|| self.root.to_string_lossy().into_owned());
                self.pending_secrets.insert(
                    request_id.clone(),
                    PendingSecret {
                        chat_id: chat_id.to_string(),
                        request_id,
                        names: names.clone(),
                        project,
                    },
                );
                if let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) {
                    let line = render::secret_request_text(&names, &self.host_name);
                    self.deliver(&room, &line);
                }
            }
            AgentNotification::SecretResolved { request_id } => {
                self.pending_secrets.remove(&request_id);
            }
            AgentNotification::OwnershipAnswered {
                room_id,
                owner_device_id,
                result,
            } => {
                self.takes.remove(chat_id);
                // fixed lines only: the desktop's own words never reach the room
                let line = match result {
                    OwnershipRequestResult::Accepted { markdown, epoch } => {
                        self.outbox.push_back(EngineAction::AdoptTakenOver {
                            chat_id: chat_id.to_string(),
                            room_id,
                            markdown,
                            epoch,
                        });
                        return;
                    }
                    OwnershipRequestResult::Offline => "That chat's device is offline.".to_string(),
                    OwnershipRequestResult::TimedOut
                    | OwnershipRequestResult::Refused(Some(OwnershipRefusal::Expired)) => {
                        "That device did not answer in time. Try /take again.".to_string()
                    }
                    OwnershipRequestResult::Refused(Some(OwnershipRefusal::Busy)) => {
                        "That device is busy with this chat. Send /take again in a moment."
                            .to_string()
                    }
                    OwnershipRequestResult::Refused(Some(
                        OwnershipRefusal::ChatNotOpen | OwnershipRefusal::VaultNotOpen,
                    )) => "This chat's vault is not open on that device. Open it there, then send \
                         /take again."
                        .to_string(),
                    OwnershipRequestResult::Refused(Some(OwnershipRefusal::NotOwner) | None) => {
                        format!("Owned by {owner_device_id} — move it from that device.")
                    }
                    OwnershipRequestResult::Failed => {
                        "Could not reach that chat's device.".to_string()
                    }
                };
                self.deliver(&room_id, &line);
            }
            AgentNotification::ModelsListed { ask, models } => {
                // the chat may have been closed or moved while its program answered
                let gone = ask.chat_id.as_deref().is_some_and(|chat| {
                    !self.opened.contains_key(chat) || !self.chat_owned_by_host(chat)
                });
                if !gone {
                    self.answer_model_ask(ask, models);
                }
            }
            AgentNotification::Error { message } => {
                let text = message.trim();
                if !text.is_empty() {
                    self.turn_error
                        .insert(chat_id.to_string(), text.to_string());
                    self.error_pending
                        .entry(chat_id.to_string())
                        .or_insert_with(|| (text.to_string(), now.saturating_add(ERROR_FLUSH_MS)));
                }
            }
        }
        self.log_counter_deltas();
    }

    fn flush_turn(&mut self, chat_id: &str) {
        // A finished turn waiting for its changes excerpt is never flushed early: the Excerpt
        // apply clears the flag and flushes it (the tick skips it too). Turns flush in order.
        if self
            .pending_turns
            .get(chat_id)
            .and_then(|turns| turns.front())
            .is_none_or(|turn| turn.excerpt_pending)
        {
            return;
        }
        let Some(turn) = self
            .pending_turns
            .get_mut(chat_id)
            .and_then(|turns| turns.pop_front())
        else {
            return;
        };
        if self
            .pending_turns
            .get(chat_id)
            .is_some_and(|turns| turns.is_empty())
        {
            self.pending_turns.remove(chat_id);
        }
        let mut body = turn.text;
        if let Some(changes) = &turn.changes {
            if let Some(block) = render::changes_text(changes, turn.excerpt.as_deref()) {
                if !body.trim().is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&block);
            }
        }
        if body.trim().is_empty() {
            return;
        }
        let _ = turn.chat_id;
        self.deliver(&turn.room_id, &body);
    }

    // ---- archive/delete reconciliation -------------------------------------------------

    /// Reconcile every bound chat with its note: an archived note makes the room post
    /// "Archived.", leave and move to `archived_rooms`; a deleted note posts "Deleted.", leaves
    /// and removes the binding.
    pub fn reconcile_chats(&mut self, now: u64) {
        let _ = now;
        #[cfg(test)]
        {
            self.reconcile_calls += 1;
        }
        if !self.transport.status().logged_in {
            return;
        }
        let bindings: Vec<(String, String)> = self
            .state
            .chats
            .iter()
            .filter_map(|(chat, b)| b.active_room.clone().map(|r| (chat.clone(), r)))
            .collect();
        for (chat_id, room_id) in bindings {
            let path = match chat_store::find(&self.root, &chat_id) {
                Ok(Some(p)) => p,
                Ok(None) => {
                    self.deleted_chat(&chat_id, &room_id);
                    continue;
                }
                Err(ChatStoreError::NotFound(_)) => {
                    self.deleted_chat(&chat_id, &room_id);
                    continue;
                }
                Err(_) => continue,
            };
            let Ok(Some(meta)) = chat_store::meta_at(&path) else {
                continue;
            };
            if meta.archived_at.is_some() {
                self.archive_chat(&chat_id, &room_id);
            }
        }
        self.log_counter_deltas();
    }

    /// Are there pending turns/approvals/questions or a pairing room still active? Used by the
    /// feature glue to decide whether the worker must keep ticking.
    pub fn has_live_state(&self) -> bool {
        self.pairing_live.is_some()
            || self.pairing_leave.is_some()
            || !self.pending_turns.is_empty()
            || !self.pending_approvals.is_empty()
            || !self.pending_questions.is_empty()
            || !self.pending_notices.is_empty()
    }
}
