//! What the agent offers to other features (ADR 2026-11-20 "let features cooperate through owned
//! points, optional services and rare requires"): two hook points, one provider point and their
//! contract types, plain data. The agent calls [`crate::features::points::Points::emit`] and
//! [`crate::features::points::Points::ask`] and never learns who listens; with no contributor (the
//! usual case) all calls return at once and the Changes card, its diffs and its Undo behave as they
//! always did.
//!
//! - [`TURN_STARTED`]: a turn is about to begin in a vault. Contributors may block briefly (the
//!   caller is a blocking thread): it is the moment to save what the user has pending, so the
//!   turn's own changes stay separate.
//! - [`TURN_FINISHED`]: a turn is over (also with no change, and when the process died under it),
//!   with the files it changed. Fires once per turn.
//! - [`CARDS_OPEN`] (provider): "does a card of a feature wait for the user in this chat", asked by
//!   the one busy fact of the session (`Session::is_busy`), so that no planned restart (an
//!   automatic reload of a changed file or a recovered MCP server, the manual reload, a project
//!   move) dismisses it.
//! - [`TURN_BASELINE`] (provider): "these files as they were when the turn started", asked when a
//!   shell command changed files (ADR 2026-11-23 "diff shell-command changes against the
//!   turn-start commit"). An answer is trusted as the file's pre-image (diff and Undo), so a
//!   contributor answers only what it can vouch for; no answer keeps the file "listed without a
//!   diff". Asked from a thread that may block (never the watcher's or the main thread).

use super::backend::Backend;
use crate::features::points::{Point, Provider};
use std::path::PathBuf;
use std::sync::Arc;

/// The properties of a chat note a Git merge settles by its own rule (`git::merge_chat`).
pub use super::chat_store::{
    K_OWNER as CHAT_OWNER, K_OWNER_AT as CHAT_OWNER_AT, K_OWNER_EPOCH as CHAT_OWNER_EPOCH,
    K_UPDATED as CHAT_UPDATED,
};

/// The core's own backend; every other one comes through [`BACKENDS`].
pub const BACKEND_CLAUDE: &str = "claude";

/// What a contributor of [`TURN_STARTED`] may spend: it bounds its own waits (a lock, a commit) by
/// this, the one budget of a feature hook ([`crate::close::FEATURE_BUDGET`]).
pub const TURN_STARTED_BUDGET: std::time::Duration = crate::close::FEATURE_BUDGET;
/// What the runner waits for the contributors in all (the budget and the grace of a feature hook,
/// [`crate::close::FEATURE_GRACE`]); a contributor still running then is left to finish alone (the
/// agent stops waiting; the contributor may still be running while the turn does) and the message
/// is sent. A finish waits, bounded by the same limit, for a start still running.
pub const TURN_STARTED_LIMIT: std::time::Duration = std::time::Duration::from_secs(
    crate::close::FEATURE_BUDGET.as_secs() + crate::close::FEATURE_GRACE.as_secs(),
);

#[derive(Debug, Clone)]
pub struct TurnStarted {
    /// The vault root (canonical).
    pub root: PathBuf,
    pub chat_id: String,
    /// The chat's turn sequence: the number the turn about to begin carries. The runner advances it
    /// every time the CLI starts a turn, also one that no `turn-started` announces (a message
    /// queued during a turn that runs after it), so a contributor that records the start of this
    /// turn can tell a later question about another turn ([`TurnBaseline::turn`]).
    pub turn: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileChangeKind {
    Add,
    Edit,
    Delete,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub kind: FileChangeKind,
    /// Vault-relative, forward slashes; a move's new path.
    pub path: String,
    /// A move's old path.
    pub from: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TurnFinished {
    pub root: PathBuf,
    pub chat_id: String,
    /// The chat's turn sequence number of the turn that ended ([`TurnStarted::turn`]). A finish
    /// can arrive late (after a Stop, behind a start hook that overran), when the chat already
    /// runs a newer turn: a contributor drops only what it recorded for this turn or an older one.
    pub turn: u64,
    /// The agent's id of the turn (`TurnChangesSummary.turn_id`): unique per app run, `None` for a
    /// turn that changed no file. A contributor that records its own work for the turn (the Git
    /// history's `Writer-Turn`) uses it, so a Changes card finds it again.
    pub turn_id: Option<String>,
    /// The chat's title when known.
    pub title: Option<String>,
    pub backend: String,
    /// The models the turn ran on, the main agent's first; empty when the backend reported none.
    pub models: Vec<String>,
    pub files: Vec<FileChange>,
}

/// Whether a vault-relative path (forward slashes) is one of the agent's chat notes
/// (`.writer/chats/**/*.md`, `<project>/.chats/*.md`). The one place that knows where chats live;
/// the Git history files them apart from the user's own changes.
pub fn is_chat_note(rel: &str) -> bool {
    super::chat_store::is_chat_note_path(rel)
}

/// Who a chat note is: its id and the title it shows, read from its front matter (never from the
/// file name). `None` for a text that is not a chat note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatNote {
    pub id: String,
    pub title: String,
}

pub fn chat_note(text: &str) -> Option<ChatNote> {
    let meta = super::chat_store::meta_from_text(text).ok()??;
    Some(ChatNote {
        id: meta.chat_id,
        title: meta.title,
    })
}

/// A chat ended for good (closed, vault switched, trust revoked): the cards a feature kept for it
/// can never be answered, so the feature drops them ([`CHAT_ENDED`], the Skills reviews).
#[derive(Debug, Clone)]
pub struct ChatEnded {
    pub root: PathBuf,
    pub chat_id: String,
}

pub static TURN_STARTED: Point<TurnStarted> = Point::new("agent.turn-started", "agent");
pub static TURN_FINISHED: Point<TurnFinished> = Point::new("agent.turn-finished", "agent");
/// Emitted once when a chat ends, under the session's lock: a contributor only drops what it
/// kept for the chat (a memory lookup, never IO or a call back into the agent).
pub static CHAT_ENDED: Point<ChatEnded> = Point::new("agent.chat-ended", "agent");

/// The question of [`TURN_BASELINE`]: the files `paths` (vault-relative, forward slashes) of the
/// vault `root`, as they were when turn number `turn` of chat `chat_id` started. One question per
/// batch of files, so a contributor opens what it reads once. The answer is positional, one entry
/// per path.
#[derive(Debug, Clone)]
pub struct TurnBaseline {
    /// The vault root (canonical).
    pub root: PathBuf,
    pub chat_id: String,
    /// The chat's current turn sequence (see [`TurnStarted::turn`]): a contributor answers only
    /// when it recorded the start of this very turn.
    pub turn: u64,
    pub paths: Vec<String>,
}

/// What a contributor vouches for about a file at the start of the turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Baseline {
    /// The file existed with these bytes (at most [`BASELINE_MAX_BYTES`]). The agent decides
    /// whether they are text, by the one rule of what its Changes card shows.
    Bytes(Vec<u8>),
    /// The file did not exist: the command created it.
    Absent,
}

/// The largest text a [`Baseline`] may hold (the Changes card's file cap): a contributor reads no
/// more than this.
pub const BASELINE_MAX_BYTES: u64 = super::changes::MAX_FILE_BYTES;

pub static TURN_BASELINE: Provider<TurnBaseline, Vec<Option<Baseline>>> =
    Provider::new("agent.turn-baseline", "agent");

/// "Give me backend `id`" (the argument is the id a chat note keeps in `writer-chat-backend`): a
/// feature that brings an agent backend answers for its own id with a [`Backend`]. The agent asks
/// when a chat starts and never names who answers; the core's own backend (Claude) is not asked
/// for, and with no answer a chat of that backend says it is not available (the feature is off).
/// Asked from a blocking thread; an answer is cheap.
pub static BACKENDS: Provider<String, Arc<Backend>> = Provider::new("agent.backends", "agent");

/// "Which of the user's skills may this chat be handed" (ADR 2026-12-02): the question of
/// [`USER_SKILLS`]. `root` is the vault root (canonical).
#[derive(Debug, Clone)]
pub struct UserSkillsAsk {
    pub root: PathBuf,
}

/// The Skills feature answers with its switches (`skills_state::Switches`) while it is live. The
/// agent asks when a chat starts and when the `/` menu is listed, and never names who answers:
/// with no answer (the feature is off) no skill of Writer's storage (`.agents/skills`) is handed
/// over or listed, and what Claude reads itself (`.claude/skills`) is as it always was. Asked
/// from a blocking thread; the answer reads two small files.
pub static USER_SKILLS: Provider<UserSkillsAsk, crate::skills_state::Switches> =
    Provider::new("agent.user-skills", "agent");

/// The question of [`CARDS_OPEN`]: does a card wait for the user in chat `chat_id` of the vault
/// `root` (canonical)?
#[derive(Debug, Clone)]
pub struct CardsAsk {
    pub root: PathBuf,
    pub chat_id: String,
}

/// A feature that raises cards of its own (the Skills feature's reviews of a skill write or run)
/// answers `true` while one waits for the user in this chat, and has no answer otherwise, so the
/// question goes on to the next contributor. The agent counts the answer as work in progress
/// (`Session::is_busy`): it never replaces the chat's process under a waiting card, and asks again
/// after the card is closed (the answer's message runs the deferred restart first, `Session::send`). With no contributor (the feature is off)
/// only the agent's own cards (permissions, questions, secret requests, run approvals) count. Asked
/// under the session's lock: an answer is a memory lookup, never IO.
pub static CARDS_OPEN: Provider<CardsAsk, bool> = Provider::new("agent.cards-open", "agent");

/// The user stopped the chat: a card a feature still has open in it ends with everything else, so
/// the feature drops it before the waiting calls are told. A memory lookup, never IO or a call back
/// into the agent.
pub static CARDS_STOPPED: Point<CardsAsk> = Point::new("agent.cards-stopped", "agent");

/// Which card of a feature is asked about: the one a call of `command` waits on.
#[derive(Debug, Clone)]
pub struct CardQuery {
    /// The vault root (canonical).
    pub root: PathBuf,
    pub chat_id: String,
    pub card_id: String,
    /// The command the waiting call is (`skill_update`).
    pub command: String,
}

/// What a feature says about a card of its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardLook {
    /// It waits for the user: what it shows and which answers it takes.
    Open(super::cards::CardView),
    /// It is over, and how, when that is known without an answer.
    Ended(super::cards::CardEnd),
}

/// "What does this card show" (ADR 2026-12-30): a card of a feature is shown where no code of the
/// feature runs, a Matrix room or a desktop that follows a server's chat. The feature that raised
/// it answers; no answer is a card nobody knows. Asked from a thread that may block, with no lock of
/// the session held.
pub static CARD_VIEW: Provider<CardQuery, CardLook> = Provider::new("agent.card-view", "agent");

/// The user's answer to a card of a feature, given in one of those places.
#[derive(Debug, Clone)]
pub struct CardAnswerAsk {
    pub card: CardQuery,
    /// The window the chat belongs to.
    pub label: String,
    /// One of the card's own offers.
    pub choice: super::cards::CardChoice,
}

/// Gives the answer to a feature's card: it does what its own card in the pane does, tells the
/// waiting call and says how the card ended. The place the answer came from is the confirmation of a
/// lasting one (ADR 2026-12-31, section 4). Asked like [`CARD_VIEW`].
pub static CARD_ANSWER: Provider<CardAnswerAsk, Result<super::cards::CardEnd, String>> =
    Provider::new("agent.card-answer", "agent");

/// "Is this `run_python` call a skill's script" (ADR 2026-12-02, addendum 2026-12-03): the
/// question of [`SKILL_SCRIPT`]. The Python feature asks before it runs a call of an agent, with
/// the call's own text, `files` and secret names, and the chat the request came from (already
/// resolved by the socket, so the route and the plugin call's one use are the call's own).
#[derive(Clone)]
pub struct SkillScriptAsk {
    pub host: Arc<dyn crate::ipc::Host>,
    /// The vault root (canonical).
    pub root: PathBuf,
    pub chat: Arc<dyn crate::ipc::ChatHandle>,
    pub route: crate::ipc::ToolRoute,
    /// The tool call's id when the route carries it (OpenCode's plugin): the pane ties the card to
    /// the row.
    pub tool_call: Option<String>,
    pub code: String,
    /// The vault files the call names.
    pub files: Vec<String>,
    /// The folders of the home folder the call names (`~/.aws`, `~/.aws rw` lines, sorted): a
    /// skill's script has only the ones its skill declares (ADR 2026-12-04).
    pub folders: Vec<String>,
    /// The secret names the call passes, sorted.
    pub secrets: Vec<String>,
}

/// What the Skills feature decided about a call that is a skill's script: `text` is the whole
/// result the agent reads (a refusal, a card that waits, or the run), `ok` whether it succeeded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillScriptAnswer {
    pub ok: bool,
    pub text: String,
}

/// What the Skills feature answers: the result, or the rest of the work for the caller's async side.
/// A skill's script that is not approved opens a card the call WAITS on (ADR 2026-12-02, addendum
/// D8), and a wait must never sit inside the blocking thread the point is asked from: so the
/// blocking part only decides, and the part that waits comes back as a future to await.
pub enum SkillScriptReply {
    Done(SkillScriptAnswer),
    Then(Box<dyn FnOnce() -> crate::ipc::BoxFuture<'static, SkillScriptAnswer> + Send>),
}

/// The Skills feature answers while it is live, from its own listing of the skill folders and
/// its own `skill_run` path; "no answer" is both the feature being off and a call that is not a
/// skill's script, so `run_python` goes on as it always did. Asked from a blocking thread, which
/// reads the skill folders; the card and the run are in the future of [`SkillScriptReply::Then`].
pub static SKILL_SCRIPT: Provider<SkillScriptAsk, SkillScriptReply> =
    Provider::new("agent.skill-script", "agent");

/// A call reduced to what the question of [`SKILL_SCRIPT`] can still read when the whole call is
/// too large for the socket: the literals that may name a file, at most `max` bytes. The seam for
/// the Python feature, which asks the point and names nothing of skills.
pub fn literals_of_call(code: &str, max: usize) -> String {
    crate::skills_run::literals_only(code, max)
}
