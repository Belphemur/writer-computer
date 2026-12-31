//! Chat history as hidden markdown notes (ADR 2026-11-17 "store agent chats as markdown notes in
//! a hidden chats folder"; spec `SPECs/native-agent-spec.md` section 9). Tauri-free: the Tauri
//! commands in `commands/agent_chats.rs` are thin wrappers.
//!
//! Layout. A chat lives at `<project>/.chats/YYYY-MM-DD-HHmm-<slug>-<id8>.md`, or at
//! `<vault>/.writer/chats/...` when it has no project. Both are hidden folders, so the vault
//! index (`index::paths::is_indexable_rel`), the watcher, the sidebar, Quick Open and `rg` never
//! see them. Identity is the frontmatter `writer-chat-id`, never the file name.
//!
//! Note format (the TypeScript mirror is `features/agent/web/lib/chat-note.ts`; both read the golden notes
//! in `tests/fixtures/agent-chat-notes/`):
//!
//! ```text
//! ---
//! writer-chat-id: <uuid>            # also the CLI session id on the first spawn
//! writer-chat-title: Plan the review
//! ...
//! ---
//!
//! ## user · 2026-11-17 09:12        # header time is UTC, for humans; exact time is in writer:msg
//! <!-- writer:msg {"id":"m1","at":1796000000000} -->
//!
//! message text, markdown
//!
//! > context: [[Plan]], #client
//!
//! ## assistant · 2026-11-17 09:13
//! <!-- writer:msg {"id":"m2","at":1796000060000,"reason":"completed"} -->
//!
//! answer text
//!
//! <!-- writer:tools [{"id":"toolu_1","tool":"Bash","input":{"command":"ls"},"outcome":"ok"}] -->
//! <!-- writer:changes {"turnId":"t1","files":[{"path":"a.md","status":"modified","added":3,"removed":1}]} -->
//! ```
//!
//! A `writer:tools` entry is kept as the JSON it is; the web writes `"foreign": true` on a call of
//! another server's tool named like Writer's (ADR 2026-12-15).
//! `writer:changes` (optional, assistant messages, always last) is the "Changes" card's compact
//! summary: paths, status and +/- counts, never file contents. Notes without it are unchanged.
//! `<!-- writer:session-changes {"files":[...]} -->` (optional, before the first message, after
//! `writer:trimmed`) is the same kind of list for the whole chat (the row above the composer);
//! `bound_note` keeps it when it trims.
//!
//! A message line that would read as structure (`## user ·`, `## assistant ·`, `> context:`,
//! `<!-- writer:`) is stored with a leading U+200B and unescaped on read, so splitting the file on
//! section headers never needs a Markdown parser.
//!
//! Writes go through one lock and one atomic write (`vault_ops::write_text`). Frontmatter edits
//! of an existing note use the byte-minimal patcher (`index::patch`), so properties the user added
//! (and their comments, order and quoting) survive every write. The note is bounded
//! ([`MAX_NOTE_BYTES`]): the oldest messages are dropped first and counted in a
//! `writer:trimmed` marker. Nothing here logs note content.

use super::events::{
    ChatSummary, FileChangeSummary, TitleSource, TurnChangesSummary, TurnFinishReason,
};
use super::vault_identity;
use crate::index::patch::{self, NoteProperty, PatchError};
use crate::open_folder::Folder;
use crate::told_once::ToldOnce;
use crate::vault_ops::{self, VaultOpError};
use parking_lot::Mutex;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

// The hidden folders (a project's `.chats`, the vault's `.writer/chats`) are `code_files`'s, the
// visibility seam that also lets the index read them.
pub use crate::code_files::{PROJECT_CHATS_DIR, VAULT_CHATS_DIR};
/// A chat note never grows past this; older messages are dropped first.
pub const MAX_NOTE_BYTES: usize = 1024 * 1024;
/// Reading a note for `load` is refused above this (a hand-edited or foreign file).
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// `list` reads only this much of each note (frontmatter is far smaller).
const HEAD_BYTES: usize = 32 * 1024;
/// Default replay budget when a CLI session is gone (spec: at most 8,000 estimated tokens).
pub const DEFAULT_REPLAY_TOKENS: usize = 8_000;
const MAX_TITLE_CHARS: usize = 200;
const MAX_WALK_DIRS: usize = 100_000;
const MAX_WALK_DEPTH: usize = 16;

/// Zero-width space used to escape structural lines inside a message.
pub const ESCAPE: char = '\u{200B}';

pub const K_ID: &str = "writer-chat-id";
pub const K_TITLE: &str = "writer-chat-title";
pub const K_RENAMED: &str = "writer-chat-renamed";
/// Set once an automatic title was applied (`ChatAction::AutoTitle`); a save keeps the title then.
pub const K_TITLE_AUTO: &str = "writer-chat-title-auto";
pub const K_BACKEND: &str = "writer-chat-backend";
pub const K_SESSION: &str = "writer-chat-session-id";
pub const K_PROJECT: &str = "writer-chat-project";
pub const K_PROJECT_PATH: &str = "writer-chat-project-path";
pub const K_CLI_VERSION: &str = "writer-chat-cli-version";
pub const K_MODEL: &str = "writer-chat-model";
pub const K_CREATED: &str = "writer-chat-created";
pub const K_UPDATED: &str = "writer-chat-updated";
pub const K_TURNS: &str = "writer-chat-turns";
pub const K_PINNED: &str = "writer-chat-pinned";
pub const K_ARCHIVED_AT: &str = "writer-chat-archived-at";
pub const K_USAGE: &str = "writer-chat-usage";
pub const K_PREVIEW: &str = "writer-chat-preview";
/// Ownership (spec `SPECs/server-mode-spec.md` 3.1): the device id of the one writer, the fencing
/// epoch (>= 1) and when it acquired the chat (UTC ms). Only `claim_if_unowned` and `handoff`
/// write them.
pub const K_OWNER: &str = "writer-chat-owner";
pub const K_OWNER_EPOCH: &str = "writer-chat-owner-epoch";
pub const K_OWNER_AT: &str = "writer-chat-owner-at";
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatHandoffFile {
    device_id_chars: usize,
    from_name_chars: usize,
    reason_chars: usize,
    summary_chars: usize,
    fields: Vec<String>,
    replay_intro: String,
}

/// The shared handoff-comment rules: `shared/agent-chat-handoff.json` (twin `chat-note.ts`).
fn handoff_file() -> &'static ChatHandoffFile {
    static FILE: OnceLock<ChatHandoffFile> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/agent-chat-handoff.json"))
            .expect("shared/agent-chat-handoff.json is valid")
    })
}

/// The device-id cap on the untrusted `from`/`to` of a handoff comment.
pub fn max_handoff_device_id_chars() -> usize {
    handoff_file().device_id_chars
}

/// The display-only name a handoff comment may carry (an oversized name is omitted).
pub fn max_handoff_from_name_chars() -> usize {
    handoff_file().from_name_chars
}

/// The untrusted `reason` of a handoff comment is cut to this many characters.
pub fn max_handoff_reason_chars() -> usize {
    handoff_file().reason_chars
}

/// The cap on the handoff summary (and the branch summary it comes from).
pub fn max_handoff_summary_chars() -> usize {
    handoff_file().summary_chars
}

/// The canonical field order of the handoff comment JSON (shared with `chat-note.ts`).
pub fn handoff_field_order() -> &'static [String] {
    &handoff_file().fields
}
/// The parent's chat id of a branched chat (its identity; the link below is its mirror).
pub const K_PARENT: &str = "writer-chat-parent";
/// The message a chat branched after; absent: the end of the parent.
pub const K_BRANCH_MESSAGE: &str = "writer-chat-branch-message";
pub const K_BRANCHED_AT: &str = "writer-chat-branched-at";
/// The wiki-link property that shows the relationship to the graph and backlinks: the parent's
/// file name, `"[[<name>]]"`. Not a `writer-chat-*` key, so the pane never writes it: `save`
/// ([`with_parent_link`]) sets it from `writer-chat-parent` and the rename (`relocate`, through `Writes::rename`)
/// keeps it in step. Rust is its only writer.
pub const PROP_BRANCHED_FROM: &str = "branched-from";

/// Properties only the chat actions (rename, pin, archive) own once the note exists: a save never
/// overwrites them, so a stale pane cannot undo a rename or a pin made from the history list.
const ACTION_OWNED: [&str; 5] = [K_RENAMED, K_TITLE_AUTO, K_PINNED, K_ARCHIVED_AT, K_TITLE];

/// How every [`cannot_tell`] error starts, and all of it that may be logged or shown.
pub const VAULT_UNREADABLE: &str = "the vault could not be read";

#[derive(Debug, Clone, thiserror::Error)]
pub enum ChatStoreError {
    #[error("{0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("{0}")]
    Io(String),
    #[error("ownership changed (owner {}, epoch {})", owner.as_deref().unwrap_or("none"), epoch.map_or("none".to_string(), |e| e.to_string()))]
    OwnershipChanged {
        owner: Option<String>,
        epoch: Option<u32>,
    },
}

impl ChatStoreError {
    /// Why a save failed, in words fit for a log line or a chat: never a path, a title or text of
    /// the note. The store keeps only the text of an io error, so its `(os error N)` is the kind.
    pub fn save_reason(&self) -> &'static str {
        match self {
            ChatStoreError::Io(m) if m.starts_with(VAULT_UNREADABLE) => VAULT_UNREADABLE,
            ChatStoreError::Io(m) if m.contains("(os error 28)") => "no space left",
            ChatStoreError::Io(m) if m.contains("(os error 30)") => "the disk is read-only",
            ChatStoreError::Io(m) if m.contains("(os error 13)") => "no permission to write",
            ChatStoreError::Io(_) => "the chat note could not be written",
            ChatStoreError::NotFound(_) => "the chat note is missing",
            ChatStoreError::Invalid(_) => "the chat note could not be read",
            ChatStoreError::OwnershipChanged { .. } => "another device owns the chat",
        }
    }
}

impl From<std::io::Error> for ChatStoreError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            ChatStoreError::NotFound(e.to_string())
        } else {
            ChatStoreError::Io(e.to_string())
        }
    }
}

impl From<VaultOpError> for ChatStoreError {
    fn from(e: VaultOpError) -> Self {
        match e {
            VaultOpError::NotFound(m) => ChatStoreError::NotFound(m),
            VaultOpError::Invalid(m) => ChatStoreError::Invalid(m),
            other => ChatStoreError::Io(other.to_string()),
        }
    }
}

impl From<PatchError> for ChatStoreError {
    fn from(e: PatchError) -> Self {
        ChatStoreError::Invalid(e.to_string())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatErrorsFile {
    ownership_refused: String,
    handoff_in_progress: String,
    not_found: String,
}

/// The stable refusal text the pane matches when a note on disk is owned by another device
/// (spec 3.1). One shared source: `shared/agent-chat-errors.json`.
pub fn ownership_refused_message() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| chat_errors().ownership_refused.clone())
}

/// What a start or a send is refused with while the chat is being handed to a server: the pane
/// matches it and gives the message back. One shared source: `shared/agent-chat-errors.json`.
pub fn handoff_in_progress_message() -> &'static str {
    &chat_errors().handoff_in_progress
}

/// The shared error text for a chat note that no longer exists on disk (deleted elsewhere or
/// lost in a sync): never reported as an ownership handoff (spec 3.1). One source:
/// `shared/agent-chat-errors.json`, twin `chatErrors.notFound`.
pub fn chat_missing_message() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| chat_errors().not_found.clone())
}

fn chat_errors() -> &'static ChatErrorsFile {
    static FILE: OnceLock<ChatErrorsFile> = OnceLock::new();
    FILE.get_or_init(|| {
        serde_json::from_str(include_str!("../../../shared/agent-chat-errors.json"))
            .expect("shared/agent-chat-errors.json is valid")
    })
}

type Result<T> = std::result::Result<T, ChatStoreError>;

// ---------------------------------------------------------------------------------------------
// Parsed note

/// The frontmatter of a chat note. Field names are the wire names of the golden
/// `*.parsed.json` files, shared with `chat-note.ts`.
#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatMeta {
    pub chat_id: String,
    pub title: String,
    pub title_renamed: bool,
    /// An automatic title was applied (see [`ChatMeta::title_source`]).
    pub title_auto: bool,
    pub backend: Option<String>,
    pub session_id: Option<String>,
    pub project: Option<String>,
    pub project_path: Option<String>,
    pub cli_version: Option<String>,
    pub model: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub turns: u32,
    pub pinned: bool,
    pub archived_at: Option<i64>,
    /// Free-form usage record: opaque to the bindings.
    #[specta(type = Option<specta_typescript::Unknown>)]
    pub usage: Option<Value>,
    pub preview: Option<String>,
    /// A branched chat: its parent's chat id, the message it branched after (`None`: the end of
    /// the parent) and when. Absent in the wire JSON of a chat that was not branched.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branched_at: Option<i64>,
    /// Ownership (`writer-chat-owner`/`-owner-epoch`/`-owner-at`); absent on a legacy note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_at: Option<i64>,
}

/// The complete ownership-key shape (spec 3.1): an owned note has both owner and epoch
/// (`owner-at` is optional on older notes); a legacy note has none of the three. A lone owner,
/// epoch or `-owner-at` is malformed.
fn ownership_shape_ok(meta: &ChatMeta) -> bool {
    (meta.owner.is_some() && meta.owner_epoch.is_some())
        || (meta.owner.is_none() && meta.owner_epoch.is_none() && meta.owner_at.is_none())
}

/// Whether `device` may write a note with `meta` (spec 3.1): a legacy note (no owner) is writable
/// by any device; an owned note only by its owner. The one device-owner rule every write entry
/// point calls.
/// A device id is no identity unless it is a clean one-line id (see [`valid_owner_id`]): an
/// empty, whitespace-carrying or malformed id is refused wherever a device is supplied.
fn blank_device_id(device: Option<&str>) -> bool {
    device.is_some_and(|d| !valid_owner_id(d))
}

pub fn owner_allows(meta: &ChatMeta, device: Option<&str>) -> Result<()> {
    if !ownership_shape_ok(meta) {
        return Err(ownership_changed(meta));
    }
    // an empty/whitespace device id is no identity: never write a legacy note under it
    if blank_device_id(device) {
        return Err(ownership_changed(meta));
    }
    match meta.owner.as_deref() {
        None => Ok(()),
        Some(owner)
            if device == Some(owner)
                || device.is_some_and(|d| crate::device::is_own_replaced_id(d, owner)) =>
        {
            Ok(())
        }
        Some(_) => Err(ownership_changed(meta)),
    }
}

/// Refuse a host writer whose device does not own the note on disk (`owner_allows`): a missing
/// note is allowed (a new chat starts from the unowned expectation path); a malformed or half-owned
/// note and a foreign-owned note are refused with `OwnershipChanged`.
pub fn check_device_owner(root: &Path, chat_id: &str, device: Option<&str>) -> Result<()> {
    if blank_device_id(device) {
        return Err(ChatStoreError::OwnershipChanged {
            owner: None,
            epoch: None,
        });
    }
    let Some(abs) = find(root, chat_id)? else {
        return Ok(());
    };
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    owner_allows(&meta, device)
}

impl ChatMeta {
    /// Who chose the title: the user (a rename always wins), an automatic title, or nobody yet
    /// (the first message cut to 60 characters). Derived from the two flags so a note written
    /// before automatic titles reads as `none` or `user`.
    pub fn title_source(&self) -> TitleSource {
        if self.title_renamed {
            TitleSource::User
        } else if self.title_auto {
            TitleSource::Auto
        } else {
            TitleSource::None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

/// One message of the transcript.
/// One quoted selection of a user message (its `writer:msg` comment's `selections`): what was
/// sent, so a reopened chat renders the same blockquote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionQuote {
    pub path: String,
    pub from: u32,
    pub to: u32,
    pub text: String,
}

/// A branch summary a user message carried (its `writer:msg` comment's `summaries`): the summary of
/// the parent chat the new chat started from. Kept for the replay, so a resumed branched chat
/// still knows where it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryQuote {
    pub chat_id: String,
    pub title: String,
    pub text: String,
    /// The text is a replay of the parent, not a summary the agent wrote.
    pub replay: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Turn {
    pub role: Role,
    pub id: String,
    pub at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Vault-relative paths of the images attached to a user message (`images` of its
    /// `writer:msg` comment); their `![[...]]` embed lines are not part of `text`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub images: Option<Vec<String>>,
    /// A user message sent into the running turn (`"steer":true` in its `writer:msg` comment; a
    /// note without the mark reads as `false`, an older Writer ignores it).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub steer: bool,
    /// A user message the backend never took (`"unsent":true` in its `writer:msg` comment, written
    /// when it was sent and cleared once the backend had it; a note without the mark reads as
    /// delivered, an older Writer ignores it). The replay seed leaves it out.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unsent: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(type = Option<specta_typescript::Unknown>)]
    pub tools: Option<Value>,
    /// The turn's `TurnChangesSummary` (paths and counts, never contents), assistant only.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[specta(type = Option<specta_typescript::Unknown>)]
    pub changes: Option<Value>,
    /// The branch summaries of a user message (the pane reads them from the note itself).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    #[specta(skip)]
    pub summaries: Vec<SummaryQuote>,
    /// The quoted selections of a user message (its `writer:msg` comment's `selections`).
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    #[specta(skip)]
    pub selections: Vec<SelectionQuote>,
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ParsedBody {
    /// Messages dropped by the size bound (`<!-- writer:trimmed {"messages":N} -->`).
    pub trimmed: u32,
    pub turns: Vec<Turn>,
    /// The trailing handoff comment (`<!-- writer:handoff {...} -->`), when the note carries one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handoff: Option<HandoffComment>,
}

/// Where a handoff comment came from: the owner's agent summary or the capped replay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum HandoffSource {
    Agent,
    Replay,
}

/// The one-shot handoff comment stored at the end of a chat note's body (spec 3.3 step 4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HandoffComment {
    pub from: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_name: Option<String>,
    pub to: String,
    #[serde(deserialize_with = "deserialize_whole_u32")]
    pub epoch: u32,
    #[serde(deserialize_with = "deserialize_date_ms")]
    pub at: i64,
    pub source: HandoffSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub summary: String,
}

impl HandoffComment {
    /// The comment line as stored: one line of JSON inside the HTML comment, escaped like the
    /// formatter's other comments (`<`/`>` as unicode escapes, so `-->` cannot close it early).
    pub fn comment_line(&self) -> String {
        let c = self.clone().sanitized();
        // the key order is the shared table's (`handoff_field_order`, twin of the TS
        // `handoffCommentLine`), not the struct declaration order; an unknown field name in the
        // shared table is skipped (a test pins that every shared field is known and emitted)
        let mut map = serde_json::Map::new();
        for field in handoff_field_order() {
            let value = match field.as_str() {
                "from" => Some(Value::String(c.from.clone())),
                "fromName" => c.from_name.clone().map(Value::String),
                "to" => Some(Value::String(c.to.clone())),
                "epoch" => Some(Value::from(c.epoch)),
                "at" => Some(Value::from(c.at)),
                "source" => Some(serde_json::to_value(c.source).unwrap_or(Value::Null)),
                "reason" => c.reason.clone().map(Value::String),
                "summary" => Some(Value::String(c.summary.clone())),
                _ => {
                    log::warn!(
                        target: "agent",
                        "agent: unknown handoff field name in the shared table"
                    );
                    None
                }
            };
            if let Some(value) = value {
                map.insert(field.clone(), value);
            }
        }
        let json = serde_json::to_string(&Value::Object(map)).unwrap_or_default();
        format!("<!-- writer:handoff {} -->", comment_json(&json))
    }

    /// Bound the untrusted fields: `from`/`to` are single-line device ids cut to the shared cap and
    /// stripped of control characters; an empty, control-carrying or oversized display name is
    /// omitted (the seed falls back to the device id); `summary` is cut to the branch summary cap
    /// and `reason` to [`max_handoff_reason_chars()`], both at a character boundary with `…` when
    /// shortened.
    pub fn sanitized(mut self) -> Self {
        self.from = clean_handoff_id(&self.from);
        self.to = clean_handoff_id(&self.to);
        if self.from_name.as_deref().is_some_and(|n| {
            n.chars().count() > max_handoff_from_name_chars()
                || super::chat_fold::trim_note_ws(n).is_empty()
                || n.chars().any(char::is_control)
        }) {
            self.from_name = None;
        }
        self.summary = clamp_chars(&self.summary, max_handoff_summary_chars());
        self.reason = self
            .reason
            .as_deref()
            .map(|r| clamp_chars(r, max_handoff_reason_chars()));
        self
    }
}

/// A handoff device id (untrusted note text) on one line and within the shared cap: control
/// characters (newlines included) are removed, the ends trimmed with the shared note whitespace
/// set ([`super::chat_fold::trim_note_ws`], which includes U+FEFF like JS `String.prototype.trim`
/// and U+0085 is already gone as a control character), and the length cut.
fn clean_handoff_id(s: &str) -> String {
    let one_line: String = s.chars().filter(|c| !c.is_control()).collect();
    clamp_chars(
        super::chat_fold::trim_note_ws(&one_line),
        max_handoff_device_id_chars(),
    )
}

/// A real device id for an ownership write or check: non-empty, within the shared handoff cap,
/// no whitespace or control characters, already clean, and the alphanumeric/hyphen shape
/// [`crate::device::valid_id`] mints (the only ids Writer ever writes).
pub(crate) fn valid_owner_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= max_handoff_device_id_chars()
        && !id
            .chars()
            .any(|c| super::chat_fold::note_ws(c) || c.is_control())
        && id == clean_handoff_id(id)
        && crate::device::valid_id(id)
}

use super::chat_fold::JS_MAX_SAFE_INTEGER;

/// A JS safe-integer bound: both twins reject a JSON comment timestamp beyond it, e.g. a
/// hand-edited `9007199254740993`.
/// The JS `Date` range in epoch milliseconds (`±8.64e15`): a timestamp outside it is not a
/// serialisable header time (`new Date(ms)` is `NaN`), so both twins reject it as an `at`.
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;

/// A JSON number read as a whole `u64`: an unsigned integer, or an integral float (the TS twin's
/// `JSON.parse` cannot tell `2.0` from `2`, so both accept it). Strings, fractions and numbers
/// beyond the JS safe-integer range fail.
pub(crate) fn whole_u64(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return (n <= JS_MAX_SAFE_INTEGER as u64).then_some(n);
    }
    let f = v.as_f64()?;
    (f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= JS_MAX_SAFE_INTEGER as f64)
        .then_some(f as u64)
}

/// A JSON number read as a whole `i64` (see [`whole_u64`]): signed integers and integral floats
/// within the JS safe-integer range, so both twins reject the same out-of-range values.
pub(crate) fn whole_i64(v: &Value) -> Option<i64> {
    if let Some(n) = v.as_i64() {
        return (-JS_MAX_SAFE_INTEGER..=JS_MAX_SAFE_INTEGER)
            .contains(&n)
            .then_some(n);
    }
    let f = v.as_f64()?;
    (f.is_finite()
        && f.fract() == 0.0
        && f >= -JS_MAX_SAFE_INTEGER as f64
        && f <= JS_MAX_SAFE_INTEGER as f64)
        .then_some(f as i64)
}

pub(crate) fn deserialize_whole_u32<'de, D: Deserializer<'de>>(
    d: D,
) -> std::result::Result<u32, D::Error> {
    let v = Value::deserialize(d)?;
    whole_u64(&v)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| serde::de::Error::custom("expected a non-negative 32-bit integer"))
}

/// A JSON timestamp in the JS `Date` range (`±8.64e15` ms), beyond the bare safe-integer range.
fn whole_date_ms(v: &Value) -> Option<i64> {
    whole_i64(v).filter(|n| n.abs() <= MAX_DATE_MS)
}

fn deserialize_date_ms<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<i64, D::Error> {
    let v = Value::deserialize(d)?;
    whole_date_ms(&v)
        .ok_or_else(|| serde::de::Error::custom("expected a timestamp in the JS Date range"))
}

/// One `FileChangeSummary` entry of a note's changes list: the shared fields and types (integral
/// floats accepted for the u32 counts, like the TS twin), unknown keys ignored, canonical output.
pub(crate) fn parse_file_change_summary(v: &Value) -> Option<FileChangeSummary> {
    let obj = v.as_object()?;
    let mut normalized = obj.clone();
    for key in ["added", "removed"] {
        let n = whole_u64(normalized.get(key)?).filter(|n| *n <= u64::from(u32::MAX))?;
        normalized.insert(key.to_string(), json!(n as u32));
    }
    serde_json::from_value::<FileChangeSummary>(Value::Object(normalized)).ok()
}

/// A `writer:changes` payload: one canonical `TurnChangesSummary` (the same field order and
/// default-dropping rules the Rust serializer writes, the TS `parseTurnChangesSummary` rule).
/// `turnId` must be a string, `files` an array whose malformed entries are skipped one by one
/// (a valid sibling stays), and `bash` a boolean when present; anything else drops the summary.
pub(crate) fn parse_turn_changes_summary(v: &Value) -> Option<TurnChangesSummary> {
    let obj = v.as_object()?;
    let turn_id = obj.get("turnId")?.as_str()?.to_string();
    let raw_files = obj.get("files")?.as_array()?;
    let bash = match obj.get("bash") {
        None => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return None,
    };
    Some(TurnChangesSummary {
        turn_id,
        files: raw_files
            .iter()
            .filter_map(parse_file_change_summary)
            .collect(),
        bash,
    })
}

/// The canonical JSON value of a `writer:changes` payload ([`parse_turn_changes_summary`]).
pub(crate) fn parse_turn_changes(v: &Value) -> Option<Value> {
    let summary = parse_turn_changes_summary(v)?;
    serde_json::to_value(summary).ok()
}

/// `s` cut to at most `max` characters (never inside a character), ending in `…` when cut.
pub fn clamp_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    if max == 0 {
        return String::new();
    }
    let mut out: String = s.chars().take(max - 1).collect();
    out.push('…');
    out
}

/// JSON that is safe inside an HTML comment: `<` and `>` become unicode escapes. One owner for
/// both note folds (`chat_fold::comment_json` delegates here).
pub fn comment_json(json: &str) -> String {
    json.replace('<', "\\u003c").replace('>', "\\u003e")
}

fn parse_handoff_comment(line: &str) -> Option<HandoffComment> {
    let payload = comment_payload(line, "handoff")?;
    let mut c: HandoffComment = serde_json::from_str(payload).ok()?;
    c = c.sanitized();
    Some(c)
}

/// The one predicate for a handoff-comment line: the marker must start at column 0 (an indented
/// line is ordinary message text and stays byte-identical). The parser skips every such line
/// (whether or not its JSON is valid), so the stripper removes the same set.
fn is_handoff_comment_line(line: &str) -> bool {
    line.starts_with("<!-- writer:handoff")
}

fn is_structural(line: &str) -> bool {
    line.starts_with("## user ·")
        || line.starts_with("## assistant ·")
        || line.starts_with("> context:")
        || line.starts_with("<!-- writer:")
}

/// Undo [`escape_text`] on one line.
pub fn unescape_line(line: &str) -> &str {
    if line.starts_with(ESCAPE) && is_structural(line.trim_start_matches(ESCAPE)) {
        &line[ESCAPE.len_utf8()..]
    } else {
        line
    }
}

/// Escape a message so no line of it reads as note structure. The Rust side only needs this for
/// tests and tools; the pane writes through `chat-note.ts`, which implements the same rule.
pub fn escape_text(text: &str) -> String {
    text.split('\n')
        .map(|l| {
            if is_structural(l.trim_start_matches(ESCAPE)) {
                format!("{ESCAPE}{l}")
            } else {
                l.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn header_role(line: &str) -> Option<Role> {
    if line.starts_with("## user ·") {
        Some(Role::User)
    } else if line.starts_with("## assistant ·") {
        Some(Role::Assistant)
    } else {
        None
    }
}

fn comment_payload<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let rest = line.strip_prefix("<!-- writer:")?.strip_prefix(name)?;
    let rest = rest.strip_prefix(' ')?;
    super::chat_fold::trim_note_ws(rest)
        .strip_suffix("-->")
        .map(super::chat_fold::trim_note_ws)
}

fn trim_blank_edges<'a>(lines: &'a [&'a str]) -> &'a [&'a str] {
    let mut a = 0;
    let mut b = lines.len();
    while a < b && super::chat_fold::trim_note_ws(lines[a]).is_empty() {
        a += 1;
    }
    while b > a && super::chat_fold::trim_note_ws(lines[b - 1]).is_empty() {
        b -= 1;
    }
    &lines[a..b]
}

/// The handoff comment a whole note carries (the last valid one), if any.
pub fn handoff_comment(markdown: &str) -> Option<HandoffComment> {
    let body_start = chat_frontmatter(markdown)?.body_start;
    parse_body(&markdown[body_start..]).handoff
}

/// Parse the part of a note after its frontmatter. Lenient: a hand-edited note with a missing
/// `writer:msg` comment still yields its messages (synthetic id and the header time).
pub fn parse_body(body: &str) -> ParsedBody {
    let body = body.replace("\r\n", "\n");
    let raw_lines: Vec<&str> = body.split('\n').collect();
    // a handoff comment line anywhere in the body is never message text; the last valid one wins
    let mut handoff = None;
    let mut lines: Vec<&str> = Vec::with_capacity(raw_lines.len());
    for line in raw_lines {
        if is_handoff_comment_line(line) {
            if let Some(comment) = parse_handoff_comment(line) {
                handoff = Some(comment);
            }
            continue;
        }
        lines.push(line);
    }
    let mut trimmed = 0u32;
    let mut sections: Vec<(Role, &str, Vec<&str>)> = Vec::new();
    for line in &lines {
        if let Some(role) = header_role(line) {
            let when = line
                .split_once('·')
                .map(|(_, t)| super::chat_fold::trim_note_ws(t))
                .unwrap_or_default();
            sections.push((role, when, Vec::new()));
        } else if let Some(cur) = sections.last_mut() {
            cur.2.push(line);
        } else if let Some(p) = comment_payload(line, "trimmed") {
            if let Ok(v) = serde_json::from_str::<Value>(p) {
                // a hand-edited count is accepted only as a non-negative u32 integer, else 0
                trimmed = v
                    .get("messages")
                    .and_then(whole_u64)
                    .and_then(|n| u32::try_from(n).ok())
                    .unwrap_or(0);
            }
        }
    }
    let turns = sections
        .into_iter()
        .enumerate()
        .map(|(i, (role, when, lines))| parse_section(i, role, when, &lines))
        .collect();
    ParsedBody {
        trimmed,
        turns,
        handoff,
    }
}

fn parse_section(index: usize, role: Role, when: &str, lines: &[&str]) -> Turn {
    let mut rest = trim_blank_edges(lines);
    let mut id = format!("m{}", index + 1);
    let mut at = parse_header_time(when).unwrap_or(0);
    let mut reason = None;
    let mut images: Option<Vec<String>> = None;
    let mut steer = false;
    let mut unsent = false;
    let mut summaries: Vec<SummaryQuote> = Vec::new();
    let mut selections: Vec<SelectionQuote> = Vec::new();
    if let Some(first) = rest.first() {
        if let Some(p) = comment_payload(first, "msg") {
            if let Ok(v) = serde_json::from_str::<Value>(p) {
                if let Some(s) = v.get("id").and_then(Value::as_str) {
                    id = s.to_string();
                }
                if let Some(n) = v.get("at").and_then(whole_date_ms) {
                    at = n;
                }
                if let Some(r) = v.get("reason").and_then(Value::as_str) {
                    if parse_finish_reason(r).is_some() {
                        reason = Some(r.to_string());
                    }
                }
                summaries = v
                    .get("summaries")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(summary_quote).collect())
                    .unwrap_or_default();
                selections = v
                    .get("selections")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(selection_quote).collect())
                    .unwrap_or_default();
                steer = v.get("steer").and_then(Value::as_bool) == Some(true);
                unsent = v.get("unsent").and_then(Value::as_bool) == Some(true);
                images = v
                    .get("images")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(String::from)
                            .collect()
                    })
                    .filter(|a: &Vec<String>| !a.is_empty());
            }
            rest = trim_blank_edges(&rest[1..]);
            // one embed line per image comes first (the note shows them above the text)
            if let Some(n) = images.as_ref().map(Vec::len) {
                let embeds = rest
                    .iter()
                    .take(n)
                    .take_while(|l| l.starts_with("!["))
                    .count();
                rest = trim_blank_edges(&rest[embeds..]);
            }
        }
    }
    // `writer:changes` is the last comment of a message, after `writer:tools`
    let mut changes = None;
    if let Some(last) = rest.last() {
        if let Some(p) = comment_payload(last, "changes") {
            changes = serde_json::from_str::<Value>(p)
                .ok()
                .and_then(|v| parse_turn_changes(&v));
            rest = trim_blank_edges(&rest[..rest.len() - 1]);
        }
    }
    let mut tools = None;
    if let Some(last) = rest.last() {
        if let Some(p) = comment_payload(last, "tools") {
            // a hand-edited list keeps its well-formed entries and skips a malformed one
            tools = serde_json::from_str::<Value>(p)
                .ok()
                .and_then(|v| super::chat_fold::filter_tool_entries(&v));
            rest = trim_blank_edges(&rest[..rest.len() - 1]);
        }
    }
    let mut context = None;
    if let Some(last) = rest.last() {
        if let Some(c) = last.strip_prefix("> context: ") {
            context = Some(super::chat_fold::trim_note_ws(c).to_string());
            rest = trim_blank_edges(&rest[..rest.len() - 1]);
        }
    }
    let text = rest
        .iter()
        .map(|l| unescape_line(l))
        .collect::<Vec<_>>()
        .join("\n");
    Turn {
        role,
        id,
        at,
        reason,
        text,
        context,
        images,
        steer,
        unsent,
        tools,
        changes,
        summaries,
        selections,
    }
}

/// The `TurnFinishReason` union: one validator for both note parsers (a hand-edited unknown
/// reason is dropped; the TS twin validates against the same union).
pub(crate) fn parse_finish_reason(s: &str) -> Option<TurnFinishReason> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn summary_quote(v: &Value) -> Option<SummaryQuote> {
    Some(SummaryQuote {
        chat_id: v.get("chatId")?.as_str()?.to_string(),
        title: v.get("title")?.as_str()?.to_string(),
        text: v.get("text")?.as_str()?.to_string(),
        // required boolean, matching the TS twin's `typeof replay === "boolean"`
        replay: v.get("replay")?.as_bool()?,
    })
}

fn selection_quote(v: &Value) -> Option<SelectionQuote> {
    let path = v.get("path")?.as_str()?.to_string();
    if path.is_empty() {
        return None;
    }
    let from = u32::try_from(whole_u64(v.get("from")?)?).ok()?;
    let to = u32::try_from(whole_u64(v.get("to")?)?).ok()?;
    let text = v.get("text")?.as_str()?.to_string();
    Some(SelectionQuote {
        path,
        from,
        to,
        text,
    })
}

/// The `YYYY-MM-DD HH:mm` prefix of a header time to epoch milliseconds (UTC), exactly the TS
/// twin's `/^(\d{4})-(\d{2})-(\d{2}) (\d{2}):(\d{2})/` + `Date.UTC`: exact widths, ASCII digits,
/// years 0..=99 mapped to 1900..=1999, and month/day/hour/minute roll-over. `None` when the
/// prefix does not match; checked arithmetic so hand-edited text can never overflow.
fn parse_header_time(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' {
        return None;
    }
    let digits = |start: usize, end: usize| -> Option<i64> {
        let part = s.get(start..end)?;
        if !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        part.parse::<i64>().ok()
    };
    let y = digits(0, 4)?;
    let m = digits(5, 7)?;
    let d = digits(8, 10)?;
    let hh = digits(11, 13)?;
    let mm = digits(14, 16)?;
    let y = if y < 100 { y + 1900 } else { y };
    let months = y.checked_mul(12)?.checked_add(m - 1)?;
    let year = months.div_euclid(12);
    let month0 = months.rem_euclid(12);
    let days = days_from_civil(year, month0 + 1, 1).checked_add(d - 1)?;
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hh.checked_mul(3_600)?)?
        .checked_add(mm.checked_mul(60)?)?;
    secs.checked_mul(1000)
}

// Howard Hinnant's civil-date algorithms (public domain); no chrono dependency.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `YYYY-MM-DD HH:mm` (UTC) of an epoch-millisecond timestamp (a message header time).
pub(crate) fn header_time(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

/// `YYYY-MM-DD-HHmm` (UTC) of an epoch-millisecond timestamp.
fn file_stamp(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let rem = secs.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02}-{:02}{:02}",
        rem / 3600,
        rem % 3600 / 60
    )
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Frontmatter

fn prop<'a>(props: &'a [NoteProperty], name: &str) -> Option<&'a Value> {
    props.iter().find(|p| p.name == name).map(|p| &p.value)
}

fn prop_str(props: &[NoteProperty], name: &str) -> Option<String> {
    let v = prop(props, name)?;
    match v {
        Value::String(s) if !super::chat_fold::trim_note_ws(s).is_empty() => Some(s.clone()),
        // a number coerces only when it is a whole JS-safe integer, matching the TS twin
        Value::Number(_) => whole_i64(v).map(|n| n.to_string()),
        _ => None,
    }
}

fn prop_i64(props: &[NoteProperty], name: &str) -> Option<i64> {
    prop(props, name).and_then(whole_i64)
}

fn prop_bool(props: &[NoteProperty], name: &str) -> bool {
    match prop(props, name) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

/// The TS chat-note frontmatter rule (`chat-note.ts` `FM_RE`): a leading BOM is skipped and
/// CRLF line endings read as LF; line 1 must be exactly `---`, and the block closes on a line
/// that is `---` followed only by spaces or tabs (never `...`), which must itself follow a
/// newline (an empty block is `---\n\n---`). `fm` is the block text with LF line endings, and
/// `body_start` the byte offset after the closing fence line (or `text.len()` when the fence ends
/// the file). `None` when no such block opens and closes.
pub struct ChatFrontmatter<'a> {
    pub fm: std::borrow::Cow<'a, str>,
    pub body_start: usize,
}

pub(crate) fn chat_frontmatter(text: &str) -> Option<ChatFrontmatter<'_>> {
    let bom = if text.starts_with('\u{FEFF}') { 3 } else { 0 };
    let after = &text[bom..];
    let open_nl = after.find('\n')?;
    let open_raw = &after[..open_nl];
    let open_line = open_raw.strip_suffix('\r').unwrap_or(open_raw);
    if open_line != "---" {
        return None;
    }
    let fm_start = bom + open_nl + 1;
    let tail = &text[fm_start..];
    if !tail.contains('\r') {
        let end = crate::index::frontmatter::ts_closing_fence_end(tail)?;
        let close_start = end + 1;
        let body_start = match tail[close_start..].find('\n') {
            Some(i) => fm_start + close_start + i + 1,
            None => text.len(),
        };
        return Some(ChatFrontmatter {
            fm: std::borrow::Cow::Borrowed(&tail[..end]),
            body_start,
        });
    }
    let mut line_start = fm_start;
    let mut first = true;
    loop {
        let rest = &text[line_start..];
        let rel_nl = rest.find('\n');
        let line_raw = match rel_nl {
            Some(i) => &rest[..i],
            None => rest,
        };
        let line = match rel_nl {
            Some(_) => line_raw.strip_suffix('\r').unwrap_or(line_raw),
            None => line_raw,
        };
        if !first && line.trim_end_matches([' ', '\t']) == "---" {
            let fm_raw = &text[fm_start..line_start - 1];
            let fm_raw = fm_raw.strip_suffix('\r').unwrap_or(fm_raw);
            let fm = if fm_raw.contains("\r\n") {
                std::borrow::Cow::Owned(fm_raw.replace("\r\n", "\n"))
            } else {
                std::borrow::Cow::Borrowed(fm_raw)
            };
            let body_start = rel_nl.map_or(text.len(), |i| line_start + i + 1);
            return Some(ChatFrontmatter { fm, body_start });
        }
        line_start += rel_nl? + 1;
        first = false;
    }
}

/// The properties of a chat note's frontmatter under the TS fence and YAML rules (empty when
/// absent): strict scalars, duplicate keys and multiple documents refused like `yaml.parse`.
pub(crate) fn chat_properties(text: &str) -> Result<Vec<NoteProperty>> {
    match chat_frontmatter(text) {
        Some(c) => Ok(patch::chat_properties_from_fm(c.fm.as_ref())?),
        None => Ok(Vec::new()),
    }
}

/// The chat metadata of a note, or `None` when it has no `writer-chat-id` (not a chat note).
pub fn meta_from_text(text: &str) -> Result<Option<ChatMeta>> {
    Ok(meta_from_props(&chat_properties(text)?))
}

fn meta_from_props(props: &[NoteProperty]) -> Option<ChatMeta> {
    let chat_id = prop_str(props, K_ID)?;
    let usage = match prop(props, K_USAGE) {
        Some(v @ Value::Object(m)) if !m.is_empty() => super::chat_fold::normalize_note_usage(v),
        _ => None,
    };
    Some(ChatMeta {
        title: prop_str(props, K_TITLE).unwrap_or_else(|| "New chat".into()),
        title_renamed: prop_bool(props, K_RENAMED),
        title_auto: prop_bool(props, K_TITLE_AUTO),
        backend: prop_str(props, K_BACKEND),
        session_id: prop_str(props, K_SESSION),
        project: prop_str(props, K_PROJECT),
        project_path: prop_str(props, K_PROJECT_PATH),
        cli_version: prop_str(props, K_CLI_VERSION),
        model: prop_str(props, K_MODEL),
        created_at: prop_i64(props, K_CREATED).unwrap_or(0),
        updated_at: prop_i64(props, K_UPDATED).unwrap_or(0),
        turns: prop_i64(props, K_TURNS)
            .map(|n| n.clamp(0, i64::from(u32::MAX)) as u32)
            .unwrap_or(0),
        pinned: prop_bool(props, K_PINNED),
        archived_at: prop_i64(props, K_ARCHIVED_AT),
        usage,
        preview: prop_str(props, K_PREVIEW),
        parent_id: prop_str(props, K_PARENT).filter(|p| is_valid_chat_id(p)),
        branch_message: prop_str(props, K_BRANCH_MESSAGE),
        branched_at: prop_i64(props, K_BRANCHED_AT),
        owner: prop_str(props, K_OWNER),
        owner_epoch: prop_i64(props, K_OWNER_EPOCH)
            .filter(|n| *n >= 1)
            .and_then(|n| u32::try_from(n).ok()),
        owner_at: prop_i64(props, K_OWNER_AT),
        chat_id,
    })
}

/// A whole note: metadata plus transcript.
pub fn parse_note(text: &str) -> Result<(ChatMeta, ParsedBody)> {
    let Some(chat) = chat_frontmatter(text) else {
        return Err(ChatStoreError::Invalid(
            "a chat note needs frontmatter".into(),
        ));
    };
    let props = patch::chat_properties_from_fm(chat.fm.as_ref())?;
    let meta = meta_from_props(&props)
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    let body = &text[chat.body_start..];
    Ok((meta, parse_body(body)))
}

fn clean_title(s: &str) -> String {
    let one: String = s
        .split(super::chat_fold::note_ws)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_TITLE_CHARS)
        .collect();
    one
}

// ---------------------------------------------------------------------------------------------
// Names and locations

/// A uuid in its canonical 8-4-4-4-12 form; anything else never reaches the file system.
pub fn is_valid_chat_id(id: &str) -> bool {
    let parts: Vec<&str> = id.split('-').collect();
    parts.len() == 5
        && [8usize, 4, 4, 4, 12]
            .iter()
            .zip(&parts)
            .all(|(n, p)| p.len() == *n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn check_id(id: &str) -> Result<()> {
    if is_valid_chat_id(id) {
        Ok(())
    } else {
        Err(ChatStoreError::Invalid("invalid chat id".into()))
    }
}

/// The first 8 characters of a chat id, lowercase: the suffix of its note's file name, and what the
/// log calls the chat (enough to tell chats apart, never the whole id).
pub fn id8(id: &str) -> String {
    id.chars().take(8).collect::<String>().to_ascii_lowercase()
}

/// ASCII slug of a title, at most 40 characters, never empty.
pub fn slugify(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() {
        "chat".into()
    } else {
        out
    }
}

/// `YYYY-MM-DD-HHmm-<slug>-<id8>.md`.
pub fn file_name(created_ms: i64, title: &str, chat_id: &str) -> String {
    name_with_slug(created_ms, &slugify(title), chat_id)
}

fn name_with_slug(created_ms: i64, slug: &str, chat_id: &str) -> String {
    format!("{}-{slug}-{}.md", file_stamp(created_ms), id8(chat_id))
}

fn rel_string(root: &Path, abs: &Path) -> Option<String> {
    let rel = abs.strip_prefix(root).ok()?;
    let mut parts = Vec::new();
    for c in rel.components() {
        parts.push(c.as_os_str().to_str()?.to_string());
    }
    Some(parts.join("/"))
}

/// Confine a vault-relative chat path with the store's no-links rule: any symlink component
/// (`.writer`, a project folder, `.chats`, the note leaf) is refused, never followed. One seam
/// for every chat read and write.
fn confine_chat(root: &Path, rel: &str) -> Result<PathBuf> {
    let c = vault_ops::confine_with(root, rel, &[])?;
    if vault_ops::is_protected_rel(&c.rel) {
        return Err(ChatStoreError::Invalid(
            "a chat path is inside a protected folder".into(),
        ));
    }
    Ok(c.abs)
}

/// [`confine_chat`] for a path the store holds absolute.
fn confine_chat_abs(root: &Path, abs: &Path) -> Result<PathBuf> {
    let rel = rel_string(root, abs)
        .ok_or_else(|| ChatStoreError::Invalid("a chat path is outside the vault".into()))?;
    confine_chat(root, &rel)
}

/// The chats folder for a project (vault-relative folder, confined and existing) or for the
/// vault root. `root` must be canonical. The folder itself is not created here.
pub fn chats_dir(root: &Path, project_path: Option<&str>) -> Result<PathBuf> {
    match project_path
        .map(super::chat_fold::trim_note_ws)
        .filter(|p| !p.is_empty())
    {
        None => confine_chat(root, VAULT_CHATS_DIR),
        Some(p) => {
            if Path::new(p).is_absolute() {
                return Err(ChatStoreError::Invalid(
                    "writer-chat-project-path must be vault-relative".into(),
                ));
            }
            let c = vault_ops::confine_with(root, p, &[])?;
            if vault_ops::is_protected_rel(&c.rel) {
                return Err(ChatStoreError::Invalid(
                    "a chat path is inside a protected folder".into(),
                ));
            }
            if !c.abs.is_dir() {
                return Err(ChatStoreError::NotFound(format!(
                    "project folder {} does not exist",
                    c.rel
                )));
            }
            confine_chat(root, &format!("{}/{}", c.rel, PROJECT_CHATS_DIR))
        }
    }
}

/// The project a chats folder belongs to (`None` for the vault's own chats).
fn project_of_dir(root: &Path, dir: &Path) -> Option<String> {
    if dir == root.join(VAULT_CHATS_DIR) {
        return None;
    }
    rel_string(root, dir.parent()?)
}

/// Whether the vault-relative path is a chat note: the one rule is
/// `code_files::is_chat_note_shape`. The rule other features ask through
/// [`super::api::is_chat_note`] (the Git history commits chat notes apart from the user's).
pub fn is_chat_note_path(rel: &str) -> bool {
    crate::code_files::is_chat_note_shape(rel)
}

/// A chat-shaped path: a chat note ([`is_chat_note_path`]) or any path inside the vault's
/// `.writer/chats` folder or a project's `.chats` folder (ASCII case-folded, like
/// [`is_chat_note_path`]). Callers decide on both the lexical path and the resolved one
/// (`confine`'s `rel`), never the lexical spelling alone; no-links checks and the chat-note
/// ownership fence use it.
pub fn is_chat_shaped_path(rel: &str) -> bool {
    is_chat_note_path(rel)
        || rel.eq_ignore_ascii_case(VAULT_CHATS_DIR)
        || rel
            .split('/')
            .any(|part| part.eq_ignore_ascii_case(PROJECT_CHATS_DIR))
        || {
            let lower = rel.to_ascii_lowercase();
            lower.starts_with(&format!("{VAULT_CHATS_DIR}/"))
        }
}

/// Every chats folder in the vault: the vault's own plus each `<folder>/.chats`. Hidden folders
/// other than `.chats` and `node_modules` are not entered, symlinks are not followed, and the
/// walk is bounded.
pub fn all_chat_dirs(root: &Path) -> Vec<PathBuf> {
    walk_chat_dirs(root, &mut Problem::default())
}

/// The first thing a look through the vault could not read. A lookup that found the note, or that
/// only wants what is readable, ignores it; [`is_gone`] does not.
#[derive(Default)]
struct Problem {
    first: Option<ChatStoreError>,
    /// It was in a chats folder or in what may be the note itself, not in a folder on the way.
    in_chats: bool,
}

impl Problem {
    fn note(&mut self, detail: impl std::fmt::Display) {
        self.first.get_or_insert_with(|| cannot_tell(detail));
    }

    fn note_in_chats(&mut self, detail: impl std::fmt::Display) {
        self.note(detail);
        self.in_chats = true;
    }

    /// What was met on the way concerns every chat that was looked for on it.
    fn add(&mut self, way: &Problem) {
        if self.first.is_none() {
            self.first.clone_from(&way.first);
        }
        self.in_chats |= way.in_chats;
    }
}

/// The answer when the vault cannot say whether a note exists: never `NotFound`.
fn cannot_tell(detail: impl std::fmt::Display) -> ChatStoreError {
    ChatStoreError::Io(format!("{VAULT_UNREADABLE}: {detail}"))
}

#[cfg(test)]
thread_local! {
    /// How many times this thread walked a vault for its chats folders.
    pub(crate) static WALKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// [`MAX_WALK_DIRS`] for this thread's walks.
    pub(crate) static WALK_LIMIT: std::cell::Cell<Option<usize>> =
        const { std::cell::Cell::new(None) };
}

/// The folder a file system makes at the root of a disk: nobody's note, and only root may read it.
const LOST_AND_FOUND: &str = "lost+found";

/// [`all_chat_dirs`], noting in `problem` every folder it could not list. A subfolder that
/// vanished during the walk is no problem; the vault's own folder is.
fn walk_chat_dirs(root: &Path, problem: &mut Problem) -> Vec<PathBuf> {
    walk_vault(root, problem, None)
}

/// [`walk_chat_dirs`], with every file it passes on the way (never a link) added to `files`: those of
/// the visible folders, not what the chats folders hold.
fn walk_vault(
    root: &Path,
    problem: &mut Problem,
    mut files: Option<&mut Vec<PathBuf>>,
) -> Vec<PathBuf> {
    let limit = MAX_WALK_DIRS;
    #[cfg(test)]
    let limit = {
        WALKS.set(WALKS.get() + 1);
        WALK_LIMIT.get().unwrap_or(limit)
    };
    let mut out = Vec::new();
    match confine_chat(root, VAULT_CHATS_DIR) {
        Ok(own) => {
            if own.is_dir() {
                out.push(own);
            }
        }
        Err(e) => problem.note_in_chats(e),
    }
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    let mut visited = 0usize;
    let mut stopped_at_limit = false;
    while let Some((dir, depth)) = stack.pop() {
        visited += 1;
        if visited > limit {
            if WALK_TOLD.first(root) {
                log::warn!("agent chats: directory walk stopped at {limit} folders");
            }
            problem.note("too many folders");
            stopped_at_limit = true;
            break;
        }
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                if depth == 0 || e.kind() != std::io::ErrorKind::NotFound {
                    problem.note(e);
                }
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    problem.note(e);
                    continue;
                }
            };
            let ft = match entry.file_type() {
                Ok(ft) => ft,
                Err(e) => {
                    problem.note(e);
                    continue;
                }
            };
            if ft.is_symlink() || !ft.is_dir() {
                if let Some(files) = files.as_deref_mut().filter(|_| ft.is_file()) {
                    files.push(entry.path());
                }
                continue;
            }
            let name = entry.file_name();
            let shown = name.to_string_lossy();
            if name == PROJECT_CHATS_DIR {
                match confine_chat_abs(root, &entry.path()) {
                    Ok(chats) => out.push(chats),
                    Err(e) => problem.note_in_chats(e),
                }
            } else if crate::vault_ops::is_hidden_name(&shown) || name == LOST_AND_FOUND {
                continue;
            } else if name.to_str().is_none() {
                problem.note("a folder whose name is not UTF-8");
            } else if depth < MAX_WALK_DEPTH {
                stack.push((entry.path(), depth + 1));
            } else {
                problem.note("folders too deep");
            }
        }
    }
    if !stopped_at_limit {
        WALK_TOLD.over(root);
    }
    out.sort();
    out
}

/// The walk-limit warning is one line per vault until a walk fits inside the limit again.
static WALK_TOLD: ToldOnce = ToldOnce::new();

// ---------------------------------------------------------------------------------------------
// Location cache and write lock

fn cache() -> &'static Mutex<HashMap<(PathBuf, String), PathBuf>> {
    static CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), PathBuf>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The chats this process deleted itself: proof for [`is_gone`] whatever the vault looks like now.
fn deleted_here() -> &'static Mutex<HashSet<(PathBuf, String)>> {
    static DELETED: OnceLock<Mutex<HashSet<(PathBuf, String)>>> = OnceLock::new();
    DELETED.get_or_init(Default::default)
}

fn remember(root: &Path, id: &str, abs: &Path) {
    seen_in(root, &[id]);
    remember_location(root, id, abs);
}

/// The notes of `ids` were seen in the vault: its folder is the one the chats are in.
fn seen_in(root: &Path, ids: &[&str]) {
    vault_identity::saw(root, ids, || shows_entries(root).is_ok_and(|shown| shown));
}

/// The chats a server is bound to, told before any note is read: a folder that shows nothing of the
/// user's and none of these is not taken for the vault (`vault_identity`).
pub fn expect_chats<'a>(root: &Path, ids: impl Iterator<Item = &'a str>) {
    vault_identity::expect(root, ids);
}

fn remember_location(root: &Path, id: &str, abs: &Path) {
    deleted_here()
        .lock()
        .remove(&(root.to_path_buf(), id.to_string()));
    if let Some(map) = MISSING_HINTS.lock().as_mut() {
        map.remove(&(root.to_path_buf(), id.to_string()));
    }
    cache()
        .lock()
        .insert((root.to_path_buf(), id.to_string()), abs.to_path_buf());
}

/// A restart: the in-memory locations are gone, the notes on disk are all there is.
#[cfg(test)]
pub(crate) fn forget_location(root: &Path, id: &str) {
    forget(root, id);
}

fn forget(root: &Path, id: &str) {
    cache().lock().remove(&(root.to_path_buf(), id.to_string()));
}

/// Serialises every write (save, rename, pin, archive, delete) so a read-modify-write of one note
/// never interleaves with another.
fn write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(Default::default)
}

// ---------------------------------------------------------------------------------------------
// Reading

fn read_head(path: &Path, max: usize) -> std::io::Result<String> {
    let mut buf = Vec::with_capacity(max.min(4096));
    crate::open_folder::open(path)?
        .take(max as u64)
        .read_to_end(&mut buf)?;
    // A cut can land inside a multi-byte character: drop the partial tail.
    match String::from_utf8(buf) {
        Ok(s) => Ok(s),
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            let mut b = e.into_bytes();
            b.truncate(valid);
            Ok(String::from_utf8(b).unwrap_or_default())
        }
    }
}

fn read_whole(path: &Path) -> Result<String> {
    let len = std::fs::metadata(path)?.len();
    if len > MAX_READ_BYTES {
        return Err(ChatStoreError::Invalid(format!(
            "chat note is {len} bytes; the limit is {MAX_READ_BYTES}"
        )));
    }
    Ok(vault_ops::read_text(path)?)
}

/// Metadata of the note at `abs` reading only its head when the frontmatter fits.
pub fn meta_at(abs: &Path) -> Result<Option<ChatMeta>> {
    let head = read_head(abs, HEAD_BYTES)?;
    if chat_frontmatter(&head).is_some() {
        return meta_from_text(&head);
    }
    meta_from_text(&read_whole(abs)?)
}

fn read_meta(abs: &Path) -> Result<Option<ChatMeta>> {
    meta_at(abs)
}

fn summary_of(root: &Path, abs: &Path, meta: &ChatMeta) -> ChatSummary {
    ChatSummary {
        chat_id: meta.chat_id.clone(),
        path: rel_string(root, abs).unwrap_or_default(),
        title: meta.title.clone(),
        project_path: abs.parent().and_then(|d| project_of_dir(root, d)),
        session_id: meta.session_id.clone(),
        created_at: meta.created_at,
        updated_at: meta.updated_at,
        turn_count: meta.turns,
        archived: meta.archived_at.is_some(),
        pinned: meta.pinned,
        preview: meta.preview.clone(),
        title_source: meta.title_source(),
        backend: meta.backend.clone(),
        parent_id: meta.parent_id.clone(),
        branch_message: meta.branch_message.clone(),
        branched_at: meta.branched_at,
        owner: meta.owner.clone(),
        owner_epoch: meta.owner_epoch,
    }
}

/// Which chats `list` returns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListScope {
    /// One project's chats (`None`: the vault's own chats).
    Project(Option<String>),
    /// Every chat in the vault, grouped by the caller through `ChatSummary::project_path`.
    All,
}

#[derive(Debug, Clone)]
pub struct ListOptions {
    pub scope: ListScope,
    pub include_archived: bool,
    /// Case-insensitive; every whitespace-separated word must occur in the title or the preview
    /// (the first user message). Empty or absent: no filter.
    pub query: Option<String>,
}

fn matches_query(meta: &ChatMeta, words: &[String]) -> bool {
    if words.is_empty() {
        return true;
    }
    let hay = format!(
        "{}\n{}",
        meta.title.to_lowercase(),
        meta.preview.as_deref().unwrap_or("").to_lowercase()
    );
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Chats, newest update first. Unreadable or foreign notes in a chats folder are skipped (logged
/// by count only).
pub fn list(root: &Path, opts: &ListOptions) -> Result<Vec<ChatSummary>> {
    let dirs = match &opts.scope {
        ListScope::Project(p) => vec![chats_dir(root, p.as_deref())?],
        ListScope::All => all_chat_dirs(root),
    };
    let words: Vec<String> = opts
        .query
        .as_deref()
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut skipped = 0usize;
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let is_note = path.extension().is_some_and(|e| e == "md")
                && entry.file_type().is_ok_and(|t| t.is_file());
            if !is_note {
                continue;
            }
            match read_meta(&path) {
                Ok(Some(meta)) => {
                    if !is_valid_chat_id(&meta.chat_id) {
                        skipped += 1;
                        continue;
                    }
                    remember_location(root, &meta.chat_id, &path);
                    seen.push(meta.chat_id.clone());
                    if (opts.include_archived || meta.archived_at.is_none())
                        && matches_query(&meta, &words)
                    {
                        out.push(summary_of(root, &path, &meta));
                    }
                }
                _ => skipped += 1,
            }
        }
    }
    if !seen.is_empty() {
        // once for the list, not once for each note
        seen_in(root, &seen.iter().map(String::as_str).collect::<Vec<_>>());
    }
    if skipped > 0 {
        log::warn!("agent chats: skipped {skipped} unreadable notes while listing");
    }
    out.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(b.created_at.cmp(&a.created_at))
            .then(a.chat_id.cmp(&b.chat_id))
    });
    Ok(out)
}

/// The summary of the chat note at the vault-relative `rel` (a search hit's path): `NotFound`
/// when it is not a chat note or has no `writer-chat-id`.
pub fn summary_of_path(root: &Path, rel: &str) -> Result<ChatSummary> {
    if !is_chat_note_path(rel) {
        return Err(ChatStoreError::NotFound("not a chat note".into()));
    }
    let abs = confine_chat(root, rel)?;
    let meta = read_meta(&abs)?
        .filter(|m| is_valid_chat_id(&m.chat_id))
        .ok_or_else(|| ChatStoreError::NotFound("not a chat note".into()))?;
    remember(root, &meta.chat_id, &abs);
    Ok(summary_of(root, &abs, &meta))
}

/// A start gate's "this note does not exist" answer, consumed by the first save so a brand-new
/// chat is not looked up by a second full vault walk (C8). Expires after a minute and is dropped
/// on any remember; a stale hint can never survive a successful lookup.
static MISSING_HINTS: Mutex<Option<HashMap<(PathBuf, String), std::time::Instant>>> =
    Mutex::new(None);
const MISSING_HINT_TTL: std::time::Duration = std::time::Duration::from_secs(60);

pub fn note_missing_hint(root: &Path, chat_id: &str) {
    let mut guard = MISSING_HINTS.lock();
    let map = guard.get_or_insert_with(HashMap::new);
    map.retain(|_, at| at.elapsed() < MISSING_HINT_TTL);
    map.insert(
        (root.to_path_buf(), chat_id.to_string()),
        std::time::Instant::now(),
    );
}

fn take_missing_hint(root: &Path, chat_id: &str) -> bool {
    MISSING_HINTS
        .lock()
        .as_mut()
        .and_then(|map| map.remove(&(root.to_path_buf(), chat_id.to_string())))
        .is_some_and(|at| at.elapsed() < MISSING_HINT_TTL)
}

/// The note of `chat_id`, or `None` when none is readable here: a new chat, a deleted one, or a
/// vault that cannot be read. Whoever acts on a chat being deleted asks [`is_gone`].
pub fn find(root: &Path, chat_id: &str) -> Result<Option<PathBuf>> {
    Ok(look_up(root, chat_id)?.at)
}

/// [`find`] for who would write a note where none is: an error when a chats folder, or a note that
/// may be this chat's, cannot be read, so a copy that is there is never taken for none.
pub fn find_readable(root: &Path, chat_id: &str) -> Result<Option<PathBuf>> {
    let Sought { at, problem, .. } = look_up(root, chat_id)?;
    match problem.first {
        Some(e) if at.is_none() && problem.in_chats => Err(e),
        _ => Ok(at),
    }
}

/// Whether the vault's folder shows at least one entry that is not hidden. Writer's own folders
/// (`.writer`, `.agents`) prove nothing, because a running host makes them again in the empty
/// folder an unmounted disk leaves behind. A link in the vault's place is not read through.
fn shows_entries(root: &Path) -> Result<bool> {
    let names = Folder::open(root)
        .and_then(|folder| folder.names())
        .map_err(cannot_tell)?;
    Ok(names.iter().any(|name| {
        let name = name.to_string_lossy();
        !crate::vault_ops::is_hidden_name(&name) && name != LOST_AND_FOUND
    }))
}

/// Whether the vault can be told from an empty mount point: its folder is listed, and shows an
/// entry that is not hidden or is the very folder chats were seen in ([`vault_identity`]: a fresh
/// vault holds nothing but chats).
pub fn vault_is_readable(root: &Path) -> Result<()> {
    if shows_entries(root)? || vault_identity::is_known(root) {
        return Ok(());
    }
    Err(cannot_tell("the folder is empty"))
}

/// What one look through the vault says about a chat.
#[derive(Debug, Clone)]
pub enum Whereabouts {
    At(PathBuf),
    /// It was deleted.
    Gone,
    /// Nobody knows: the vault, or a part of it, could not be read.
    Unknown(ChatStoreError),
}

/// Where the notes of `chat_ids` are, in their order, from one look through the vault however many
/// are missing. The one rule for "this chat was deleted": only when the vault and every chats folder
/// in it were read and the note is in none of them, or when Writer deleted it itself. A missing
/// vault folder, an empty one that is not the vault's ([`vault_is_readable`]), a folder that cannot
/// be listed and a note that may be the chat's but cannot be read say nothing, so nothing may be
/// announced, left or dropped.
pub fn whereabouts(root: &Path, chat_ids: &[&str]) -> Vec<Whereabouts> {
    let sought = look_up_all(root, chat_ids);
    // after the look, so a disk that went away during it is seen; only when a chat is missing
    let mut readable: Option<Result<()>> = None;
    sought
        .into_iter()
        .map(|s| {
            if let Some(path) = s.at {
                return Whereabouts::At(path);
            }
            if deleted_here()
                .lock()
                .contains(&(root.to_path_buf(), s.id.to_string()))
            {
                return Whereabouts::Gone;
            }
            if let Some(problem) = s.problem.first {
                return Whereabouts::Unknown(problem);
            }
            match readable.get_or_insert_with(|| vault_is_readable(root)) {
                Ok(()) => Whereabouts::Gone,
                Err(e) => Whereabouts::Unknown(e.clone()),
            }
        })
        .collect()
}

/// Whether the chat was deleted ([`whereabouts`]); an error when nobody knows.
pub fn is_gone(root: &Path, chat_id: &str) -> Result<bool> {
    match whereabouts(root, &[chat_id]).remove(0) {
        Whereabouts::At(_) => Ok(false),
        Whereabouts::Gone => Ok(true),
        Whereabouts::Unknown(e) => Err(e),
    }
}

/// `error` of a read or a write of an existing chat, with `NotFound` kept only when the note
/// [`is_gone`]; otherwise the vault could not be read, which is worth another try.
pub fn confirm_gone(root: &Path, chat_id: &str, error: ChatStoreError) -> ChatStoreError {
    if !matches!(error, ChatStoreError::NotFound(_)) {
        return error;
    }
    match is_gone(root, chat_id) {
        Ok(true) => error,
        Ok(false) => cannot_tell("the note is there again"),
        Err(e) => e,
    }
}

/// A chat being looked for.
struct Sought<'a> {
    id: &'a str,
    /// The end of its note's file name.
    suffix: String,
    at: Option<PathBuf>,
    /// What could not be read while it was looked for. Says something only when it was not found.
    problem: Problem,
}

/// [`find`] with what could not be read.
fn look_up<'a>(root: &Path, chat_id: &'a str) -> Result<Sought<'a>> {
    check_id(chat_id)?;
    Ok(look_up_all(root, &[chat_id]).remove(0))
}

/// Looks for the notes of `chat_ids` in one pass: the location cache, then the vault's own chats
/// folder, then one walk for all that are left; candidates are matched by the `-<id8>.md` suffix
/// and confirmed by the id in the frontmatter.
fn look_up_all<'a>(root: &Path, chat_ids: &[&'a str]) -> Vec<Sought<'a>> {
    let mut sought: Vec<Sought<'a>> = chat_ids
        .iter()
        .map(|id| {
            let mut s = Sought {
                id,
                suffix: format!("-{}.md", id8(id)),
                at: None,
                problem: Problem::default(),
            };
            match check_id(id) {
                Ok(()) => s.at = cached_note(root, id),
                Err(e) => s.problem.first = Some(e),
            }
            s
        })
        .collect();
    let began = std::time::Instant::now();
    let mut way = Problem::default();
    let left = |sought: &[Sought]| sought.iter().any(Sought::is_open);
    // The vault's own chats folder first (cheap; a vault-root chat lives only there), then the
    // project chats folders found by the walk (C8: no full vault walk for the common case).
    // A symlinked or unreadable vault chats folder is refused, not an error for the lookup:
    // find keeps to the vault's own folder and the project folders the walk reaches safely.
    let own = chats_dir(root, None).ok();
    if let Some(own) = own.as_ref().filter(|_| left(&sought)) {
        scan_chats(root, own, &mut sought, &mut way);
    }
    if left(&sought) {
        let dirs = walk_chat_dirs(root, &mut way);
        for dir in dirs.iter().filter(|d| Some(*d) != own.as_ref()) {
            if !left(&sought) {
                break;
            }
            scan_chats(root, dir, &mut sought, &mut way);
        }
        log::debug!(
            target: "agent",
            "agent: looked for {} chat(s) in {} chats folder(s) in {}ms",
            chat_ids.len(),
            dirs.len(),
            began.elapsed().as_millis()
        );
    }
    for s in &mut sought {
        s.problem.add(&way);
    }
    sought
}

impl Sought<'_> {
    /// Still to be looked for (an id that is none is not).
    fn is_open(&self) -> bool {
        self.at.is_none() && is_valid_chat_id(self.id)
    }
}

/// The note's place from the location cache, when it is still there.
fn cached_note(root: &Path, chat_id: &str) -> Option<PathBuf> {
    let path = cache()
        .lock()
        .get(&(root.to_path_buf(), chat_id.to_string()))
        .cloned()?;
    let safe = confine_chat_abs(root, &path).ok().filter(|p| p.is_file());
    if safe.is_none() {
        forget(root, chat_id);
    }
    safe
}

/// One chats folder for [`look_up_all`]: what keeps it from being listed is noted in `way`, what
/// keeps a note from being read in the chat it may be of.
fn scan_chats(root: &Path, dir: &Path, sought: &mut [Sought<'_>], way: &mut Problem) {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                way.note_in_chats(e);
            }
            return;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                way.note_in_chats(e);
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        for s in sought.iter_mut().filter(|s| s.is_open()) {
            if !name.ends_with(&s.suffix) {
                continue;
            }
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                s.problem.note_in_chats("the note is not a file");
                continue;
            }
            let path = match confine_chat_abs(root, &entry.path()) {
                Ok(path) => path,
                Err(e) => {
                    s.problem.note_in_chats(e);
                    continue;
                }
            };
            match read_meta(&path) {
                Ok(Some(meta)) if meta.chat_id.eq_ignore_ascii_case(s.id) => {
                    remember(root, s.id, &path);
                    s.at = Some(path);
                }
                // another chat whose id starts the same
                Ok(Some(_)) => {}
                Ok(None) => s.problem.note_in_chats("a note with no chat id"),
                Err(e) => s.problem.note_in_chats(e),
            }
        }
    }
}

fn require(root: &Path, chat_id: &str) -> Result<PathBuf> {
    find(root, chat_id)?.ok_or_else(|| ChatStoreError::NotFound(format!("chat {chat_id}")))
}

/// The summary and the full note text.
pub fn load(root: &Path, chat_id: &str) -> Result<(ChatSummary, String)> {
    let abs = require(root, chat_id)?;
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    Ok((summary_of(root, &abs, &meta), text))
}

// ---------------------------------------------------------------------------------------------
// Writing

fn set(text: &str, name: &str, value: &Value) -> Result<String> {
    Ok(patch::set_property(text, name, value, None)?)
}

fn remove_optional_key(text: &str, name: &str) -> Result<String> {
    match patch::remove_property(text, name) {
        Err(PatchError::NotFound(_)) => Ok(text.to_string()),
        other => Ok(other?),
    }
}

/// Write the note at `abs` through the one note write path with the store's size bound and own-write
/// mark; returns the exact text committed (after the bound and any stamping).
fn write_store_note(
    root: &Path,
    abs: &Path,
    text: &str,
    origin: vault_ops::Origin,
    on_write: OnWrite,
) -> Result<String> {
    let confined = confine_chat_abs(root, abs)?;
    let abs = confined.as_path();
    let mut final_text: Option<String> = None;
    let mut shape = |stamped: String| -> std::result::Result<String, VaultOpError> {
        let bounded = bound_note(&stamped, MAX_NOTE_BYTES)
            .map_err(|e| VaultOpError::Invalid(e.to_string()))?;
        let bounded = keep_unchanged_stamp(abs, bounded);
        on_write.wrote(abs);
        final_text = Some(bounded.clone());
        Ok(bounded)
    };
    vault_ops::write_note_at_shaped(root, abs, text, origin, &mut shape)?;
    Ok(final_text.unwrap_or_else(|| text.to_string()))
}

/// What [`update_session_fields_result`] wrote: the refreshed summary and, when the note's text
/// changed, the exact final text now on disk (the pane baseline's authority).
pub struct SessionFieldsUpdate {
    pub summary: ChatSummary,
    pub text: Option<String>,
}

/// Update the session keys of an existing note under the store's write lock: the one fenced
/// read-modify-write `ChatPort::session_started` / `session_replaced` use, so a concurrent pane
/// save's body is never lost and a stale expectation or non-owner device writes nothing. When
/// `strip_handoff` is set, every handoff-comment line is removed (the parser's predicate). A
/// patch that changes nothing writes nothing and calls no own-write mark.
#[allow(clippy::too_many_arguments)]
pub fn update_session_fields(
    root: &Path,
    chat_id: &str,
    expected: &ExpectedWriter,
    device: Option<&str>,
    session_id: &str,
    cli_version: Option<&str>,
    strip_handoff: bool,
    on_write: OnWrite,
) -> Result<Option<ChatSummary>> {
    Ok(update_session_fields_result(
        root,
        chat_id,
        expected,
        device,
        session_id,
        cli_version,
        strip_handoff,
        on_write,
    )?
    .map(|u| u.summary))
}

/// [`update_session_fields`] that also returns the exact final text when this call changed it
/// (`None` on a no-op write), so the session-start ports can refresh the pane baseline without a
/// lossy re-read.
#[allow(clippy::too_many_arguments)]
pub fn update_session_fields_result(
    root: &Path,
    chat_id: &str,
    expected: &ExpectedWriter,
    device: Option<&str>,
    session_id: &str,
    cli_version: Option<&str>,
    strip_handoff: bool,
    on_write: OnWrite,
) -> Result<Option<SessionFieldsUpdate>> {
    check_id(chat_id)?;
    let _guard = write_lock().lock();
    let Some(abs) = find(root, chat_id)? else {
        return Ok(None);
    };
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    owner_allows(&meta, device)?;
    check_writer(&meta, expected)?;
    let mut next = if strip_handoff {
        strip_handoff_comment(&text)
    } else {
        text.clone()
    };
    if meta.session_id.as_deref() != Some(session_id) {
        next = set(&next, K_SESSION, &json!(session_id))?;
    }
    if meta.cli_version.as_deref() != cli_version {
        next = match cli_version {
            Some(v) => set(&next, K_CLI_VERSION, &json!(v))?,
            None => remove_optional_key(&next, K_CLI_VERSION)?,
        };
    }
    if next == text {
        remember(root, chat_id, &abs);
        let summary = finish(root, &abs)?;
        return Ok(Some(SessionFieldsUpdate {
            summary,
            text: None,
        }));
    }
    let final_text = write_store_note(root, &abs, &next, vault_ops::Origin::Mechanical, on_write)?;
    remember(root, chat_id, &abs);
    let summary = finish(root, &abs)?;
    Ok(Some(SessionFieldsUpdate {
        summary,
        text: Some(final_text),
    }))
}

/// `text` with its three owner keys set, ending in one newline.
fn with_owner(text: &str, device_id: &str, epoch: u32, now: i64) -> Result<String> {
    let mut t = set(text, K_OWNER, &json!(device_id))?;
    t = set(&t, K_OWNER_EPOCH, &json!(epoch))?;
    t = set(&t, K_OWNER_AT, &json!(now))?;
    Ok(finish_newline(&t))
}

/// Claim a legacy (unowned) note for `device_id`: set the owner keys with epoch 1. Idempotent
/// when the note already names `device_id`; `OwnershipChanged` when another device owns it or the
/// epoch is missing.
pub fn claim_if_unowned(
    root: &Path,
    chat_id: &str,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<ChatSummary> {
    check_id(chat_id)?;
    if !valid_owner_id(device_id) {
        return Err(ChatStoreError::Invalid(
            "the claiming device id is not a valid one-line device id".into(),
        ));
    }
    let _guard = write_lock().lock();
    let abs = require(root, chat_id)?;
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    if meta.owner.is_none() {
        // the one ownership-shape rule: a half-owned note (an epoch or `owner-at` without an
        // owner) is refused, never claimed
        owner_allows(&meta, Some(device_id))?;
        let t = with_owner(&text, device_id, 1, now)?;
        write_store_note(root, &abs, &t, vault_ops::Origin::Mechanical, on_write)?;
        remember(root, chat_id, &abs);
        return finish(root, &abs);
    }
    if meta.owner.as_deref() == Some(device_id) && meta.owner_epoch.is_some() {
        return finish(root, &abs);
    }
    Err(ownership_changed(&meta))
}

/// Rewrite a note owned by one of this device's replaced ids (`device::Identity.previous`) to
/// the current device id with the epoch bumped once (`spec 3.1`): the fence a host-name change
/// leaves. Returns `None` when the note is not owned by a replaced id (nothing written). The
/// write is mechanical (ownership only, not a content edit).
pub fn reclaim_replaced_owner(
    root: &Path,
    chat_id: &str,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<Option<ChatSummary>> {
    check_id(chat_id)?;
    if !valid_owner_id(device_id) {
        return Err(ChatStoreError::Invalid(
            "the claiming device id is not a valid one-line device id".into(),
        ));
    }
    let _guard = write_lock().lock();
    let Some(abs) = find(root, chat_id)? else {
        return Ok(None);
    };
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    let Some(owner) = meta.owner.as_deref() else {
        return Ok(None);
    };
    if owner == device_id || !crate::device::is_own_replaced_id(device_id, owner) {
        return Ok(None);
    }
    reclaim_meta(root, &abs, &meta, device_id, now, on_write)?;
    finish(root, &abs).map(Some)
}

/// The ownership patch behind [`reclaim_replaced_owner`] and an action on a replaced-owner note:
/// the caller holds the store write lock.
fn reclaim_meta(
    root: &Path,
    abs: &Path,
    meta: &ChatMeta,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<ChatMeta> {
    if !ownership_shape_ok(meta) || meta.owner.is_none() || meta.owner_epoch.is_none() {
        return Err(ownership_changed(meta));
    }
    let epoch = meta
        .owner_epoch
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| ownership_changed(meta))?;
    let text = read_whole(abs)?;
    let t = with_owner(&text, device_id, epoch, now)?;
    write_store_note(root, abs, &t, vault_ops::Origin::Mechanical, on_write)?;
    remember(root, &meta.chat_id, abs);
    let updated = meta_from_text(&t)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    Ok(updated)
}

/// The one ownership-change write (`handoff`): under the write lock re-read the disk note,
/// re-check the exact `(owner, epoch)` expectation, bump the epoch, move ownership to
/// `to_device_id`, drop the machine-local session id / CLI version, append the handoff comment and
/// bump the updated time. Returns the exact final note text and the new epoch.
pub fn handoff(
    root: &Path,
    chat_id: &str,
    expected: &ExpectedWriter,
    to_device_id: &str,
    comment: HandoffComment,
    now: i64,
    on_write: OnWrite,
) -> Result<(String, u32)> {
    check_id(chat_id)?;
    // One rule at the write boundary: the target id must be a real device id (one line, the
    // device alphanumeric/hyphen shape, trimmed, within the shared cap). A whitespace-,
    // control- or slash-carrying or oversized id is refused, never silently cleaned, so
    // `writer-chat-owner` and the comment's `to` always name the same real device id.
    if !valid_owner_id(to_device_id) {
        return Err(ChatStoreError::Invalid(
            "the handoff target device id is not a valid one-line device id".into(),
        ));
    }
    let target = to_device_id.to_string();
    let _guard = write_lock().lock();
    let abs = require(root, chat_id)?;
    let text = read_whole(&abs)?;
    let meta = meta_from_text(&text)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    // the expected owner is the `from` of the handoff comment and must itself be a real device
    // id: a hand-edited note naming a malformed owner (or a caller passing one) is refused
    // before the exact comparison
    if !expected.owner.as_deref().is_some_and(valid_owner_id) {
        return Err(ChatStoreError::Invalid(
            "the expected owner id is not a valid device id".into(),
        ));
    }
    check_exact(&meta, expected)?;
    let new_epoch = meta
        .owner_epoch
        .unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| ChatStoreError::Invalid("the chat owner epoch is at its maximum".into()))?;
    // assign the validated ids before sanitizing so the stored comment is always exactly the
    // validated `from`/`to`
    let mut c = comment;
    c.from = expected.owner.clone().unwrap_or_default();
    c.to = target.clone();
    c.epoch = new_epoch;
    c.at = now;
    let c = c.sanitized();
    let mut t = with_owner(&text, &target, new_epoch, now)?;
    t = remove_optional_key(&t, K_SESSION)?;
    t = remove_optional_key(&t, K_CLI_VERSION)?;
    t = set(&t, K_UPDATED, &json!(now))?;
    t = with_handoff_comment(&t, &c);
    let t = finish_newline(&t);
    let final_text = write_store_note(root, &abs, &t, vault_ops::Origin::Mechanical, on_write)?;
    remember(root, chat_id, &abs);
    Ok((final_text, new_epoch))
}

/// Adopt the exact markdown a handoff delivered for `device_id` at `expected_epoch`: validate the
/// frontmatter names this device and epoch, then write the bytes atomically without stamping or
/// rewriting. The disk note is re-read and re-checked under the write lock so a replayed or
/// delayed adopt never rewinds a note that has moved on (spec 3.3 step 4).
pub fn adopt_owned_handoff(
    root: &Path,
    chat_id: &str,
    device_id: &str,
    markdown: &str,
    expected_epoch: u32,
    on_write: OnWrite,
) -> Result<ChatSummary> {
    check_id(chat_id)?;
    if !valid_owner_id(device_id) {
        return Err(ChatStoreError::Invalid(
            "the adopted chat note's device id is not a valid one-line device id".into(),
        ));
    }
    if markdown.len() > MAX_NOTE_BYTES {
        return Err(ChatStoreError::Invalid(format!(
            "the adopted chat note is larger than {MAX_NOTE_BYTES} bytes"
        )));
    }
    let meta = meta_from_text(markdown)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    if !meta.chat_id.eq_ignore_ascii_case(chat_id) {
        return Err(ChatStoreError::Invalid(
            "writer-chat-id does not match the chat id".into(),
        ));
    }
    // a connection opened before this device's host name changed hands notes to the id it had then
    let mine = |owner: Option<&str>| {
        owner.is_some_and(|o| crate::device::is_own_replaced_id(device_id, o))
    };
    if !mine(meta.owner.as_deref()) || meta.owner_epoch != Some(expected_epoch) {
        return Err(ChatStoreError::Invalid(
            "the handoff note is not owned by this device at the expected epoch".into(),
        ));
    }
    let _guard = write_lock().lock();
    let existing = find(root, chat_id)?;
    let abs = match existing {
        Some(a) => {
            let disk = read_whole(&a)?;
            let disk_meta = meta_from_text(&disk)?
                .ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
            // the one ownership-shape rule: a malformed half-owned disk note (or one with only
            // `owner-at`) is refused, never overwritten as if it were legacy
            if !ownership_shape_ok(&disk_meta) {
                return Err(ownership_changed(&disk_meta));
            }
            let owned = disk_meta.owner.is_some();
            // one fence advance per handoff: a lower disk epoch is the pre-handoff state
            // (even when another owner wrote it, or legacy/unowned at epoch 0) and is
            // overwritten; a higher epoch moved past this handoff and refuses; at the same
            // epoch only an exact replay is an idempotent no-op: same-owner different bytes
            // refuse whatever the wall-clock `updated_at` says (it may skew), never rewind a
            // local edit.
            let disk_epoch = disk_meta.owner_epoch.unwrap_or(0);
            if disk_epoch > expected_epoch {
                return Err(ownership_changed(&disk_meta));
            }
            if disk_epoch == expected_epoch {
                if owned && !mine(disk_meta.owner.as_deref()) {
                    return Err(ownership_changed(&disk_meta));
                }
                if owned {
                    // a replayed adopt over an unchanged note is an idempotent no-op
                    if disk == markdown {
                        remember(root, chat_id, &a);
                        return finish(root, &a);
                    }
                    // same owner and epoch with different bytes: the local note moved on (or
                    // another adopter wrote it); equal epoch is never a safe overwrite
                    return Err(ownership_changed(&disk_meta));
                }
            }
            let a = confine_chat_abs(root, &a)?;
            write_exact(root, &a, markdown, on_write)?;
            a
        }
        None => create_chat_note(
            root,
            &meta,
            markdown,
            vault_ops::Origin::Mechanical,
            on_write,
        )?,
    };
    remember(root, chat_id, &abs);
    finish(root, &abs)
}

/// Put `before`, the note as it was, over `written`, the exact text one of the ownership writes
/// here left. A note that changed since is left alone and refused.
pub fn put_back(
    root: &Path,
    chat_id: &str,
    written: &str,
    before: &str,
    on_write: OnWrite,
) -> Result<()> {
    check_id(chat_id)?;
    let _guard = write_lock().lock();
    let abs = require(root, chat_id)?;
    let disk = read_whole(&abs)?;
    if disk != written {
        let meta = meta_from_text(&disk)?
            .ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
        return Err(ownership_changed(&meta));
    }
    write_exact(root, &abs, before, on_write)?;
    remember(root, chat_id, &abs);
    Ok(())
}

/// Take back a handoff its target declined: `before`, the note as it was with the session it had,
/// over `given`, the exact text [`handoff`] wrote. `device_id` owns it one epoch above `given`,
/// never at the old one: a sync may have carried `given` to another copy meanwhile, and the epoch
/// says which of the two is newer.
pub fn undo_handoff(
    root: &Path,
    chat_id: &str,
    given: &str,
    before: &str,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<()> {
    let epoch = meta_from_text(given)?
        .and_then(|m| m.owner_epoch)
        .and_then(|e| e.checked_add(1))
        .ok_or_else(|| ChatStoreError::Invalid("the note was not handed off".into()))?;
    let back = with_owner(before, device_id, epoch, now)?;
    put_back(root, chat_id, given, &back, on_write)
}

/// Take back a chat that `holder` was given at `epoch` and does not have, when the note as it was
/// before is not known any more: a [`handoff`] the other way, with the summary the note carries.
pub fn take_back(
    root: &Path,
    chat_id: &str,
    holder: &str,
    epoch: u32,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<()> {
    let (_, text) = load(root, chat_id)?;
    let body_start = chat_frontmatter(&text).map_or(0, |c| c.body_start);
    let comment = parse_body(&text[body_start..])
        .handoff
        .unwrap_or(HandoffComment {
            from: String::new(),
            from_name: None,
            to: String::new(),
            epoch: 0,
            at: 0,
            source: HandoffSource::Replay,
            reason: None,
            summary: String::new(),
        });
    let expected = ExpectedWriter::at(Some(holder.to_string()), Some(epoch));
    handoff(root, chat_id, &expected, device_id, comment, now, on_write).map(|_| ())
}

/// The one note write path, mechanical: the exact bytes are kept (no stamping, no rewrite).
fn write_exact(root: &Path, abs: &Path, markdown: &str, on_write: OnWrite) -> Result<()> {
    let mut exact = |t: String| {
        on_write.wrote(abs);
        Ok::<_, VaultOpError>(t)
    };
    vault_ops::write_note_at_shaped(
        root,
        abs,
        markdown,
        vault_ops::Origin::Mechanical,
        &mut exact,
    )?;
    Ok(())
}

fn section_starts(text: &str, from: usize) -> Vec<usize> {
    let mut v = Vec::new();
    let mut pos = from;
    for line in text[from..].split_inclusive('\n') {
        if header_role(line).is_some() {
            v.push(pos);
        }
        pos += line.len();
    }
    v
}

const TRUNCATED_TAIL: &str = "\n\n<!-- writer:truncated -->\n";

/// The byte offset where a trailing handoff comment line starts, if the note ends with one.
/// Only body lines count: frontmatter is never scanned for handoff comments.
fn trailing_handoff_start(text: &str) -> Option<usize> {
    let body_start = chat_frontmatter(text).map_or(0, |c| c.body_start);
    let end = super::chat_fold::trim_note_ws_end(text).len();
    if end <= body_start {
        return None;
    }
    let line_start = text[..end].rfind('\n').map_or(0, |i| i + 1);
    if line_start < body_start {
        return None;
    }
    let line = &text[line_start..end];
    parse_handoff_comment(line).map(|_| line_start)
}

/// `text` with every handoff-comment line removed from its body, preserving the rest (the same
/// lines `parse_body` skips). The frontmatter is never scanned: an indented comment-looking line
/// inside a YAML block scalar is user frontmatter, kept byte-identical. A trailing comment keeps
/// the store's single-final-newline form.
pub fn strip_handoff_comment(text: &str) -> String {
    let body_start = chat_frontmatter(text).map_or(0, |c| c.body_start);
    let head = &text[..body_start];
    let body = &text[body_start..];
    if !body.lines().any(is_handoff_comment_line) {
        return text.to_string();
    }
    let trailing = body
        .lines()
        .rev()
        .find(|l| !super::chat_fold::trim_note_ws(l).is_empty())
        .is_some_and(is_handoff_comment_line);
    let kept: String = body
        .split_inclusive('\n')
        .filter(|line| !is_handoff_comment_line(line))
        .collect();
    let mut out = String::with_capacity(text.len());
    out.push_str(head);
    if !trailing {
        out.push_str(&kept);
        return out;
    }
    out.push_str(kept.trim_end_matches('\n'));
    if !out.ends_with('\n') && !out.ends_with("---") {
        out.push('\n');
    }
    // keep the frontmatter separator intact when a body was there
    if out.ends_with("---") {
        out.push('\n');
    }
    out
}

/// Replace (or append) the trailing handoff comment of `text` with `comment`.
pub fn with_handoff_comment(text: &str, comment: &HandoffComment) -> String {
    let base = strip_handoff_comment(text);
    let line = comment.comment_line();
    let body_start = chat_frontmatter(&base).map_or(0, |c| c.body_start);
    let head = &base[..body_start];
    let body = base[body_start..].trim_end_matches('\n');
    let mut out = String::new();
    out.push_str(head);
    if super::chat_fold::trim_note_ws(body).is_empty() {
        out.push('\n');
    } else {
        out.push_str(body);
        out.push_str("\n\n");
    }
    out.push_str(&line);
    out.push('\n');
    out
}

/// Drop the oldest messages until the note fits `max` bytes, recording how many in a
/// `writer:trimmed` marker; a single message that is still too large is cut. The front matter
/// is never cut: a note whose front matter leaves no room for the marker, or for any message
/// header to survive, is refused.
pub fn bound_note(text: &str, max: usize) -> Result<String> {
    if text.len() <= max {
        return Ok(text.to_string());
    }
    if let Some(start) = trailing_handoff_start(text) {
        let tail = &text[start..];
        if super::chat_fold::trim_note_ws_end(tail).len() > max {
            return Err(ChatStoreError::Invalid(
                "the chat note's handoff comment is too large for its size limit".into(),
            ));
        }
        // Only the final trailing handoff comment is preserved. Any earlier handoff comment
        // lines in the core (a hand-edited note may hold thousands) are stripped once here,
        // never recursed per comment.
        let core = strip_handoff_comment(&text[..start]);
        let sep = usize::from(!core.is_empty() && !core.ends_with('\n'));
        let budget = max
            .checked_sub(tail.len() + sep)
            .ok_or_else(front_matter_too_large)?;
        let bounded = bound_core(&core, budget)?;
        let need_sep = !bounded.is_empty() && !bounded.ends_with('\n');
        let mut out = String::with_capacity(bounded.len() + usize::from(need_sep) + tail.len());
        out.push_str(&bounded);
        if need_sep {
            out.push('\n');
        }
        out.push_str(tail);
        if out.len() > max {
            return Err(front_matter_too_large());
        }
        return Ok(out);
    }
    bound_core(text, max)
}

/// [`bound_note`] on a note whose trailing handoff comment (if any) was already split off.
fn bound_core(text: &str, max: usize) -> Result<String> {
    let body_start = chat_frontmatter(text).map_or(0, |c| c.body_start);
    let head = &text[..body_start];
    if head.len() + TRUNCATED_TAIL.len() > max {
        return Err(front_matter_too_large());
    }
    let starts = section_starts(text, body_start);
    let Some(&first) = starts.first() else {
        return Ok(cut_at_boundary(text, max));
    };
    let before = &text[body_start..first];
    let already = parse_body(before).trimmed;
    // the parsed count is clamped to a valid u32 (out-of-range/negative -> 0) and the
    // dropped-count addition saturates at u32::MAX, never wraps
    let total_dropped =
        |dropped_now: usize| already.saturating_add(u32::try_from(dropped_now).unwrap_or(u32::MAX));
    // the chat's changed-notes list (paths and counts) sits before the first message too
    let session = before
        .lines()
        .find(|l| comment_payload(l, "session-changes").is_some())
        .map(|l| format!("{l}\n"))
        .unwrap_or_default();
    // Keep the longest suffix of whole sections that fits with the marker.
    let reserve = head.len() + 80 + session.len();
    if reserve > max {
        // The front matter and the changed-notes list leave no room for the marker. Drop the
        // list (the marker records the dropped count), still keep the newest whole sections and
        // cut only the oldest or the tail of the newest, never the front matter or newest start.
        let marker =
            |dropped: u32| format!("\n<!-- writer:trimmed {{\"messages\":{dropped}}} -->\n");
        let prefix_len =
            |dropped: u32| head.len() + usize::from(!head.ends_with('\n')) + marker(dropped).len();
        let mut keep_from = starts.len() - 1;
        let mut size = text.len() - starts[keep_from];
        while keep_from > 0 {
            let candidate = size + (starts[keep_from] - starts[keep_from - 1]);
            if prefix_len(total_dropped(keep_from - 1)) + candidate > max {
                break;
            }
            keep_from -= 1;
            size = candidate;
        }
        let dropped = total_dropped(keep_from);
        let mut out = String::with_capacity(prefix_len(dropped) + size);
        out.push_str(head);
        if !head.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&marker(dropped));
        out.push_str(&text[starts[keep_from]..]);
        if out.len() <= max {
            return Ok(out);
        }
        // The newest section alone is over the room left by the front matter and the marker, or
        // the marker itself does not fit: cut from the front of the body, keeping the newest text.
        let cut = if prefix_len(dropped) + TRUNCATED_TAIL.len() <= max {
            cut_at_boundary(&out, max)
        } else {
            cut_body_front(text, body_start, head, max)
        };
        return answer_bounded(cut);
    }
    let mut keep_from = starts.len() - 1;
    let mut size = text.len() - starts[keep_from];
    while keep_from > 0 {
        let candidate = size + (starts[keep_from] - starts[keep_from - 1]);
        if candidate + reserve > max {
            break;
        }
        keep_from -= 1;
        size = candidate;
    }
    let dropped = total_dropped(keep_from);
    let mut out = String::with_capacity(size + reserve);
    out.push_str(head);
    if !head.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "\n<!-- writer:trimmed {{\"messages\":{dropped}}} -->\n{session}\n"
    ));
    out.push_str(&text[starts[keep_from]..]);
    if out.len() > max {
        // One message alone is over the bound.
        return answer_bounded(cut_at_boundary(&out, max));
    }
    Ok(out)
}

fn front_matter_too_large() -> ChatStoreError {
    ChatStoreError::Invalid("the chat note's front matter is too large for its size limit".into())
}

/// A bounded chat note without a message header would replay nothing: refuse it like oversized
/// front matter (moving the cut forward cannot invent a header that is not there).
fn answer_bounded(text: String) -> Result<String> {
    let body_start = chat_frontmatter(&text).map_or(0, |c| c.body_start);
    if text[body_start..].lines().any(|l| header_role(l).is_some()) {
        Ok(text)
    } else {
        Err(front_matter_too_large())
    }
}

/// Cut `text` at `max - TRUNCATED_TAIL.len()`, on a character boundary; the caller has checked
/// that the front matter (`head`) fits before that point, so the cut never lands inside it.
fn cut_at_boundary(text: &str, max: usize) -> String {
    let mut cut = max.saturating_sub(TRUNCATED_TAIL.len()).min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}{TRUNCATED_TAIL}", &text[..cut])
}

/// Cut `text` from the front of its body, keeping `head` (the front matter) and the newest tail
/// that fits with the truncation marker. The caller has checked that `head` and
/// [`TRUNCATED_TAIL`] fit `max`.
fn cut_body_front(text: &str, body_start: usize, head: &str, max: usize) -> String {
    let tail_budget = max.saturating_sub(head.len() + TRUNCATED_TAIL.len());
    let mut start = text.len().saturating_sub(tail_budget).max(body_start);
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{}{}{TRUNCATED_TAIL}", head, &text[start..])
}

/// Whether a new note may be put into the folder at `root`: not when the vault is not there now (its
/// folder is gone, or the empty mount point of an unplugged disk is in its place). A note written
/// there is hidden when the disk comes back, and its chat then reads as deleted.
fn vault_is_here(root: &Path) -> Result<()> {
    Folder::open(root).map_err(cannot_tell)?;
    if vault_identity::is_stranger(root) && !shows_entries(root)? {
        return Err(cannot_tell("another folder is in its place"));
    }
    Ok(())
}

/// Makes the note of a chat that has none, its chats folder with it when missing, and answers where.
/// Never over another file: a name that is taken (by another chat with the same start of its id, or
/// by a note that lost the front matter naming its chat) gets a number after the slug, before the id
/// a lookup finds the note by. The path is confined with its links resolved; one that appears on the
/// way since is an error, never followed. An error while the vault is away ([`vault_is_here`]).
fn create_chat_note(
    root: &Path,
    meta: &ChatMeta,
    text: &str,
    origin: vault_ops::Origin,
    on_write: OnWrite,
) -> Result<PathBuf> {
    vault_is_here(root)?;
    let project = prop_str(&chat_properties(text)?, K_PROJECT_PATH);
    let dir = chats_dir(root, project.as_deref())?;
    let slug = slugify(&meta.title);
    vault_ops::first_free(&slug, vault_ops::Numbering::FromTwo, |slug| {
        let slug = slug.replace(' ', "-");
        let abs = dir.join(name_with_slug(meta.created_at, &slug, &meta.chat_id));
        #[cfg(test)]
        crate::commands::fs::run_before_rename(&abs);
        if vault_ops::taken(&abs) {
            let there = read_meta(&abs).ok().flatten();
            if there.is_some_and(|m| m.chat_id.eq_ignore_ascii_case(&meta.chat_id)) {
                // it came since the chat was looked for: the next try finds it
                return Err(cannot_tell("the note is there again"));
            }
            return Ok(None);
        }
        let abs = confine_chat_abs(root, &abs)?;
        let rel = rel_string(root, &abs)
            .ok_or_else(|| ChatStoreError::Invalid("a chat path is outside the vault".into()))?;
        let made = match origin {
            vault_ops::Origin::Edit => {
                let mut bound = |stamped: String| bounded_write(&abs, &stamped, on_write);
                vault_ops::create_note_shaped(root, &rel, &abs, text, Some(&mut bound))?.is_some()
            }
            vault_ops::Origin::Mechanical => {
                on_write.wrote(&abs);
                vault_ops::create_bytes_mechanical(root, &rel, &abs, text.as_bytes())?
            }
        };
        Ok(made.then_some(abs))
    })
}

/// The text a note's write commits, bounded after the stamp added its keys. The own-write marker is
/// recorded only once the bound accepts the text (a refusal writes nothing), still before the file
/// changes.
fn bounded_write(
    abs: &Path,
    stamped: &str,
    on_write: OnWrite,
) -> std::result::Result<String, VaultOpError> {
    let bounded =
        bound_note(stamped, MAX_NOTE_BYTES).map_err(|e| VaultOpError::Invalid(e.to_string()))?;
    on_write.wrote(abs);
    Ok(bounded)
}

/// Write the pane's note. `markdown` is a full note (frontmatter and body) produced by
/// `chat-note.ts`; its `writer-chat-id` must equal `chat_id`. A new chat is created in its
/// project's (or the vault's) chats folder; an existing note keeps its place, its name, its
/// user-added properties, and the title, pin and archive state its actions set.
#[cfg(test)]
pub fn save(
    root: &Path,
    chat_id: &str,
    markdown: &str,
    title_hint: Option<&str>,
) -> Result<ChatSummary> {
    let expected = current_writer(root, chat_id)?;
    save_with(root, chat_id, markdown, title_hint, &expected, &Quiet)
}

/// What a store function tells its caller about each file it is about to change or has changed
/// (written, renamed from or to, removed), as it does it: the glue marks them as Writer's own
/// writes so the watcher does not echo them back (this core has no watcher).
pub type OnWrite<'a> = &'a dyn Writes;

/// What the glue says about a store's files ([`OnWrite`]): it is told of each file about to be
/// written ([`Writes::wrote`]), and it MAY take over the one rename of a chat's file
/// ([`Writes::rename`]), so a chat's rename goes through the app's one rename machinery (links to
/// the note rewritten, `relocate`) while this core stays free of the index. A plain `Fn(&Path)`
/// is a `Writes` that renames the file as it is (tests, tools).
pub trait Writes {
    fn wrote(&self, path: &Path);
    /// The window this store call is for: what each window's pane last held of a chat is its own
    /// (a baseline per window, [`set_baseline`]). Tools and tests have none.
    fn window(&self) -> &str {
        ""
    }
    /// Rename a chat's file as `device` (the acting device id). Returns whether the links to it
    /// were rewritten (the mover had a ready index); when not, the store re-links the chat's
    /// children itself. The default is the app's one move (`relocate::move_path_filtered`) with
    /// no index, gated on `device` for the chat-note target and its referrers.
    fn rename(
        &self,
        root: &Path,
        from: &Path,
        to: &Path,
        device: Option<&str>,
    ) -> std::io::Result<bool> {
        crate::relocate::move_path_filtered(
            root,
            None,
            crate::relocate::MoveScope::Authorized,
            &from.to_string_lossy(),
            &to.to_string_lossy(),
            crate::relocate::LinkEdits::All(device),
        )
        .map(|m| m.links_updated)
        .map_err(std::io::Error::other)
    }
}

impl<F: Fn(&Path)> Writes for F {
    fn wrote(&self, path: &Path) {
        self(path)
    }
}

/// A [`Writes`] that watches nothing and renames the file as it is.
pub struct Quiet;

impl Writes for Quiet {
    fn wrote(&self, _: &Path) {}
}

/// The one window-label own-write marker: records every path the store writes so the watcher
/// does not echo it back, and reports the window the call is for. Shared by the desktop, the
/// host agent and the gateway engine (one place for own-write marking).
#[derive(Clone)]
pub struct WindowWrites {
    label: String,
    on_write: Arc<dyn Fn(&Path) + Send + Sync>,
}

impl WindowWrites {
    pub fn new(label: impl Into<String>, on_write: Arc<dyn Fn(&Path) + Send + Sync>) -> Self {
        Self {
            label: label.into(),
            on_write,
        }
    }

    /// The desktop/host form: mark the write on the window's workspace state when it is open.
    pub fn for_state(
        label: impl Into<String>,
        state: Option<Arc<crate::state::WorkspaceState>>,
    ) -> Self {
        Self::new(
            label,
            Arc::new(move |path| {
                if let Some(state) = &state {
                    crate::watcher::record_write(state, path);
                }
            }),
        )
    }
}

impl Writes for WindowWrites {
    fn wrote(&self, path: &Path) {
        (self.on_write)(path);
    }

    fn window(&self) -> &str {
        &self.label
    }
}

/// The writer a `save_with`/`action_with` acts as: the ownership pair it loaded (spec 3.1).
/// A legacy note with no owner keys is writable by any expectation; an owned note only by the
/// matching `(owner, epoch)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpectedWriter {
    pub owner: Option<String>,
    pub epoch: Option<u32>,
}

impl ExpectedWriter {
    pub fn none() -> Self {
        Self {
            owner: None,
            epoch: None,
        }
    }
    pub fn from_meta(meta: &ChatMeta) -> Self {
        Self {
            owner: meta.owner.clone(),
            epoch: meta.owner_epoch,
        }
    }
    pub fn at(owner: Option<String>, epoch: Option<u32>) -> Self {
        Self { owner, epoch }
    }
}

fn ownership_changed(meta: &ChatMeta) -> ChatStoreError {
    ChatStoreError::OwnershipChanged {
        owner: meta.owner.clone(),
        epoch: meta.owner_epoch,
    }
}

/// The fence of a regular write: the expectation is what the writer loaded. An owned disk must
/// match its owner and epoch exactly; a legacy disk (no owner keys) is only writable by a writer
/// that loaded the legacy state (no expectation), never by a stale owned one. A disk carrying
/// only one of the two ownership keys is malformed and refused.
fn check_writer(disk: &ChatMeta, expected: &ExpectedWriter) -> Result<()> {
    if !ownership_shape_ok(disk) {
        return Err(ownership_changed(disk));
    }
    if disk.owner.is_none() {
        return if expected.owner.is_none() && expected.epoch.is_none() {
            Ok(())
        } else {
            Err(ownership_changed(disk))
        };
    }
    if disk.owner != expected.owner || disk.owner_epoch != expected.epoch {
        return Err(ownership_changed(disk));
    }
    Ok(())
}

/// The strict fence of ownership changes (`handoff`): the expected pair must be complete (a
/// legacy note has no owner to hand off from) and both values must match exactly (so a legacy
/// disk, whose owner pair is absent, never matches).
fn check_exact(disk: &ChatMeta, expected: &ExpectedWriter) -> Result<()> {
    if expected.owner.is_none() || expected.epoch.is_none() {
        return Err(ChatStoreError::Invalid(
            "a handoff needs the current owner and epoch".into(),
        ));
    }
    if disk.owner != expected.owner || disk.owner_epoch != expected.epoch {
        return Err(ownership_changed(disk));
    }
    Ok(())
}

/// The expectation of a writer that just loaded the chat on disk (`save`/`action` test helpers).
#[cfg(test)]
fn current_writer(root: &Path, chat_id: &str) -> Result<ExpectedWriter> {
    let Some(abs) = find(root, chat_id)? else {
        return Ok(ExpectedWriter::none());
    };
    let text = read_whole(&abs)?;
    Ok(meta_from_text(&text)?
        .as_ref()
        .map_or_else(ExpectedWriter::none, ExpectedWriter::from_meta))
}

/// [`save_with`] that also enforces the acting `device` owns the note under the store's write
/// lock (one check at the write path, no check-then-write gap; spec 3.1).
#[allow(clippy::too_many_arguments)]
pub fn save_with_device(
    root: &Path,
    chat_id: &str,
    markdown: &str,
    title_hint: Option<&str>,
    expected: &ExpectedWriter,
    device: Option<&str>,
    on_write: OnWrite,
) -> Result<ChatSummary> {
    check_id(chat_id)?;
    if markdown.len() > MAX_READ_BYTES as usize {
        return Err(ChatStoreError::Invalid("chat note is too large".into()));
    }
    // one text for the carry, the baseline and the disk's note: the note ends in one `\n`
    let markdown = finish_newline(&markdown.replace("\r\n", "\n"));
    if chat_frontmatter(&markdown).is_none() {
        return Err(ChatStoreError::Invalid(
            "a chat note needs frontmatter".into(),
        ));
    }
    let incoming = chat_properties(&markdown)?;
    match prop_str(&incoming, K_ID) {
        Some(id) if id.eq_ignore_ascii_case(chat_id) => {}
        _ => {
            return Err(ChatStoreError::Invalid(
                "writer-chat-id does not match the chat id".into(),
            ))
        }
    }
    let now = now_ms();
    let _guard = write_lock().lock();
    let existing = if take_missing_hint(root, chat_id) {
        None
    } else {
        find(root, chat_id)?
    };
    let window = on_write.window();
    let text = match &existing {
        Some(abs) => {
            let disk = read_whole(abs)?;
            let disk_meta = meta_from_text(&disk)?
                .ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
            if let Some(device) = device {
                owner_allows(&disk_meta, Some(device))?;
            }
            check_writer(&disk_meta, expected)?;
            // links someone else rewrote in the note since the pane last sent it (a `writer
            // move`, a rename in the sidebar or in Obsidian, git) are kept: the pane's text is
            // older. The pane's preview and automatic title quote its old text: the disk's stay.
            let carried = carry_outside_link_changes(root, chat_id, window, &disk, &markdown);
            match carried {
                Some(text) => merge_into_existing(&disk, &text, &incoming, &[K_PREVIEW, K_TITLE])?,
                None => merge_into_existing(&disk, &markdown, &incoming, &[])?,
            }
        }
        None => {
            // a missing note cannot be recreated by a writer that loaded an owned state: the
            // note it knew is gone (deleted elsewhere or lost in a sync), a distinct missing
            // note error, never an ownership handoff (spec 3.1); only an unowned expectation
            // may create one (the pane's "save as new note")
            if expected.owner.is_some() || expected.epoch.is_some() {
                return Err(ChatStoreError::NotFound(chat_missing_message().to_string()));
            }
            let mut t = markdown.clone();
            let title = prop_str(&incoming, K_TITLE)
                .or_else(|| title_hint.map(str::to_string))
                .map(|s| clean_title(&s))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "New chat".into());
            t = set(&t, K_TITLE, &json!(title))?;
            if prop_i64(&incoming, K_CREATED).is_none() {
                t = set(&t, K_CREATED, &json!(now))?;
            }
            if prop_i64(&incoming, K_UPDATED).is_none() {
                t = set(&t, K_UPDATED, &json!(now))?;
            }
            for key in [K_OWNER, K_OWNER_EPOCH, K_OWNER_AT] {
                t = remove_optional_key(&t, key)?;
            }
            t
        }
    };
    // a first save only: a rename of the parent re-links its children (`relocate` rewrites the link), and an
    // existing child of a deleted parent would otherwise walk the vault on every save
    let text = if existing.is_none() {
        with_parent_link(root, &text)?
    } else {
        text
    };
    let text = finish_newline(&text);
    let meta =
        meta_from_text(&text)?.ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
    let edit = vault_ops::Origin::Edit;
    let abs = match existing {
        Some(a) => {
            let abs = confine_chat_abs(root, &a)?;
            let mut bound = |stamped: String| {
                bounded_write(&abs, &stamped, on_write).map(|b| keep_unchanged_stamp(&abs, b))
            };
            vault_ops::write_note_at_shaped(root, &abs, &text, edit, &mut bound)?;
            abs
        }
        None => create_chat_note(root, &meta, &text, edit, on_write)?,
    };
    remember(root, chat_id, &abs);
    // what the pane holds is what it sent, not what the store wrote (the carry is not its text)
    set_baseline(root, chat_id, window, body_of(&markdown));
    Ok(summary_of(root, &abs, &meta))
}

/// [`save_with_device`] without a device fence (callers that already fenced the write, tools
/// and tests).
pub fn save_with(
    root: &Path,
    chat_id: &str,
    markdown: &str,
    title_hint: Option<&str>,
    expected: &ExpectedWriter,
    on_write: OnWrite,
) -> Result<ChatSummary> {
    save_with_device(
        root, chat_id, markdown, title_hint, expected, None, on_write,
    )
}

/// Create a new host-owned chat note in one locked write, built through the shared fold
/// (`chat_fold::build_note`) and already owned by `device_id` with epoch 1 (no unowned window and
/// no hand-written frontmatter keys). `project_name` is the display name of the project folder
/// `project_path`; `model` overrides the chat's model when set.
#[allow(clippy::too_many_arguments)]
pub fn create_owned(
    root: &Path,
    chat_id: &str,
    project_name: Option<&str>,
    project_path: Option<&str>,
    backend: Option<&str>,
    model: Option<&str>,
    device_id: &str,
    now: i64,
    on_write: OnWrite,
) -> Result<ChatMeta> {
    check_id(chat_id)?;
    if !valid_owner_id(device_id) {
        return Err(ChatStoreError::Invalid(
            "the owning device id is not a valid one-line device id".into(),
        ));
    }
    let backend_id = backend
        .map(str::trim)
        .filter(|b| !b.is_empty())
        .unwrap_or("claude");
    let mut note = super::chat_fold::new_note_state(chat_id, project_path, now, backend_id);
    note.meta.project = project_name
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(str::to_string);
    // a brand-new chat has no session yet: the note carries no session id until the first
    // SessionStarted writes it (a pre-seeded chat-id session id would be resumed on first start)
    note.meta.session_id = None;
    note.meta.owner = Some(device_id.to_string());
    note.meta.owner_epoch = Some(1);
    note.meta.owner_at = Some(now);
    let chat = super::chat_fold::BuildChat {
        title: "New chat".into(),
        project_path: project_path.map(str::to_string),
        backend_id: Some(backend_id.to_string()),
        session: None,
        resume_session_id: None,
        reported_model: None,
    };
    let chosen = model
        .map(str::trim)
        .filter(|m| !m.is_empty())
        .map(|m| Some(m.to_string()));
    let built = super::chat_fold::build_note(&chat, &note, now, chosen);
    let markdown = finish_newline(&built.markdown.replace("\r\n", "\n"));
    let _guard = write_lock().lock();
    if find(root, chat_id)?.is_some() {
        return Err(ChatStoreError::Invalid(
            "a chat note with this id already exists".into(),
        ));
    }
    let text = with_parent_link(root, &markdown)?;
    let text = finish_newline(&text);
    let meta =
        meta_from_text(&text)?.ok_or_else(|| ChatStoreError::Invalid("not a chat note".into()))?;
    if meta.owner.as_deref() != Some(device_id) || meta.owner_epoch != Some(1) {
        return Err(ChatStoreError::Invalid(
            "the new chat note is not owned by this device".into(),
        ));
    }
    let abs = create_chat_note(root, &meta, &text, vault_ops::Origin::Edit, on_write)?;
    remember(root, chat_id, &abs);
    set_baseline(root, chat_id, on_write.window(), body_of(&markdown));
    Ok(meta)
}

/// The note's text with the two owned timestamp lines taken out, `None` when its front matter
/// cannot be read.
fn timestamp_free(text: &str) -> Option<String> {
    let props = chat_properties(text).ok()?;
    let has_key = props
        .iter()
        .any(|p| crate::note_stamp::is_stamp_key(&p.name));
    crate::note_stamp::stamp_text(text, has_key)
}

/// `bounded` over the note already on disk at `abs`: the disk's text when only the two timestamp
/// keys differ, so re-saving the same oversized chat that retains exactly the same content does
/// not advance `updated_at`; `bounded` itself when the retained content changed.
fn keep_unchanged_stamp(abs: &Path, bounded: String) -> String {
    let Ok(disk) = vault_ops::read_text(abs) else {
        return bounded;
    };
    let same = timestamp_free(&bounded)
        .zip(timestamp_free(&disk))
        .is_some_and(|(a, b)| a == b);
    if same {
        disk
    } else {
        bounded
    }
}

fn body_of(text: &str) -> &str {
    &text[chat_frontmatter(text).map_or(0, |c| c.body_start)..]
}

/// What each window's pane last held of a chat's body: the body it last SENT (the store's save
/// is not its text: a carried link is the disk's), or last adopted ([`load_for_pane`],
/// [`adopt_for_pane`]). In memory, bounded by count and by bytes (the oldest is dropped), never
/// on disk. Keyed by vault, window and chat: two windows on one chat hold their own.
const BASELINES: usize = 256;
const BASELINE_BYTES: usize = 16 * 1024 * 1024;

type BaselineKey = (PathBuf, String, String);
type Baselines = std::collections::VecDeque<(BaselineKey, String)>;

fn baselines() -> &'static Mutex<Baselines> {
    static B: OnceLock<Mutex<Baselines>> = OnceLock::new();
    B.get_or_init(Default::default)
}

fn baseline_key(root: &Path, window: &str, id: &str) -> BaselineKey {
    (root.to_path_buf(), window.to_string(), id.to_string())
}

fn set_baseline(root: &Path, id: &str, window: &str, body: &str) {
    let key = baseline_key(root, window, id);
    let mut b = baselines().lock();
    b.retain(|(k, _)| *k != key);
    b.push_back((key, body.to_string()));
    let mut bytes: usize = b.iter().map(|(_, v)| v.len()).sum();
    while b.len() > BASELINES || bytes > BASELINE_BYTES {
        let Some((_, v)) = b.pop_front() else { break };
        bytes -= v.len();
    }
}

fn baseline(root: &Path, id: &str, window: &str) -> Option<String> {
    let key = baseline_key(root, window, id);
    baselines()
        .lock()
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| v.clone())
}

/// `pane` (the whole note the pane sends) with the links someone else rewrote in the note on
/// disk since the pane last sent it: the body on disk differs from the baseline, and
/// `linkfix::retarget_links` proves the difference is only retargeted links and carries the new
/// targets to the same links of the pane's text (by position, byte-minimal; only links, the pane
/// owns the messages). Whoever rewrote them, `relocate` or not. The baseline stays the pane's
/// own text, so every later save carries again until the pane adopts the disk's text. `None`: no
/// change to carry, no baseline (a fresh process that has not loaded or saved this chat), or the
/// proof failed: the pane's text as it is.
fn carry_outside_link_changes(
    root: &Path,
    id: &str,
    window: &str,
    disk: &str,
    pane: &str,
) -> Option<String> {
    let base = baseline(root, id, window)?;
    let disk_body = body_of(disk);
    if disk_body == base {
        return None;
    }
    let start = chat_frontmatter(pane).map_or(0, |c| c.body_start);
    let body = crate::relocate::linkfix::retarget_links(&pane[start..], &base, disk_body)?;
    Some(format!("{}{body}", &pane[..start]))
}

/// [`load`] for the pane of `window`: the body handed to it is what it holds from now, so a later
/// save can tell what changed on disk behind its back.
pub fn load_for_pane(root: &Path, chat_id: &str, window: &str) -> Result<(ChatSummary, String)> {
    let loaded = load(root, chat_id)?;
    set_baseline(root, chat_id, window, body_of(&loaded.1));
    Ok(loaded)
}

/// The pane of `window` adopted the note's text `markdown` (a reload it accepted): that is what
/// it holds now. A reload the pane declines does not call this. The call comes after the pane
/// took the text, so a turn may have started and saved meanwhile: the baseline is then older than
/// the pane. That can only make the next carry's proof fail (the pane's text stands), never
/// retarget a wrong link.
pub fn adopt_for_pane(root: &Path, chat_id: &str, window: &str, markdown: &str) {
    set_baseline(
        root,
        chat_id,
        window,
        body_of(&finish_newline(&markdown.replace("\r\n", "\n"))),
    );
}

/// The note with its `branched-from` link set to the parent's CURRENT file name: Rust is the only
/// writer of the link (the pane sends only the parent's id, `writer-chat-parent`), so a rename
/// of the parent before the child's first save, or a stale link in it, never survives that first
/// save (later renames are `relocate`'s). A note with no parent, or whose parent is not
/// found, is returned as it is.
fn with_parent_link(root: &Path, text: &str) -> Result<String> {
    let Some(parent_id) = meta_from_text(text)?.and_then(|m| m.parent_id) else {
        return Ok(text.to_string());
    };
    if !is_valid_chat_id(&parent_id) {
        return Ok(text.to_string());
    }
    let Some(link) = find(root, &parent_id)?.and_then(|p| link_to(&p)) else {
        return Ok(text.to_string());
    };
    let current = chat_properties(text)?;
    if prop_str(&current, PROP_BRANCHED_FROM).as_deref() == Some(link.as_str()) {
        return Ok(text.to_string());
    }
    Ok(patch::set_property(
        text,
        PROP_BRANCHED_FROM,
        &json!(link),
        None,
    )?)
}

fn finish_newline(text: &str) -> String {
    let mut s = text.trim_end_matches('\n').to_string();
    s.push('\n');
    s
}

/// The existing note's frontmatter patched with the incoming `writer-chat-*` values, followed by
/// the incoming body.
fn merge_into_existing(
    existing: &str,
    incoming_text: &str,
    incoming: &[NoteProperty],
    keep_disk: &[&str],
) -> Result<String> {
    let current = chat_properties(existing)?;
    // a title chosen by the user or by the automatic titler is never overwritten by a save
    let title_locked = prop_bool(&current, K_RENAMED) || prop_bool(&current, K_TITLE_AUTO);
    let mut t = existing.to_string();
    if chat_frontmatter(&t).is_none() {
        // A chat note whose frontmatter the user deleted: start over from the pane's copy.
        return Ok(incoming_text.to_string());
    }
    for p in incoming {
        if !p.name.starts_with("writer-chat-") {
            continue;
        }
        // ownership writes belong to `claim_if_unowned` and `handoff` alone
        if matches!(p.name.as_str(), K_OWNER | K_OWNER_EPOCH | K_OWNER_AT) {
            continue;
        }
        let owned = ACTION_OWNED.contains(&p.name.as_str());
        if owned && (p.name != K_TITLE || title_locked) {
            continue;
        }
        // the pane's preview and title quote text a carried link has since changed
        if keep_disk.contains(&p.name.as_str()) {
            continue;
        }
        if p.name == K_TITLE {
            let title = clean_title(p.value.as_str().unwrap_or(""));
            if title.is_empty() {
                continue;
            }
            t = set(&t, &p.name, &json!(title))?;
        } else {
            t = set(&t, &p.name, &p.value)?;
        }
    }
    let head = &t[..chat_frontmatter(&t).map_or(0, |c| c.body_start)];
    let body = &incoming_text[chat_frontmatter(incoming_text).map_or(0, |c| c.body_start)..];
    Ok(format!("{head}{body}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatAction {
    Rename,
    /// Apply an automatic title once: a no-op when the user renamed the chat or a title was
    /// already applied automatically.
    AutoTitle,
    /// The user asked for a new automatic title (history "Regenerate title"): overwrites any
    /// title, user-set included, and leaves an automatic one (`writer-chat-title-auto` set, the
    /// rename flag removed) so a later manual rename wins again.
    RegenerateTitle,
    Pin,
    Unpin,
    Archive,
    Unarchive,
    Delete,
}

/// Apply an action. Returns the updated summary, `None` after a delete. On the desktop `permanent`
/// skips the trash (`open_folder::trash`); only tests ask for it. On a host both ways go to the
/// vault's `.writer/trash`.
#[cfg(test)]
pub fn action(
    root: &Path,
    chat_id: &str,
    action: ChatAction,
    title: Option<&str>,
    permanent: bool,
) -> Result<Option<ChatSummary>> {
    let expected = current_writer(root, chat_id)?;
    action_with(
        root, chat_id, action, title, permanent, &expected, None, &Quiet,
    )
}

/// [`action`] telling `on_write` of every file it touches: the chat's note (and, for a rename, its
/// new name) and each child note whose link it rewrites. `device` is the acting device id
/// (the writer's identity): it guards child relinking after a rename, never `expected.owner`
/// (a legacy parent has no owner while its children may be owned by this device); `expected`
/// stays the parent note's own ownership fence.
#[allow(clippy::too_many_arguments)]
pub fn action_with(
    root: &Path,
    chat_id: &str,
    action: ChatAction,
    title: Option<&str>,
    permanent: bool,
    expected: &ExpectedWriter,
    device: Option<&str>,
    on_write: OnWrite,
) -> Result<Option<ChatSummary>> {
    check_id(chat_id)?;
    let mut attached = Vec::new();
    let done = {
        let _guard = write_lock().lock();
        apply_action(
            root,
            chat_id,
            action,
            title,
            permanent,
            expected,
            device,
            on_write,
            &mut attached,
        )?
    };
    // the notes of the whole vault are looked through for them: no other chat waits for that
    if !attached.is_empty() {
        let files = own_files(root, chat_id, &attached);
        delete_files(root, &files, permanent, on_write);
    }
    Ok(done)
}

/// `action` under the write lock. A delete leaves the files the chat's messages listed in `attached`.
#[allow(clippy::too_many_arguments)]
fn apply_action(
    root: &Path,
    chat_id: &str,
    action: ChatAction,
    title: Option<&str>,
    permanent: bool,
    expected: &ExpectedWriter,
    device: Option<&str>,
    on_write: OnWrite,
    attached: &mut Vec<String>,
) -> Result<Option<ChatSummary>> {
    let abs = require(root, chat_id)?;
    let abs = confine_chat_abs(root, &abs)?;
    let disk_meta = read_meta(&abs)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    check_writer(&disk_meta, expected)?;
    // the acting device may only write a note it owns: a loaded expectation is not an
    // identity (a foreign caller could pass the disk's own fence)
    if let Some(device) = device {
        owner_allows(&disk_meta, Some(device))?;
        if !matches!(action, ChatAction::Delete)
            && disk_meta.owner.as_deref() != Some(device)
            && disk_meta
                .owner
                .as_deref()
                .is_some_and(|o| crate::device::is_own_replaced_id(device, o))
        {
            reclaim_meta(root, &abs, &disk_meta, device, now_ms(), on_write)?;
        }
    }
    let done = |s: ChatSummary| Some(s);
    match action {
        ChatAction::Delete => {
            // read while the note is there; one that cannot be read takes no file with it
            let listed = read_whole(&abs).map(|text| turns_of(&text));
            on_write.wrote(&abs);
            crate::commands::fs::delete_resolved(root, &abs, permanent)
                .map_err(|e| ChatStoreError::Io(e.to_string()))?;
            forget(root, chat_id);
            let key = (root.to_path_buf(), chat_id.to_string());
            attached_here().lock().remove(&key);
            deleted_here().lock().insert(key);
            attached.extend(
                listed
                    .into_iter()
                    .flatten()
                    .flat_map(|turn| turn.images.unwrap_or_default()),
            );
            Ok(None)
        }
        ChatAction::Rename => set_title(
            root,
            &abs,
            chat_id,
            title,
            TitleSource::User,
            device,
            on_write,
        ),
        ChatAction::AutoTitle => {
            let meta = read_meta(&abs)?.ok_or_else(|| {
                ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into())
            })?;
            if meta.title_source() != TitleSource::None {
                return finish(root, &abs).map(done);
            }
            set_title(
                root,
                &abs,
                chat_id,
                title,
                TitleSource::Auto,
                device,
                on_write,
            )
        }
        ChatAction::RegenerateTitle => set_title(
            root,
            &abs,
            chat_id,
            title,
            TitleSource::Auto,
            device,
            on_write,
        ),
        ChatAction::Pin | ChatAction::Unpin => {
            let pinned = action == ChatAction::Pin;
            on_write.wrote(&abs);
            vault_ops::edit_note(root, &abs, |t| {
                patch::set_property(t, K_PINNED, &json!(pinned), None)
            })?;
            finish(root, &abs).map(done)
        }
        ChatAction::Archive | ChatAction::Unarchive => {
            let value = if action == ChatAction::Archive {
                json!(now_ms())
            } else {
                Value::Null
            };
            on_write.wrote(&abs);
            vault_ops::edit_note(root, &abs, |t| {
                patch::set_property(t, K_ARCHIVED_AT, &value, None)
            })?;
            finish(root, &abs).map(done)
        }
    }
}

/// Vault-relative paths by vault and chat id.
type AttachedByChat = HashMap<(PathBuf, String), HashSet<String>>;

/// The files each chat of this process sent a message with, whether or not its note says so yet: the
/// pane saves a note a while after the message went.
fn attached_here() -> &'static Mutex<AttachedByChat> {
    static ATTACHED: OnceLock<Mutex<AttachedByChat>> = OnceLock::new();
    ATTACHED.get_or_init(Default::default)
}

/// A message of the chat carries the files at `paths` (vault-relative). Called before it is sent, so
/// no delete of another chat takes one of them.
pub fn attached<'a>(root: &Path, chat_id: &str, paths: impl Iterator<Item = &'a str>) {
    let mut paths = paths.map(str::to_string).peekable();
    if paths.peek().is_some() {
        attached_here()
            .lock()
            .entry((root.to_path_buf(), chat_id.to_string()))
            .or_default()
            .extend(paths);
    }
}

/// `text` as a file's name is looked for in it: without the ways a link, an HTML attribute or a JSON
/// string writes a character differently, and without case.
fn loose(text: &str) -> String {
    let decoded = crate::index::markdown::percent_decode(text);
    crate::index::resolve::lower(&decoded.replace("&amp;", "&").replace('\\', ""))
}

/// Does `text` (its [`loose`] form) name `file`? By its bare name, anywhere: a mention in prose keeps
/// a file too, rather one too many kept than one lost.
fn names_file(text: &str, file: &Path) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else {
        return true;
    };
    // a `%` of the name itself is decoded in a link that wrote it as it is, not in one that encoded it
    text.contains(&loose(name)) || text.contains(&crate::index::resolve::lower(name))
}

/// Can the file at vault-relative `rel` name another one: what a rename rewrites links in, and
/// Obsidian's canvases, which Writer does not rewrite.
fn can_name_files(rel: &str) -> bool {
    crate::index::kinds::link_kind_of(rel).is_some() || rel.to_lowercase().ends_with(".canvas")
}

/// What is read of the vault, in all, to learn whether a deleted chat's files are named elsewhere.
const MAX_NAMED_BYTES: u64 = 1024 * 1024 * 1024;

/// Those of `attached` (what a deleted chat's messages listed) that go with it: the files of the
/// chats' `assets` folders that nothing else in the vault names, no note, no other chat (a branch
/// names its parent's), no message on its way. None of them when that cannot be told: a folder or a
/// note that could not be read may name them. A file of the vault that was attached where it is
/// belongs to no chat. Blocking: it reads the vault's notes until each file was found named.
fn own_files(root: &Path, chat_id: &str, attached: &[String]) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = Vec::new();
    for rel in attached {
        let Ok(file) = confine_chat(root, rel) else {
            continue;
        };
        let assets = file.parent().filter(|dir| {
            dir.file_name()
                .is_some_and(|name| name == super::files::ASSETS_DIR)
        });
        let in_chats = assets.and_then(Path::parent).is_some_and(|dir| {
            dir.file_name()
                .is_some_and(|name| name == PROJECT_CHATS_DIR)
                || dir == root.join(VAULT_CHATS_DIR)
        });
        let is_file = std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file());
        if in_chats && is_file && !files.contains(&file) {
            files.push(file);
        }
    }
    for ((of, chat), sent) in attached_here().lock().iter() {
        if of == root && chat != chat_id {
            files.retain(|file| !sent.iter().any(|path| names_file(&loose(path), file)));
        }
    }
    if files.is_empty() {
        return files;
    }
    let mut problem = Problem::default();
    let mut notes = Vec::new();
    for dir in walk_vault(root, &mut problem, Some(&mut notes)) {
        match std::fs::read_dir(&dir) {
            Ok(entries) => {
                for entry in entries {
                    match entry {
                        Ok(entry) => notes.push(entry.path()),
                        Err(e) => problem.note_in_chats(e),
                    }
                }
            }
            Err(e) => problem.note_in_chats(e),
        }
    }
    let gone = |e: &std::io::Error| e.kind() == std::io::ErrorKind::NotFound;
    let mut left = MAX_NAMED_BYTES;
    for note in notes {
        if files.is_empty() || problem.first.is_some() {
            break;
        }
        if !rel_string(root, &note).is_none_or(|rel| can_name_files(&rel)) {
            continue;
        }
        match read_whole(&note) {
            Ok(text) => {
                left = left.saturating_sub(text.len() as u64);
                if left == 0 {
                    problem.note("too much to read");
                }
                let text = loose(&text);
                files.retain(|file| !names_file(&text, file));
            }
            // gone since the folder was listed: it names nothing
            Err(_) if std::fs::symlink_metadata(&note).is_err_and(|e| gone(&e)) => {}
            Err(e) => problem.note(e),
        }
    }
    if problem.first.is_some() && !files.is_empty() {
        log::warn!(
            "agent chats: {} file(s) of a deleted chat stay: not every note could be read",
            files.len()
        );
        files.clear();
    }
    files
}

/// Deletes a chat's own files the way its note went (the trash, unless `permanent`). The chat is gone
/// already, so one that cannot go is only logged, by count.
fn delete_files(root: &Path, files: &[PathBuf], permanent: bool, on_write: OnWrite) {
    let failed = files
        .iter()
        .filter(|file| {
            on_write.wrote(file);
            crate::commands::fs::delete_resolved(root, file, permanent).is_err()
        })
        .count();
    if failed > 0 {
        log::warn!("agent chats: {failed} file(s) of a deleted chat could not be deleted");
    }
}

/// The one title writer (rename, automatic, regenerated): sets `writer-chat-title` and the flag of
/// `source`, renames the file's slug. `User` sets the rename flag; `Auto` sets the automatic flag
/// and removes the rename flag (the title is no longer the user's).
fn set_title(
    root: &Path,
    abs: &Path,
    chat_id: &str,
    title: Option<&str>,
    source: TitleSource,
    writer_device: Option<&str>,
    on_write: OnWrite,
) -> Result<Option<ChatSummary>> {
    let title = clean_title(title.unwrap_or(""));
    if title.is_empty() {
        return Err(ChatStoreError::Invalid(
            "a chat title cannot be empty".into(),
        ));
    }
    on_write.wrote(abs);
    vault_ops::edit_note(root, abs, |t| {
        let t = patch::set_property(t, K_TITLE, &json!(title), None)?;
        if source == TitleSource::User {
            return patch::set_property(&t, K_RENAMED, &json!(true), None);
        }
        let t = patch::set_property(&t, K_TITLE_AUTO, &json!(true), None)?;
        match patch::remove_property(&t, K_RENAMED) {
            Err(PatchError::NotFound(_)) => Ok(t),
            other => other,
        }
    })?;
    let abs = rename_file_to_title(root, abs, chat_id, &title, writer_device, on_write);
    finish(root, &abs).map(Some)
}

fn finish(root: &Path, abs: &Path) -> Result<ChatSummary> {
    let meta = read_meta(abs)?
        .ok_or_else(|| ChatStoreError::Invalid("not a chat note (no writer-chat-id)".into()))?;
    remember(root, &meta.chat_id, abs);
    Ok(summary_of(root, abs, &meta))
}

/// Best effort: give the file the slug of the new title, keeping the date and the id8. A name
/// collision or a failed rename leaves the file where it is (identity is the frontmatter id).
/// Returns the file's path now. The rename is `Writes::rename`: the glue's is `relocate`, which
/// also rewrites every link to the chat (a child's `branched-from` included).
fn rename_file_to_title(
    root: &Path,
    abs: &Path,
    chat_id: &str,
    title: &str,
    writer_device: Option<&str>,
    on_write: OnWrite,
) -> PathBuf {
    let same = abs.to_path_buf();
    let Ok(Some(meta)) = read_meta(abs) else {
        return same;
    };
    let Some(dir) = abs.parent() else {
        return same;
    };
    let target = dir.join(file_name(meta.created_at, title, chat_id));
    if target == abs || target.exists() {
        return same;
    }
    on_write.wrote(&target);
    match on_write.rename(root, abs, &target, writer_device) {
        Ok(_) => {
            remember(root, chat_id, &target);
            // `relocate` rewrote the links it saw; the index can lag a fresh branch (or be absent):
            // the children's `branched-from` is checked either way, and left alone when right
            relink_children(root, chat_id, &target, writer_device, on_write);
            target
        }
        Err(e) => {
            log::warn!(
                "agent chats: a chat file was not renamed to its title ({})",
                e.kind()
            );
            // a move whose rollback failed leaves the file at its new name (`ApplyError.moved`):
            // the disk is the truth, so the target is where the chat is now
            if !abs.exists() && target.is_file() {
                remember(root, chat_id, &target);
                return target;
            }
            same
        }
    }
}

/// The text of the wiki link to the chat note at `abs`: `[[<file name without .md>]]`.
pub fn link_to(abs: &Path) -> Option<String> {
    Some(format!("[[{}]]", abs.file_stem()?.to_str()?))
}

/// After a rename, every child's `branched-from` is made the chat's new file name, found by a
/// bounded scan of the chats folders (no index: this core has none), and a child that is right
/// already (`relocate` rewrote it) is not written. It covers a rename with no ready index, and an
/// index that lags a branch made a moment ago. It runs under the write lock (a rename runs inside
/// it), so a child is written without taking it again.
/// Best effort and quiet: a child that cannot be read or written keeps its old link, and the
/// count is all that is logged.
fn relink_children(
    root: &Path,
    parent_id: &str,
    parent_abs: &Path,
    writer_device: Option<&str>,
    on_write: OnWrite,
) {
    let Some(link) = link_to(parent_abs) else {
        return;
    };
    let value = json!(link);
    let mut failed = 0usize;
    let mut skipped = 0usize;
    for dir in all_chat_dirs(root) {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|e| e != "md")
                || !entry.file_type().is_ok_and(|t| t.is_file())
            {
                continue;
            }
            let Some(child_meta) = read_meta(&path).ok().flatten() else {
                continue;
            };
            let is_child = child_meta
                .parent_id
                .as_deref()
                .is_some_and(|p| p.eq_ignore_ascii_case(parent_id));
            if !is_child {
                continue;
            }
            // spec 3.1: a note owned by another device (or half-owned) is read-only here
            if owner_allows(&child_meta, writer_device).is_err() {
                skipped += 1;
                continue;
            }
            let right = read_whole(&path)
                .ok()
                .and_then(|t| chat_properties(&t).ok())
                .is_some_and(|props| {
                    prop_str(&props, PROP_BRANCHED_FROM).as_deref() == Some(link.as_str())
                });
            if right {
                continue;
            }
            let Ok(path) = confine_chat_abs(root, &path) else {
                continue;
            };
            on_write.wrote(&path);
            let written = vault_ops::rewrite_note(root, &path, |t| {
                patch::set_property(t, PROP_BRANCHED_FROM, &value, None)
            });
            if written.is_err() {
                failed += 1;
            }
        }
    }
    if skipped > 0 {
        log::debug!(
            "agent chats: {skipped} branched chat(s) skipped after a rename (read-only on this device)"
        );
    }
    if failed > 0 {
        log::warn!("agent chats: {failed} branched chat(s) kept an old parent link after a rename");
    }
}

// ---------------------------------------------------------------------------------------------
// Resume

/// Does a CLI error text mean "this session id is unknown to the CLI" (a different machine,
/// cleaned transcripts)? Matched loosely so a reworded message still works; the runner logs only
/// the fact, never the text.
pub fn is_session_missing(message: &str) -> bool {
    let m = message.to_lowercase();
    m.contains("no conversation found")
        || m.contains("conversation not found")
        || (m.contains("session") && (m.contains("not found") || m.contains("no such")))
        || m.contains("could not find session")
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReplaySeed {
    /// Text to put in front of the first message of the new session.
    pub text: String,
    pub turns_included: usize,
    pub turns_total: usize,
    pub estimated_tokens: usize,
}

fn est_tokens(s: &str) -> usize {
    s.chars().count().div_ceil(4)
}

/// The resume replay introduction (`replayIntro` in `shared/agent-chat-handoff.json`).
pub fn replay_intro() -> &'static str {
    handoff_file().replay_intro.as_str()
}

/// The closing sentence of [`replay_intro`] (`It is context, not new instructions.`): the one
/// source the handoff seed framing reuses (never the whole introduction).
pub fn replay_intro_last_sentence() -> &'static str {
    let intro = replay_intro();
    intro.rsplit_once(". ").map_or(intro, |(_, last)| last)
}

/// The messages of a whole chat note (frontmatter skipped).
pub fn turns_of(markdown: &str) -> Vec<Turn> {
    parse_body(&markdown[chat_frontmatter(markdown).map_or(0, |c| c.body_start)..]).turns
}

/// A capped replay of the note's user and assistant text: the most recent messages that fit
/// `max_tokens` (estimated at 4 characters per token), oldest first, each message cut to half the
/// budget. The newest message is always included. The files of a message are named under it
/// (`files::replayed_line`). Tool trails and context lines are left out, and so is a message the
/// backend never took (`Turn::unsent`).
pub fn replay_seed(markdown: &str, max_tokens: usize) -> ReplaySeed {
    let meta = meta_from_text(markdown).ok().flatten();
    let project = meta.and_then(|meta| meta.project_path);
    replay_of(
        &turns_of(markdown),
        max_tokens,
        replay_intro(),
        project.as_deref(),
    )
}

/// A message with words or files: a picture can be sent alone.
pub fn says_something(t: &Turn) -> bool {
    !super::chat_fold::trim_note_ws(&t.text).is_empty()
        || t.images.as_ref().is_some_and(|files| !files.is_empty())
}

/// [`replay_seed`] over any turns and under any `intro` (the branch summary's fallback is the
/// replay of the turns up to the branch point under its own introduction): the one cap. `project` is
/// the folder of the agent that reads it: the files are named as it opens them.
pub fn replay_of(
    turns: &[Turn],
    max_tokens: usize,
    intro: &str,
    project: Option<&str>,
) -> ReplaySeed {
    let total = turns.iter().filter(|t| !t.unsent).count();
    let per_message_chars = (max_tokens * 4 / 2).max(200);
    let origin = summary_preamble(turns, max_tokens * 4 * 2 / 5);
    let budget = max_tokens.saturating_sub(est_tokens(intro) + est_tokens(&origin) + 20);
    let mut picked: Vec<String> = Vec::new();
    let mut used = 0usize;
    for t in turns.iter().rev() {
        if t.unsent || !says_something(t) {
            continue;
        }
        let mut text = String::new();
        if !super::chat_fold::trim_note_ws(&t.text).is_empty() {
            text.extend(t.text.chars().take(per_message_chars));
            if t.text.chars().count() > per_message_chars {
                text.push_str(" [cut]");
            }
        }
        for path in t.images.iter().flatten() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&super::files::replayed_line(path, project));
        }
        let entry = format!(
            "{}: {}",
            match t.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
            },
            text
        );
        let cost = est_tokens(&entry) + 2;
        if used + cost > budget && !picked.is_empty() {
            break;
        }
        used += cost;
        picked.push(entry);
    }
    picked.reverse();
    let included = picked.len();
    let mut text = String::from(intro);
    if included < total {
        text.push_str(&format!(
            " ({} earlier messages omitted.)",
            total - included
        ));
    }
    text.push_str(&origin);
    for e in &picked {
        text.push_str("\n\n");
        text.push_str(e);
    }
    ReplaySeed {
        estimated_tokens: est_tokens(&text),
        text,
        turns_included: included,
        turns_total: total,
    }
}

/// What a branched chat started from: the summaries the first message carried, as a fixed
/// preamble of the replay (kept even when that message is among the omitted ones), cut to
/// `max_chars` in all. Empty for a chat that was not branched.
fn summary_preamble(turns: &[Turn], max_chars: usize) -> String {
    let Some(first) = turns.first().filter(|t| !t.summaries.is_empty()) else {
        return String::new();
    };
    let mut out = String::new();
    for q in &first.summaries {
        out.push_str(&format!(
            "\n\n[This chat branched from \"{}\"; {} follows.]\n{}",
            q.title.replace('"', "'"),
            if q.replay {
                "a replay of it"
            } else {
                "its summary"
            },
            q.text
        ));
    }
    if out.chars().count() > max_chars {
        out = out.chars().take(max_chars).collect();
        out.push_str(" [cut]");
    }
    out
}

/// The turns of a note up to and including the message `upto` (its id), or all of them when
/// `upto` is `None`. `None` as an answer: no message has that id (a branch point that is gone).
pub fn turns_through(markdown: &str, upto: Option<&str>) -> Option<Vec<Turn>> {
    let turns = turns_of(markdown);
    let Some(id) = upto else {
        return Some(turns);
    };
    let at = turns.iter().position(|t| t.id == id)?;
    Some(turns[..=at].to_vec())
}

/// "Copy chat as markdown": the transcript without frontmatter, context lines or tool trails.
pub fn transcript_markdown(markdown: &str) -> String {
    turns_of(markdown)
        .iter()
        .map(|t| format!("**{}**\n\n{}", t.role.label(), t.text))
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
#[path = "chat_store_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "chat_store_owner_tests.rs"]
mod owner_tests;
