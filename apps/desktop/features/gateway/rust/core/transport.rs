//! The transport seam (SPECs/server-mode-spec.md §6.1): the core never names Matrix; the
//! adapter in `matrix/` implements this trait and the tests use a fake.
//!
//! Every event the adapter hands the core carries the facts the policy needs: the sender user
//! id, the verified device id and whether that device is verified (read through the SDK's
//! device state, never guessed), and whether the room/event was encrypted. Anything the adapter
//! cannot attribute is delivered with `device_verified: false`, never dropped silently, so the
//! core fails closed on it.

use crate::agent::files::FileKind;
use crate::features::scope::CancelToken;
use std::any::Any;
use std::sync::Arc;
use std::time::Duration;

pub type RoomId = String;
pub type EventId = String;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageEvent {
    pub room_id: RoomId,
    pub event_id: EventId,
    pub sender: String,
    pub sender_device: Option<String>,
    /// The sending device's own (ed25519) key, as the encrypted session the message came in
    /// names it.
    pub sender_key: Option<String>,
    pub device_verified: bool,
    pub encrypted: bool,
    pub body: String,
    /// When the sender's homeserver took the message (Unix ms); `None` counts as now.
    pub sent_at: Option<u64>,
    /// The event this one is a reply to.
    pub reply_to: Option<EventId>,
}

/// A picture or PDF in a room, before it is fetched: where it is and what its sender says of it,
/// which is only a claim. The sender's name for it goes no further than the adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoomFile {
    pub room_id: RoomId,
    pub event_id: EventId,
    pub kind: FileKind,
    /// In bytes, when it was said.
    pub size: Option<u64>,
    pub handle: FileHandle,
}

/// How the adapter gets to a file ([`GatewayTransport::fetch_file`]): its address and its key, which
/// only the adapter can read. The adapter keeps no copy, so the key is gone when who holds the file
/// lets go of it. The default one leads nowhere.
#[derive(Clone)]
pub struct FileHandle(Arc<dyn Any + Send + Sync>);

impl FileHandle {
    pub fn new(way: impl Any + Send + Sync) -> Self {
        Self(Arc::new(way))
    }

    pub fn get<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }
}

impl Default for FileHandle {
    fn default() -> Self {
        Self::new(())
    }
}

impl std::fmt::Debug for FileHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FileHandle(<redacted>)")
    }
}

impl PartialEq for FileHandle {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for FileHandle {}

/// Why [`GatewayTransport::fetch_file`] has no bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchFailed {
    /// There is more of it than was allowed: the rest was not fetched.
    TooLarge,
    Failed(TransportError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReactionEvent {
    pub room_id: RoomId,
    pub event_id: EventId,
    pub target_event_id: EventId,
    pub sender: String,
    pub sender_device: Option<String>,
    pub device_verified: bool,
    pub encrypted: bool,
    /// The reaction key (what each means is `core::cards`).
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MembershipEvent {
    pub room_id: RoomId,
    pub user_id: String,
    pub left: bool,
    pub sender: String,
    pub sender_device: Option<String>,
    pub device_verified: bool,
    pub encrypted: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InviteEvent {
    pub room_id: RoomId,
    /// Who invited the bot.
    pub sender: String,
    /// The stripped invite state carried `m.room.encryption` with a supported algorithm.
    pub encrypted: bool,
    /// The invite is a direct (one-to-one) room: the only kind that may become a control room.
    pub is_direct: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportEvent {
    Message(MessageEvent),
    /// A message the bot itself sent, at its place in the room's timeline.
    Echo {
        room_id: RoomId,
        event_id: EventId,
    },
    Reaction(ReactionEvent),
    /// `sender` deleted an event of theirs in this room: what it was is not known here.
    EventRemoved {
        room_id: RoomId,
        removed_event_id: EventId,
        sender: String,
    },
    Membership(MembershipEvent),
    Invite(InviteEvent),
    /// A photo, file, voice note or video. Apart from [`Self::Message`], so that a caption (`body`)
    /// is never read as a command, a code or the answer to a card.
    Attachment {
        message: MessageEvent,
        /// `None`: not one the gateway reads.
        file: Option<RoomFile>,
    },
    /// The sync returned only the newest events of this room: older ones were not seen.
    Gap {
        room_id: RoomId,
    },
    /// An event the adapter deliberately dropped (an edit, a non-text message, a reaction from
    /// an unlisted user...): counted by the engine as ignored, never acted on (M10/G16/M15).
    Ignored,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConnectionMode {
    /// No connection, no timers (off, unconfigured or no session).
    #[default]
    Idle,
    /// Only the pairing room of an outstanding pairing code may be synced/joined.
    PairingOnly,
    /// The allowlisted users' rooms.
    Full,
}

/// A joined room: its newest messages after the join (at most 10), and whether it is a one-to-one
/// room with its inviter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JoinedRoom {
    pub messages: Vec<MessageEvent>,
    pub is_direct: bool,
}

/// Why a transport call failed: the class is what logs and statuses carry, never the homeserver's
/// text or a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportErrorKind {
    Unconfigured,
    Auth,
    Network,
    RateLimited,
    /// The room or the homeserver does not let the bot do this: no attempt and no other message
    /// there would work either.
    Refused,
    /// This one request will never be taken (too large, malformed); others may be.
    Rejected,
    Internal,
}

impl TransportErrorKind {
    pub fn class(self) -> &'static str {
        match self {
            TransportErrorKind::Unconfigured => "unconfigured",
            TransportErrorKind::Auth => "auth",
            TransportErrorKind::Network => "network",
            TransportErrorKind::RateLimited => "rate_limited",
            TransportErrorKind::Refused => "refused",
            TransportErrorKind::Rejected => "rejected",
            TransportErrorKind::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub kind: TransportErrorKind,
    /// A short class-level detail that never carries a secret or a message body.
    pub detail: String,
}

impl TransportError {
    pub fn new(kind: TransportErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
        }
    }
}

impl std::fmt::Display for TransportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}({})", self.kind.class(), self.detail)
    }
}

/// The login request. Debug redacts both secret fields.
#[derive(Clone, Default)]
pub struct LoginRequest {
    pub homeserver: String,
    pub user: String,
    pub password: Option<String>,
    pub access_token: Option<String>,
}

impl std::fmt::Debug for LoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginRequest")
            .field("homeserver", &self.homeserver)
            .field("user", &self.user)
            .field("password", &self.password.as_deref().map(|_| "<redacted>"))
            .field(
                "access_token",
                &self.access_token.as_deref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginInfo {
    pub user_id: String,
    pub device_id: String,
    /// The login made a new device in place of the one the user had verified: they must verify
    /// the bot again. A password login always does (the homeserver gives it a new device).
    pub verify_again: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransportStatus {
    pub logged_in: bool,
    pub user_id: Option<String>,
    pub device_id: Option<String>,
    /// The class of the last failure (never a credential or server text).
    pub last_error: Option<String>,
}

pub use crate::control::protocol::{EmojiEntry, SasInfo};

/// The Matrix operations the gateway uses. Implementations keep the SDK client inside the
/// adapter; the core is synchronous and calls these from its one worker thread, `fetch_file` and
/// `device_verified` apart (tests use a fake with no network).
pub trait GatewayTransport: Send + Sync {
    fn status(&self) -> TransportStatus;

    /// Switch between idle, pairing-only and full mode. The adapter opens, closes or narrows its
    /// sync connection accordingly; `Idle` closes it and starts no timer.
    fn set_mode(&self, mode: ConnectionMode) -> Result<(), TransportError>;

    /// Log in with a password or an access token; the session persists in the SDK store.
    fn login(&self, request: LoginRequest) -> Result<LoginInfo, TransportError>;

    /// Commit a just-succeeded login once its host settings are saved: drop the rollback state,
    /// then give the bot its cross-signing keys (on the store that stays, never on one a
    /// rollback would delete).
    fn confirm_login(&self);

    /// Undo a just-succeeded login whose host settings write failed, restoring the previous
    /// session, store and status so the transport matches the rolled-back config.
    fn rollback_login(&self) -> Result<(), TransportError>;

    /// One sync pass. In `Idle`/`PairingOnly` the adapter returns only what the mode admits
    /// (nothing in `Idle`, only the pairing room in `PairingOnly`).
    fn sync_once(&self) -> Result<Vec<TransportEvent>, TransportError>;

    /// Create an encrypted room with `m.room.encryption` before inviting `invite`.
    fn create_encrypted_room(&self, name: &str, invite: &str) -> Result<RoomId, TransportError>;

    /// Can `user_id` use `room_id` as it is: joined, or invited and free to accept (from the
    /// room's `m.room.member` state)? Fail-closed: an unknown room, an unreadable member or an
    /// error answers `Err`, which the engine treats as no (never reuse a room the user is not in).
    fn is_joined(&self, room_id: &str, user_id: &str) -> Result<bool, TransportError>;

    /// Join an invited encrypted room. `direct_with` is the inviter when the invite was flagged
    /// direct: a client's flag says nothing about who is in the room, so the answer says whether
    /// it really holds only the bot and that user. An error leaves the invite as it was (the bot
    /// may be in the room already), so the same call can be made again.
    fn join_room(
        &self,
        room_id: &str,
        direct_with: Option<&str>,
    ) -> Result<JoinedRoom, TransportError>;

    /// Let one device read the bot's messages before it is verified: the device whose encrypted
    /// message carried the valid one-time `/pair` code. It never counts as verified by this, and
    /// a device already trusted is left as it is. `key` is the one that message was sent with: a
    /// device that has another one is `Refused` and not trusted.
    fn trust_pairing_device(
        &self,
        user_id: &str,
        device_id: &str,
        key: &str,
    ) -> Result<(), TransportError>;

    /// Take back what [`Self::trust_pairing_device`] gave: the device gets no more room keys
    /// unless it is verified. Local, and nothing to do for a device that is not known.
    fn forget_pairing_device(&self, user_id: &str, device_id: &str) -> Result<(), TransportError>;

    /// Is this device of `user_id` verified now? An event says it of the moment it came; this is for
    /// one that waited since. Local.
    fn device_verified(&self, user_id: &str, device_id: &str) -> Result<bool, TransportError>;

    /// Leave a room the bot is in (idempotent).
    fn leave_room(&self, room_id: &str) -> Result<(), TransportError>;

    /// Decline an invite: leave and forget the room (idempotent, NotFound ignored) and clear the
    /// invite bookkeeping so a later invite can pair.
    fn decline_invite(&self, room_id: &str) -> Result<(), TransportError>;

    /// Send a message into an encrypted-room-gated room; returns the event id. `txn_id` is the
    /// same for every attempt of one message, so a homeserver that took an attempt whose answer
    /// was lost does not post it twice.
    fn send_message(
        &self,
        room_id: &str,
        body: &str,
        txn_id: &str,
    ) -> Result<EventId, TransportError>;

    /// Put a reaction of the bot on a message. `txn_id` as in [`Self::send_message`]; one the bot has
    /// there already is `Rejected`.
    fn send_reaction(
        &self,
        room_id: &str,
        event_id: &str,
        key: &str,
        txn_id: &str,
    ) -> Result<(), TransportError>;

    /// The bytes of a file: an encrypted one decrypted and checked against the hash its sender gave, one
    /// at a plain address as the homeserver gives them, which nothing can check. Blocking: one attempt
    /// that ends after `within`, when more than `limit` bytes come, or soon after `cancel` fired. Never called from the worker's thread, so no message and no sync waits for it.
    fn fetch_file(
        &self,
        file: &RoomFile,
        limit: u64,
        within: Duration,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, FetchFailed>;

    /// Edit a message the bot sent (a card).
    fn edit_message(&self, room_id: &str, event_id: &str, body: &str)
        -> Result<(), TransportError>;

    /// Set or clear a room tag (`m.tag`). Used for the bot's own room bookkeeping only.
    fn set_room_tag(&self, room_id: &str, tag: &str, on: bool) -> Result<(), TransportError>;

    /// Show or clear "typing" in a room. Called again while a turn runs (the notice expires by
    /// itself); returns at once and says nothing when it fails, so it never delays a message.
    fn set_typing(&self, room_id: &str, on: bool);

    /// The Matrix user ids allowed to talk to the bot (the flow gates verification requests
    /// on it too).
    fn set_allowlist(&self, _users: &[String]) {}

    /// The pending SAS emoji, if a device verification is in progress.
    fn pending_sas(&self) -> Option<SasInfo>;

    /// Confirm the bot side of the SAS for `flow` (`gateway.verification.accept`); a flow that
    /// is not the pending one is refused.
    fn accept_verification(&self, flow: &str) -> Result<(), TransportError>;

    /// Cancel/mismatch the pending verification for `flow` (`gateway.verification.reject`); a
    /// flow that is not the pending one is refused.
    fn reject_verification(&self, flow: &str) -> Result<(), TransportError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_request_debug_never_prints_secrets() {
        let req = LoginRequest {
            homeserver: "https://m.example".into(),
            user: "@bot:m.example".into(),
            password: Some("sentinel-password".into()),
            access_token: Some("sentinel-token".into()),
        };
        let dbg = format!("{req:?}");
        assert!(!dbg.contains("sentinel-password"));
        assert!(!dbg.contains("sentinel-token"));
        assert!(dbg.contains("<redacted>"));
        assert!(dbg.contains("@bot:m.example"));
    }

    #[test]
    fn error_classes_carry_only_the_class_and_a_short_detail() {
        let e = TransportError::new(TransportErrorKind::Auth, "login refused");
        assert_eq!(e.kind.class(), "auth");
        assert_eq!(e.to_string(), "auth(login refused)");
    }
}
