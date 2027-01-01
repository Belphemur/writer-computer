//! The gateway state machine (SPECs/server-mode-spec.md §6): one `Engine` owns the bindings,
//! pairing room, approval/question cards, turn splitting and the Matrix policy. It is
//! synchronous and deterministic: the feature glue's worker feeds it sync events, agent
//! notifications, control calls and ticks, and tests drive it through the same methods with a
//! fake transport and fake agent.

use super::agent::{
    self, AgentNotification, AgentOpen, AgentPort, AgentSink, ModelAsk, NotAnswered, NotSent,
    OwnershipRequestResult, OWNERSHIP_ASK_TIMEOUT,
};
use super::cards::{is_word, refusal, CardKey, CardRef, Effect, RoomCards, Typed};
use super::commands::{self, Command, Parsed};
use super::config::{self, keys, GatewayConfig, SettingsWriter};
use super::incoming::{self, Due, Fetch, Incoming, Message, NotFetched};
use super::outbox::{Outbox, Retry};
use super::policy::{
    self, WindowCounter, PAIRING_ROOM_MAX_MS, PAIR_ATTEMPTS_MAX, PAIR_ATTEMPT_WINDOW_MS,
    PAIR_JOINS_PER_SENDER, PAIR_JOIN_WINDOW_MS, USER_TURNS_PER_MINUTE, USER_TURN_WINDOW_MS,
};
use super::render::{self, ChangesBlock, MAX_MESSAGE_BYTES};
use super::store::{self, ChatBinding, GatewayState, PairTrust, PairedDevice};
use super::transport::{
    ConnectionMode, EventId, GatewayTransport, InviteEvent, JoinedRoom, LoginInfo, LoginRequest,
    MessageEvent, ReactionEvent, RoomFile, RoomId, TransportError, TransportErrorKind,
    TransportEvent, TransportStatus,
};
use super::waiting::{Line, Waiting, LOOK_MS};
use crate::agent::backend::{self, AgentModel};
use crate::agent::cards::{CardChoice, CardEnd, CardReply, OpenCard};
use crate::agent::chat_store::{
    self, ChatMeta, ChatStoreError, ExpectedWriter, ListOptions, ListScope, Whereabouts,
    WindowWrites,
};
use crate::agent::events::{ContextRef, TurnFinishReason};
use crate::agent::files::{self, FileKind, NewFile};
use crate::control::protocol::OwnershipRefusal;
pub use crate::control::protocol::{GatewayStatusData, SasInfo};
use crate::features::scope::CancelToken;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// How long after `turn-finished` the engine waits for the turn's `TurnChanges` before sending
/// its final message anyway.
pub const TURN_FLUSH_MS: u64 = 150;
/// Fallback interval for reconciling the bound chats with the vault's notes (archive/delete
/// mapping); the watcher flag triggers the same reconcile on changes and overrides this.
pub const RECONCILE_INTERVAL_MS: u64 = 30_000;
/// The answer of `!chats` and `!open` while it cannot be told which chats there are.
const VAULT_UNREADABLE: &str = "The vault could not be read.";
/// The one line posted when a message could not be sent after retries.
const SEND_FAILURE_LINE: &str = "That message could not be sent.";
/// How long an Error notification waits for its TurnFinished before it is posted on its own (G4).
const ERROR_FLUSH_MS: u64 = 150;
const NOT_RUN: &str = "Your last message was not run.";
/// The line that replaces a turn the last run of the host did not finish.
const RESTARTED_LINE: &str = "The host restarted. Send your message again.";
/// `gateway.status` while a paired device cannot be given the room keys.
const PAIRED_DEVICE_LINE: &str = "The paired phone cannot read the bot's messages. Take the user \
     off the allowlist and pair again.";
/// `gateway.status` after a valid `/pair` code whose device the homeserver has not named yet.
const PAIR_AGAIN_LINE: &str =
    "The phone that sent the pairing code is not known yet. Send the /pair message again.";
/// The messages kept from a room whose join is not through, and looked at for a pairing code.
const EARLY_MESSAGES_MAX: usize = 10;
/// The line after an answer the agent was no longer waiting for.
const ANSWER_LOST_LINE: &str =
    "The agent is no longer waiting for this answer. Send your message again.";
/// A value sent to the room by mistake: it is neither given to the agent nor repeated.
const LOOKS_SECRET_LINE: &str = "Not sent to the agent: that looks like a secret. Enter it in \
     Writer, and delete your message here.";
/// In place of a desktop's message that may hold the value a card asks for: no room gets one.
const SECRET_NOT_SHOWN: &str = "Not shown here: it may hold a secret. It is in the chat's note.";
/// A voice note, a video or a file of another type.
const NOT_READ_LINE: &str = "Only text, images and PDFs work here.";
/// A picture in the control room, where no agent reads it.
const WRONG_ROOM_LINE: &str = "Send pictures in a chat's room.";
const TOO_MANY_LINE: &str = "Too many messages; wait a minute.";
/// The chat has [`incoming::QUEUE_MAX`] messages that wait.
const QUEUE_FULL_LINE: &str = "Too many messages wait here. Send it again in a moment.";
/// How a chat or model with nothing chosen reads in a `Current:` line.
const AGENT_DEFAULT: &str = "agent default";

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

/// Whom something said in a room is for. Fixed when it is queued: by the time it leaves, the room
/// may be bound to nobody any more.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Reader {
    User(String),
    /// Who is pairing: not on the allowlist yet.
    Pairing,
    /// The room is bound to nobody: nothing is said there.
    Nobody,
}

impl From<Option<&str>> for Reader {
    fn from(user: Option<&str>) -> Self {
        user.map_or(Self::Nobody, |user| Self::User(user.to_string()))
    }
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

/// An archive/delete notice on its way: the line, then the leave, then the binding (the outbox
/// retries both).
#[derive(Debug, Clone)]
struct PendingNotice {
    room_id: String,
    kind: ChatNoticeKind,
}

/// Whose chat note it is, as far as the note can be read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ownership {
    Ours,
    /// Another device owns it, or there is no note.
    NotOurs,
    Unreadable,
}

enum NoteError {
    NotFound,
    Unreadable,
}

/// What a delivery's result means for the engine state (the one action type for every send).
#[derive(Debug, Clone)]
pub(crate) enum DeliverHook {
    Plain,
    Notice {
        chat_id: String,
        room_id: String,
    },
    /// The last part is the card; the parts before it are the full request (GW-N23).
    Card {
        key: CardKey,
    },
    /// The answer of a finished turn: until it is settled a restart says where it is.
    Answer {
        chat_id: String,
    },
    /// The line about what the last run of the host did not finish.
    Restarted {
        chat_id: String,
    },
    /// The control room's line about a card nobody sees.
    Waiting {
        key: CardKey,
    },
    /// The one line that says another message was given up.
    GivenUp,
    /// A short failure line replying to a failed settings write: its delivery must not clear
    /// `last_error` (the setting failure stays visible in `gateway.status`).
    Failure,
}

/// What a leave settles.
#[derive(Debug, Clone)]
pub(crate) enum LeaveHook {
    Plain,
    Notice {
        chat_id: String,
    },
    /// The pairing room stays in the persisted state until the bot has left it (G21).
    Pairing,
}

#[derive(Debug, Clone)]
pub(crate) enum CreateHook {
    New {
        /// Made before the room, whose name carries its short form.
        chat_id: String,
        control_room: String,
        project_name: Option<String>,
        project_path: Option<String>,
        backend: String,
        model: Option<String>,
        /// The project's `writer-project-agent` was unknown or stale; the reply says so.
        project_agent_ignored: bool,
        /// The configured default project, when it no longer exists.
        stale_project: Option<String>,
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
        device: PairedDevice,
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

/// One I/O action the engine queues while holding its lock; the caller executes it without the
/// lock (transport, agent and settings I/O) and applies the result under the lock.
#[derive(Debug, Clone)]
pub(crate) enum EngineAction {
    /// One message, one part at a time: a stop is seen between two attempts.
    Deliver {
        room: String,
        to: Reader,
        parts: VecDeque<String>,
        /// The first part's transaction id, the same for each of its attempts.
        txn: String,
        attempts: u32,
        hook: DeliverHook,
    },
    EditCard {
        room: String,
        to: Reader,
        event_id: String,
        body: String,
        /// The card takes no answer any more.
        closes: bool,
        attempts: u32,
    },
    /// Put one of its reactions on a card. In the outbox's second queue (`Outbox::react`).
    React {
        room: String,
        to: Reader,
        event_id: String,
        emoji: &'static str,
        txn: String,
        attempts: u32,
    },
    CreateRoom {
        name: String,
        invite: String,
        hook: Box<CreateHook>,
    },
    JoinRoom {
        room: String,
        attempts: u32,
        hook: JoinHook,
    },
    LeaveRoom {
        room: String,
        attempts: u32,
        hook: LeaveHook,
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
        /// The key it paired with: no other one is trusted.
        key: String,
        /// The room whose messages it must be able to read: they wait behind this.
        room: String,
        attempts: u32,
    },
    /// Take that back.
    ForgetPairingDevice {
        user: String,
        device: String,
        attempts: u32,
    },
    SetRoomTag {
        room: String,
        tag: String,
        on: bool,
    },
    SetTyping {
        room: String,
        to: Reader,
        on: bool,
    },
    AnswerCard {
        key: CardKey,
        reply: CardReply,
        /// The user answered in the room; the gateway itself otherwise.
        user: bool,
    },
    CancelAgent {
        chat_id: String,
        /// `/stop`: the room to answer.
        reply: Option<String>,
        /// Something that waited to be sent was dropped with it.
        dropped: bool,
    },
    SendAgent {
        chat_id: String,
        /// The event's own ([`incoming::message_id`]): the agent takes each once.
        message_id: String,
        text: String,
        sender: String,
        /// The device it came from, when it waited since: whether it is still verified is asked again.
        waited_from: Option<String>,
        error_room: String,
    },
    /// The turn of a message with files has come ([`Incoming::take_message`]). It is sent off the pump:
    /// each picture is decoded and made smaller first.
    SendFiles {
        chat_id: String,
        job: u64,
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
    /// Put one user on the host's allowlist (`listed`: they were on it when this was queued).
    AllowUser {
        user: String,
        listed: bool,
        follow: SettingFollow,
    },
    FetchExcerpt {
        chat_id: String,
        turn_id: String,
    },
    /// See which cards wait where nobody sees them.
    /// `shown`: the cards their user finds in a room.
    LookForWaiting {
        shown: BTreeSet<CardKey>,
    },
    /// Ask a paired desktop owner to hand `chat_id` to the host (Matrix `/take`).
    TakeOverRequest {
        chat_id: String,
        room_id: String,
        to: Reader,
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
    Deliver(Result<EventId, TransportError>),
    Room(Result<RoomId, TransportError>),
    Joined(Result<JoinedRoom, TransportError>),
    /// A pairing trust was given or taken back.
    Trust(Result<(), TransportError>),
    Stopped(Result<bool, String>),
    Edit(Result<(), TransportError>),
    Leave(Result<(), TransportError>),
    Agent(Result<(), String>),
    Sent(Result<(), NotSent>),
    Card(Result<(), NotAnswered>),
    React(Result<(), TransportError>),
    Setting(Result<(), String>),
    /// The user is on the host's allowlist, or was taken off it meanwhile (`false`).
    Allowed(Result<bool, String>),
    Excerpt(Option<Vec<String>>),
    Waiting(Vec<agent::WaitingCard>),
    Membership(Result<bool, TransportError>),
    OwnershipStarted,
    /// Why not in words fit for a log line (`ChatStoreError::save_reason`), never a path.
    Adopted(Result<(), &'static str>),
}

impl EngineIo {
    pub(crate) fn execute(&self, action: &EngineAction) -> ActionResult {
        match action {
            EngineAction::Deliver {
                room, parts, txn, ..
            } => ActionResult::Deliver(self.transport.send_message(
                room,
                parts.front().map(String::as_str).unwrap_or_default(),
                txn,
            )),
            EngineAction::EditCard {
                room,
                event_id,
                body,
                ..
            } => ActionResult::Edit(self.transport.edit_message(room, event_id, body)),
            EngineAction::React {
                room,
                event_id,
                emoji,
                txn,
                ..
            } => ActionResult::React(self.transport.send_reaction(room, event_id, emoji, txn)),
            EngineAction::CreateRoom { name, invite, .. } => {
                ActionResult::Room(self.transport.create_encrypted_room(name, invite))
            }
            EngineAction::JoinRoom { room, hook, .. } => {
                ActionResult::Joined(self.transport.join_room(room, hook.direct_with()))
            }
            EngineAction::TrustPairingDevice {
                user, device, key, ..
            } => ActionResult::Trust(self.transport.trust_pairing_device(user, device, key)),
            EngineAction::ForgetPairingDevice { user, device, .. } => {
                ActionResult::Trust(self.transport.forget_pairing_device(user, device))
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
            EngineAction::SetTyping { room, on, .. } => {
                self.transport.set_typing(room, *on);
                ActionResult::Unit
            }
            EngineAction::AnswerCard { key, reply, .. } => {
                ActionResult::Card(self.agent.answer_card(&key.0, &key.1, reply))
            }
            EngineAction::CancelAgent { chat_id, .. } => {
                ActionResult::Stopped(self.agent.cancel(chat_id))
            }
            EngineAction::SendAgent {
                chat_id,
                message_id,
                text,
                sender,
                waited_from,
                ..
            } => {
                let message = agent::HostMessage {
                    id: message_id.clone(),
                    ..agent::HostMessage::text(text.as_str())
                };
                let sent = still_verified(&*self.transport, sender, waited_from.iter())
                    .and_then(|()| self.agent.send(chat_id, message).map_err(NotSent::Refused));
                ActionResult::Sent(sent.map(drop))
            }
            // see `apply_action`
            EngineAction::SendFiles { .. } => ActionResult::Unit,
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
            EngineAction::AllowUser { user, listed, .. } => match &self.settings {
                Some(w) => ActionResult::Allowed(w.allow_user(user, *listed)),
                None => ActionResult::Allowed(Ok(true)),
            },
            EngineAction::FetchExcerpt { chat_id, turn_id } => {
                ActionResult::Excerpt(self.agent.changes_excerpt(chat_id, turn_id))
            }
            EngineAction::LookForWaiting { shown } => {
                ActionResult::Waiting(self.agent.waiting_cards(shown))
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
                .map_err(|e| e.save_reason()),
            ),
        }
    }
}

/// A message that waited is sent only while every device it came from is verified.
fn still_verified<'a>(
    transport: &dyn GatewayTransport,
    user: &str,
    devices: impl Iterator<Item = &'a String>,
) -> Result<(), NotSent> {
    for device in devices {
        match transport.device_verified(user, device) {
            Ok(true) => {}
            Ok(false) => {
                log::warn!(target: "gateway", "gateway: a message that waited is from a device no more verified");
                return Err(NotSent::Dropped);
            }
            Err(e) => {
                let why = agent::SendRefused::Failed(e.kind.class().to_string());
                return Err(NotSent::Refused(why));
            }
        }
    }
    Ok(())
}

const ATTACHMENT_LINE_WINDOW_MS: u64 = 10_000;

/// A chat asked back from the device that owns it (`!take`, `!open`).
struct OwnerAsk {
    /// When the ask is over at the latest.
    until: u64,
    /// `!open`: the control room and the user to open the chat's room for once it is here.
    open: Option<(String, String)>,
}

/// A join of an allowlisted user's new control room under way.
struct PendingControlJoin {
    room_id: RoomId,
    /// What the user said in it before the join answered.
    early: Vec<MessageEvent>,
}

#[derive(Clone)]
struct LivePairingRoom {
    room_id: RoomId,
    user_id: String,
    timeout_at: u64,
    /// Only a direct (one-to-one) pairing room becomes the user's control room.
    is_direct: bool,
    /// What the room said before the join answered (`None` once it did). `is_direct` is only the
    /// inviter's word until then, so no code is looked at.
    early: Option<Vec<MessageEvent>>,
}

/// What one `/pair` attempt did.
enum PairOutcome {
    Paired,
    /// Wrong or expired code: the caller leaves the pairing room (once per batch).
    Wrong,
    /// Over the per-sender throttle: dropped with no leave and no reply.
    Throttled,
    /// The right code from a device whose id or key is not known: nothing it would be answered
    /// could be read, so the code and the room stay for another try.
    NoDevice,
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
    data_dir: PathBuf,
    root: PathBuf,
    label: String,
    device_id: String,
    transport: Arc<dyn GatewayTransport>,
    agent: Arc<dyn AgentPort>,
    settings: Option<Arc<dyn SettingsWriter>>,
    on_write: Arc<dyn Fn(&Path) + Send + Sync>,
    notify: Arc<dyn Fn(String, AgentNotification) + Send + Sync>,
    state: GatewayState,
    mode: ConnectionMode,
    pairing_live: Option<LivePairingRoom>,
    /// The pairing rooms whose leave is queued.
    pairing_leaves: BTreeSet<RoomId>,
    /// A `/pair` setting write is queued; a second `/pair` message in the same batch is ignored
    /// until it applies.
    pairing_pending: bool,
    pair_attempts: WindowCounter,
    pair_joins: WindowCounter,
    turn_rate: WindowCounter,
    /// An album is many events: its room gets one line that they are not read, not one each.
    attachment_lines: WindowCounter,
    /// The pictures and PDFs on their way to the chats, and the texts behind them.
    incoming: Incoming,
    /// The open cards of the chats, in their rooms.
    cards: RoomCards,
    /// The cards of chats with no room.
    waiting: Waiting,
    last_look: u64,
    /// Pending archive/delete notices by chat: the chat's active room is not reusable until the
    /// notice finishes (a new `/open` room binds beside it).
    pending_notices: HashMap<String, PendingNotice>,
    /// Short-lived threads of this feature (the off-pump `/take` ask, a file being fetched).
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
    /// Chats whose waiting message was given back, and when the room is told. Not at once: a
    /// take-over that ends now says it in its own line ([`Self::forget_chat`]).
    given_back: HashMap<String, u64>,
    pending_turns: HashMap<String, VecDeque<PendingTurn>>,
    /// Rooms that show "typing", and to whom (`refresh_typing`).
    typing: BTreeMap<RoomId, Reader>,
    /// Open chats by id to their canonical project path (the agent's grant scope).
    opened: HashMap<String, String>,
    /// Chats whose binding still says that a turn runs, from the last run of the host: none does.
    lost_turns: HashSet<String>,
    outbox: Outbox,
    /// The last sync failed: nothing for a room is attempted until one succeeds. Not the same as
    /// `!synced`, which is also true between a login and its first sync.
    sync_down: bool,
    /// The control-room joins under way, by user.
    pending_control_joins: HashMap<String, PendingControlJoin>,
    /// The chats asked back from their owner, by chat: one ask at a time each.
    owner_asks: HashMap<String, OwnerAsk>,
    /// Rooms with no binding that were told so in this process.
    unbound_told: HashSet<RoomId>,
    /// How many models were chosen in a room: only the last choice counts.
    model_turns: HashMap<RoomId, u64>,
    pub counters: GatewayCounters,
    logged_counters: GatewayCounters,
    last_error: Option<String>,
    /// A failed host settings write stays visible in `gateway.status` until a later settings
    /// write succeeds (independent of transport/sync errors, which clear on a good sync).
    settings_error: Option<String>,
    /// What the user must do before pairing works, until it does.
    pairing_error: Option<&'static str>,
    last_reconcile: u64,
    /// Has a sync pass succeeded since the session started (status: connecting vs connected)?
    synced: bool,
    #[cfg(test)]
    reconcile_calls: u64,
}

/// A chat room's name. Room names are not encrypted: the short chat id says nothing about the
/// note, and it is the one `/chats` prints and `/open` takes.
fn room_name(chat_id: &str) -> String {
    format!("Writer chat {}", chat_store::id8(chat_id))
}

/// What the agent may do without asking, as `/mode` says it: the mode decides the edits, the
/// gateway's own setting the shell commands.
fn mode_line(mode: &str, config: &GatewayConfig) -> String {
    let edits = config::permission_mode_words(mode).map_or(String::new(), |w| format!(" — {w}"));
    format!("Mode: {mode}{edits}. {}", config.command_words())
}

/// A message that may hold a secret's value, while a card asks for one (`wanted`, the names): a word
/// as long as the shortest value the agent may use, when it is the whole message or is no plain word.
/// A value made of plain words is not seen.
fn holds_secret(text: &str, wanted: &[String]) -> bool {
    let min = crate::secret_consumers::rules().agent_min_value_bytes;
    let mut words = text.split_whitespace();
    let alone = words.next().is_some() && words.next().is_none();
    text.split_whitespace().any(|word| {
        let bare = word.trim_matches(|c: char| !c.is_alphanumeric());
        let mut letters = bare.chars().skip(1);
        let plain = bare
            .chars()
            .all(|c| c.is_alphabetic() || matches!(c, '\'' | '’'))
            && !letters.any(char::is_uppercase);
        word.len() >= min && (alone || !plain) && !wanted.iter().any(|name| name == bare)
    })
}

/// One message as an outbox action.
fn message(room: &str, to: Reader, parts: Vec<String>, hook: DeliverHook) -> EngineAction {
    EngineAction::Deliver {
        room: room.to_string(),
        to,
        parts: parts.into(),
        txn: uuid::Uuid::new_v4().to_string(),
        attempts: 0,
        hook,
    }
}

/// The line for an answer the last run of the host finished and did not send. The chat note has
/// its text, so no other copy of it is kept.
fn unsent_answer_line(root: &Path, chat_id: &str) -> String {
    let note = chat_store::find(root, chat_id).ok().flatten();
    let rel = note.as_deref().and_then(|p| p.strip_prefix(root).ok());
    let place = match rel {
        Some(rel) => format!("the chat's note: {}", rel.to_string_lossy()),
        None => "the chat's note.".to_string(),
    };
    format!("The host restarted before the last answer was sent. It is in {place}")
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
        transport: Arc<dyn GatewayTransport>,
        agent: Arc<dyn AgentPort>,
        settings: Option<Arc<dyn SettingsWriter>>,
        on_write: Arc<dyn Fn(&Path) + Send + Sync>,
        notify: Arc<dyn Fn(String, AgentNotification) + Send + Sync>,
    ) -> Result<Self, String> {
        let gateway_dir = data_dir.join("gateway");
        store::ensure_gateway_dir(&gateway_dir)?;
        let state = GatewayState::load(&gateway_dir)?;
        chat_store::expect_chats(&root, state.chats.keys().map(String::as_str));
        transport.set_allowlist(&config.allowlist);
        // everything queued here waits for a session: with none, the outbox holds room actions
        // back without using up an attempt
        let mut outbox = Outbox::default();
        // a restart mid-pairing keeps the room id persisted until its leave succeeds (G21)
        let pairing_leaves = state.pairing_rooms.clone();
        for room in &pairing_leaves {
            outbox.push(EngineAction::LeaveRoom {
                room: room.clone(),
                attempts: 0,
                hook: LeaveHook::Pairing,
            });
        }
        // the turns and cards of the last run are gone: say so instead of leaving the room to wait
        for (chat_id, binding) in &state.chats {
            let to = Reader::from(binding.user_id.as_deref());
            for (room, event_id) in &binding.open_cards {
                outbox.push(EngineAction::EditCard {
                    room: room.clone(),
                    to: to.clone(),
                    event_id: event_id.clone(),
                    body: CardEnd::Gone.text(),
                    closes: true,
                    attempts: 0,
                });
            }
            let mut lines = Vec::new();
            if binding.unsent_answer {
                lines.push(unsent_answer_line(&root, chat_id));
            }
            if binding.running {
                lines.push(RESTARTED_LINE.to_string());
            }
            if let (false, Some(room)) = (lines.is_empty(), &binding.active_room) {
                outbox.push(message(
                    room,
                    to,
                    vec![lines.join("\n")],
                    DeliverHook::Restarted {
                        chat_id: chat_id.clone(),
                    },
                ));
            }
        }
        let lost = state.chats.iter().filter(|(_, binding)| binding.running);
        let lost_turns = lost.map(|(chat_id, _)| chat_id.clone()).collect();
        let mut engine = Self {
            config,
            gateway_dir,
            data_dir: data_dir.to_path_buf(),
            root,
            label,
            device_id,
            transport,
            agent,
            settings,
            on_write,
            notify,
            state,
            mode: ConnectionMode::Idle,
            pairing_live: None,
            pairing_leaves,
            pairing_pending: false,
            pair_attempts: WindowCounter::default(),
            pair_joins: WindowCounter::default(),
            turn_rate: WindowCounter::default(),
            attachment_lines: WindowCounter::default(),
            incoming: Incoming::default(),
            spawner: crate::features::scope::Spawner::detached(),
            cards: RoomCards::default(),
            pending_notices: HashMap::new(),
            membership_left: HashSet::new(),
            seen_events: HashSet::new(),
            seen_event_order: VecDeque::new(),
            turn_text: HashMap::new(),
            turn_error: HashMap::new(),
            error_pending: HashMap::new(),
            given_back: HashMap::new(),
            pending_turns: HashMap::new(),
            typing: BTreeMap::new(),
            opened: HashMap::new(),
            lost_turns,
            outbox,
            sync_down: false,
            pending_control_joins: HashMap::new(),
            owner_asks: HashMap::new(),
            unbound_told: HashSet::new(),
            model_turns: HashMap::new(),
            counters: GatewayCounters::default(),
            logged_counters: GatewayCounters::default(),
            last_error: None,
            settings_error: None,
            pairing_error: None,
            last_reconcile: 0,
            waiting: Waiting::default(),
            last_look: 0,
            synced: false,
            #[cfg(test)]
            reconcile_calls: 0,
        };
        engine.queue_pairing_trusts();
        // a user may have left the allowlist while the host was off
        if engine.forget_unlisted_devices() {
            engine.save_state();
        }
        // before anybody can write to a chat of this run
        engine.hear_rooms();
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
        let turn = self.agent.turn_state(chat_id);
        let dropped = self.incoming.drop_chat(chat_id);
        self.opened.remove(chat_id);
        self.reset_chat_state(chat_id);
        // the room says where the chat went: its user may be waiting for an answer. Here and not
        // in the reset, which `/stop` and `/archive` use too
        let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) else {
            return;
        };
        let owner = self.note_meta(chat_id).ok().and_then(|meta| meta.owner);
        let name = self.device_name(owner.as_deref().unwrap_or_default());
        let mut line = format!("Moved to {name}. Send !take to get it back.");
        if turn.waiting || turn.unsent || dropped {
            line.push_str(&format!(" {NOT_RUN}"));
        }
        self.deliver(&room, &line);
    }

    /// The name a room reads for a device: never its id, which means nothing to a user.
    fn device_name(&self, device_id: &str) -> String {
        crate::control::devices::list(&self.data_dir)
            .ok()
            .and_then(|devices| devices.into_iter().find(|d| d.device_id == device_id))
            .map(|d| render::escape_md(d.name.trim()))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "another device".to_string())
    }

    /// One-line refusal for a chat note this host does not own (empty owner = legacy/unowned).
    fn not_owned_message(&self, owner: Option<&str>) -> String {
        match owner {
            Some(owner) => format!(
                "Owned by {} — send !take to request it here, or open it on that device.",
                self.device_name(owner)
            ),
            None => "This chat has no owner — open it on a device to claim it.".to_string(),
        }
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
            self.outbox.set_paused(true);
            return self.outbox.has_ready();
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
        self.outbox.push(EngineAction::SettingString {
            key: key.to_string(),
            value: value.to_string(),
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

    /// The user of a pairing was taken off the allowlist while it was being saved: the pairing ends
    /// with its code, and they stay off.
    fn drop_pairing(&mut self, now: u64) {
        self.pairing_pending = false;
        if let Err(e) = store::clear_pairing(&self.gateway_dir) {
            self.fail(e);
        }
        if let Some(live) = self.pairing_live.take() {
            self.request_pairing_leave(&live.room_id);
        }
        let _ = self.sync_mode(now);
    }

    fn finish_setting_ok(&mut self, follow: SettingFollow, now: u64) {
        match follow {
            SettingFollow::Reply { room, ok, .. } => self.deliver(&room, &ok),
            SettingFollow::Pair {
                room_id,
                sender,
                device,
                is_direct,
            } => {
                self.pairing_pending = false;
                self.counters.pairing_paired += 1;
                if let Err(e) = store::clear_pairing(&self.gateway_dir) {
                    self.fail(e);
                }
                self.pairing_live = None;
                if is_direct {
                    self.replace_control_room(&sender, &room_id);
                    self.outbox.push(EngineAction::SetRoomTag {
                        room: room_id.clone(),
                        tag: "writer.control".into(),
                        on: true,
                    });
                }
                self.pairing_error = None;
                // before the reply: the reply and the bot's side of the verification in this room
                // are encrypted, and an unverified device otherwise gets no key for them
                self.state
                    .forget_devices
                    .remove(&(sender.clone(), device.device_id.clone()));
                self.outbox
                    .withdraw_forgets(|u, d| u == sender && d == device.device_id);
                let earlier = self.state.paired_devices.insert(sender.clone(), device);
                self.forget_replaced_device(&sender, earlier);
                self.queue_trust(&sender, &room_id);
                self.save_state();
                // a group room is not bound to its user
                let to = Reader::User(sender);
                let mut parts = vec!["Paired.".to_string()];
                if is_direct {
                    parts.push(commands::welcome_text());
                }
                // one action, two messages: a full outbox never trades the first for the second
                self.outbox
                    .push(message(&room_id, to, parts, DeliverHook::Plain));
                if !is_direct {
                    // only a direct room becomes the control room; the group pairing room is left
                    self.request_pairing_leave(&room_id);
                }
                let _ = self.sync_mode(now);
            }
        }
    }

    /// `room` is the control room of `user` from here on, and the bot leaves the one before it (G5).
    fn replace_control_room(&mut self, user: &str, room: &str) {
        let previous = self.state.control_room_of(user).map(str::to_string);
        self.state.bind_control(user, room);
        // no pairing room to be left any more
        self.state.pairing_rooms.remove(room);
        if let Some(old) = previous.filter(|old| old != room) {
            self.queue_leave(&old, LeaveHook::Plain);
        }
    }

    /// `user` paired again: another device they paired with before has no claim to the keys now.
    fn forget_replaced_device(&mut self, user: &str, earlier: Option<PairedDevice>) {
        let now = self.state.paired_devices.get(user).map(|p| &p.device_id);
        if let Some(earlier) = earlier.filter(|earlier| Some(&earlier.device_id) != now) {
            self.forget_device(user, earlier.device_id);
        }
    }

    /// Take the trust of a paired device back. Recorded until it is through: a removed user's
    /// device must not keep it because one call failed.
    fn forget_device(&mut self, user: &str, device: String) {
        self.state
            .forget_devices
            .insert((user.to_string(), device.clone()));
        self.outbox.push(EngineAction::ForgetPairingDevice {
            user: user.to_string(),
            device,
            attempts: 0,
        });
    }

    /// Forget the paired devices of users who are not on the allowlist; whether there was one.
    fn forget_unlisted_devices(&mut self) -> bool {
        let config = &self.config;
        let (kept, gone): (BTreeMap<_, _>, BTreeMap<_, _>) =
            std::mem::take(&mut self.state.paired_devices)
                .into_iter()
                .partition(|(user, _)| config.allowed(user));
        self.state.paired_devices = kept;
        let any = !gone.is_empty();
        for (user, paired) in gone {
            self.forget_device(&user, paired.device_id);
        }
        any
    }

    /// Queue the trust of the device `user` paired with, before anything that waits for `room`.
    /// Only by the key it paired with: a device is never trusted by its id alone, which is the
    /// homeserver's to give, so one with no recorded key has to be paired again.
    fn queue_trust(&mut self, user: &str, room: &str) {
        let Some(paired) = self.state.paired_devices.get_mut(user) else {
            return;
        };
        let Some(key) = paired.ed25519.clone() else {
            paired.trust = PairTrust::Failed;
            return;
        };
        paired.trust = PairTrust::Waiting;
        self.outbox.push_front(EngineAction::TrustPairingDevice {
            user: user.to_string(),
            device: paired.device_id.clone(),
            key,
            room: room.to_string(),
            attempts: 0,
        });
    }

    /// Queue the trust of every paired device, and what is still to be taken back, at a start and
    /// after a login. A login may begin a new crypto store, which trusts no device, and a stop in the
    /// middle of one leaves that store with a record that says `Given`: the record is never proof.
    fn queue_pairing_trusts(&mut self) {
        let before = self.state.paired_devices.clone();
        self.outbox.withdraw_trusts();
        for user in before.keys() {
            let room = self.state.control_room_of(user).unwrap_or(user).to_string();
            self.queue_trust(user, &room);
        }
        self.outbox.withdraw_forgets(|_, _| true);
        for (user, device) in std::mem::take(&mut self.state.forget_devices) {
            self.forget_device(&user, device);
        }
        if self.state.paired_devices != before {
            self.save_state();
        }
    }

    /// Record how the trust of the device `user` paired with ended.
    fn paired_device_settled(&mut self, user: &str, device: &str, key: &str, trust: PairTrust) {
        let paired = self.state.paired_devices.get_mut(user);
        let paired = paired.filter(|p| p.device_id == device && p.ed25519.as_deref() == Some(key));
        if let Some(paired) = paired {
            paired.trust = trust;
            self.save_state();
        }
    }

    /// A settings write failed and its value is out of the config again.
    fn setting_failed(&mut self, detail: String, follow: SettingFollow, now: u64) {
        self.transport.set_allowlist(&self.config.allowlist);
        let _ = self.sync_mode(now);
        self.fail_setting(detail);
        self.finish_setting_fail(follow);
    }

    fn finish_setting_fail(&mut self, follow: SettingFollow) {
        match follow {
            SettingFollow::Reply { room, err, .. } => self.queue_error_line(&room, &err),
            SettingFollow::Pair { room_id, .. } => {
                // the code and pairing room stay live so the user can try `/pair` again
                self.pairing_pending = false;
                let line = "Could not pair.";
                self.queue_for(&room_id, Reader::Pairing, line, DeliverHook::Failure);
            }
        }
    }

    fn queue_error_line(&mut self, room: &str, text: &str) {
        self.queue_text(room, text, DeliverHook::Failure);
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

    /// Can nothing reach a room now: logged out, or the last sync failed?
    fn away(&self) -> bool {
        self.sync_down || !self.transport.status().logged_in
    }

    /// Take the next queued I/O action (the caller runs it outside the lock, then calls
    /// [`Engine::apply_action`] under the lock).
    pub(crate) fn pop_action(&mut self) -> Option<EngineAction> {
        let away = self.away();
        self.outbox.set_paused(away);
        while let Some(action) = self.outbox.pop() {
            if !self.withheld(&action) {
                return Some(action);
            }
            self.withdraw(action);
        }
        None
    }

    /// The one rule of [`Self::pop_action`]: nothing leaves for a user who is not on the allowlist
    /// at the moment of sending, nor for a room that is nobody's. The bot still leaves rooms and
    /// declines invites, and a pairing room's user is not on the list yet.
    fn withheld(&self, action: &EngineAction) -> bool {
        match action {
            EngineAction::Deliver { to, .. }
            | EngineAction::EditCard { to, .. }
            | EngineAction::React { to, .. }
            | EngineAction::SetTyping { to, .. }
            | EngineAction::TakeOverRequest { to, .. } => match to {
                Reader::User(user) => !self.config.allowed(user),
                Reader::Pairing => false,
                Reader::Nobody => true,
            },
            EngineAction::CreateRoom { invite: user, .. }
            | EngineAction::CheckJoined { user, .. }
            | EngineAction::SendAgent { sender: user, .. }
            | EngineAction::TrustPairingDevice { user, .. }
            | EngineAction::JoinRoom {
                hook: JoinHook::Control { sender: user, .. },
                ..
            } => !self.config.allowed(user),
            EngineAction::JoinRoom {
                hook: JoinHook::Pairing { .. },
                ..
            }
            | EngineAction::LeaveRoom { .. }
            | EngineAction::DeclineInvite { .. }
            | EngineAction::ForgetPairingDevice { .. }
            | EngineAction::SetRoomTag { .. }
            | EngineAction::AnswerCard { .. }
            | EngineAction::CancelAgent { .. }
            // whose it is is asked when its message is taken
            | EngineAction::SendFiles { .. }
            | EngineAction::CloseChat { .. }
            | EngineAction::SetModel { .. }
            | EngineAction::SettingString { .. }
            | EngineAction::SettingStrings { .. }
            | EngineAction::AllowUser { .. }
            | EngineAction::FetchExcerpt { .. }
            | EngineAction::LookForWaiting { .. }
            | EngineAction::AdoptTakenOver { .. } => false,
        }
    }

    /// An action whose user was removed is not made: settle what waited for it.
    fn withdraw(&mut self, action: EngineAction) {
        match action {
            EngineAction::Deliver { hook, .. } => self.settle_message(hook),
            EngineAction::EditCard {
                room,
                event_id,
                closes: true,
                ..
            } => self.card_edited(&room, &event_id),
            EngineAction::JoinRoom {
                hook: JoinHook::Control {
                    room_id, sender, ..
                },
                ..
            } => {
                self.pending_control_joins.remove(&sender);
                self.queue_decline(&room_id);
            }
            EngineAction::TakeOverRequest { chat_id, .. } => {
                self.owner_asks.remove(&chat_id);
            }
            _ => {}
        }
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
        self.queue_text(room, text, DeliverHook::Plain);
    }

    fn queue_text(&mut self, room: &str, text: &str, hook: DeliverHook) {
        self.queue_for(room, self.reader_of(room), text, hook);
    }

    /// [`Self::queue_text`] where the reader is known apart from the room's binding.
    fn queue_for(&mut self, room: &str, to: Reader, text: &str, hook: DeliverHook) {
        let parts = render::split_message(text, MAX_MESSAGE_BYTES);
        if !parts.is_empty() {
            self.outbox.push(message(room, to, parts, hook));
        }
    }

    /// Whose the room is right now.
    fn reader_of(&self, room: &str) -> Reader {
        self.state.user_of_room(room).into()
    }

    /// Do what a step of a card asks for. `to` is who the card's room is for, when it was fixed
    /// with the card's message.
    fn carry_out(&mut self, effects: Vec<Effect>, to: Option<&Reader>) {
        for effect in effects {
            let reader =
                |this: &Self, room: &str| to.cloned().unwrap_or_else(|| this.reader_of(room));
            match effect {
                Effect::Post { key, room, parts } => {
                    let to = reader(self, &room);
                    let hook = DeliverHook::Card { key };
                    self.outbox.push(message(&room, to, parts, hook));
                }
                Effect::Posted { chat_id, card } => self.card_posted(&chat_id, &card),
                Effect::React { card, emojis } => {
                    let to = reader(self, &card.room);
                    self.outbox.react(&card, &to, &emojis);
                }
                Effect::Edit { card, body, closes } => {
                    if closes {
                        self.outbox.drop_reactions(&card);
                    }
                    let to = reader(self, &card.room);
                    self.outbox.push(EngineAction::EditCard {
                        room: card.room,
                        to,
                        event_id: card.event_id,
                        body,
                        closes,
                        attempts: 0,
                    });
                }
                Effect::Answer { key, reply, user } => {
                    match &reply {
                        CardReply::Picked(_) => self.counters.questions_answered += 1,
                        CardReply::Chose(CardChoice::No | CardChoice::Mute) => {
                            self.counters.approvals_denied += 1
                        }
                        CardReply::Chose(_) => self.counters.approvals_allowed += 1,
                    }
                    self.outbox
                        .push(EngineAction::AnswerCard { key, reply, user });
                }
                Effect::Say { room, text } => {
                    let to = reader(self, &room);
                    self.queue_for(&room, to, text, DeliverHook::Plain);
                }
            }
        }
    }

    /// Send or change the control room's lines about cards nobody sees.
    fn tell_waiting(&mut self, lines: impl IntoIterator<Item = Line>) {
        for line in lines {
            match line {
                Line::Tell { key, text } => {
                    let rooms: Vec<(String, Reader)> = self
                        .state
                        .users
                        .iter()
                        .filter(|(user, _)| self.config.allowed(user))
                        .map(|(user, room)| (room.clone(), Reader::User(user.clone())))
                        .collect();
                    self.waiting.sending(&key, rooms.len());
                    for (room, to) in rooms {
                        let hook = DeliverHook::Waiting { key: key.clone() };
                        self.outbox
                            .push(message(&room, to, vec![text.clone()], hook));
                    }
                }
                Line::Edit { line, text } => {
                    let to = self.reader_of(&line.room);
                    self.outbox.push(EngineAction::EditCard {
                        room: line.room,
                        to,
                        event_id: line.event_id,
                        body: text,
                        closes: false,
                        attempts: 0,
                    });
                }
            }
        }
    }

    /// The gateway's own no to a card it shows nobody.
    fn refuse_card(&mut self, chat_id: &str, card_id: &str) {
        self.carry_out(
            vec![refusal((chat_id.to_string(), card_id.to_string()))],
            None,
        );
    }

    fn queue_leave(&mut self, room: &str, hook: LeaveHook) {
        self.outbox.push(EngineAction::LeaveRoom {
            room: room.to_string(),
            attempts: 0,
            hook,
        });
    }

    /// Change a chat's binding and save it when that changed something.
    fn update_binding(&mut self, chat_id: &str, change: impl FnOnce(&mut ChatBinding)) {
        let Some(binding) = self.state.chats.get_mut(chat_id) else {
            return;
        };
        let before = binding.clone();
        change(binding);
        if *binding != before {
            self.save_state();
        }
    }

    /// A chat bound before chats had a user is the verified, allowed user's who uses its room.
    fn adopt_chat(&mut self, chat_id: &str, user: &str) {
        self.update_binding(chat_id, |b| {
            b.user_id.get_or_insert_with(|| user.to_string());
        });
    }

    /// Record whether a chat's turn is under way, so the next start can say it was lost.
    fn set_running(&mut self, chat_id: &str, running: bool) {
        self.lost_turns.remove(chat_id);
        self.update_binding(chat_id, |b| b.running = running);
    }

    /// Record whether a finished answer of the chat is still not in its room.
    fn note_unsent_answer(&mut self, chat_id: &str) {
        let unsent = self.outbox.has_answer(chat_id)
            || self
                .pending_turns
                .get(chat_id)
                .is_some_and(|turns| turns.iter().any(|t| !t.text.trim().is_empty()));
        self.update_binding(chat_id, |b| b.unsent_answer = unsent);
    }

    /// The room read (or can no longer be told) what the last run of the host left behind.
    fn restart_told(&mut self, chat_id: &str) {
        // a turn of this run may be under way by now
        if self.lost_turns.contains(chat_id) {
            self.set_running(chat_id, false);
        }
        self.note_unsent_answer(chat_id);
    }

    /// Record a posted card until its closing edit is through.
    fn card_posted(&mut self, chat_id: &str, card: &CardRef) {
        if let Some(binding) = self.state.chats.get_mut(chat_id) {
            binding
                .open_cards
                .push((card.room.clone(), card.event_id.clone()));
            self.save_state();
        }
    }

    fn card_edited(&mut self, room: &str, event_id: &str) {
        let mut changed = false;
        for binding in self.state.chats.values_mut() {
            let before = binding.open_cards.len();
            binding
                .open_cards
                .retain(|(r, e)| r != room || e != event_id);
            changed |= binding.open_cards.len() != before;
        }
        if changed {
            self.save_state();
        }
    }

    /// Leave a pairing room while keeping it in persisted state until the leave succeeds (G21).
    fn request_pairing_leave(&mut self, room: &str) {
        if self.state.pairing_rooms.insert(room.to_string()) {
            self.save_state();
        }
        self.outbox.withdraw_pairing_join(room);
        self.arm_pairing_leave(room);
    }

    fn arm_pairing_leave(&mut self, room: &str) {
        if self.pairing_leaves.insert(room.to_string()) {
            self.queue_leave(room, LeaveHook::Pairing);
        }
    }

    fn is_live_pairing_room(&self, room: &str) -> bool {
        self.pairing_live
            .as_ref()
            .is_some_and(|live| live.room_id == room)
    }

    fn queue_decline(&mut self, room: &str) {
        self.outbox.push(EngineAction::DeclineInvite {
            room: room.to_string(),
        });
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
            (action @ EngineAction::Deliver { .. }, ActionResult::Deliver(result)) => {
                self.apply_deliver_result(action, result, now)
            }
            (action @ EngineAction::EditCard { .. }, ActionResult::Edit(result)) => {
                let settled = match result {
                    Ok(()) => Some(action),
                    Err(e) => self.room_action_failed("card edit", action, &e, now),
                };
                if let Some(EngineAction::EditCard {
                    room,
                    event_id,
                    closes: true,
                    ..
                }) = settled
                {
                    self.card_edited(&room, &event_id);
                }
            }
            (action @ EngineAction::React { .. }, ActionResult::React(Err(e))) => {
                // the card works without it: tried again later, or left out, and never said
                let final_no = matches!(
                    e.kind,
                    TransportErrorKind::Refused | TransportErrorKind::Rejected
                );
                if !final_no {
                    self.outbox.retry_reaction(action, now);
                }
            }
            (EngineAction::React { .. }, _) => {}
            (EngineAction::LookForWaiting { .. }, ActionResult::Waiting(cards)) => {
                let root = &self.root;
                let title = |chat: &str| {
                    chat_store::load(root, chat).map_or_else(|_| String::new(), |(s, _)| s.title)
                };
                let lines = self.waiting.look(cards, now, title);
                self.tell_waiting(lines);
            }
            (EngineAction::LookForWaiting { .. }, _) => {}
            (action @ EngineAction::LeaveRoom { .. }, ActionResult::Leave(result)) => {
                // a refused leave means the bot is not in the room any more
                let left = !matches!(&result, Err(e) if e.kind != TransportErrorKind::Refused);
                let settled = match result {
                    Ok(()) => {
                        self.counters.rooms_left += 1;
                        Some(action)
                    }
                    Err(e) => {
                        self.last_error = Some(e.kind.class().to_string());
                        self.room_action_failed("room leave", action, &e, now)
                    }
                };
                if let Some(EngineAction::LeaveRoom { room, hook, .. }) = settled {
                    self.finish_leave(&room, hook, left);
                }
            }
            (action @ EngineAction::TrustPairingDevice { .. }, ActionResult::Trust(result)) => {
                let (settled, trust) = match result {
                    Ok(()) => (Some(action), PairTrust::Given),
                    Err(e) => (
                        self.room_action_failed("pairing device trust", action, &e, now),
                        PairTrust::Failed,
                    ),
                };
                if let Some(EngineAction::TrustPairingDevice {
                    user, device, key, ..
                }) = settled
                {
                    self.paired_device_settled(&user, &device, &key, trust);
                }
            }
            (
                EngineAction::ForgetPairingDevice { user, device, .. },
                ActionResult::Trust(Ok(())),
            ) => {
                if self.state.forget_devices.remove(&(user, device)) {
                    self.save_state();
                }
            }
            (action @ EngineAction::ForgetPairingDevice { .. }, ActionResult::Trust(Err(e))) => {
                // one that is given up stays recorded for the next start or login
                self.room_action_failed("pairing trust withdrawal", action, &e, now);
            }
            (EngineAction::DeclineInvite { .. }, _)
            | (EngineAction::SetRoomTag { .. }, _)
            | (EngineAction::SetTyping { .. }, _)
            | (EngineAction::ForgetPairingDevice { .. }, _)
            | (EngineAction::TrustPairingDevice { .. }, _) => {}
            (EngineAction::CheckJoined { room, hook, .. }, ActionResult::Membership(result)) => {
                let reuse = matches!(&result, Ok(true))
                    && self.state.active_room_of(&hook.chat_id) == Some(room.as_str())
                    && !self.pending_notices.contains_key(&hook.chat_id);
                if reuse {
                    self.adopt_chat(&hook.chat_id, &hook.sender);
                    self.hear(&hook.chat_id, &hook.meta);
                    self.deliver(&hook.control_room, &format!("https://matrix.to/#/{room}"));
                } else {
                    if let Err(e) = &result {
                        log::warn!(
                            target: "gateway",
                            "gateway: membership check failed ({})",
                            e.kind.class()
                        );
                    }
                    // the old room is left only once the new one is bound
                    self.queue_open_room(
                        &hook.control_room,
                        &hook.sender,
                        &hook.chat_id,
                        &hook.meta,
                    );
                }
            }
            (EngineAction::CreateRoom { invite, .. }, ActionResult::Room(Ok(room)))
                if !self.config.allowed(&invite) =>
            {
                // the user was removed while the homeserver made it
                self.queue_leave(&room, LeaveHook::Plain);
            }
            (EngineAction::CreateRoom { hook, invite, .. }, ActionResult::Room(result)) => {
                self.apply_create_result(*hook, &invite, result, now)
            }
            (action @ EngineAction::JoinRoom { .. }, ActionResult::Joined(Err(e))) => {
                // a slow homeserver is not a refusal: the invite stays and is tried again
                self.last_error = Some(e.kind.class().to_string());
                if let Some(EngineAction::JoinRoom { room, hook, .. }) =
                    self.room_action_failed("room join", action, &e, now)
                {
                    self.apply_join_result(room, hook, Err(e), now);
                }
            }
            (EngineAction::JoinRoom { room, hook, .. }, ActionResult::Joined(Ok(messages))) => {
                self.apply_join_result(room, hook, Ok(messages), now)
            }
            (EngineAction::AnswerCard { key, user, .. }, ActionResult::Card(Err(why))) => {
                log::warn!(target: "gateway", "gateway: a card answer was not taken by the agent");
                if user {
                    let lost_at = now.saturating_add(ERROR_FLUSH_MS);
                    let effects = self.cards.refused(&key, why, lost_at);
                    self.carry_out(effects, None);
                }
            }
            (EngineAction::AnswerCard { .. }, _) => {}
            (
                EngineAction::CancelAgent {
                    reply: Some(room),
                    dropped,
                    ..
                },
                ActionResult::Stopped(result),
            ) => {
                let line = match result {
                    Err(_) => "Could not stop the turn.",
                    Ok(stopped) if stopped || dropped => "Stopped.",
                    Ok(_) => "Nothing is running.",
                };
                self.queue_deliver(&room, line);
            }
            (EngineAction::CancelAgent { .. }, _) => {}
            (
                EngineAction::SendAgent {
                    chat_id,
                    error_room,
                    ..
                },
                ActionResult::Sent(result),
            ) => match result {
                Ok(()) => {
                    self.set_running(&chat_id, true);
                    self.refresh_typing();
                }
                Err(why) => self.tell_not_sent(&error_room, why),
            },
            (EngineAction::SendAgent { .. }, _) => {}
            (EngineAction::SendFiles { chat_id, job }, _) => self.start_send(&chat_id, job, now),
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
            (EngineAction::AllowUser { user, follow, .. }, ActionResult::Allowed(Ok(added))) => {
                self.settings_error = None;
                // the host's list is asked again: the user can be removed between the write and here
                if added && self.settings.as_ref().is_none_or(|w| w.allows(&user)) {
                    self.config.allow_once(&user);
                    self.transport.set_allowlist(&self.config.allowlist);
                    let _ = self.sync_mode(now);
                    self.finish_setting_ok(follow, now);
                } else {
                    self.drop_pairing(now);
                }
            }
            (
                EngineAction::SettingString {
                    key,
                    value,
                    rollback,
                    follow,
                },
                ActionResult::Setting(Err(e)),
            ) => {
                if let Some(mut before) = rollback {
                    self.config.undo_setting_string(&key, &value, &mut before);
                }
                self.setting_failed(e, follow, now);
            }
            (
                EngineAction::SettingStrings {
                    entries,
                    rollback,
                    follow,
                },
                ActionResult::Setting(Err(e)),
            ) => {
                if let Some(mut before) = rollback {
                    for (key, value) in &entries {
                        self.config.undo_setting_string(key, value, &mut before);
                    }
                }
                self.setting_failed(e, follow, now);
            }
            (EngineAction::AllowUser { follow, .. }, ActionResult::Allowed(Err(e))) => {
                self.setting_failed(e, follow, now);
            }
            (EngineAction::SettingString { .. }, _)
            | (EngineAction::SettingStrings { .. }, _)
            | (EngineAction::AllowUser { .. }, _) => {}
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
            (EngineAction::EditCard { .. }, _) => {}
            (EngineAction::LeaveRoom { .. }, _) => {}
            (EngineAction::CheckJoined { .. }, _) => {}
            (EngineAction::CreateRoom { .. }, _) => {}
            (EngineAction::JoinRoom { .. }, _) => {}
            (EngineAction::SetModel { .. }, _) => {}
            (EngineAction::FetchExcerpt { .. }, _) => {}
            (
                EngineAction::TakeOverRequest {
                    chat_id,
                    room_id,
                    host_device_id,
                    owner_device_id,
                    ..
                },
                ActionResult::OwnershipStarted,
            ) => {
                let agent = Arc::clone(&self.agent);
                let notify = Arc::clone(&self.notify);
                let asked_chat = chat_id.clone();
                let task_chat = chat_id;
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
                    self.owner_asks.remove(&asked_chat);
                    self.deliver(&room_id, "Could not reach that chat's device.");
                }
            }
            (
                EngineAction::AdoptTakenOver {
                    chat_id, room_id, ..
                },
                ActionResult::Adopted(result),
            ) => {
                let open = self.owner_asks.remove(&chat_id).and_then(|ask| ask.open);
                match (result, open) {
                    (Ok(()), Some((control_room, sender))) => {
                        self.opened.remove(&chat_id);
                        self.handle_open(&control_room, &sender, &chat_id, now);
                    }
                    (Ok(()), None) => {
                        self.opened.remove(&chat_id);
                        if let Ok(meta) = self.note_meta(&chat_id) {
                            self.hear(&chat_id, &meta);
                        }
                        self.deliver(&room_id, "Taken over.");
                    }
                    (Err(why), _) => {
                        log::warn!(target: "gateway", "gateway: a chat was not taken over ({why})");
                        self.deliver(&room_id, "Could not take over the chat.");
                    }
                }
            }
            (EngineAction::TakeOverRequest { .. }, _)
            | (EngineAction::AdoptTakenOver { .. }, _) => {}
        }
        self.log_counter_deltas();
    }

    /// A room action failed: the retry rule puts it back in the queue, or its attempts are used
    /// up (at once for an answer no attempt can change) and it is given back to settle.
    fn room_action_failed(
        &mut self,
        what: &str,
        action: EngineAction,
        e: &TransportError,
        now: u64,
    ) -> Option<EngineAction> {
        log::warn!(target: "gateway", "gateway: {what} failed ({})", e.kind.class());
        let refused = match e.kind {
            TransportErrorKind::Refused | TransportErrorKind::Rejected => true,
            TransportErrorKind::Unconfigured
            | TransportErrorKind::Auth
            | TransportErrorKind::Network
            | TransportErrorKind::RateLimited
            | TransportErrorKind::Internal => false,
        };
        if refused {
            return Some(action);
        }
        match self.outbox.retry(action, now) {
            Retry::Queued => None,
            Retry::GaveUp(action) => Some(*action),
        }
    }

    fn apply_deliver_result(
        &mut self,
        action: EngineAction,
        result: Result<EventId, TransportError>,
        now: u64,
    ) {
        let answer_of = match &action {
            EngineAction::Deliver {
                hook: DeliverHook::Answer { chat_id },
                ..
            } => Some(chat_id.clone()),
            _ => None,
        };
        match result {
            Ok(event_id) => {
                let EngineAction::Deliver {
                    room,
                    to,
                    mut parts,
                    hook,
                    ..
                } = action
                else {
                    return;
                };
                parts.pop_front();
                if parts.is_empty() {
                    self.delivered(&room, to, hook, event_id);
                } else {
                    self.outbox
                        .push_front(message(&room, to, parts.into(), hook));
                }
            }
            Err(e) => {
                self.last_error = Some(e.kind.class().to_string());
                let refused = e.kind == TransportErrorKind::Refused;
                if let Some(EngineAction::Deliver { room, to, hook, .. }) =
                    self.room_action_failed("send", action, &e, now)
                {
                    self.not_delivered(room, to, hook, refused);
                }
            }
        }
        if let Some(chat_id) = answer_of {
            self.note_unsent_answer(&chat_id);
        }
    }

    /// Every part of a message is in the room; `event_id` is the last one's.
    fn delivered(&mut self, room: &str, to: Reader, hook: DeliverHook, event_id: EventId) {
        if !matches!(hook, DeliverHook::Failure | DeliverHook::GivenUp) {
            self.clear_error();
        }
        match hook {
            hook @ (DeliverHook::Plain
            | DeliverHook::Failure
            | DeliverHook::GivenUp
            | DeliverHook::Answer { .. }
            | DeliverHook::Restarted { .. }
            | DeliverHook::Notice { .. }) => self.settle_message(hook),
            DeliverHook::Card { key } => {
                let effects = self.cards.delivered(&key, event_id);
                self.carry_out(effects, Some(&to));
            }
            DeliverHook::Waiting { key } => {
                let line = CardRef {
                    room: room.to_string(),
                    event_id,
                };
                let edit = self.waiting.settled(&key, Some(line));
                self.tell_waiting(edit);
            }
        }
    }

    /// A message was given up. `refused`: the room takes nothing, so no line is tried either.
    fn not_delivered(&mut self, room: String, to: Reader, hook: DeliverHook, refused: bool) {
        self.counters.sends_failed += 1;
        let silent = matches!(
            hook,
            DeliverHook::GivenUp | DeliverHook::Notice { .. } | DeliverHook::Waiting { .. }
        );
        let line = !refused && !silent;
        self.settle_message(hook);
        if line {
            self.outbox.push_front(message(
                &room,
                to,
                vec![SEND_FAILURE_LINE.to_string()],
                DeliverHook::GivenUp,
            ));
        }
    }

    /// A message is through, given up or withdrawn: what waited for it goes on. A posted card is
    /// the exception, it has its own way in [`Self::delivered`].
    fn settle_message(&mut self, hook: DeliverHook) {
        match hook {
            DeliverHook::Plain | DeliverHook::Failure | DeliverHook::GivenUp => {}
            DeliverHook::Answer { chat_id } => self.note_unsent_answer(&chat_id),
            DeliverHook::Restarted { chat_id } => self.restart_told(&chat_id),
            // told or not, the bot leaves the room
            DeliverHook::Notice { chat_id, room_id } => {
                self.queue_leave(&room_id, LeaveHook::Notice { chat_id });
            }
            DeliverHook::Card { key } => {
                self.cards.not_delivered(&key);
            }
            DeliverHook::Waiting { key } => {
                self.waiting.settled(&key, None);
            }
        }
    }

    /// The bot left a room (`left`), or gave up trying to.
    fn finish_leave(&mut self, room: &str, hook: LeaveHook, left: bool) {
        match hook {
            LeaveHook::Plain => {}
            LeaveHook::Notice { chat_id } => self.finish_notice(&chat_id, room),
            LeaveHook::Pairing => {
                self.pairing_leaves.remove(room);
                // a room the bot could not leave stays persisted, and silent, until a later leave
                // succeeds; so does one that a new pairing is about to join again
                if left && !self.is_live_pairing_room(room) && self.state.pairing_rooms.remove(room)
                {
                    self.save_state();
                }
            }
        }
    }

    /// The archive/delete notice is through: move or drop the binding.
    fn finish_notice(&mut self, chat_id: &str, room: &str) {
        if self
            .pending_notices
            .get(chat_id)
            .is_none_or(|p| p.room_id != room)
        {
            return;
        }
        let Some(notice) = self.pending_notices.remove(chat_id) else {
            return;
        };
        let active = self.state.active_room_of(chat_id) == Some(room);
        match notice.kind {
            ChatNoticeKind::Archived => {
                if active {
                    self.state.archive_active_room(chat_id);
                } else {
                    // the chat was reopened in a new room while the leave was pending
                    self.record_archived_room(chat_id, room);
                }
                self.counters.archived += 1;
            }
            ChatNoticeKind::Deleted => {
                if active {
                    self.state.remove_chat(chat_id);
                }
                self.counters.deleted += 1;
            }
        }
        self.save_state();
        self.log_counter_deltas();
    }

    fn record_archived_room(&mut self, chat_id: &str, room: &str) {
        if let Some(binding) = self.state.chats.get_mut(chat_id) {
            if !binding.archived_rooms.iter().any(|r| r == room) {
                binding.archived_rooms.push(room.to_string());
            }
        }
    }

    /// A chat's room is made, or could not be. `user` is who was invited: the chat is theirs,
    /// whatever became of the control room they asked from.
    fn apply_create_result(
        &mut self,
        hook: CreateHook,
        user: &str,
        result: Result<RoomId, TransportError>,
        now: u64,
    ) {
        match result {
            Ok(room) => {
                self.counters.rooms_created += 1;
                match hook {
                    CreateHook::New {
                        chat_id,
                        control_room,
                        project_name,
                        project_path,
                        backend,
                        model,
                        project_agent_ignored,
                        stale_project,
                    } => {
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
                                self.state.bind_chat(&chat_id, &room, user);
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
                                if let Some(name) = stale_project {
                                    self.queue_deliver(
                                        &control_room,
                                        &format!(
                                            "Default project {name} was not found; using the vault."
                                        ),
                                    );
                                }
                                self.queue_deliver(
                                    &control_room,
                                    &format!("https://matrix.to/#/{room}"),
                                );
                            }
                            Err(_) => {
                                self.queue_leave(&room, LeaveHook::Plain);
                                self.queue_deliver(&control_room, "Could not create the chat.");
                            }
                        }
                    }
                    CreateHook::Open {
                        control_room,
                        chat_id,
                        meta,
                    } => {
                        // a pending notice already leaves the old room itself
                        let old = self
                            .state
                            .active_room_of(&chat_id)
                            .filter(|_| !self.pending_notices.contains_key(&chat_id))
                            .map(|old| (old.to_string(), self.reader_of(old)));
                        // an answer that is finished belongs to the old room
                        self.flush_all_turns(&chat_id);
                        // a card in the old room could not be answered from the new one: it is asked
                        // again there
                        let cards = self.close_chat_cards(&chat_id);
                        self.state.bind_chat(&chat_id, &room, user);
                        self.incoming.moved(&chat_id, &room);
                        self.save_state();
                        self.ensure_agent_open(&chat_id, &meta);
                        for card in cards {
                            let effects = self.cards.open(&chat_id, &room, card);
                            self.carry_out(effects, None);
                        }
                        self.queue_deliver(&control_room, &format!("https://matrix.to/#/{room}"));
                        if let Some((old, to)) = old {
                            let line = "This chat moved to a new room.";
                            self.queue_for(&old, to, line, DeliverHook::Plain);
                            self.queue_leave(&old, LeaveHook::Plain);
                        }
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
                let join = self.pending_control_joins.remove(&sender);
                match result {
                    Ok(JoinedRoom {
                        messages,
                        is_direct,
                    }) => {
                        if !is_direct || !self.config.allowed(&sender) {
                            // other people are in it: a group room is declined, as its invite is;
                            // so is the room of a user removed while the bot joined it
                            self.counters.ignored += 1;
                            self.queue_decline(&room_id);
                        } else {
                            // and feed the invite's first messages (G19)
                            self.replace_control_room(&sender, &room_id);
                            self.save_state();
                            // what a sync brought before the join answered; the join may bring it
                            // again, and then it was seen
                            for msg in join.into_iter().flat_map(|join| join.early) {
                                self.route_message(msg, now);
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
                    let mut said = Vec::new();
                    if let Some(live) = self.pairing_live.as_mut() {
                        if live.room_id == room_id {
                            live.timeout_at = timeout_at;
                            live.is_direct = is_direct;
                            said = live.early.take().unwrap_or_default();
                        }
                    }
                    // a sync may have brought some of the join's messages already
                    let early = said.len();
                    for msg in messages {
                        if !said[..early].iter().any(|m| m.event_id == msg.event_id) {
                            said.push(msg);
                        }
                    }
                    let mut wrong = false;
                    let mut paired = false;
                    for msg in said.into_iter().take(EARLY_MESSAGES_MAX) {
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
                            PairOutcome::Throttled | PairOutcome::NoDevice => {}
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
                    if self.is_live_pairing_room(&room) {
                        self.pairing_live = None;
                        self.state.pairing_rooms.remove(&room);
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
        let someone_left = self.config.allowlist.iter().any(|u| !config.allowed(u));
        self.config = config;
        // a confirmed host settings write resolves an earlier settings-write failure
        self.settings_error = None;
        self.transport.set_allowlist(&self.config.allowlist);
        let removed: Vec<String> = self
            .state
            .chats
            .iter()
            .filter(|(_, binding)| binding.active_room.is_some())
            .filter(|(_, binding)| match &binding.user_id {
                Some(user) => !self.config.allowed(user),
                // it may be the one who left
                None => someone_left,
            })
            .map(|(chat_id, _)| chat_id.clone())
            .collect();
        for chat_id in removed {
            self.reset_chat_state(&chat_id);
            self.outbox.push(EngineAction::CancelAgent {
                chat_id: chat_id.clone(),
                reply: None,
                dropped: false,
            });
            self.incoming.forget(&chat_id);
            self.opened.remove(&chat_id);
            self.pending_notices.remove(&chat_id);
            self.state.detach_chat_room(&chat_id);
        }
        let devices_out = self.forget_unlisted_devices();
        // fail closed: turning command approvals off revokes every pending shell card (its Allow
        // reaction can no longer run a shell command)
        if !self.config.command_approvals {
            let effects = self.cards.refuse_shell();
            self.carry_out(effects, None);
        }
        if !self.state.chats.is_empty() || devices_out {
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
            self.rearm_pairing_leaves();
        }
    }

    /// Re-arm the persisted pairing-room leaves that earlier retries gave up on, once a session can
    /// actually leave the rooms. Never touches one already armed; the attempt cap still bounds
    /// genuine network failures while logged in.
    fn rearm_pairing_leaves(&mut self) {
        if !self.transport.status().logged_in {
            return;
        }
        for room in self.state.pairing_rooms.clone() {
            // the live pairing room is persisted while pairing is in progress; only an orphaned
            // room (no live pairing bound to it) needs a leave re-armed
            if !self.is_live_pairing_room(&room) {
                self.arm_pairing_leave(&room);
            }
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
        self.pairing_error = None;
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
        self.finish_login(&entries, now);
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
    pub fn finish_login(&mut self, entries: &[(String, String)], now: u64) {
        for (key, value) in entries {
            self.apply_setting_string_ok(key, value, now);
        }
        // a login that wrote no settings has not resolved an earlier settings write failure
        if !entries.is_empty() {
            self.settings_error = None;
        }
        self.clear_error();
        self.incoming.forget_ways();
        self.synced = false;
        self.sync_down = false;
        self.sync_mode(now);
        self.rearm_pairing_leaves();
        self.queue_pairing_trusts();
        // the rooms are heard from here on, not from the worker's next look
        self.hear_rooms();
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
            logged_in: Some(transport_status.logged_in),
            last_error: self
                .settings_error
                .clone()
                .or_else(|| self.pairing_error.map(str::to_string))
                .or_else(|| self.paired_device_error())
                .or_else(|| self.last_error.clone())
                .or(transport_status.last_error),
        }
    }

    /// Derived from the record, so a good sync does not hide it.
    fn paired_device_error(&self) -> Option<String> {
        self.state
            .paired_devices
            .values()
            .any(|p| p.trust == PairTrust::Failed)
            .then(|| PAIRED_DEVICE_LINE.to_string())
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
        self.cards.sync_begins();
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
                self.sync_down = false;
                self.clear_error();
                true
            }
            Err(e) => {
                log::warn!(target: "gateway", "gateway: sync failed ({})", e.kind.class());
                self.last_error = Some(e.kind.class().to_string());
                self.synced = false;
                self.sync_down = true;
                false
            }
        };
        self.tick(now);
        self.log_counter_deltas();
        ok
    }

    /// Time-driven work: pairing-room/code timeout, pending turn flush, and the note reconcile
    /// (archive/delete). No card ends by time.
    pub fn tick(&mut self, now: u64) {
        let _ = self.sync_mode(now);
        if self.mode == ConnectionMode::Idle {
            // no sync runs in this mode, so the last one says nothing about now
            self.sync_down = false;
        }
        self.drop_unwanted_notices(now);
        self.outbox.release(now);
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
            self.set_running(&chat_id, false);
            if let Some(room) = self.state.active_room_of(&chat_id).map(str::to_string) {
                self.deliver(&room, &text);
            }
        }
        let given_back: Vec<String> = self
            .given_back
            .iter()
            .filter(|(_, at)| now >= **at)
            .map(|(chat, _)| chat.clone())
            .collect();
        for chat_id in given_back {
            self.given_back.remove(&chat_id);
            self.agent.told_unsent(&chat_id);
            if let Some(room) = self.state.active_room_of(&chat_id).map(str::to_string) {
                self.deliver(&room, NOT_RUN);
            }
        }
        // pairing room timeout or code expiry
        if let Some(live) = &self.pairing_live {
            let expired = now >= live.timeout_at
                || matches!(store::outstanding_pairing(&self.gateway_dir, now), Ok(None));
            if expired {
                let room = live.room_id.clone();
                self.pairing_live = None;
                self.pairing_error = None;
                self.request_pairing_leave(&room);
            }
        }
        // an answer the agent did not take, with no word since of how its card ended
        let effects = self.cards.lost(now, ANSWER_LOST_LINE);
        self.carry_out(effects, None);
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
        if now.saturating_sub(self.last_look) >= LOOK_MS
            && !self.away()
            && !self.state.users.is_empty()
        {
            self.last_look = now;
            let shown = self.cards_seen();
            self.outbox.push(EngineAction::LookForWaiting { shown });
        }
        self.run_incoming(now);
        self.refresh_typing();
        self.log_counter_deltas();
    }

    /// The cards whose user is in the room that has them. One who left finds them there no more.
    fn cards_seen(&self) -> BTreeSet<CardKey> {
        self.cards
            .in_rooms()
            .filter(|((chat, _), room)| {
                let user = self
                    .state
                    .chats
                    .get(chat)
                    .and_then(|b| b.user_id.as_deref());
                !user.is_some_and(|user| {
                    self.membership_left
                        .contains(&(room.to_string(), user.to_string()))
                })
            })
            .map(|(key, _)| key.clone())
            .collect()
    }

    /// Show "typing" in the room of every chat whose turn runs, unless the turn waits for the
    /// user (a card or a secret), and clear it in the others.
    /// The notice expires by itself, so one that cannot be sent now is dropped, not queued.
    fn refresh_typing(&mut self) {
        if self.away() {
            self.typing.clear();
            return;
        }
        let waiting: HashSet<&str> = self.cards.waiting_chats().collect();
        let on: BTreeMap<RoomId, Reader> = self
            .state
            .chats
            .iter()
            .filter(|(chat, b)| b.running && !self.lost_turns.contains(*chat))
            .filter(|(chat, _)| !waiting.contains(chat.as_str()))
            .filter_map(|(_, b)| b.active_room.clone())
            .map(|room| {
                let to = self.reader_of(&room);
                (room, to)
            })
            .collect();
        let before = std::mem::replace(&mut self.typing, on.clone());
        let off = before
            .into_iter()
            .filter(|(room, _)| !on.contains_key(room));
        for (room, to) in off {
            let on = false;
            self.outbox.push(EngineAction::SetTyping { room, to, on });
        }
        for (room, to) in on {
            let on = true;
            self.outbox.push(EngineAction::SetTyping { room, to, on });
        }
    }

    // ---- message delivery --------------------------------------------------------------

    /// Send one message to a room (queued, split at 16 KiB; the outbox retries each part and one
    /// failure line follows a message that is given up). The action runs outside the engine lock.
    fn deliver(&mut self, room_id: &str, text: &str) {
        self.queue_deliver(room_id, text);
    }

    // ---- transport events --------------------------------------------------------------

    pub fn handle_transport_event(&mut self, event: TransportEvent, now: u64) {
        match event {
            TransportEvent::Message(m) => self.handle_message(m, now),
            TransportEvent::Echo { event_id, .. } => self.cards.echoed(&event_id),
            TransportEvent::Attachment { message, file } => {
                self.handle_attachment(message, file, now)
            }
            TransportEvent::Reaction(r) => self.handle_reaction(r),
            TransportEvent::EventRemoved {
                room_id,
                removed_event_id,
                sender,
            } => {
                let taken = self
                    .card_user(&room_id, &sender)
                    .is_some_and(|chat| self.cards.removed(&chat, &room_id, &removed_event_id));
                // whoever may delete it there: what is gone from the room is not for the agent
                let waited = self.incoming.removed(&room_id, &removed_event_id);
                if waited {
                    self.run_incoming(now);
                }
                if !taken && !waited {
                    self.counters.ignored += 1;
                }
            }
            TransportEvent::Membership(m) => self.handle_membership(m),
            TransportEvent::Invite(i) => self.handle_invite(i, now),
            TransportEvent::Gap { room_id } => {
                self.cards.echoes_skipped(&room_id);
                if matches!(
                    self.room_kind(&room_id),
                    Some(RoomKind::Chat | RoomKind::Control)
                ) {
                    self.deliver(
                        &room_id,
                        "Some messages may have been missed. Send them again.",
                    );
                }
            }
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

    fn turn_rate_ok(&mut self, m: &MessageEvent, now: u64) -> bool {
        if self.turn_rate.allow_at(
            &m.sender,
            m.sent_at.unwrap_or(now),
            now,
            USER_TURNS_PER_MINUTE,
            USER_TURN_WINDOW_MS,
        ) {
            true
        } else {
            self.counters.rate_limited += 1;
            false
        }
    }

    /// A photo, file, voice note or video in a bound room from someone the bot answers: a picture or a
    /// PDF in a chat's room is for its agent, everything else gets one line. Anyone else gets the
    /// silence every other event gets, and nothing of theirs is fetched.
    fn handle_attachment(&mut self, m: MessageEvent, file: Option<RoomFile>, now: u64) {
        let Some(kind) = self
            .admit(&m)
            .then(|| self.known_room(&m.room_id))
            .flatten()
        else {
            return;
        };
        if kind == RoomKind::Pairing || !self.may_drive(kind, &m) {
            return;
        }
        let chat = self.state.chat_of_room(&m.room_id).map(str::to_string);
        let line = match (file, chat) {
            (Some(file), Some(chat_id)) => {
                self.adopt_chat(&chat_id, &m.sender);
                self.handle_file(&chat_id, m, file, now);
                return;
            }
            (Some(_), None) => WRONG_ROOM_LINE,
            (None, _) => NOT_READ_LINE,
        };
        self.tell_once(&m.room_id, line, now);
    }

    /// A picture or PDF for the agent of a chat. Its caption is what the user says to the agent,
    /// whatever it is: no command, and no answer to an open card.
    fn handle_file(&mut self, chat_id: &str, m: MessageEvent, file: RoomFile, now: u64) {
        if self.looks_secret(chat_id, &m.body) {
            self.deliver(&m.room_id, LOOKS_SECRET_LINE);
            return;
        }
        if let Err(line) = self.may_wait(chat_id, &m, now) {
            self.tell_once(&m.room_id, line, now);
            return;
        }
        self.incoming.add_file(chat_id, m, file, now);
        self.run_incoming(now);
    }

    /// An album is an event each: its room is told once.
    fn tell_once(&mut self, room_id: &str, line: &str, now: u64) {
        if self
            .attachment_lines
            .allow(room_id, now, 1, ATTACHMENT_LINE_WINDOW_MS)
        {
            self.deliver(room_id, line);
        }
    }

    /// May `m` be a message for the agent? Asked when it comes, whatever it then waits for: one of its
    /// sender's messages of this minute is used up. What belongs to files that are still coming is no
    /// message of its own. Why not is for the room.
    fn may_wait(&mut self, chat_id: &str, m: &MessageEvent, now: u64) -> Result<(), &'static str> {
        if self.incoming.joins(chat_id, m, now) {
            return Ok(());
        }
        if self.incoming.is_full(chat_id) {
            self.counters.rate_limited += 1;
            return Err(QUEUE_FULL_LINE);
        }
        if !self.turn_rate_ok(m, now) {
            return Err(TOO_MANY_LINE);
        }
        Ok(())
    }

    /// Do what is due for the files on their way and the texts behind them.
    fn run_incoming(&mut self, now: u64) {
        while let Some((chat_id, due)) = self.incoming.due(now) {
            match due {
                Due::Text(m) => {
                    if let Some(room) = self.still_wanted(&chat_id, &m) {
                        let from = m.sender_device.clone();
                        self.send_text(&chat_id, &room, m, from, now);
                    }
                }
                Due::Check { job, first, files } => {
                    if self.may_fetch(&chat_id, &first, &files, now) {
                        self.incoming.pass(&chat_id, job);
                    } else {
                        self.incoming.refuse(&chat_id, job);
                    }
                }
                Due::Fetch(fetch) => self.start_fetch(&chat_id, fetch, now),
                Due::Send { job } => {
                    // behind the texts that are on their way to the agent already
                    let action = EngineAction::SendFiles {
                        chat_id: chat_id.clone(),
                        job,
                    };
                    if !self.outbox.push(action) {
                        self.incoming.refuse(&chat_id, job);
                    }
                }
            }
        }
    }

    /// The room of a message that waited, unless its sender was taken off the allowlist or the chat
    /// has no room any more.
    fn still_wanted(&self, chat_id: &str, m: &MessageEvent) -> Option<RoomId> {
        let room = self.state.active_room_of(chat_id)?;
        self.config.allowed(&m.sender).then(|| room.to_string())
    }

    /// Everything that can refuse a message with files before one of them is fetched, but for the
    /// model ([`incoming::fetch`]). The room was told when it is a no.
    fn may_fetch(
        &mut self,
        chat_id: &str,
        first: &MessageEvent,
        files: &[RoomFile],
        now: u64,
    ) -> bool {
        let Some(room) = self.still_wanted(chat_id, first) else {
            return false;
        };
        let limits = files::limits();
        let claimed = |f: &RoomFile| (f.kind, f.size.unwrap_or(0));
        let one = files.iter().enumerate().find_map(|(at, f)| {
            let why = limits.refuse_declared(&[claimed(f)]).err()?;
            let line = incoming::about_one_of(&incoming::refusal(&why), at + 1, files.len());
            Some((why, line))
        });
        let all: Vec<(FileKind, u64)> = files.iter().map(claimed).collect();
        let refused = match limits.refuse_declared(&all) {
            Ok(()) => None,
            Err(why) => one.or_else(|| {
                let line = incoming::refusal(&why);
                Some((why, line))
            }),
        };
        if let Some((why, line)) = refused {
            log::warn!(target: "gateway", "gateway: files not taken ({})", why.class());
            self.deliver(&room, &line);
            return false;
        }
        self.ready_agent(chat_id, &room, now)
    }

    /// Fetch one file off the pump, as it can take a minute: the answer comes back as
    /// [`AgentNotification::FileFetched`].
    fn start_fetch(&mut self, chat_id: &str, fetch: Fetch, now: u64) {
        let (transport, agent) = (self.transport(), Arc::clone(&self.agent));
        let notify = Arc::clone(&self.notify);
        let what = match fetch.file.kind {
            FileKind::Image => "photo",
            FileKind::Document => "document",
        };
        // the name a sender gave is not used: it says what it likes
        let day = crate::local_time::local_day(now as i64);
        let name = format!("{what}-{day}-{}", fetch.number);
        let chat = chat_id.to_string();
        let job = fetch.job;
        let spawned = self.spawner.spawn("gateway-file", move |token| {
            let cancel = CancelToken::child_of(&[&token, &fetch.cancel]);
            let file = incoming::fetch(&*transport, &agent, &chat, &fetch, name, &cancel);
            notify(chat, AgentNotification::FileFetched { job, file });
        });
        if let Err(e) = spawned {
            log::warn!(target: "gateway", "gateway: a file could not be fetched ({})", e.kind());
            let failed = NotFetched::Failed(TransportErrorKind::Internal);
            self.file_fetched(chat_id, job, Err(failed), now);
        }
    }

    /// A file is here, or its message does not go.
    fn file_fetched(
        &mut self,
        chat_id: &str,
        job: u64,
        file: Result<NewFile, NotFetched>,
        now: u64,
    ) {
        let (why, several) = match file {
            Ok(file) => {
                log::info!(target: "gateway", "gateway: a file came, {} bytes", file.bytes.len());
                match self.incoming.fetched(chat_id, job, file, now) {
                    Ok(()) => return,
                    Err(why) => (NotFetched::Refused(why), false),
                }
            }
            Err(why) => (why, true),
        };
        let Some(refused) = self.incoming.refuse(chat_id, job) else {
            return;
        };
        let class = match &why {
            NotFetched::Refused(why) => why.class(),
            NotFetched::Failed(kind) => kind.class(),
        };
        log::warn!(target: "gateway", "gateway: a file was not taken ({class})");
        let line = incoming::not_fetched(&why, refused.kind);
        let line = match several {
            true => incoming::about_one_of(&line, refused.number, refused.files),
            false => line,
        };
        // the room the chat has now: it may have got another one meanwhile
        let room = self.state.active_room_of(chat_id).map(str::to_string);
        self.deliver(&room.unwrap_or(refused.room_id), &line);
    }

    /// Give the agent a message with files off the pump, as its pictures are decoded for that: the
    /// answer comes back as [`AgentNotification::FilesSent`].
    fn start_send(&mut self, chat_id: &str, job: u64, now: u64) {
        let Some(message) = self.incoming.take_message(chat_id, job) else {
            return;
        };
        let room = self.still_wanted(chat_id, &message.first);
        if !room.is_some_and(|room| self.ready_agent(chat_id, &room, now)) {
            self.incoming.refuse(chat_id, job);
            return;
        }
        // flush any finished turn waiting for its changes before starting a new one
        self.flush_turn(chat_id);
        let (transport, agent) = (self.transport(), Arc::clone(&self.agent));
        let notify = Arc::clone(&self.notify);
        let chat = chat_id.to_string();
        let spawned = self.spawner.spawn("gateway-send", move |token| {
            let Message {
                first,
                devices,
                text,
                context,
                files,
                cancel,
            } = message;
            let result = match CancelToken::child_of(&[&token, &cancel]).is_cancelled() {
                true => Err(NotSent::Dropped),
                false => {
                    still_verified(&*transport, &first.sender, devices.iter()).and_then(|()| {
                        let message = agent::HostMessage {
                            id: incoming::message_id(&first.room_id, &first.event_id),
                            context,
                            files,
                            ..agent::HostMessage::text(text)
                        };
                        agent.send(&chat, message).map_err(NotSent::Refused)
                    })
                }
            };
            notify(chat, AgentNotification::FilesSent { job, result });
        });
        if let Err(e) = spawned {
            log::warn!(target: "gateway", "gateway: files could not be sent ({})", e.kind());
            let failed = agent::SendRefused::Failed(e.kind().to_string());
            self.files_sent(chat_id, job, Err(NotSent::Refused(failed)));
        }
    }

    /// The agent has the files, or did not take them.
    fn files_sent(&mut self, chat_id: &str, job: u64, result: Result<Vec<ContextRef>, NotSent>) {
        let (saved, refused) = match result {
            Ok(saved) => (saved, None),
            Err(why) => (Vec::new(), Some(why)),
        };
        let wanted = self.incoming.sent(chat_id, job, saved);
        match refused {
            Some(why) => {
                let room = self.state.active_room_of(chat_id).map(str::to_string);
                if let Some(room) = room.filter(|_| wanted) {
                    self.tell_not_sent(&room, why);
                }
            }
            // its turn may be over already
            None if wanted => {
                let turn = self.agent.turn_state(chat_id);
                self.set_running(chat_id, turn.running || turn.waiting);
                self.refresh_typing();
            }
            // the stop found nothing to stop yet
            None => {
                self.outbox.push(EngineAction::CancelAgent {
                    chat_id: chat_id.to_string(),
                    reply: None,
                    dropped: false,
                });
            }
        }
    }

    /// A message the agent did not take, and why, as the room reads it.
    fn tell_not_sent(&mut self, room: &str, why: NotSent) {
        let why = match why {
            NotSent::Dropped => return,
            NotSent::Refused(why) => why,
        };
        if let agent::SendRefused::File(why) = &why {
            log::warn!(target: "gateway", "gateway: files not sent ({})", why.class());
            self.queue_deliver(room, &incoming::refusal(why));
            return;
        }
        let failure = agent::SendFailure::of(&why.to_string());
        log::warn!(target: "gateway", "gateway: message not sent ({})", failure.class());
        self.queue_deliver(room, failure.line());
    }

    /// Is this what a card asks for, a secret's value? It stays out of the chat.
    fn looks_secret(&self, chat_id: &str, text: &str) -> bool {
        let wanted = self.cards.wanted(chat_id);
        !wanted.is_empty() && !is_word(text) && holds_secret(text, &wanted)
    }

    /// The chat is this host's to drive and its agent can take a message; the room is told when not.
    fn ready_agent(&mut self, chat_id: &str, room: &str, now: u64) -> bool {
        let Some(meta) = self.chat_note_gate(chat_id, room, Some(now)) else {
            return false;
        };
        self.ensure_agent_open(chat_id, &meta);
        true
    }

    /// Send a text to the agent. `waited_from`: its device, when it did not go at once.
    fn send_text(
        &mut self,
        chat_id: &str,
        room: &str,
        m: MessageEvent,
        waited_from: Option<String>,
        now: u64,
    ) {
        if !self.ready_agent(chat_id, room, now) {
            return;
        }
        // flush any finished turn waiting for its changes before starting a new one
        self.flush_turn(chat_id);
        self.outbox.push(EngineAction::SendAgent {
            chat_id: chat_id.to_string(),
            message_id: incoming::message_id(&m.room_id, &m.event_id),
            text: m.body,
            sender: m.sender,
            waited_from,
            error_room: room.to_string(),
        });
    }

    /// The checks every incoming room event passes first: not seen before, and encrypted.
    fn admit(&mut self, m: &MessageEvent) -> bool {
        if !m.event_id.is_empty() {
            let key = (m.room_id.clone(), m.event_id.clone());
            if !self.seen_events.insert(key.clone()) {
                self.counters.ignored += 1;
                return false;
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
            return false;
        }
        true
    }

    /// [`Self::room_kind`], counting an event of a room the gateway does not know as ignored.
    fn known_room(&mut self, room_id: &str) -> Option<RoomKind> {
        let kind = self.room_kind(room_id);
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
        if !self.admit(&m) {
            return;
        }
        self.route_message(m, now);
    }

    /// Where an admitted message goes, by what its room is now.
    fn route_message(&mut self, m: MessageEvent, now: u64) {
        let Some(kind) = self.known_room(&m.room_id) else {
            self.tell_unbound(&m);
            return;
        };
        match kind {
            RoomKind::Pairing => self.handle_pairing_message(&m, now),
            RoomKind::Chat => {
                let Some(chat_id) = self.state.chat_of_room(&m.room_id).map(str::to_string) else {
                    return;
                };
                if self.may_drive(kind, &m) {
                    self.adopt_chat(&chat_id, &m.sender);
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

    /// A room this gateway has no chat for (its state was lost, or its user was removed and added
    /// back) says so once per process, to an allowed and verified sender only. Their `/help` is
    /// answered each time.
    fn tell_unbound(&mut self, m: &MessageEvent) {
        // the room is about to become the sender's control room: read once it is
        if let Some(join) = self.pending_control_joins.get_mut(&m.sender) {
            if join.room_id == m.room_id {
                if join.early.len() < EARLY_MESSAGES_MAX {
                    join.early.push(m.clone());
                }
                return;
            }
        }
        // the bot is still on its way out of a pairing room, whose other members are nobody it
        // answers
        if self.state.pairing_rooms.contains(&m.room_id) {
            return;
        }
        if !policy::sender_allowed(
            &self.config,
            &m.sender,
            m.sender_device.as_deref(),
            m.device_verified,
        ) {
            return;
        }
        let has_control_room = self.state.control_room_of(&m.sender).is_some();
        let text = if commands::parse(&m.body) == Parsed::Command(Ok(Command::Help)) {
            commands::unbound_help_text(has_control_room)
        } else if self.unbound_told.insert(m.room_id.clone()) {
            let next = if has_control_room {
                "Use !chats in the control room."
            } else {
                commands::NO_CONTROL_ROOM
            };
            format!("This room is no longer linked to a chat. {next}")
        } else {
            return;
        };
        let to = Reader::User(m.sender.clone());
        self.queue_for(&m.room_id, to, &text, DeliverHook::Plain);
    }

    fn handle_pairing_message(&mut self, m: &MessageEvent, now: u64) {
        let Some(live) = &mut self.pairing_live else {
            return;
        };
        if live.room_id != m.room_id || live.user_id != m.sender {
            self.counters.ignored += 1;
            return;
        }
        if let Some(early) = &mut live.early {
            if early.len() < EARLY_MESSAGES_MAX {
                early.push(m.clone());
            }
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
        let named = |field: &Option<String>| {
            let value = field.as_deref().map(str::trim);
            value.filter(|v| !v.is_empty()).map(str::to_string)
        };
        let Some((device_id, key)) = named(&m.sender_device).zip(named(&m.sender_key)) else {
            log::warn!(target: "gateway", "gateway: a valid pairing code came from an unknown device");
            self.pairing_error = Some(PAIR_AGAIN_LINE);
            return PairOutcome::NoDevice;
        };
        self.pairing_pending = true;
        self.outbox.push(EngineAction::AllowUser {
            user: m.sender.clone(),
            listed: self.config.allowed(&m.sender),
            follow: SettingFollow::Pair {
                room_id: live.room_id.clone(),
                sender: m.sender.clone(),
                device: PairedDevice {
                    device_id,
                    ed25519: Some(key),
                    trust: PairTrust::Waiting,
                },
                is_direct: live.is_direct,
            },
        });
        PairOutcome::Paired
    }

    fn handle_invite(&mut self, invite: InviteEvent, now: u64) {
        if !invite.encrypted {
            self.counters.refused_unencrypted += 1;
            self.counters.ignored += 1;
            self.queue_decline(&invite.room_id);
            return;
        }
        // an invite reported again while its join is under way
        let joining = self
            .pending_control_joins
            .get(&invite.sender)
            .is_some_and(|join| join.room_id == invite.room_id)
            || self
                .pairing_live
                .as_ref()
                .is_some_and(|live| live.room_id == invite.room_id);
        if joining {
            return;
        }
        if self.config.allowed(&invite.sender) {
            // an allowlisted user's encrypted direct (DM) invite joins as their control room
            // when they have none yet and there is no join in flight; any other invite (including
            // an encrypted non-direct group room) is declined without joining
            if self.state.control_room_of(&invite.sender) == Some(invite.room_id.as_str())
                || self.pending_control_joins.contains_key(&invite.sender)
                || !invite.is_direct
            {
                self.queue_decline(&invite.room_id);
                return;
            }
            let room_id = invite.room_id.clone();
            let join = PendingControlJoin {
                room_id: room_id.clone(),
                early: Vec::new(),
            };
            self.pending_control_joins
                .insert(invite.sender.clone(), join);
            self.outbox.push(EngineAction::JoinRoom {
                room: invite.room_id.clone(),
                attempts: 0,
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
            early: Some(Vec::new()),
        });
        self.state.pairing_rooms.insert(invite.room_id.clone());
        self.save_state();
        self.outbox.push(EngineAction::JoinRoom {
            room: invite.room_id.clone(),
            attempts: 0,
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

    /// The chat of a room whose cards `sender` may answer with a reaction. Reactions are Matrix
    /// plaintext (never encrypted) and carry no device proof. The owner ruling (issue #121 G1,
    /// ADR 2026-12-31) keeps them as the answer to every card: inside a bound chat room, from the
    /// chat's own user, who is on the allowlist. A chat no longer owned by this host (handoff) never
    /// resolves a stale card.
    fn card_user(&mut self, room_id: &str, sender: &str) -> Option<String> {
        let chat_id = self.state.chat_of_room(room_id).map(str::to_string)?;
        // a note that cannot be read right now does not lose the answer: the card is still ours
        // (a handoff closes it)
        if self.ownership(&chat_id) == Ownership::NotOurs {
            return None;
        }
        if !self.config.allowed(sender) {
            self.counters.unverified += 1;
            return None;
        }
        let user = self.state.chats.get(&chat_id)?.user_id.as_deref();
        (user == Some(sender)).then_some(chat_id)
    }

    fn handle_reaction(&mut self, r: ReactionEvent) {
        let effects = self.card_user(&r.room_id, &r.sender).and_then(|chat| {
            self.cards
                .reacted(&chat, &r.room_id, &r.target_event_id, &r.key, &r.event_id)
        });
        match effects {
            Some(effects) => self.carry_out(effects, None),
            None => self.counters.ignored += 1,
        }
    }

    // ---- chat room ---------------------------------------------------------------------

    /// `NotFound` only when the note is gone (`chat_store::is_gone`); every other failure, a
    /// vault that is away among them, is `Unreadable`.
    fn note_meta(&self, chat_id: &str) -> Result<ChatMeta, NoteError> {
        let (_, text) = chat_store::load(&self.root, chat_id).map_err(|e| {
            match chat_store::confirm_gone(&self.root, chat_id, e) {
                ChatStoreError::NotFound(_) => NoteError::NotFound,
                _ => NoteError::Unreadable,
            }
        })?;
        match chat_store::meta_from_text(&text) {
            Ok(Some(meta)) => Ok(meta),
            _ => Err(NoteError::Unreadable),
        }
    }

    /// [`Self::note_meta`] for a chat the user is about to use: a note no device owns becomes
    /// this host's, so the user is never sent to a device to claim it.
    fn claimed_meta(&mut self, chat_id: &str, now: u64) -> Result<ChatMeta, NoteError> {
        let meta = self.note_meta(chat_id)?;
        if meta.owner.is_some() {
            return Ok(meta);
        }
        let claimed = chat_store::claim_if_unowned(
            &self.root,
            chat_id,
            &self.device_id,
            now as i64,
            &self.writes(),
        );
        if claimed.is_err() {
            log::warn!(target: "gateway", "gateway: an unowned chat could not be claimed");
        }
        self.note_meta(chat_id)
    }

    fn ownership(&self, chat_id: &str) -> Ownership {
        match self.note_meta(chat_id) {
            Ok(meta) if meta.owner.as_deref() == Some(self.device_id.as_str()) => Ownership::Ours,
            Ok(_) | Err(NoteError::NotFound) => Ownership::NotOurs,
            Err(NoteError::Unreadable) => Ownership::Unreadable,
        }
    }

    /// Read a chat room's note, answering the room when that is not possible. `claim` is the time
    /// of an action that makes a note no device owns this host's.
    fn room_note(&mut self, chat_id: &str, room_id: &str, claim: Option<u64>) -> Option<ChatMeta> {
        let meta = match claim {
            Some(now) => self.claimed_meta(chat_id, now),
            None => self.note_meta(chat_id),
        };
        match meta {
            Ok(meta) => Some(meta),
            Err(NoteError::NotFound) => {
                self.deleted_chat(chat_id, room_id);
                None
            }
            Err(NoteError::Unreadable) => {
                self.deliver(room_id, "That chat's note could not be read.");
                None
            }
        }
    }

    /// Check the chat note exists and is owned by this host. `None` when a reply was already sent
    /// (deleted or owned elsewhere); `Some(meta)` when it is ours to drive. Without `claim` (a
    /// command that only reads) a note no device owns passes as it is.
    fn chat_note_gate(
        &mut self,
        chat_id: &str,
        room_id: &str,
        claim: Option<u64>,
    ) -> Option<ChatMeta> {
        let meta = self.room_note(chat_id, room_id, claim)?;
        let reads_unowned = claim.is_none() && meta.owner.is_none();
        if meta.owner.as_deref() != Some(self.device_id.as_str()) && !reads_unowned {
            let line = self.not_owned_message(meta.owner.as_deref());
            self.deliver(room_id, &line);
            return None;
        }
        if meta.archived_at.is_some() {
            // an archived chat is not driven: run the archive notice (once) instead (G12b)
            self.archive_chat(chat_id, room_id);
            return None;
        }
        Some(meta)
    }

    /// The room of a chat that is this host's hears it from now on, also before anybody in the room
    /// says something: a desktop can write to the chat first. With the bot logged out nobody reads
    /// the room, and nothing is kept for it.
    fn hear(&mut self, chat_id: &str, meta: &ChatMeta) {
        let ours = meta.owner.as_deref() == Some(self.device_id.as_str());
        let told = self.pending_notices.contains_key(chat_id);
        let logged_in = self.transport.status().logged_in;
        if logged_in && ours && meta.archived_at.is_none() && !told {
            self.ensure_agent_open(chat_id, meta);
        }
    }

    fn hear_rooms(&mut self) {
        for (chat_id, _, meta) in self.bound_notes() {
            if let Some(meta) = meta {
                self.hear(&chat_id, &meta);
            }
        }
    }

    /// A chat's note was changed on this host ([`Self::hear`]).
    pub fn note_changed(&mut self, chat_id: &str) {
        if self.state.active_room_of(chat_id).is_none() {
            return;
        }
        if let Ok(meta) = self.note_meta(chat_id) {
            self.hear(chat_id, &meta);
        }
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
            if self.looks_secret(chat_id, &m.body) {
                self.deliver(&m.room_id, LOOKS_SECRET_LINE);
                return;
            }
            // a word of an open card is its answer
            if let Typed::Card(effects) = self.cards.typed(chat_id, &m.body) {
                self.carry_out(effects, None);
                return;
            }
            if let Err(line) = self.may_wait(chat_id, m, now) {
                self.deliver(&m.room_id, line);
                return;
            }
            // it stays behind the pictures sent before it, or goes with them
            match self.incoming.add_text(chat_id, m.clone(), now) {
                Some(m) => {
                    let room = m.room_id.clone();
                    self.send_text(chat_id, &room, m, None, now);
                }
                None => self.run_incoming(now),
            }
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
                // what has not reached the agent yet does not, whatever the note says
                let dropped = self.incoming.drop_chat(chat_id);
                let Some(_) = self.chat_note_gate(chat_id, &m.room_id, None) else {
                    return;
                };
                // an answer that is already finished is not what is being stopped
                self.flush_all_turns(chat_id);
                self.reset_chat_state(chat_id);
                self.outbox.push(EngineAction::CancelAgent {
                    chat_id: chat_id.to_string(),
                    reply: Some(m.room_id.clone()),
                    dropped,
                });
            }
            Command::Model { id } => {
                // only a choice makes an unowned note this host's: a listing is a read
                let claim = id.as_ref().map(|_| now);
                let Some(meta) = self.chat_note_gate(chat_id, &m.room_id, claim) else {
                    return;
                };
                let backend = meta
                    .backend
                    .clone()
                    .unwrap_or_else(|| self.agent.default_agent());
                let ask = |choose: Option<String>, turn: u64| ModelAsk {
                    room_id: m.room_id.clone(),
                    user: m.sender.clone(),
                    backend,
                    chat_id: Some(chat_id.to_string()),
                    choose,
                    turn,
                };
                let Some(id) = id else {
                    self.ask_models(ask(None, 0));
                    return;
                };
                // validate the shared safe-model predicate before opening the agent or touching
                // the note/state; an invalid or empty name answers at once with nothing queued
                let id = id.trim();
                let reset = id.eq_ignore_ascii_case("default");
                if id.is_empty() || (!reset && !crate::agent::session::valid_model_name(id)) {
                    self.deliver(&m.room_id, "Could not set the model.");
                    return;
                }
                self.ensure_agent_open(chat_id, &meta);
                let turn = self.next_model_turn(&m.room_id);
                if reset {
                    self.outbox.push(EngineAction::SetModel {
                        chat_id: chat_id.to_string(),
                        model: None,
                        room: m.room_id.clone(),
                        ok_text: "Model reset to the agent default.".into(),
                    });
                } else {
                    self.ask_models(ask(Some(id.to_string()), turn));
                }
            }
            Command::Archive => {
                let Some(meta) = self.chat_note_gate(chat_id, &m.room_id, Some(now)) else {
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
                    Ok(None) | Err(_) => {
                        self.deliver(&m.room_id, "Could not archive the chat.");
                    }
                }
            }
            Command::Take => {
                let unowned = self
                    .note_meta(chat_id)
                    .is_ok_and(|meta| meta.owner.is_none());
                let Some(meta) = self.room_note(chat_id, &m.room_id, Some(now)) else {
                    return;
                };
                match meta.owner.as_deref() {
                    Some(owner) if owner == self.device_id => {
                        let line = if unowned {
                            "Taken over."
                        } else {
                            "This chat is already here."
                        };
                        self.deliver(&m.room_id, line);
                    }
                    Some(owner) => self.ask_owner(&m.room_id, chat_id, owner, None, now),
                    None => {
                        self.deliver(&m.room_id, "This chat has no owner.");
                    }
                }
            }
            Command::New { .. }
            | Command::Chats
            | Command::Open { .. }
            | Command::Project { .. }
            | Command::Agent { .. }
            | Command::Mode { .. } => {
                self.deliver(&m.room_id, "That command works in the control room.");
            }
            Command::Unknown { .. } | Command::Pair { .. } => {
                // a prompt that starts with a path lands here too: never a silent loss
                self.deliver(&m.room_id, "Unknown command. !help lists them.");
            }
        }
    }

    /// Drop a chat's transient gateway state: its cards in the room, files on their way, queued turns,
    /// turn text/error and any pending error post (G4). What stops the chat closes its cards for the agent.
    /// One cleanup path for `/stop`, archive/delete notices and handoff (`forget_chat`).
    fn reset_chat_state(&mut self, chat_id: &str) {
        self.close_chat_cards(chat_id);
        self.incoming.drop_chat(chat_id);
        self.pending_turns.remove(chat_id);
        self.turn_text.remove(chat_id);
        self.turn_error.remove(chat_id);
        self.error_pending.remove(chat_id);
        self.given_back.remove(chat_id);
        self.set_running(chat_id, false);
        self.note_unsent_answer(chat_id);
    }

    /// Close every card of a chat in its room; one still waiting to be sent is never posted, one
    /// being sent right now is closed as soon as it appears. The cards, for the chat's next room.
    fn close_chat_cards(&mut self, chat_id: &str) -> Vec<OpenCard> {
        let unsent = self.outbox.take_cards(|(chat, _)| chat == chat_id);
        let (cards, effects) = self.cards.close_chat(chat_id);
        self.carry_out(effects, None);
        for key in unsent {
            self.cards.withdrawn(&key);
        }
        cards
    }

    /// Queue the one notice; once it is delivered the bot leaves the room and the binding moves.
    /// The outbox retries both, and the pending notice keeps the binding until then.
    fn request_chat_notice(&mut self, chat_id: &str, room_id: &str, kind: ChatNoticeKind) {
        if self
            .pending_notices
            .get(chat_id)
            .is_some_and(|p| p.room_id == room_id && p.kind == kind)
        {
            return;
        }
        // a pending notice for another room is abandoned: leave that room (and record it when
        // it was archived) so it is never orphaned
        if let Some(prev) = self.pending_notices.remove(chat_id) {
            self.outbox.withdraw_notice(chat_id);
            if prev.room_id != room_id {
                if prev.kind == ChatNoticeKind::Archived {
                    self.record_archived_room(chat_id, &prev.room_id);
                    self.save_state();
                }
                self.queue_leave(&prev.room_id, LeaveHook::Plain);
            }
        }
        self.pending_notices.insert(
            chat_id.to_string(),
            PendingNotice {
                room_id: room_id.to_string(),
                kind,
            },
        );
        // an answer that is already finished goes out before the room closes
        self.flush_all_turns(chat_id);
        self.queue_text(
            room_id,
            kind.text(),
            DeliverHook::Notice {
                chat_id: chat_id.to_string(),
                room_id: room_id.to_string(),
            },
        );
        self.reset_chat_state(chat_id);
        self.incoming.forget(chat_id);
        self.outbox.push(EngineAction::CloseChat {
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
        let meta = self.note_meta(chat_id);
        match kind {
            ChatNoticeKind::Archived => meta.is_ok_and(|m| m.archived_at.is_some()),
            ChatNoticeKind::Deleted => matches!(meta, Err(NoteError::NotFound)),
        }
    }

    /// Before a held notice is tried again: withdraw it when the note was unarchived (or
    /// re-created) meanwhile.
    fn drop_unwanted_notices(&mut self, now: u64) {
        if self.away() {
            return;
        }
        let due: Vec<(String, PendingNotice)> = self
            .pending_notices
            .iter()
            .filter(|(_, p)| self.outbox.due(&p.room_id, now))
            .map(|(chat, p)| (chat.clone(), p.clone()))
            .collect();
        for (chat_id, notice) in due {
            if self.notice_still_wanted(&chat_id, notice.kind)
                || !self.outbox.withdraw_notice(&chat_id)
            {
                continue;
            }
            self.pending_notices.remove(&chat_id);
            // leave an orphaned old room silently when a newer room is active (G12b)
            if self.state.active_room_of(&chat_id) != Some(notice.room_id.as_str()) {
                self.queue_leave(&notice.room_id, LeaveHook::Plain);
            }
        }
    }

    // ---- control room ------------------------------------------------------------------

    fn handle_control_message(&mut self, m: &MessageEvent, now: u64) {
        let room = &m.room_id;
        let Parsed::Command(parsed) = commands::parse(&m.body) else {
            // plain text here has nowhere to go: show what works
            self.deliver(room, &commands::help_text(true));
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
            Command::Help | Command::Unknown { .. } | Command::Pair { .. } => {
                self.deliver(room, &commands::help_text(true));
            }
            Command::Stop | Command::Take | Command::Archive => {
                self.deliver(room, "That command works in a chat room.");
            }
            Command::New { project, agent } => {
                self.handle_new(room, &m.sender, project, agent);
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
                self.handle_control_model(room, &m.sender, id);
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
        mut agent_arg: Option<String>,
    ) {
        // resolve the project (argument, then default-project, else the vault root)
        let mut stale_project = None;
        let project_choice = match project.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(name) => match agent::resolve_project(&self.root, name) {
                Ok(p) => Some(p),
                // `/new opencode`: one word that is no project but a live agent
                Err(_) if agent_arg.is_none() && self.match_agent(name).is_some() => {
                    agent_arg = Some(name.to_string());
                    self.default_project(&mut stale_project)
                }
                Err(e) => {
                    self.deliver(control_room, &e);
                    return;
                }
            },
            None => self.default_project(&mut stale_project),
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
        let model = self.default_model_for(&backend);
        let project_name = project_choice.as_ref().map(|p| p.name.clone());
        let project_path = project_choice.as_ref().and_then(|p| p.path.clone());
        let chat_id = uuid::Uuid::new_v4().to_string();
        self.outbox.push(EngineAction::CreateRoom {
            name: room_name(&chat_id),
            invite: sender.to_string(),
            hook: Box::new(CreateHook::New {
                chat_id,
                control_room: control_room.to_string(),
                project_name,
                project_path,
                backend,
                model,
                project_agent_ignored,
                stale_project,
            }),
        });
    }

    /// The configured default project. One that was renamed or deleted never blocks `/new`: the
    /// vault root is used and `stale` names it for the reply.
    fn default_project(&self, stale: &mut Option<String>) -> Option<agent::ProjectChoice> {
        let name = self.config.default_project.trim();
        if name.is_empty() {
            return None;
        }
        let project = agent::resolve_project(&self.root, name).ok();
        if project.is_none() {
            *stale = Some(name.to_string());
        }
        project
    }

    /// A listing with the choice in use on its first line.
    fn deliver_choices(&mut self, room: &str, current: &str, choices: Vec<String>) {
        let mut lines = vec![format!("Current: {current}")];
        lines.extend(choices);
        self.deliver(room, &lines.join("\n"));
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

    /// The default model, when it was chosen for `backend`.
    fn default_model_for(&self, backend: &str) -> Option<String> {
        let model = self.config.default_model.trim();
        (!model.is_empty() && self.config.default_model_backend == backend)
            .then(|| model.to_string())
    }

    fn match_agent(&self, name: &str) -> Option<String> {
        let needle = name.trim().to_lowercase();
        self.agent
            .list_agents()
            .into_iter()
            .find(|id| id.to_lowercase() == needle)
    }

    /// Is an empty list of chats no answer? The bound chats have notes: when it cannot be told
    /// whether one of them is gone, the vault is away.
    fn vault_unreadable(&self) -> bool {
        match self.state.chats.keys().next() {
            Some(chat) => chat_store::is_gone(&self.root, chat).is_err(),
            None => crate::open_folder::Folder::open(&self.root).is_err(),
        }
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
            let line = if self.vault_unreadable() {
                VAULT_UNREADABLE
            } else {
                "No chats."
            };
            self.deliver(room, line);
        } else {
            self.deliver(room, &lines.join("\n"));
        }
    }

    fn handle_open(&mut self, control_room: &str, sender: &str, id: &str, now: u64) {
        let arg = id.trim().to_ascii_lowercase();
        if arg.is_empty() {
            self.deliver(control_room, "usage: !open <id>");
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
            let line = if self.vault_unreadable() {
                VAULT_UNREADABLE
            } else {
                "NotFound"
            };
            self.deliver(control_room, line);
            return;
        }
        if matches.len() > 1 {
            self.deliver(control_room, "Ambiguous chat id.");
            return;
        }
        let summary = matches[0].clone();
        let chat_id = summary.chat_id.clone();
        let meta = match self.claimed_meta(&chat_id, now) {
            Ok(meta) => meta,
            Err(NoteError::NotFound) => {
                self.deliver(control_room, "NotFound");
                return;
            }
            Err(NoteError::Unreadable) => {
                self.deliver(control_room, "That chat's note could not be read.");
                return;
            }
        };
        match meta.owner.as_deref() {
            Some(owner) if owner == self.device_id => {}
            Some(owner) => {
                // the room is made only once the chat is here, so a refusal leaves nothing behind
                let open = (control_room.to_string(), sender.to_string());
                self.ask_owner(control_room, &chat_id, owner, Some(open), now);
                return;
            }
            None => {
                let line = self.not_owned_message(None);
                self.deliver(control_room, &line);
                return;
            }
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
            // (rooms are invite-only): create a new room. The old one is left once the new one
            // is bound; a pending notice finishes on it and never clears the new binding.
            self.queue_open_room(control_room, sender, &chat_id, &meta);
            return;
        }
        self.outbox.push(EngineAction::CheckJoined {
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

    /// Ask the device that owns a chat to hand it over; `room` reads how that goes. The owner writes
    /// a summary of the chat first, which can take minutes, so the room is told at once.
    fn ask_owner(
        &mut self,
        room: &str,
        chat_id: &str,
        owner: &str,
        open: Option<(String, String)>,
        now: u64,
    ) {
        let name = self.device_name(owner);
        if self.owner_asks.get(chat_id).is_some_and(|a| now < a.until) {
            self.deliver(room, &format!("Still waiting for {name}."));
            return;
        }
        let until = now.saturating_add(OWNERSHIP_ASK_TIMEOUT.as_millis() as u64);
        self.owner_asks
            .insert(chat_id.to_string(), OwnerAsk { until, open });
        self.deliver(room, &format!("Asking {name} for this chat…"));
        self.outbox.push(EngineAction::TakeOverRequest {
            chat_id: chat_id.to_string(),
            room_id: room.to_string(),
            to: self.reader_of(room),
            host_device_id: self.device_id.clone(),
            owner_device_id: owner.to_string(),
        });
    }

    fn queue_open_room(
        &mut self,
        control_room: &str,
        sender: &str,
        chat_id: &str,
        meta: &ChatMeta,
    ) {
        self.outbox.push(EngineAction::CreateRoom {
            name: room_name(chat_id),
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
                let projects = agent::list_projects(&self.root);
                let current = match self.config.default_project.trim() {
                    "" => "vault".to_string(),
                    name => name.to_string(),
                };
                self.deliver_choices(room, &current, projects);
            }
            Some(name) => {
                let trimmed = name.trim();
                if trimmed.is_empty() {
                    self.deliver(room, "usage: !project [name]");
                    return;
                }
                // a real project named "default" wins; otherwise the word clears the setting
                let (value, ok) = match agent::resolve_project(&self.root, trimmed) {
                    Ok(choice) => {
                        let ok = format!("Default project: {}", choice.name);
                        (choice.name, ok)
                    }
                    Err(_) if trimmed.eq_ignore_ascii_case("default") => {
                        (String::new(), "Default project: vault".to_string())
                    }
                    Err(e) => {
                        self.deliver(room, &e);
                        return;
                    }
                };
                let rollback = self.config.clone();
                self.config.default_project = value.clone();
                self.set_setting_string(
                    keys::DEFAULT_PROJECT,
                    &value,
                    Some(rollback),
                    SettingFollow::Reply {
                        room: room.to_string(),
                        ok,
                        err: "Could not set the default project.".into(),
                    },
                );
            }
        }
    }

    fn handle_agent(&mut self, room: &str, id: Option<String>) {
        match id {
            None => {
                let agents = self.agent.list_agents();
                let current = self.default_backend();
                self.deliver_choices(room, &current, agents);
            }
            Some(id) => match self.match_agent(&id) {
                Some(canonical) => {
                    // a model still being looked up was meant for the agent chosen before
                    self.next_model_turn(room);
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
            let mode = mode_line(&self.agent.permission_mode(), &self.config);
            self.deliver(room, &format!("{mode}\nModes: {options}"));
            return;
        };
        let Some(mode) = config::permission_mode_option(&name) else {
            self.deliver(room, &format!("No such mode. Modes: {options}"));
            return;
        };
        self.set_setting_string(
            keys::PERMISSION_MODE,
            mode,
            None,
            SettingFollow::Reply {
                room: room.to_string(),
                ok: mode_line(mode, &self.config),
                err: "Could not set the mode.".into(),
            },
        );
    }

    fn handle_control_model(&mut self, room: &str, user: &str, id: Option<String>) {
        let backend = self.default_backend();
        let ask = |choose: Option<String>, turn: u64| ModelAsk {
            room_id: room.to_string(),
            user: user.to_string(),
            backend: backend.clone(),
            chat_id: None,
            choose,
            turn,
        };
        match id {
            None => self.ask_models(ask(None, 0)),
            Some(id) => {
                let trimmed = id.trim();
                if trimmed.eq_ignore_ascii_case("default") {
                    self.next_model_turn(room);
                    let rollback = self.config.clone();
                    self.config.default_model.clear();
                    self.config.default_model_backend.clear();
                    self.outbox.push(EngineAction::SettingStrings {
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
                    self.deliver(room, "usage: !model [id]");
                    return;
                }
                if !crate::agent::session::valid_model_name(trimmed) {
                    self.deliver(room, "Could not set the model.");
                    return;
                }
                let turn = self.next_model_turn(room);
                self.ask_models(ask(Some(trimmed.to_string()), turn));
            }
        }
    }

    /// A model is chosen in `room`: an earlier choice that still waits for its list is replaced.
    fn next_model_turn(&mut self, room: &str) -> u64 {
        let turn = self.model_turns.entry(room.to_string()).or_default();
        *turn += 1;
        *turn
    }

    /// `/model` of either room: answered at once from the known list. With none known (a fresh
    /// host), or for a name that is not in it (the program may have been updated since), the
    /// backend's program is asked off the pump and the answer comes back as a notification. A
    /// program that cannot be asked leaves the known list.
    fn ask_models(&mut self, ask: ModelAsk) {
        let known = self.agent.list_models(Some(&ask.backend));
        let missing = |name: &String| backend::model_named(&known, name).is_none();
        if !known.is_empty() && !ask.choose.as_ref().is_some_and(missing) {
            self.answer_model_ask(ask, Ok(known));
            return;
        }
        let agent = Arc::clone(&self.agent);
        let notify = Arc::clone(&self.notify);
        let task = ask.clone();
        let spawned = self.spawner.spawn("gateway-models", move |_| {
            let models = agent.fetch_models(&task.backend).or_else(|e| {
                if known.is_empty() {
                    Err(e)
                } else {
                    Ok(known)
                }
            });
            let chat = task.chat_id.clone().unwrap_or_default();
            notify(chat, AgentNotification::ModelsListed { ask: task, models });
        });
        if let Err(e) = spawned {
            self.answer_model_ask(ask, Err(e.to_string()));
        }
    }

    /// The one check of a model name against its backend's list. A list that cannot be read (or
    /// is empty) accepts the name and says it was not checked.
    fn answer_model_ask(&mut self, ask: ModelAsk, models: Result<Vec<AgentModel>, String>) {
        let ModelAsk {
            room_id,
            user: _,
            backend,
            chat_id,
            choose,
            turn,
        } = ask;
        let Some(id) = choose else {
            let current = match &chat_id {
                Some(chat) => self.note_meta(chat).ok().and_then(|meta| meta.model),
                None => self.default_model_for(&backend),
            };
            let lines = match models {
                Ok(list) if list.is_empty() => vec!["No models listed.".to_string()],
                Ok(list) => list.into_iter().map(|m| m.id).collect(),
                Err(_) => vec!["Could not read the model list.".to_string()],
            };
            self.deliver_choices(&room_id, current.as_deref().unwrap_or(AGENT_DEFAULT), lines);
            return;
        };
        if self.model_turns.get(&room_id) != Some(&turn) {
            return;
        }
        let list = models.unwrap_or_default();
        if !list.is_empty() && backend::model_named(&list, &id).is_none() {
            self.deliver(&room_id, &format!("No such model: {id}"));
            return;
        }
        let checked = if list.is_empty() {
            " (not checked)"
        } else {
            ""
        };
        if let Some(chat_id) = chat_id {
            self.outbox.push(EngineAction::SetModel {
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
        self.outbox.push(EngineAction::SettingStrings {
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
        // answers to an off-pump ask still apply. A chat that is not being saved is told whatever
        // its note says: that note may be the one that cannot be read
        if !matches!(
            notification,
            AgentNotification::OwnershipAnswered { .. }
                | AgentNotification::ModelsListed { .. }
                | AgentNotification::FileFetched { .. }
                | AgentNotification::FilesSent { .. }
                | AgentNotification::Saving { .. }
        ) {
            if !self.opened.contains_key(chat_id) {
                return;
            }
            match (self.ownership(chat_id), &notification) {
                (Ownership::NotOurs, _) => return,
                // no card is posted on a note that cannot be read, but the agent is answered:
                // it would wait for ever
                (Ownership::Unreadable, AgentNotification::CardOpened(card)) => {
                    self.refuse_card(chat_id, &card.id);
                    return;
                }
                (Ownership::Ours | Ownership::Unreadable, _) => {}
            }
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
                reason,
                is_error,
                errors,
                result,
                turn_id,
            } => {
                self.error_pending.remove(chat_id);
                // a message that waited for this turn starts the next one
                let waiting = self.agent.turn_state(chat_id).waiting;
                self.set_running(chat_id, waiting);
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
                let stored = self.turn_error.remove(chat_id);
                // a turn the user stopped is not a failure, whatever the backend calls it
                if is_error && reason != TurnFinishReason::Interrupted {
                    let error = stored
                        .filter(|e| !e.trim().is_empty())
                        .or_else(|| {
                            let joined = errors.join("\n");
                            (!joined.trim().is_empty()).then_some(joined)
                        })
                        .or_else(|| result.filter(|r| !r.trim().is_empty()))
                        .unwrap_or_else(|| "The agent reported an error.".into());
                    // what was written before the failure is kept; a backend may report the
                    // same words as its last text and as its error
                    if text.trim().is_empty() {
                        text = error;
                    } else if !text.trim_end().ends_with(error.trim()) {
                        text = format!("{text}\n\n{error}");
                    }
                } else if !is_error && text.trim().is_empty() {
                    if let Some(r) = result.filter(|r| !r.trim().is_empty()) {
                        text = r;
                    }
                }
                self.pending_turns
                    .entry(chat_id.to_string())
                    .or_default()
                    .push_back(PendingTurn {
                        chat_id: chat_id.to_string(),
                        room_id: room,
                        text,
                        turn_id,
                        changes: None,
                        excerpt: None,
                        excerpt_pending: false,
                        flush_at: now.saturating_add(TURN_FLUSH_MS),
                    });
                self.note_unsent_answer(chat_id);
            }
            AgentNotification::TurnChanges { turn_id, files } => {
                let changes = ChangesBlock {
                    turn_id: turn_id.clone(),
                    files,
                };
                let needs_excerpt = !changes.files.is_empty();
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
                        self.outbox.push(EngineAction::FetchExcerpt {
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
                        self.outbox.push(EngineAction::FetchExcerpt {
                            chat_id: chat_id.to_string(),
                            turn_id,
                        });
                    } else {
                        self.flush_turn(chat_id);
                    }
                }
            }
            AgentNotification::CardOpened(card) => {
                // The shell gate normally denies these before any request is raised; if one
                // reaches the engine with approvals off it is denied with no card.
                let cwd = self
                    .opened
                    .get(chat_id)
                    .map_or(self.root.as_path(), Path::new);
                let files = (!card.shell).then_some((self.root.as_path(), cwd));
                let refused = (card.shell && !self.config.command_approvals)
                    || policy::touches_vault_config(&card.input, files);
                if refused {
                    self.refuse_card(chat_id, &card.id);
                    return;
                }
                // with no room it waits for a desktop, and the control room says so
                if let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) {
                    let effects = self.cards.open(chat_id, &room, card);
                    self.carry_out(effects, None);
                }
            }
            AgentNotification::CardClosed(card) => {
                // one that is over before it was sent is not sent
                let unsent = self
                    .outbox
                    .take_cards(|(chat, id)| chat == chat_id && *id == card.id);
                for key in &unsent {
                    self.cards.withdrawn(key);
                }
                let effects = self.cards.closed(chat_id, &card);
                self.carry_out(effects, None);
            }
            AgentNotification::OwnershipAnswered {
                room_id,
                owner_device_id,
                result,
            } => {
                if !matches!(result, OwnershipRequestResult::Accepted { .. }) {
                    self.owner_asks.remove(chat_id);
                }
                // fixed lines only: the desktop's own words never reach the room
                let line = match result {
                    OwnershipRequestResult::Accepted { markdown, epoch } => {
                        self.outbox.push(EngineAction::AdoptTakenOver {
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
                        "That device did not answer in time. Try !take again.".to_string()
                    }
                    OwnershipRequestResult::Refused(Some(OwnershipRefusal::Busy)) => {
                        "That device is busy with this chat. Send !take again in a moment."
                            .to_string()
                    }
                    OwnershipRequestResult::Refused(Some(
                        OwnershipRefusal::ChatNotOpen | OwnershipRefusal::VaultNotOpen,
                    )) => "This chat's vault is not open on that device. Open it there, then send \
                         !take again."
                        .to_string(),
                    OwnershipRequestResult::Refused(Some(OwnershipRefusal::NotOwner) | None) => {
                        let name = self.device_name(&owner_device_id);
                        format!("Owned by {name} — move it from that device.")
                    }
                    OwnershipRequestResult::Failed => {
                        "Could not reach that chat's device.".to_string()
                    }
                };
                self.deliver(&room_id, &line);
            }
            AgentNotification::ModelsListed { ask, models } => {
                // the user may have been removed while the program answered, and the chat closed or
                // moved
                let gone = !self.config.allowed(&ask.user)
                    || ask.chat_id.as_deref().is_some_and(|chat| {
                        ask.choose.is_some()
                            && (!self.opened.contains_key(chat)
                                || self.ownership(chat) != Ownership::Ours)
                    });
                if !gone {
                    self.answer_model_ask(ask, models);
                }
            }
            AgentNotification::Saving { problem } => {
                if let Some(room) = self.state.active_room_of(chat_id).map(str::to_string) {
                    let text = match problem {
                        Some(why) => {
                            format!("This chat is not being saved on the server: {why}.")
                        }
                        None => "This chat is being saved again.".to_string(),
                    };
                    self.deliver(&room, &text);
                }
            }
            AgentNotification::FileFetched { job, file } => {
                self.file_fetched(chat_id, job, file, now);
                self.run_incoming(now);
            }
            AgentNotification::FilesSent { job, result } => {
                self.files_sent(chat_id, job, result);
                self.run_incoming(now);
            }
            AgentNotification::FromDesktop { text, files } => {
                // logged out it is dropped, or the next login would post all of them at once
                let logged_in = self.transport.status().logged_in;
                let room = self.state.active_room_of(chat_id).filter(|_| logged_in);
                if let Some(room) = room.map(str::to_string) {
                    // an answer that is finished comes before the next question
                    self.flush_all_turns(chat_id);
                    let text = match self.looks_secret(chat_id, &text) {
                        true => SECRET_NOT_SHOWN,
                        false => &text,
                    };
                    self.deliver(&room, &render::from_desktop(text, &files));
                }
            }
            AgentNotification::Received => self.set_running(chat_id, true),
            AgentNotification::GivenBack => {
                self.given_back
                    .insert(chat_id.to_string(), now.saturating_add(ERROR_FLUSH_MS));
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

    /// Post every finished turn now, without waiting for its changes: the chat is about to be
    /// stopped or closed, or its next question is shown.
    fn flush_all_turns(&mut self, chat_id: &str) {
        while let Some(turn) = self
            .pending_turns
            .get_mut(chat_id)
            .and_then(|turns| turns.front_mut())
        {
            turn.excerpt_pending = false;
            self.flush_turn(chat_id);
        }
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
        let answer = !turn.text.trim().is_empty();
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
        let hook = if answer {
            DeliverHook::Answer {
                chat_id: turn.chat_id,
            }
        } else {
            DeliverHook::Plain
        };
        self.queue_text(&turn.room_id, &body, hook);
    }

    /// A line that belongs to no chat, for everyone allowed who has a control room.
    pub fn tell_control_rooms(&mut self, text: &str) {
        let rooms: Vec<String> = self
            .config
            .allowlist
            .iter()
            .filter_map(|user| self.state.control_room_of(user).map(str::to_string))
            .collect();
        for room in rooms {
            self.queue_deliver(&room, text);
        }
    }

    // ---- archive/delete reconciliation -------------------------------------------------

    /// Every chat with a room, the room, and the chat's note (`None`: it was deleted), from one look
    /// through the vault. A chat whose note cannot be read now is left out.
    fn bound_notes(&self) -> Vec<(String, RoomId, Option<ChatMeta>)> {
        let bindings: Vec<(&String, &RoomId)> = self
            .state
            .chats
            .iter()
            .filter_map(|(chat, b)| Some((chat, b.active_room.as_ref()?)))
            .collect();
        let ids: Vec<&str> = bindings.iter().map(|(chat, _)| chat.as_str()).collect();
        let places = chat_store::whereabouts(&self.root, &ids);
        let noted = bindings.into_iter().zip(places);
        noted
            .filter_map(|((chat, room), place)| {
                let meta = match place {
                    Whereabouts::At(path) => Some(chat_store::meta_at(&path).ok()??),
                    Whereabouts::Gone => None,
                    Whereabouts::Unknown(_) => return None,
                };
                Some((chat.clone(), room.clone(), meta))
            })
            .collect()
    }

    /// Reconcile every bound chat with its note: an archived note makes the room post
    /// "Archived.", leave and move to `archived_rooms`; a deleted note
    /// (`chat_store::whereabouts`, asked once for all of them) posts "Deleted.", leaves and removes
    /// the binding. The others are heard in their rooms ([`Self::hear`]). A vault that cannot be read
    /// changes nothing: the next call looks again.
    pub fn reconcile_chats(&mut self, now: u64) {
        let _ = now;
        #[cfg(test)]
        {
            self.reconcile_calls += 1;
        }
        if !self.transport.status().logged_in {
            return;
        }
        for (chat_id, room_id, meta) in self.bound_notes() {
            match meta {
                None => self.deleted_chat(&chat_id, &room_id),
                Some(meta) if meta.archived_at.is_some() => self.archive_chat(&chat_id, &room_id),
                Some(meta) => self.hear(&chat_id, &meta),
            }
        }
        self.log_counter_deltas();
    }

    /// Are there pending turns, files on their way or a pairing room still active? Used by the
    /// feature glue to decide whether the worker must keep ticking.
    pub fn has_live_state(&self) -> bool {
        self.pairing_live.is_some()
            || !self.pairing_leaves.is_empty()
            || !self.pending_turns.is_empty()
            || !self.pending_notices.is_empty()
            || !self.incoming.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn incoming(&self) -> &Incoming {
        &self.incoming
    }

    /// How long one file may take to come, for a test that waits for it.
    #[cfg(test)]
    pub fn set_fetch_time(&mut self, time: std::time::Duration) {
        self.incoming.fetch_time = time;
    }
}
