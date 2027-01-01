//! The control channel's wire format (`SPECs/server-mode-spec.md` §4.2): a `u32` little-endian
//! byte length followed by one named-MessagePack map (`{"frame": "<name>", ...fields}`), at most
//! [`super::MAX_CONTROL_FRAME_BYTES`]. The length prefix, MessagePack codec and error codes reuse
//! the socket's (`ipc::protocol`): one codec, two caps.
//!
//! Every payload struct refuses unknown fields (`deny_unknown_fields`), and the frame tag is
//! parsed explicitly before the payload is decoded, so an unknown `frame` name or an unexpected
//! field is refused with `bad_request` instead of being ignored.
//!
//! Error codes are [`crate::ipc::protocol::ErrorCode`] itself, under its snake_case strings; its
//! `conflict` (an ownership, epoch or state conflict) is only ever sent on this channel.

use super::PROTOCOL_VERSION;
use crate::control::MAX_CONTROL_FRAME_BYTES;
use crate::ipc::protocol::{self as ipc_protocol, IpcError, FRAME_HEADER_BYTES};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The control channel's error codes are the socket's: one enum, one set of wire strings.
pub use crate::ipc::protocol::ErrorCode as ControlErrorCode;

/// A refusal or failure on the control channel: a code and a short message. The message never
/// carries tokens, pairing codes, note text or absolute paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ControlErrorCode,
    pub message: String,
    /// Whether this error was an answer from the host (`true`), rather than a failure to reach
    /// it (`false`). Never on the wire: `answered()` is the one marker set wherever a `Reply`
    /// frame's error is decoded.
    #[serde(skip)]
    pub answered: bool,
    /// Whether the call is known not to have left this computer. Never on the wire.
    #[serde(skip)]
    pub unsent: bool,
}

impl ControlError {
    /// The one marker for an error a `Reply` frame carried from the host, as opposed to a
    /// failure to reach it. Every `Reply` decode calls this; the wire never carries the flag.
    pub fn answered(mut self) -> Self {
        self.answered = true;
        self
    }

    /// Marks an error of a call that never left this computer. What is not marked may have left.
    pub fn unsent(mut self) -> Self {
        self.unsent = true;
        self
    }

    /// Whether the host may have done what was asked all the same: the call may have left, and the
    /// host did not refuse it. Its own timeout is no refusal: the work can go on there.
    pub fn may_be_done(&self) -> bool {
        let refused = self.answered && self.code != ControlErrorCode::Timeout;
        !self.unsent && !refused
    }

    /// [`Self::may_be_done`] for a call that the host does in steps (a message to a chat, the answer to
    /// a card): `internal` is its word for a failure between two of them too. A write in one step says
    /// `internal` only when nothing was written.
    pub fn may_be_half_done(&self) -> bool {
        self.may_be_done() || (self.answered && self.code == ControlErrorCode::Internal)
    }

    pub fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            answered: false,
            unsent: false,
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(ControlErrorCode::BadRequest, message)
    }

    pub fn invalid_args(message: impl Into<String>) -> Self {
        Self::new(ControlErrorCode::InvalidArgs, message)
    }

    pub fn unauthorized() -> Self {
        Self::new(ControlErrorCode::Unauthorized, "unauthorized")
    }

    pub fn unsupported_version() -> Self {
        Self::new(
            ControlErrorCode::UnsupportedVersion,
            "the control protocol version is not supported",
        )
    }

    pub fn unknown_command() -> Self {
        Self::new(ControlErrorCode::UnknownCommand, "unknown command")
    }

    pub fn too_large() -> Self {
        Self::new(ControlErrorCode::TooLarge, "the frame is too large")
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(ControlErrorCode::Unavailable, message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ControlErrorCode::Internal, message)
    }
}

impl From<IpcError> for ControlError {
    fn from(error: IpcError) -> Self {
        Self {
            code: error.code,
            message: error.message,
            answered: false,
            unsent: false,
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code.as_str(), self.message)
    }
}

impl std::error::Error for ControlError {}

/// A secret value on the control wire (`credentials.put`, `secrets.put`): serialises as the bare
/// string, deserialises from it, prints `<redacted>` in `Debug`; no `Display`, no `Clone`
/// (SPECs/server-mode-spec.md §4.2). Distinct from `features::secrets::SecretValue`, which is
/// neither `Serialize` nor `Deserialize`.
#[derive(Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretWire(String);

impl SecretWire {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value, for the one place that stores it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretWire {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretWire(<redacted>)")
    }
}

/// The typed `gateway.login` control arguments (SPECs/server-mode-spec.md §4.2, §6.2): the
/// secret fields use [`SecretWire`] (redacted `Debug`, no `Clone`) and never round-trip through
/// a `serde_json::Value`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoginArgs {
    pub homeserver: String,
    pub user: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub password: Option<SecretWire>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_token: Option<SecretWire>,
}

/// The `gateway.config.get` / `gateway.config.set` reply shape (the one place the desktop, the
/// gateway core and the protocol agree on the field list).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ConfigView {
    pub enabled: bool,
    pub homeserver: String,
    pub bot_user: String,
    pub allowlist: Vec<String>,
    pub default_project: String,
    pub default_agent: String,
    pub default_model: String,
    pub default_model_backend: String,
    pub command_approvals: bool,
    /// The host's `agent.permission-mode` in force. `None` only from a host older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

/// The one typed `gateway.config.set` argument shape (camelCase fields; unknown fields refused).
#[derive(Debug, Clone, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ConfigSet {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homeserver: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bot_user: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allowlist: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_project: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model_backend: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_approvals: Option<bool>,
    /// No card ends by time any more: taken from a desktop older than that, and ignored.
    #[serde(default, skip_serializing)]
    #[specta(skip)]
    pub approval_timeout: Option<u64>,
    /// One of the `agent.permission-mode` options of the agent settings schema. A host older
    /// than the field refuses the whole call, so it is sent only when it changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct EmojiEntry {
    pub symbol: String,
    pub description: String,
}

/// The SAS payload surfaced to `gateway.status` while a device verification is in progress.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SasInfo {
    pub emojis: Vec<EmojiEntry>,
    pub decimals: [u16; 3],
    #[serde(default)]
    pub emoji_line: String,
    #[serde(default)]
    pub description_line: String,
    /// The user and device this verification flow is with (never logged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// The verification flow this SAS belongs to: accept/reject must name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flow_id: Option<String>,
}

/// The `gateway.status` facts.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct GatewayStatusData {
    #[serde(default)]
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sas: Option<SasInfo>,
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default)]
    pub rooms: usize,
    /// The bot has a session, also while it is idle (`off`). `None` from a gateway that is not
    /// running, and from a host older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logged_in: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
}

/// What a server's vault is to its version history (ADR 2026-12-30, decision 6).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum HostGitKind {
    /// `git.setup` never ran: nothing is versioned.
    #[default]
    NotSetUp,
    /// The host keeps the history, in a repository of its own outside the vault.
    Private,
    /// The folder came as a Git clone: its state is shown, and nothing is committed or synced.
    Clone,
}

/// How a server reaches its vault's remote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum GitAuth {
    /// `https` with the stored token.
    Token,
    /// SSH with a key the server made.
    DeployKey,
    /// SSH with a key file the user mounted.
    MountedKey,
}

/// Where a key comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum GitKeySource {
    Made,
    Mounted,
}

/// What a server's Git does right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum HostGitStep {
    Key,
    HostKey,
    Read,
    Write,
    Sync,
}

/// The public half of a key. There is no type here for the private one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostGitKey {
    pub source: GitKeySource,
    pub public: String,
    pub fingerprint: String,
    /// The forge greeted it as an account's key (a mounted key on GitHub).
    #[serde(default)]
    pub opens_account: bool,
}

/// A key that the remote's host showed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct HostGitHostKey {
    /// `ED25519`.
    pub algorithm: String,
    /// `SHA256:...`.
    pub fingerprint: String,
}

/// The SSH setup of a server's vault, from the first `git.ssh.prepare` on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostGitSsh {
    /// The address it is for: `git@host:owner/repo.git`, never with a password.
    pub url: String,
    pub host: String,
    pub port: u16,
    /// The key in use, or the one that is to be.
    pub key: Option<HostGitKey>,
    /// One that takes its place once it was seen to read and write.
    pub next_key: Option<HostGitKey>,
    /// What the last scan of the host showed, ED25519 first.
    pub scanned: Vec<HostGitHostKey>,
    /// The user accepted all of it.
    pub host_key_accepted: bool,
    /// The key in use was seen to read and to write.
    pub verified: bool,
}

/// The `git.status` facts. No file path, no title and no URL with a login.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct HostGitStatus {
    pub kind: HostGitKind,
    /// The remote as `host/owner/repo`, `None` without one.
    pub remote: Option<String>,
    pub branch: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Seconds since the epoch of the last successful sync since the host started.
    pub last_sync: Option<f64>,
    /// The remote's history is on its way into the vault.
    pub cloning: bool,
    pub syncing: bool,
    /// The last failure (a clone, a version or a sync), one line.
    pub error: Option<String>,
    /// How many files the user has to settle.
    pub conflicts: u32,
    /// There is no name and email for the versions, so none is made.
    pub identity_error: bool,
    /// One line about the vault that needs the user's eye: a clone that is only shown, a folder that
    /// came up empty, ignore rules that keep notes out of versions.
    pub attention: Option<String>,
    pub auth: Option<GitAuth>,
    pub ssh: Option<HostGitSsh>,
    /// The server has an SSH client. `None`: it is too old to know SSH.
    pub ssh_ready: Option<bool>,
    /// The user mounted a key file.
    pub key_file: bool,
    /// What it does right now, while it says so.
    pub step: Option<HostGitStep>,
    /// What `error` is, as `transport::Kind::name`.
    pub error_kind: Option<String>,
}

/// The arguments of `git.ssh.prepare`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitSshPrepareArgs {
    /// `git@host:owner/repo.git` or `ssh://`.
    pub url: String,
    pub key: GitKeySource,
    /// Make another key also when there is one for this repository.
    #[serde(default)]
    pub new_key: bool,
}

impl std::fmt::Debug for GitSshPrepareArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitSshPrepareArgs")
            .field("url", &"<redacted>")
            .field("key", &self.key)
            .field("new_key", &self.new_key)
            .finish()
    }
}

/// The arguments of `git.setup`. The token never travels here: `secrets.put` has it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GitSetupArgs {
    /// An `https://` remote without a login in it, or an SSH one; absent, the history stays on the
    /// server (or the remote there is, stays).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The name and email of the versions; absent, the ones there are stay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The stored token (`features.git.token`) is for the host of `url`, or of the remote there is.
    #[serde(default)]
    pub token_for_url: bool,
    /// How the remote is reached; absent, as it is now, or as its address says. (A server from before
    /// SSH refuses this and the next: they are sent when they say something.)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<GitAuth>,
    /// The fingerprints the user accepted: all of the last scan's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub host_keys: Vec<String>,
}

impl std::fmt::Debug for GitSetupArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitSetupArgs")
            .field("url", &self.url.as_ref().map(|_| "<redacted>"))
            .field("name", &self.name.as_ref().map(|_| "<redacted>"))
            .field("email", &self.email.as_ref().map(|_| "<redacted>"))
            .field("token_for_url", &self.token_for_url)
            .field("auth", &self.auth)
            .field("host_keys", &self.host_keys.len())
            .finish()
    }
}

/// The flow-bound verification args (issue #121 M9): the SAS flow the desktop showed must be
/// named, so a confirmation can never answer a flow the user did not see.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GatewayFlowArgs {
    pub flow_id: String,
}

/// One live-follow snapshot (`SPECs/server-mode-spec.md` §4.4): the note identity and owner, the
/// host session state and ring tail after `after_seq`, and whether the asked seq was trimmed (or
/// the follower lagged) so the desktop reads the note and resumes from `after_seq`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FollowSnapshot {
    pub chat_id: String,
    /// The host's `device.rs` id (equal to the note's `writer-chat-owner`), never `hostId`.
    pub owner_device_id: String,
    pub owner_epoch: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<crate::agent::events::ChatSummary>,
    pub state: crate::agent::events::AgentSessionState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Last `seq` carried in this snapshot (or the requested `after_seq` when no events); on a
    /// `resync` snapshot, the host's head (0 when there is no session/fresh log).
    pub after_seq: u64,
    pub events: Vec<crate::agent::events::AgentEventEnvelope>,
    pub resync: bool,
    /// The event stream `after_seq` counts in (one per host session; `seq` starts again at 1 in
    /// the next). Absent when the chat has no session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    /// The cards that wait for the user now, each as the event that opened it. It is read after
    /// `events`: a card a follower shows that is not in it is over. Absent from a host older than the
    /// field, and when it does not fit in a frame.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_cards: Option<Vec<crate::agent::events::AgentEvent>>,
    /// What a desktop can send to this chat. Absent from a host older than `chat.send` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub takes: Option<ChatTakes>,
}

/// What cannot be sent to the chat, each as the sentence the user gets: nothing at all now, or what its
/// model says it does not read. Absent: it can, or nobody knows (it is then offered, and a refusal
/// shown).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatTakes {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_images: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_pdfs: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub no_messages: Option<String>,
}

impl ChatTakes {
    pub fn nothing(why: impl Into<String>) -> Self {
        Self {
            no_messages: Some(why.into()),
            ..Self::default()
        }
    }

    /// Of a snapshot that only says "read the note again": a server that takes messages sent it.
    pub fn not_known_now() -> Self {
        Self::nothing("The chat is not live now.")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FollowSubscribeArgs {
    pub chat_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_seq: Option<u64>,
    /// The snapshot's `stream` that `after_seq` belongs to: another one now is a `resync`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FollowUnsubscribeArgs {
    pub id: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatReadArgs {
    pub chat_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatReadReply {
    pub markdown: String,
    pub summary: crate::agent::events::ChatSummary,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatActionArgs {
    pub chat_id: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatActionReply {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<crate::agent::events::ChatSummary>,
}

/// `chat.card.view`: what an open card shows.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatCardArgs {
    pub chat_id: String,
    pub card_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatCardReply {
    /// `None`: the card waits for nobody any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<crate::agent::cards::CardView>,
}

/// `chat.card.answer`: the user's answer to an open card, from the paired desktop that sends it.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatCardAnswerArgs {
    pub chat_id: String,
    pub card_id: String,
    pub reply: crate::agent::cards::CardReply,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatCardAnswerReply {
    pub end: crate::agent::cards::CardEnd,
}

/// `chat.file.put`: the next piece of a file for the message `message_id` of this chat, at most
/// `uploads::PIECE_BYTES`. The pieces of a file follow each other, and one file is on its way at a
/// time; a piece at offset 0 starts the file (over).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatFilePutArgs {
    pub chat_id: String,
    pub message_id: String,
    pub upload_id: String,
    pub name: String,
    /// What the whole file has.
    pub size: u64,
    pub offset: u64,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for ChatFilePutArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatFilePutArgs")
            .field("chat_id", &self.chat_id)
            .field("message_id", &self.message_id)
            .field("upload_id", &self.upload_id)
            .field("name", &"<redacted>")
            .field("size", &self.size)
            .field("offset", &self.offset)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ChatFilePutReply {
    /// The next piece is awaited.
    More,
    /// The file is whole and waits for its `chat.send`.
    #[serde(rename_all = "camelCase")]
    Whole { file_id: String },
    /// The chat does not take this file. `message` is for the user.
    Refused { message: String },
}

/// `chat.file.drop`: the message is not sent, so the files that wait for it can go. Nothing waits: fine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatFileDropArgs {
    pub chat_id: String,
    pub message_id: String,
}

/// `chat.send`: a message from a paired desktop. `message_id` is a UUID: the same one again is
/// answered what the first was, and sends nothing. `files` are the ids of `chat.file.put`; they are
/// in neither `context` nor `prompt`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatSendArgs {
    pub chat_id: String,
    pub message_id: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default)]
    pub context: Vec<crate::agent::events::ContextRef>,
    #[serde(default)]
    pub files: Vec<String>,
}

impl std::fmt::Debug for ChatSendArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatSendArgs")
            .field("chat_id", &self.chat_id)
            .field("message_id", &self.message_id)
            .field("text", &"<redacted>")
            .field("prompt", &self.prompt.as_ref().map(|_| "<redacted>"))
            .field("context", &self.context.len())
            .field("files", &self.files.len())
            .finish()
    }
}

/// What became of the message. A file that is not here (any more) is the error `conflict`: the
/// desktop brings the files again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum ChatSendReply {
    Taken,
    /// `message` is for the user. Trying again on purpose takes a new `message_id`.
    Refused {
        message: String,
    },
}

/// `chat.file.get`: a piece of a picture or PDF that the chat's note names.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ChatFileGetArgs {
    pub chat_id: String,
    /// The path as the note has it.
    pub path: String,
    pub offset: u64,
}

impl std::fmt::Debug for ChatFileGetArgs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatFileGetArgs")
            .field("chat_id", &self.chat_id)
            .field("path", &"<redacted>")
            .field("offset", &self.offset)
            .finish()
    }
}

/// At most `uploads::PIECE_BYTES` from `offset`; the file has `size`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatFileGetReply {
    pub size: u64,
    #[serde(with = "serde_bytes")]
    pub bytes: Vec<u8>,
}

impl std::fmt::Debug for ChatFileGetReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatFileGetReply")
            .field("size", &self.size)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnershipTakeArgs {
    pub chat_id: String,
    /// The requester's cancellation key for this take (`ownership.take_cancel`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipTakeReply {
    pub markdown: String,
    pub epoch: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnershipTakeCancelArgs {
    pub chat_id: String,
    pub request_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipTakeCancelReply {
    pub cancelled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnershipGiveArgs {
    pub chat_id: String,
    pub markdown: String,
    pub epoch: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipGiveReply {
    pub accepted: bool,
    /// Why not. Absent from a host that gives no reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<crate::agent::handoff::GiveRefusal>,
}

/// The `ownership.request` Ask (`SPECs/server-mode-spec.md` §4.3–§4.5): the host asks the owning
/// desktop to hand a chat to `host_device_id`. The reply is `accepted: true` with the final note
/// and epoch, or `accepted: false` with a short reason.
#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct OwnershipRequestArgs {
    pub chat_id: String,
    pub host_device_id: String,
    pub requester: String,
    /// The host's ask deadline (unix milliseconds): the desktop refuses an expired request
    /// before writing ownership (the host self-heals on a late handoff on its next message).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// Why a desktop did not hand a chat over, for the reasons the host can tell its user something
/// useful about. The desktop's own text for each lives here too, so the two cannot drift.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum OwnershipRefusal {
    /// A handoff of this chat is already running there.
    Busy,
    /// Writer has no vault open.
    VaultNotOpen,
    /// No open window has a vault holding the chat.
    ChatNotOpen,
    NotOwner,
    Expired,
}

impl OwnershipRefusal {
    const ALL: [Self; 5] = [
        Self::Busy,
        Self::VaultNotOpen,
        Self::ChatNotOpen,
        Self::NotOwner,
        Self::Expired,
    ];

    pub fn text(self) -> &'static str {
        match self {
            Self::Busy => "a handoff is already in progress for this chat",
            Self::VaultNotOpen => "the vault is not open",
            Self::ChatNotOpen => "the chat is not open in this window",
            Self::NotOwner => crate::agent::handoff::NOT_OWNER,
            Self::Expired => "the ownership request expired",
        }
    }

    /// The refusal a handoff error text stands for, if it is one of these.
    pub fn of_text(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.text() == text)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct OwnershipRequestReply {
    pub accepted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub markdown: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The typed form of `reason` (absent from an older desktop, or for any other reason).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<OwnershipRefusal>,
}

/// The arguments handed to the feature control seam: plain JSON for the config/status commands,
/// a typed [`LoginArgs`] for the one secret-bearing command, a typed [`ConfigSet`] and a typed
/// [`GatewayFlowArgs`].
pub enum ControlArgs {
    Json(serde_json::Value),
    Login(LoginArgs),
    Config(ConfigSet),
    Flow(GatewayFlowArgs),
}

/// How a connection authenticates in its `Hello`: exactly one of a paired device token or a
/// one-time pairing code.
#[derive(Clone, PartialEq, Eq)]
pub enum HelloAuth<'a> {
    Token(&'a str),
    PairCode(&'a str),
}

impl std::fmt::Debug for HelloAuth<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Token(_) => f.write_str("Token(<redacted>)"),
            Self::PairCode(_) => f.write_str("PairCode(<redacted>)"),
        }
    }
}

/// The first frame a connection must send (`SPECs/server-mode-spec.md` §4.1–4.2).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Hello {
    pub v: u32,
    pub device_id: String,
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_code: Option<String>,
    /// Set by the desktop's persistent connection: only a persistent session answers host
    /// `Ask` frames, so on-demand one-shot calls never evict it as the `Ask` target (§4.3).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub persistent: bool,
    /// The ids this desktop had before its host name changed, newest first, at most
    /// [`MAX_REPLACED_IDS`]. A claim: only the device token proves one of them (§4.1).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced_ids: Vec<String>,
}

/// The most replaced ids a `Hello` carries and a device record keeps: the list on the desktop
/// grows with every rename, and the first frame has a small cap.
pub const MAX_REPLACED_IDS: usize = 16;

impl std::fmt::Debug for Hello {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Hello")
            .field("v", &self.v)
            .field("device_id", &self.device_id)
            .field("device_name", &self.device_name)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("pair_code", &self.pair_code.as_ref().map(|_| "<redacted>"))
            .field("persistent", &self.persistent)
            .field("replaced_ids", &self.replaced_ids.len())
            .finish()
    }
}

impl Hello {
    pub fn with_token(
        device_id: impl Into<String>,
        device_name: impl Into<String>,
        token: impl Into<String>,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            device_id: device_id.into(),
            device_name: device_name.into(),
            token: Some(token.into()),
            pair_code: None,
            persistent: false,
            replaced_ids: Vec::new(),
        }
    }

    pub fn with_pair_code(
        device_id: impl Into<String>,
        device_name: impl Into<String>,
        code: impl Into<String>,
    ) -> Self {
        Self {
            v: PROTOCOL_VERSION,
            device_id: device_id.into(),
            device_name: device_name.into(),
            token: None,
            pair_code: Some(code.into()),
            persistent: false,
            replaced_ids: Vec::new(),
        }
    }

    /// Mark this Hello as the desktop's persistent control session (the `Ask` target).
    pub fn persistent(mut self) -> Self {
        self.persistent = true;
        self
    }

    /// Name the ids this desktop had before (the newest [`MAX_REPLACED_IDS`]).
    pub fn replacing(mut self, ids: Vec<String>) -> Self {
        self.replaced_ids = ids;
        self.replaced_ids.truncate(MAX_REPLACED_IDS);
        self
    }

    /// The one credential set: both set, neither set or an empty value is refused as `invalid_args`.
    pub fn auth(&self) -> Result<HelloAuth<'_>, ControlError> {
        const BOTH: &str = "a Hello carries exactly one of token or pair_code";
        match (self.token.as_deref(), self.pair_code.as_deref()) {
            (Some(token), None) if !token.is_empty() => Ok(HelloAuth::Token(token)),
            (None, Some(code)) if !code.is_empty() => Ok(HelloAuth::PairCode(code)),
            _ => Err(ControlError::invalid_args(BOTH)),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Welcome {
    pub v: u32,
    pub host_id: String,
    pub host_name: String,
    pub host_version: String,
    /// The host's `deviceId` (`device.rs`'s uuid, §4.1), distinct from `host_id`.
    pub device_id: String,
    pub paired: bool,
}

/// The answer to a pairing `Hello`: the device token (returned once) and the host's `deviceId`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairIssued {
    pub token: String,
    pub device_id: String,
}

impl std::fmt::Debug for PairIssued {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PairIssued")
            .field("token", &"<redacted>")
            .field("device_id", &self.device_id)
            .finish()
    }
}

/// Which request a `Reply` answers. Both sides allocate `u64` ids independently, so `to` is the
/// discriminator: a desktop `Call` id 1 and a host `Ask` id 1 in flight never collide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReplyTo {
    Call,
    Ask,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Call {
    pub id: u64,
    pub cmd: String,
    #[serde(default = "empty_args")]
    pub args: rmpv::Value,
}

impl std::fmt::Debug for Call {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Call")
            .field("id", &self.id)
            .field("cmd", &self.cmd)
            .field("args", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub id: u64,
    pub to: ReplyTo,
    pub outcome: Result<rmpv::Value, ControlError>,
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let outcome = match &self.outcome {
            Ok(_) => "Ok(<redacted>)".to_string(),
            Err(error) => format!("Err({}, {:?})", error.code.as_str(), error.message),
        };
        f.debug_struct("Reply")
            .field("id", &self.id)
            .field("to", &self.to)
            .field("outcome", &outcome)
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ask {
    pub id: u64,
    pub cmd: String,
    #[serde(default = "empty_args")]
    pub args: rmpv::Value,
}

impl std::fmt::Debug for Ask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ask")
            .field("id", &self.id)
            .field("cmd", &self.cmd)
            .field("args", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscribe {
    pub id: u64,
    pub topic: String,
    #[serde(default = "empty_args")]
    pub args: rmpv::Value,
}

impl std::fmt::Debug for Subscribe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscribe")
            .field("id", &self.id)
            .field("topic", &self.topic)
            .field("args", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Subscribed {
    pub id: u64,
    pub snapshot: rmpv::Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    pub id: u64,
    pub seq: u64,
    pub event: rmpv::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unsubscribe {
    pub id: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ping {
    pub nonce: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pong {
    pub nonce: u64,
}

fn empty_args() -> rmpv::Value {
    rmpv::Value::Map(Vec::new())
}

/// One control frame, encoded as a named map with the `"frame"` tag first.
#[derive(Debug, Clone, PartialEq)]
pub enum ControlFrame {
    Hello(Hello),
    Welcome(Welcome),
    PairIssued(PairIssued),
    Call(Call),
    Reply(Reply),
    Ask(Ask),
    Subscribe(Subscribe),
    Subscribed(Subscribed),
    Event(Event),
    Unsubscribe(Unsubscribe),
    Ping(Ping),
    Pong(Pong),
}

impl ControlFrame {
    /// The wire `frame` tag (`snake_case`).
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Hello(_) => "hello",
            Self::Welcome(_) => "welcome",
            Self::PairIssued(_) => "pair_issued",
            Self::Call(_) => "call",
            Self::Reply(_) => "reply",
            Self::Ask(_) => "ask",
            Self::Subscribe(_) => "subscribe",
            Self::Subscribed(_) => "subscribed",
            Self::Event(_) => "event",
            Self::Unsubscribe(_) => "unsubscribe",
            Self::Ping(_) => "ping",
            Self::Pong(_) => "pong",
        }
    }

    fn to_value(&self) -> Result<rmpv::Value, String> {
        let (tag, body) = match self {
            Self::Hello(v) => ("hello", body_value(v)?),
            Self::Welcome(v) => ("welcome", body_value(v)?),
            Self::PairIssued(v) => ("pair_issued", body_value(v)?),
            Self::Call(v) => ("call", body_value(v)?),
            Self::Reply(v) => ("reply", body_value(v)?),
            Self::Ask(v) => ("ask", body_value(v)?),
            Self::Subscribe(v) => ("subscribe", body_value(v)?),
            Self::Subscribed(v) => ("subscribed", body_value(v)?),
            Self::Event(v) => ("event", body_value(v)?),
            Self::Unsubscribe(v) => ("unsubscribe", body_value(v)?),
            Self::Ping(v) => ("ping", body_value(v)?),
            Self::Pong(v) => ("pong", body_value(v)?),
        };
        let rmpv::Value::Map(mut entries) = body else {
            return Err("a control frame payload must be a named map".to_string());
        };
        entries.insert(
            0,
            (
                rmpv::Value::String("frame".into()),
                rmpv::Value::String(tag.into()),
            ),
        );
        Ok(rmpv::Value::Map(entries))
    }

    /// Decode one frame value. The `frame` tag is read and removed before the payload struct is
    /// decoded with `deny_unknown_fields`, so an unknown frame or an extra field is refused.
    pub fn from_value(value: rmpv::Value) -> Result<Self, String> {
        let rmpv::Value::Map(mut entries) = value else {
            return Err("expected a named map".to_string());
        };
        let mut tag: Option<String> = None;
        let mut rest = Vec::with_capacity(entries.len());
        for (key, value) in entries.drain(..) {
            let key = key
                .as_str()
                .ok_or_else(|| "frame field names must be strings".to_string())?;
            if key == "frame" {
                if tag.is_some() {
                    return Err("duplicate frame tag".to_string());
                }
                let name = value
                    .as_str()
                    .ok_or_else(|| "the frame tag must be a string".to_string())?;
                tag = Some(name.to_string());
            } else {
                rest.push((rmpv::Value::String(key.into()), value));
            }
        }
        let tag = tag.ok_or_else(|| "missing frame tag".to_string())?;
        let body = rmpv::Value::Map(rest);
        let frame = match tag.as_str() {
            "hello" => Self::Hello(decode_body(body)?),
            "welcome" => Self::Welcome(decode_body(body)?),
            "pair_issued" => Self::PairIssued(decode_body(body)?),
            "call" => Self::Call(decode_body(body)?),
            "reply" => Self::Reply(decode_body(body)?),
            "ask" => Self::Ask(decode_body(body)?),
            "subscribe" => Self::Subscribe(decode_body(body)?),
            "subscribed" => Self::Subscribed(decode_body(body)?),
            "event" => Self::Event(decode_body(body)?),
            "unsubscribe" => Self::Unsubscribe(decode_body(body)?),
            "ping" => Self::Ping(decode_body(body)?),
            "pong" => Self::Pong(decode_body(body)?),
            // never echo peer text (no unbounded or attacker-controlled message in a refusal)
            _ => return Err("unknown frame".to_string()),
        };
        Ok(frame)
    }
}

fn body_value<T: Serialize>(body: &T) -> Result<rmpv::Value, String> {
    let bytes = rmp_serde::to_vec_named(body).map_err(|e| e.to_string())?;
    let mut cursor = std::io::Cursor::new(bytes);
    rmpv::decode::read_value(&mut cursor).map_err(|_| "could not encode the frame".to_string())
}

fn decode_body<T: serde::de::DeserializeOwned>(body: rmpv::Value) -> Result<T, String> {
    let bytes = rmp_serde::to_vec_named(&body).map_err(|_| "malformed frame".to_string())?;
    rmp_serde::from_slice(&bytes).map_err(|e| {
        let text = e.to_string();
        if text.starts_with("unknown field") {
            "unknown field".to_string()
        } else {
            "malformed frame".to_string()
        }
    })
}

impl Serialize for ControlFrame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value()
            .map_err(serde::ser::Error::custom)?
            .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ControlFrame {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = rmpv::Value::deserialize(deserializer)?;
        ControlFrame::from_value(value).map_err(serde::de::Error::custom)
    }
}

/// One frame's bytes with its length prefix (no allocation cap: [`write_frame`] enforces the cap
/// through [`protocol::encode_frame_with`]).
pub fn encode_frame(frame: &ControlFrame) -> Result<Vec<u8>, ControlError> {
    encode_frame_with(frame, MAX_CONTROL_FRAME_BYTES)
}

pub fn encode_frame_with(frame: &ControlFrame, max: usize) -> Result<Vec<u8>, ControlError> {
    ipc_protocol::encode_frame_with(frame, max, "the frame is too large")
        .map_err(ControlError::from)
}

/// Decode a whole frame (length prefix + payload) from bytes, refusing an over-cap declared length
/// before allocating.
pub fn decode_frame_bytes(frame: &[u8], max: usize) -> Result<ControlFrame, ControlError> {
    if frame.len() < FRAME_HEADER_BYTES {
        return Err(ControlError::bad_request("malformed frame"));
    }
    let header: [u8; FRAME_HEADER_BYTES] = frame[..FRAME_HEADER_BYTES].try_into().expect("4 bytes");
    let len = ipc_protocol::declared_len_with(header, max, "the frame is too large")?;
    let payload = &frame[FRAME_HEADER_BYTES..];
    if payload.len() != len {
        return Err(ControlError::bad_request("malformed frame"));
    }
    decode_payload(payload)
}

fn decode_payload(payload: &[u8]) -> Result<ControlFrame, ControlError> {
    if payload.is_empty() {
        return Err(ControlError::bad_request("empty frame"));
    }
    let value = ipc_protocol::decode_value(payload)
        .map_err(|_| ControlError::bad_request("malformed frame"))?;
    ControlFrame::from_value(value).map_err(ControlError::bad_request)
}

/// One connection's frame reader. It owns what has arrived of the next frame, so a poll that is
/// dropped half way (another branch of a `select!` won) loses nothing and the next one goes on
/// where it stopped. Every loop that reads frames beside other work reads through one of these.
pub struct FrameReader<R> {
    reader: R,
    max: usize,
    header: [u8; FRAME_HEADER_BYTES],
    /// Allocated once the header is whole and its length is within `max`.
    payload: Option<Vec<u8>>,
    /// Bytes read of the part being filled (the header, then the payload).
    filled: usize,
    /// When the last whole frame arrived: what the idle limit counts from.
    last_frame: tokio::time::Instant,
}

impl<R: AsyncRead + Unpin> FrameReader<R> {
    pub fn new(reader: R, max: usize) -> Self {
        Self {
            reader,
            max,
            header: [0; FRAME_HEADER_BYTES],
            payload: None,
            filled: 0,
            last_frame: tokio::time::Instant::now(),
        }
    }

    /// The next frame; `Ok(None)` is a clean EOF between frames. A declared length over `max` is
    /// refused before the payload buffer is allocated, and a zero-length frame, a truncated frame
    /// or trailing garbage is a `bad_request`. Cancel-safe: `read` is, and every byte it returns
    /// is kept in `self` before the next await.
    pub async fn next(&mut self) -> Result<Option<ControlFrame>, ControlError> {
        if self.payload.is_none() {
            while self.filled < FRAME_HEADER_BYTES {
                let n = self
                    .reader
                    .read(&mut self.header[self.filled..])
                    .await
                    .map_err(|_| ControlError::bad_request("malformed frame"))?;
                if n == 0 {
                    return if self.filled == 0 {
                        Ok(None)
                    } else {
                        Err(ControlError::bad_request("malformed frame"))
                    };
                }
                self.filled += n;
            }
            let len =
                ipc_protocol::declared_len_with(self.header, self.max, "the frame is too large")?;
            if len == 0 {
                return Err(ControlError::bad_request("empty frame"));
            }
            self.payload = Some(vec![0; len]);
            self.filled = 0;
        }
        let payload = self.payload.as_mut().expect("allocated with the header");
        while self.filled < payload.len() {
            let n = self
                .reader
                .read(&mut payload[self.filled..])
                .await
                .map_err(|_| ControlError::bad_request("the frame is not a full frame"))?;
            if n == 0 {
                return Err(ControlError::bad_request("the frame is not a full frame"));
            }
            self.filled += n;
        }
        self.filled = 0;
        self.last_frame = tokio::time::Instant::now();
        let payload = self.payload.take().expect("filled above");
        decode_payload(&payload).map(Some)
    }

    /// [`Self::next`] under the connection's idle limit: `Err` when no whole frame has arrived
    /// for `idle`. The deadline counts from the last frame, not from this call, so the session's
    /// other work (events going out, pings) never extends it.
    pub async fn next_within(
        &mut self,
        idle: std::time::Duration,
    ) -> Result<Result<Option<ControlFrame>, ControlError>, tokio::time::error::Elapsed> {
        let deadline = self.last_frame + idle;
        tokio::time::timeout_at(deadline, self.next()).await
    }
}

/// Read one frame from a reader nothing else polls meanwhile (the first frame, a client that only
/// waits for its answer): [`FrameReader`] used once. A dropped call loses what it read.
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Option<ControlFrame>, ControlError> {
    FrameReader::new(reader, max).next().await
}

/// Bound any control operation (a frame write, a client call) by `timeout`: the one write/read
/// deadline helper shared by the client and the server.
pub async fn with_deadline<T>(
    timeout: std::time::Duration,
    fut: impl std::future::Future<Output = Result<T, ControlError>>,
) -> Result<T, ControlError> {
    match tokio::time::timeout(timeout, fut).await {
        Err(_) => Err(timed_out()),
        Ok(result) => result,
    }
}

pub(crate) fn timed_out() -> ControlError {
    ControlError::new(ControlErrorCode::Timeout, "the host did not answer in time")
}

/// Write one frame under `timeout`; the server uses this so a peer that stops reading cannot
/// hold its connection slot past the deadline.
pub async fn write_frame_within<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ControlFrame,
    timeout: std::time::Duration,
) -> bool {
    with_deadline(timeout, write_frame(writer, frame))
        .await
        .is_ok()
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ControlFrame,
) -> Result<(), ControlError> {
    write_frame_with(writer, frame, MAX_CONTROL_FRAME_BYTES).await
}

pub async fn write_frame_with<W: AsyncWrite + Unpin>(
    writer: &mut W,
    frame: &ControlFrame,
    max: usize,
) -> Result<(), ControlError> {
    write_bytes(writer, &encode_frame_with(frame, max)?).await
}

/// Write one encoded frame ([`encode_frame`]).
pub(super) async fn write_bytes<W: AsyncWrite + Unpin>(
    writer: &mut W,
    bytes: &[u8],
) -> Result<(), ControlError> {
    writer
        .write_all(bytes)
        .await
        .map_err(|_| ControlError::unavailable("the connection closed"))?;
    writer
        .flush()
        .await
        .map_err(|_| ControlError::unavailable("the connection closed"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc::protocol::ErrorCode;

    #[test]
    fn every_error_code_is_serialized_as_its_string() {
        let all = [
            ErrorCode::BadRequest,
            ErrorCode::Unauthorized,
            ErrorCode::UnsupportedVersion,
            ErrorCode::UnknownCommand,
            ErrorCode::FeatureOff,
            ErrorCode::VaultNotOpen,
            ErrorCode::InvalidArgs,
            ErrorCode::InvalidPath,
            ErrorCode::NotFound,
            ErrorCode::Timeout,
            ErrorCode::TooLarge,
            ErrorCode::Unavailable,
            ErrorCode::Internal,
            ErrorCode::Conflict,
        ];
        for code in all {
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(json, format!("\"{}\"", code.as_str()));
            assert_eq!(serde_json::from_str::<ErrorCode>(&json).unwrap(), code);
        }
        let shared = ControlError::from(IpcError::new(ErrorCode::NotFound, "not there"));
        assert_eq!(shared.code, ControlErrorCode::NotFound);
        assert_eq!(shared.message, "not there");
    }

    #[test]
    fn hello_carries_exactly_one_credential() {
        let token = Hello::with_token("d1", "Desk", "tok");
        assert_eq!(token.auth().unwrap(), HelloAuth::Token("tok"));
        let code = Hello::with_pair_code("d2", "Desk", "ABCD-EFGH");
        assert_eq!(code.auth().unwrap(), HelloAuth::PairCode("ABCD-EFGH"));
        let mut both = token.clone();
        both.pair_code = Some("x".into());
        assert_eq!(both.auth().unwrap_err().code, ControlErrorCode::InvalidArgs);
        let none = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: None,
            pair_code: None,
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(none.auth().unwrap_err().code, ControlErrorCode::InvalidArgs);
        let empty = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: Some(String::new()),
            pair_code: None,
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(
            empty.auth().unwrap_err().code,
            ControlErrorCode::InvalidArgs
        );
        let empty_code = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: None,
            pair_code: Some(String::new()),
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(
            empty_code.auth().unwrap_err().code,
            ControlErrorCode::InvalidArgs
        );
        // a present-but-empty field never combines with the other credential
        let empty_token_with_code = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: Some(String::new()),
            pair_code: Some("ABCD-EFGH".into()),
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(
            empty_token_with_code.auth().unwrap_err().code,
            ControlErrorCode::InvalidArgs
        );
        let token_with_empty_code = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: Some("tok".into()),
            pair_code: Some(String::new()),
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(
            token_with_empty_code.auth().unwrap_err().code,
            ControlErrorCode::InvalidArgs
        );
        let both_empty = Hello {
            v: 1,
            device_id: "d".into(),
            device_name: "n".into(),
            token: Some(String::new()),
            pair_code: Some(String::new()),
            persistent: false,
            replaced_ids: Vec::new(),
        };
        assert_eq!(
            both_empty.auth().unwrap_err().code,
            ControlErrorCode::InvalidArgs
        );
    }

    #[test]
    fn debug_output_redacts_credentials_and_arguments() {
        let sentinel = "sentinel-Zq93-secret";
        let hello_token = Hello::with_token("d", "Desk", sentinel);
        let debug = format!("{hello_token:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let hello_code = Hello::with_pair_code("d", "Desk", sentinel);
        let debug = format!("{hello_code:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        let auth = hello_token.auth().unwrap();
        assert!(!format!("{auth:?}").contains(sentinel));
        let issued = PairIssued {
            token: sentinel.into(),
            device_id: "host".into(),
        };
        let debug = format!("{issued:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let call = Call {
            id: 1,
            cmd: "host.info".into(),
            args: rmpv::Value::String(sentinel.into()),
        };
        let debug = format!("{call:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let ask = Ask {
            id: 2,
            cmd: "ownership.request".into(),
            args: rmpv::Value::String(sentinel.into()),
        };
        let debug = format!("{ask:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let ok_reply = Reply {
            id: 1,
            to: ReplyTo::Call,
            outcome: Ok(rmpv::Value::String(sentinel.into())),
        };
        let debug = format!("{ok_reply:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
        let err_reply = Reply {
            id: 1,
            to: ReplyTo::Call,
            outcome: Err(ControlError::unauthorized()),
        };
        let debug = format!("{err_reply:?}");
        assert!(debug.contains("unauthorized"), "{debug}");
        assert!(!debug.contains(sentinel), "{debug}");
        let sub = Subscribe {
            id: 3,
            topic: "follow".into(),
            args: rmpv::Value::String(sentinel.into()),
        };
        let debug = format!("{sub:?}");
        assert!(!debug.contains(sentinel), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    #[test]
    fn frames_round_trip_through_named_maps() {
        let frames = vec![
            ControlFrame::Hello(Hello::with_token("d", "Desk", "tok")),
            ControlFrame::Welcome(Welcome {
                v: 1,
                host_id: "h".into(),
                host_name: "Host".into(),
                host_version: "0.16.0".into(),
                device_id: "host-device".into(),
                paired: true,
            }),
            ControlFrame::PairIssued(PairIssued {
                token: "t".into(),
                device_id: "host-device".into(),
            }),
            ControlFrame::Call(Call {
                id: 7,
                cmd: "host.info".into(),
                args: rmpv::Value::Map(vec![]),
            }),
            ControlFrame::Reply(Reply {
                id: 7,
                to: ReplyTo::Call,
                outcome: Ok(rmpv::Value::String("ok".into())),
            }),
            ControlFrame::Reply(Reply {
                id: 1,
                to: ReplyTo::Ask,
                outcome: Err(ControlError::new(ControlErrorCode::Conflict, "epoch")),
            }),
            ControlFrame::Ask(Ask {
                id: 1,
                cmd: "ownership.request".into(),
                args: rmpv::Value::Map(vec![]),
            }),
            ControlFrame::Subscribe(Subscribe {
                id: 9,
                topic: "follow".into(),
                args: rmpv::Value::Map(vec![]),
            }),
            ControlFrame::Subscribed(Subscribed {
                id: 9,
                snapshot: rmpv::Value::Nil,
            }),
            ControlFrame::Event(Event {
                id: 9,
                seq: 3,
                event: rmpv::Value::Map(vec![]),
            }),
            ControlFrame::Unsubscribe(Unsubscribe { id: 9 }),
            ControlFrame::Ping(Ping { nonce: 42 }),
            ControlFrame::Pong(Pong { nonce: 42 }),
        ];
        for frame in frames {
            let bytes = rmp_serde::to_vec_named(&frame).unwrap();
            let value = rmpv::decode::read_value(&mut &bytes[..]).unwrap();
            let rmpv::Value::Map(entries) = &value else {
                panic!("frame is not a map");
            };
            assert_eq!(entries[0].0.as_str(), Some("frame"));
            assert_eq!(entries[0].1.as_str(), Some(frame.tag()));
            let back: ControlFrame = rmp_serde::from_slice(&bytes).unwrap();
            assert_eq!(back, frame);
            assert!(encode_frame(&frame).unwrap().len() > 4);
            let framed = encode_frame(&frame).unwrap();
            let decoded = decode_frame_bytes(&framed, MAX_CONTROL_FRAME_BYTES).unwrap();
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn frames_refuse_unknown_fields_tags_and_wrong_shapes() {
        let hello = Hello::with_token("d", "Desk", "tok");
        let value = ControlFrame::Hello(hello).to_value().unwrap();
        let rmpv::Value::Map(mut entries) = value else {
            unreachable!()
        };
        entries.push((
            rmpv::Value::String("extra".into()),
            rmpv::Value::Boolean(true),
        ));
        let err = ControlFrame::from_value(rmpv::Value::Map(entries)).unwrap_err();
        assert!(err.contains("unknown field"), "{err}");
        let unknown = rmpv::Value::Map(vec![(
            rmpv::Value::String("frame".into()),
            rmpv::Value::String("bogus".into()),
        )]);
        assert!(ControlFrame::from_value(unknown)
            .unwrap_err()
            .contains("unknown frame"));
        let missing = rmpv::Value::Map(vec![(
            rmpv::Value::String("id".into()),
            rmpv::Value::Integer(1.into()),
        )]);
        assert!(ControlFrame::from_value(missing)
            .unwrap_err()
            .contains("missing frame"));
        // positional arrays are refused, not accepted as structs
        assert!(ControlFrame::from_value(rmpv::Value::Array(vec![])).is_err());
        // a Call with an extra field
        let call = ControlFrame::Call(Call {
            id: 1,
            cmd: "host.info".into(),
            args: rmpv::Value::Nil,
        });
        let rmpv::Value::Map(mut entries) = call.to_value().unwrap() else {
            unreachable!()
        };
        entries.push((rmpv::Value::String("nope".into()), rmpv::Value::Nil));
        assert!(ControlFrame::from_value(rmpv::Value::Map(entries)).is_err());
    }

    #[test]
    fn answered_is_local_only_and_decodes_false_over_json_and_msgpack() {
        let host = ControlError::unavailable("too many calls are running").answered();
        assert!(host.answered);
        let json = serde_json::to_value(&host).unwrap();
        assert!(json.get("answered").is_none(), "{json}");
        assert_eq!(json.as_object().unwrap().len(), 2);
        let from_json: ControlError = serde_json::from_value(json).unwrap();
        assert!(!from_json.answered);
        assert_eq!(from_json.code, ControlErrorCode::Unavailable);
        assert_eq!(from_json.message, host.message);

        let reply = ControlFrame::Reply(Reply {
            id: 7,
            to: ReplyTo::Call,
            outcome: Err(host),
        });
        let bytes = rmp_serde::to_vec_named(&reply).unwrap();
        let raw = rmpv::decode::read_value(&mut &bytes[..]).unwrap();
        assert!(
            !format!("{raw:?}").contains("answered"),
            "the wire carries no answered field: {raw:?}"
        );
        let back: ControlFrame = rmp_serde::from_slice(&bytes).unwrap();
        let ControlFrame::Reply(Reply {
            outcome: Err(error),
            ..
        }) = back
        else {
            panic!("a Reply frame decoded as something else");
        };
        assert!(!error.answered);
        assert_eq!(error.code, ControlErrorCode::Unavailable);
    }

    #[test]
    fn the_git_arguments_survive_the_wire() {
        use crate::ipc::protocol::{from_wire, to_wire};
        for auth in [GitAuth::Token, GitAuth::DeployKey, GitAuth::MountedKey] {
            let setup = GitSetupArgs {
                auth: Some(auth),
                host_keys: vec!["SHA256:x".into()],
                ..Default::default()
            };
            assert!(from_wire::<GitSetupArgs>(to_wire(&setup).unwrap()) == Ok(setup));
        }
        for key in [GitKeySource::Made, GitKeySource::Mounted] {
            let prepare = GitSshPrepareArgs {
                url: "git@forge.test:a/b.git".into(),
                key,
                new_key: true,
            };
            assert!(from_wire::<GitSshPrepareArgs>(to_wire(&prepare).unwrap()) == Ok(prepare));
        }
        // a server from before SSH refuses a field it does not know: a token's setup has none
        let plain = GitSetupArgs {
            url: Some("https://forge.test/a/b.git".into()),
            token_for_url: true,
            ..Default::default()
        };
        let json = serde_json::to_value(&plain).unwrap();
        let fields: Vec<&String> = json.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["url", "tokenForUrl"]);
    }

    #[test]
    fn reply_outcome_encodes_ok_and_err_as_named_maps() {
        let frame = ControlFrame::Call(Call {
            id: 1,
            cmd: "c".into(),
            args: rmpv::Value::Map(vec![]),
        });
        let bytes = rmp_serde::to_vec_named(&frame).unwrap();
        assert!(!bytes.is_empty());
        let reply = ControlFrame::Reply(Reply {
            id: 1,
            to: ReplyTo::Call,
            outcome: Err(ControlError::unknown_command()),
        });
        let value = reply.to_value().unwrap();
        let rmpv::Value::Map(entries) = value else {
            unreachable!()
        };
        let outcome = entries
            .iter()
            .find(|(k, _)| k.as_str() == Some("outcome"))
            .map(|(_, v)| v)
            .unwrap();
        let rmpv::Value::Map(map) = outcome else {
            panic!("outcome is not a map: {outcome:?}");
        };
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].0.as_str(), Some("Err"));
        let back: ControlFrame =
            rmp_serde::from_slice(&rmp_serde::to_vec_named(&reply).unwrap()).unwrap();
        assert_eq!(back, reply);
    }

    #[test]
    fn read_frame_check_cases() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            // clean EOF
            let mut empty: &[u8] = &[];
            assert!(read_frame(&mut empty, MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap()
                .is_none());
            // oversize declared length refused before allocation (header only)
            let mut big = Vec::new();
            big.extend_from_slice(&((MAX_CONTROL_FRAME_BYTES + 1) as u32).to_le_bytes());
            let err = read_frame(&mut &big[..], MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap_err();
            assert_eq!(err.code, ControlErrorCode::TooLarge);
            assert_eq!(err.message, "the frame is too large");
            // zero-length frame
            let mut zero = vec![0u8; 4];
            zero.extend_from_slice(b"");
            let err = read_frame(&mut &zero[..], MAX_CONTROL_FRAME_BYTES)
                .await
                .unwrap_err();
            assert_eq!(err.code, ControlErrorCode::BadRequest);
            // truncated header and truncated payload
            let mut partial = vec![1u8, 0];
            assert!(read_frame(&mut &partial[..], 1024).await.is_err());
            partial.extend_from_slice(&[0, 0]);
            assert!(read_frame(&mut &partial[..], 1024).await.is_err());
            let frame = ControlFrame::Ping(Ping { nonce: 5 });
            let bytes = encode_frame(&frame).unwrap();
            let cut = bytes[..bytes.len() - 1].to_vec();
            let err = read_frame(&mut &cut[..], 1024).await.unwrap_err();
            assert_eq!(err.code, ControlErrorCode::BadRequest);
            // trailing garbage inside the payload
            let mut trailing = bytes.clone();
            trailing.push(0x00);
            let len = (trailing.len() - 4) as u32;
            trailing[..4].copy_from_slice(&len.to_le_bytes());
            let err = read_frame(&mut &trailing[..], 1024).await.unwrap_err();
            assert_eq!(err.code, ControlErrorCode::BadRequest);
            // good frame
            let got = read_frame(&mut &bytes[..], 1024).await.unwrap().unwrap();
            assert_eq!(got, frame);
        });
    }

    #[test]
    fn async_framing_round_trips_over_a_duplex_and_enforces_its_cap() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (mut a, mut b) = tokio::io::duplex(4096);
            let frames = [
                ControlFrame::Ping(Ping { nonce: 1 }),
                ControlFrame::Call(Call {
                    id: 2,
                    cmd: "x".into(),
                    args: rmpv::Value::String("y".into()),
                }),
            ];
            let to_write = frames.clone();
            let writer = tokio::spawn(async move {
                for frame in &to_write {
                    write_frame(&mut a, frame).await.unwrap();
                }
            });
            for expected in &frames {
                let got = read_frame(&mut b, MAX_CONTROL_FRAME_BYTES)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&got, expected);
            }
            writer.await.unwrap();
            // writing over a tiny cap is refused with too_large
            let (mut a, _b) = tokio::io::duplex(64);
            let err = write_frame_with(&mut a, &frames[0], 2).await.unwrap_err();
            assert_eq!(err.code, ControlErrorCode::TooLarge);
            assert_eq!(err.message, "the frame is too large");
        });
    }

    #[test]
    fn secret_wire_hides_its_value() {
        let secret = SecretWire::new("sentinel-Zq93");
        assert!(format!("{secret:?}").contains("<redacted>"));
        assert!(!format!("{secret:?}").contains("sentinel"));
        let json = serde_json::to_string(&secret).unwrap();
        assert_eq!(json, "\"sentinel-Zq93\"");
        let back: SecretWire = serde_json::from_str(&json).unwrap();
        assert_eq!(back.expose(), "sentinel-Zq93");
    }

    #[test]
    fn a_half_read_frame_survives_a_competing_select_branch() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (mut a, b) = tokio::io::duplex(4096);
            let mut reader = FrameReader::new(b, 1024);
            let frame = ControlFrame::Ping(Ping { nonce: 5 });
            let bytes = encode_frame(&frame).unwrap();
            // cut inside the header, then inside the payload: the read is polled first and takes
            // what is there, then the other branch wins
            let mut sent = 0;
            for cut in [2, bytes.len() / 2] {
                a.write_all(&bytes[sent..cut]).await.unwrap();
                sent = cut;
                tokio::select! {
                    biased;
                    got = reader.next() => panic!("only a part was written: {got:?}"),
                    _ = tokio::task::yield_now() => {}
                }
            }
            a.write_all(&bytes[sent..]).await.unwrap();
            let got = reader.next_within(std::time::Duration::from_secs(1)).await;
            assert!(
                matches!(&got, Ok(Ok(Some(f))) if *f == frame),
                "the frame was corrupted: {got:?}"
            );
            // the idle limit counts from the last frame, however often the wait is started again
            let idle = std::time::Duration::from_millis(120);
            let mut waits = 0;
            loop {
                tokio::select! {
                    got = reader.next_within(idle) => {
                        assert!(got.is_err(), "nothing was sent: {got:?}");
                        break;
                    }
                    _ = tokio::time::sleep(std::time::Duration::from_millis(40)) => waits += 1,
                }
                assert!(waits < 20, "the idle limit started again with every wait");
            }
        });
    }
}

#[cfg(test)]
mod may_be_done_tests {
    use super::{ControlError, ControlErrorCode as Code};

    /// The one rule and its wider form differ in the host's own `internal` alone.
    #[test]
    fn a_call_in_steps_may_be_half_done_when_the_host_failed_in_it() {
        let error = |code| ControlError::new(code, "why");
        let said = |e: ControlError| (e.may_be_done(), e.may_be_half_done());
        for code in [Code::Internal, Code::Timeout, Code::Unavailable] {
            assert_eq!(said(error(code)), (true, true), "{code:?}: no answer came");
            assert_eq!(
                said(error(code).unsent()),
                (false, false),
                "{code:?}: never left"
            );
        }
        assert_eq!(said(error(Code::Timeout).answered()), (true, true));
        assert_eq!(said(error(Code::Internal).answered()), (false, true));
        assert_eq!(said(error(Code::Conflict).answered()), (false, false));
    }
}
