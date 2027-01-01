//! The cards of a chat, whatever raised them and wherever they are shown (ADR 2026-12-30 "show every
//! approval card in the Matrix room" and 2026-12-31 "show a server chat's cards in its room and on
//! the desktop"). Tauri-free.
//!
//! - [`CARD_KINDS`] is the one registry: which event opens a card of a kind, which closes it, what it
//!   shows and how its answer is given. A place that shows cards (a room, a desktop that follows the
//!   chat) draws a [`CardView`] and never learns what raised it.
//! - [`OpenCards`] is the chat's list of open cards, kept by the session's event log under its lock,
//!   so the list and the stream always agree.
//! - An answer from any place goes through `AgentSessions::answer_card`. It **claims** the card first
//!   ([`CardClaim`]), so of two answers one acts and the other hears [`ALREADY_ANSWERED`]. The event
//!   that closes a claimed card waits for the claim, and [`AgentEvent::CardAnswered`] goes out before
//!   it with the exact end and the place: every copy closes with the same words.

use super::api::{CardAnswerAsk, CardLook, CardQuery, CARD_ANSWER, CARD_VIEW};
use super::events::{
    AgentEvent, PermissionDecision, PermissionPersist, PermissionResolution, Question,
    QuestionAnswer, QuestionResolution, SecretOutcome, SecretRow, SecretRunAnswer,
};
use super::kept_rules::Request;
use super::runner::Session;
use super::session::{AgentSessions, EventLog};
use crate::pysandbox::grants::{self, Folder, Mode};
use crate::visible_chars::mark;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// What a card asks the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CardKind {
    /// To use a tool, edit a file or run a shell command.
    Permission,
    /// A question of the agent, with its options.
    Question,
    /// To run a script that uses the network, a secret or a folder of the home.
    Run,
    /// To store secrets.
    Secret,
    /// What a feature raised with a card of its own: a skill's create, update or run.
    Review,
}

/// What a card shows, as plain data: a place draws it without knowing what raised it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CardView {
    /// One line. It stays when the card is closed.
    pub title: String,
    /// What the user needs to see to decide, in order.
    pub blocks: Vec<CardBlock>,
    /// The answers this card takes, in the order they are shown.
    pub offers: Vec<CardOffer>,
    /// Names of secrets the card needs and the host does not have. Names only.
    pub wants: Vec<String>,
}

impl CardView {
    /// The view as it leaves the core: what cannot be seen in any of its texts is marked, and said.
    /// The one place for it; a text that is marked already stays as it is.
    pub fn marked(mut self) -> CardView {
        let mut hidden = false;
        let mut see = |t: &mut String| {
            if let (marked, true) = mark(t) {
                *t = marked;
                hidden = true;
            }
        };
        see(&mut self.title);
        for block in &mut self.blocks {
            match block {
                CardBlock::Text { text }
                | CardBlock::AgentSays { text }
                | CardBlock::Code { text, .. } => see(text),
            }
        }
        for offer in &mut self.offers {
            see(&mut offer.label);
        }
        if hidden {
            self.blocks.insert(0, text(HIDDEN_TEXT));
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CardBlock {
    Text {
        text: String,
    },
    /// The agent's own words, always labelled as such.
    AgentSays {
        text: String,
    },
    Code {
        lang: String,
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CardOffer {
    pub choice: CardChoice,
    /// What the choice does, as a few lower-case words ("allow once").
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum CardChoice {
    /// Yes, this once.
    Yes,
    /// Yes, but stricter: folders read-only, or a skill without the network.
    YesStricter,
    /// Yes, and don't ask again in this chat.
    ForChat,
    /// Yes, and don't ask again in this project.
    Always,
    No,
    /// No, and don't ask for secrets again in this chat.
    Mute,
    /// Option `n` of a question, from 1.
    Option(u8),
}

/// The user's answer to a card, from any place: the one shape on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum CardReply {
    Chose(CardChoice),
    /// The picked options of each question, in order, each from 0.
    Picked(Vec<Vec<u32>>),
}

/// How a card ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CardEnd {
    Allowed,
    AllowedForChat,
    AlwaysAllowed,
    /// The user asked to remember it and it could not be saved: allowed this once.
    AllowedOnce,
    Denied,
    Answered {
        text: String,
    },
    Skipped,
    /// The secrets it asked for are stored.
    Saved,
    /// "Keep these changes?" whose call is over.
    NotKept,
    /// Nobody can answer it any more: stopped, replaced, or its chat ended.
    Gone,
}

impl CardEnd {
    /// The words a closed card ends with.
    pub fn text(&self) -> String {
        match self {
            CardEnd::Allowed => "Allowed".into(),
            CardEnd::AllowedForChat => "Allowed in this chat".into(),
            CardEnd::AlwaysAllowed => "Always allowed in this project".into(),
            CardEnd::AllowedOnce => "Allowed once: it could not be saved".into(),
            CardEnd::Denied => "Denied".into(),
            CardEnd::Answered { text } => format!("Answered: {text}"),
            CardEnd::Skipped => "Skipped".into(),
            CardEnd::Saved => "Saved".into(),
            CardEnd::NotKept => "Not kept: no answer in time".into(),
            CardEnd::Gone => "No longer waiting".into(),
        }
    }
}

/// Where a card was answered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CardPlace {
    Room,
    /// A paired desktop, by its name.
    Device {
        name: String,
    },
}

impl CardPlace {
    /// What the copy in another place says.
    pub fn text(&self) -> String {
        match self {
            CardPlace::Room => "Answered in the room".into(),
            CardPlace::Device { name } => format!("Answered on {name}"),
        }
    }
}

/// A card that opened, ready to be shown.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenCard {
    pub kind: CardKind,
    pub id: String,
    pub view: CardView,
    /// A question card's questions; empty for every other kind.
    pub questions: Vec<Question>,
    /// A permission to run a shell command.
    pub shell: bool,
    /// A permission's raw input: a place with rules of its own reads it (`.obsidian`, `.git`).
    pub input: Value,
}

/// A card that closed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedCard {
    pub id: String,
    pub end: CardEnd,
    /// Where it was answered; `None` for one that ended by itself.
    pub place: Option<CardPlace>,
}

/// What a second answer hears: the first one counts, nothing runs twice.
pub const ALREADY_ANSWERED: &str = "Already answered";
const NOT_OFFERED: &str = "This card does not take that answer";

/// The chat a card is in, for the functions of a kind.
pub struct CardCx<'a> {
    pub sessions: &'a AgentSessions,
    pub label: &'a str,
    pub session: &'a Session,
}

impl CardCx<'_> {
    fn chat(&self) -> &str {
        &self.session.chat_id
    }
}

fn query(session: &Session, card_id: &str, command: &str) -> CardQuery {
    CardQuery {
        root: session.root_dir().to_path_buf(),
        chat_id: session.chat_id.clone(),
        card_id: card_id.to_string(),
        command: command.to_string(),
    }
}

pub struct CardKindSpec {
    pub kind: CardKind,
    /// The id of the card this event opens, if it is one of this kind.
    pub opens: fn(&AgentEvent) -> Option<&str>,
    /// The card this event closes, and how it ended when nobody claimed it.
    pub closes: fn(&AgentEvent) -> Option<(&str, CardEnd)>,
    /// The card `event` opened, as it is shown; `None` when it is not there any more. May block; no
    /// session lock is held.
    pub open: fn(&CardCx<'_>, &AgentEvent) -> Option<OpenCard>,
    /// Gives the user's answer to whoever waits for it. May block; no session lock is held.
    pub answer: fn(&CardCx<'_>, &AgentEvent, &CardReply) -> Result<CardEnd, String>,
}

pub static CARD_KINDS: &[CardKindSpec] = &[
    CardKindSpec {
        kind: CardKind::Permission,
        opens: |e| match e {
            AgentEvent::PermissionRequest { request_id, .. } => Some(request_id),
            _ => None,
        },
        closes: |e| match e {
            AgentEvent::PermissionResolved {
                request_id,
                resolution,
            } => Some((
                request_id,
                match resolution {
                    PermissionResolution::Allowed => CardEnd::Allowed,
                    PermissionResolution::Denied => CardEnd::Denied,
                    PermissionResolution::Cancelled => CardEnd::Gone,
                },
            )),
            _ => None,
        },
        open: permission_card,
        answer: answer_permission,
    },
    CardKindSpec {
        kind: CardKind::Question,
        opens: |e| match e {
            AgentEvent::QuestionRequest { request_id, .. } => Some(request_id),
            _ => None,
        },
        closes: |e| match e {
            AgentEvent::QuestionResolved {
                request_id,
                resolution,
                answers,
                ..
            } => Some((
                request_id,
                match resolution {
                    QuestionResolution::Answered => CardEnd::Answered {
                        text: answers_text(answers),
                    },
                    QuestionResolution::Skipped => CardEnd::Skipped,
                    QuestionResolution::Cancelled => CardEnd::Gone,
                },
            )),
            _ => None,
        },
        open: question_card,
        answer: answer_question,
    },
    CardKindSpec {
        kind: CardKind::Run,
        opens: |e| match e {
            AgentEvent::SecretRunRequest { request_id, .. } => Some(request_id),
            _ => None,
        },
        closes: secret_resolved,
        open: run_card,
        answer: answer_run,
    },
    CardKindSpec {
        kind: CardKind::Secret,
        opens: |e| match e {
            AgentEvent::SecretRequest { request_id, .. } => Some(request_id),
            _ => None,
        },
        closes: secret_resolved,
        open: secret_card,
        answer: answer_secret,
    },
    CardKindSpec {
        kind: CardKind::Review,
        // only a feature's card carries the command it waits in
        opens: |e| match e {
            AgentEvent::CardWaiting {
                card_id,
                waiting: true,
                command: Some(_),
                ..
            } => Some(card_id),
            _ => None,
        },
        // a wait that ended says nothing about the card: whoever shows it looks again
        // (`AgentSessions::card_closed`)
        closes: |_| None,
        open: review_card,
        answer: answer_review,
    },
];

/// Runs and requests for secrets end with one event; the id tells which it was.
fn secret_resolved(e: &AgentEvent) -> Option<(&str, CardEnd)> {
    let AgentEvent::SecretResolved {
        request_id,
        outcome,
    } = e
    else {
        return None;
    };
    Some((
        request_id,
        match outcome {
            SecretOutcome::Saved | SecretOutcome::Granted | SecretOutcome::Replaced => {
                CardEnd::Saved
            }
            SecretOutcome::Approved => CardEnd::Allowed,
            SecretOutcome::Denied => CardEnd::Denied,
            SecretOutcome::Declined => CardEnd::Gone,
        },
    ))
}

/// The kind whose card `event` opens.
pub fn opening(event: &AgentEvent) -> Option<(&'static CardKindSpec, &str)> {
    CARD_KINDS
        .iter()
        .find_map(|k| (k.opens)(event).map(|id| (k, id)))
}

/// The event that opened a card, for a list of the open ones: which card it is and what a place
/// needs to ask it (a question's options). What the card shows is asked of the host (`CardView`), so
/// the list stays small however long a script is.
pub fn listed_opening(event: AgentEvent) -> AgentEvent {
    match event {
        AgentEvent::PermissionRequest {
            request_id,
            tool_call_id,
            tool,
            display_name,
            by,
            foreign,
            ..
        } => AgentEvent::PermissionRequest {
            request_id,
            tool_call_id,
            tool,
            display_name,
            input: Value::Null,
            description: None,
            decision_reason: None,
            suggestions: Vec::new(),
            by,
            foreign,
        },
        AgentEvent::SecretRunRequest {
            request_id,
            secrets,
            online,
            via_shell,
            ..
        } => AgentEvent::SecretRunRequest {
            request_id,
            secrets,
            folders: Vec::new(),
            online,
            input: Value::Null,
            via_shell,
        },
        AgentEvent::SecretRequest { request_id, .. } => AgentEvent::SecretRequest {
            request_id,
            secrets: Vec::new(),
        },
        other => other,
    }
}

/// The card `event` closes by itself, whatever its kind.
pub fn closing(event: &AgentEvent) -> Option<(&str, CardEnd)> {
    CARD_KINDS.iter().find_map(|k| (k.closes)(event))
}

// ------------------------------------------------------------------------------- open cards

struct Row {
    id: String,
    /// The event that opened it: what a follower that joins late is told again.
    event: AgentEvent,
    claim: Option<Claim>,
    /// A call waits in it. Only a feature's card can be open without one.
    waiting: bool,
    /// Stop ended it and that was said.
    stopped: bool,
}

struct Claim {
    place: CardPlace,
    /// What closes the card, held until the claim says how it ended.
    held: Vec<AgentEvent>,
}

/// The most cards kept for a chat. Only a feature's card needs the bound: it closes with no event
/// of its own, so its row stays and says what became of it to whoever looks. One that Stop ended
/// goes first, then the oldest no call waits in; one a call waits in never does.
const MAX_OPEN: usize = 64;

/// The open cards of one chat, in the order they opened.
#[derive(Default)]
pub struct OpenCards {
    rows: Vec<Row>,
}

impl OpenCards {
    /// `event` is about to go out. What goes out in its place: itself, or nothing yet when it closes
    /// a card whose answer is being given.
    pub fn observe(&mut self, event: AgentEvent) -> Option<AgentEvent> {
        if let Some((_, id)) = opening(&event) {
            match self.rows.iter_mut().find(|r| r.id == id) {
                Some(row) => {
                    row.event = event.clone();
                    row.waiting = true;
                    row.stopped = false;
                }
                None => {
                    if self.rows.len() >= MAX_OPEN {
                        let rows = &self.rows;
                        let free = |r: &Row| r.claim.is_none() && !r.waiting;
                        let stopped = rows.iter().position(|r| free(r) && r.stopped);
                        if let Some(at) = stopped.or_else(|| rows.iter().position(free)) {
                            self.rows.remove(at);
                        }
                    }
                    self.rows.push(Row {
                        id: id.to_string(),
                        event: event.clone(),
                        claim: None,
                        waiting: true,
                        stopped: false,
                    });
                }
            }
            return Some(event);
        }
        if matches!(event, AgentEvent::SessionEnded { .. }) {
            // an answer being given still says how its card ended
            self.rows.retain(|r| r.claim.is_some());
            return Some(event);
        }
        // the end of a feature's wait closes its card only for a claimed one
        let waited = match &event {
            AgentEvent::CardWaiting {
                card_id,
                waiting: false,
                ..
            } => Some(card_id.as_str()),
            _ => None,
        };
        let closed = closing(&event).map(|(id, _)| id);
        let Some(at) = closed
            .or(waited)
            .and_then(|id| self.rows.iter().position(|r| r.id == id))
        else {
            return Some(event);
        };
        if let Some(claim) = &mut self.rows[at].claim {
            claim.held.push(event);
            return None;
        }
        if closed.is_some() {
            self.rows.remove(at);
        } else {
            self.rows[at].waiting = false;
        }
        Some(event)
    }

    /// Stop ended every feature's card: those it was not said of yet.
    pub fn stop(&mut self) -> Vec<String> {
        self.rows
            .iter_mut()
            .filter(|r| !r.stopped && waiting_command(&r.event).is_some())
            .map(|r| {
                r.stopped = true;
                r.id.clone()
            })
            .collect()
    }

    /// Whoever raised the card says it is over: its row has nothing left to tell.
    pub fn forget(&mut self, id: &str) {
        self.rows
            .retain(|r| r.id != id || r.waiting || r.claim.is_some());
    }

    /// Takes the card for an answer from `place`: the event that opened it, or an error when it is
    /// closed or another answer has it.
    pub fn claim(&mut self, id: &str, place: CardPlace) -> Result<AgentEvent, String> {
        let row = self
            .rows
            .iter_mut()
            .find(|r| r.id == id && r.claim.is_none())
            .ok_or_else(|| ALREADY_ANSWERED.to_string())?;
        row.claim = Some(Claim {
            place,
            held: Vec::new(),
        });
        Ok(row.event.clone())
    }

    /// The answer was given (`end`) or was not (`None`). What goes out now, in order. A card that
    /// closed under an answer that failed is closed; one that did not is open again.
    pub fn settle(&mut self, id: &str, end: Option<CardEnd>) -> Vec<AgentEvent> {
        let Some(at) = self
            .rows
            .iter()
            .position(|r| r.id == id && r.claim.is_some())
        else {
            return Vec::new();
        };
        let claim = self.rows[at].claim.take().expect("it was just found");
        let mut out = Vec::new();
        if end.is_some() || claim.held.iter().any(|e| closing(e).is_some()) {
            self.rows.remove(at);
        } else if !claim.held.is_empty() {
            self.rows[at].waiting = false;
        }
        if let Some(end) = end {
            out.push(AgentEvent::CardAnswered {
                card_id: id.to_string(),
                end,
                place: claim.place,
            });
        }
        out.extend(claim.held);
        out
    }

    /// The events that opened the cards open now.
    pub fn events(&self) -> Vec<AgentEvent> {
        self.rows.iter().map(|r| r.event.clone()).collect()
    }

    pub fn event(&self, id: &str) -> Option<AgentEvent> {
        self.rows
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.event.clone())
    }
}

/// An answer that has a card. Dropped without [`CardClaim::answered`], the card is open again.
pub struct CardClaim {
    log: Arc<EventLog>,
    id: String,
    /// The event that opened the card.
    pub event: AgentEvent,
    end: Option<CardEnd>,
}

impl CardClaim {
    pub fn take(log: Arc<EventLog>, id: &str, place: CardPlace) -> Result<CardClaim, String> {
        let event = log.claim_card(id, place)?;
        Ok(CardClaim {
            log,
            id: id.to_string(),
            event,
            end: None,
        })
    }

    /// The answer was given: every copy of the card closes with `end`.
    pub fn answered(mut self, end: CardEnd) {
        self.end = Some(end);
    }
}

impl Drop for CardClaim {
    fn drop(&mut self) {
        self.log.settle_card(&self.id, self.end.take());
    }
}

/// Gives `reply` to the card of a claim. Only what the card offers is taken.
pub(super) fn give(
    cx: &CardCx<'_>,
    claim: &CardClaim,
    reply: &CardReply,
) -> Result<CardEnd, String> {
    let (kind, _) = opening(&claim.event).ok_or(ALREADY_ANSWERED)?;
    let card = (kind.open)(cx, &claim.event).ok_or(ALREADY_ANSWERED)?;
    let takes = match reply {
        CardReply::Chose(choice) => card.view.offers.iter().any(|o| o.choice == *choice),
        CardReply::Picked(_) => !card.questions.is_empty(),
    };
    if !takes {
        return Err(NOT_OFFERED.into());
    }
    (kind.answer)(cx, &claim.event, reply)
}

// ------------------------------------------------------------------------------- blocks

fn text(text: impl Into<String>) -> CardBlock {
    CardBlock::Text { text: text.into() }
}

fn offer(choice: CardChoice, label: &str) -> CardOffer {
    CardOffer {
        choice,
        label: label.into(),
    }
}

pub const HIDDEN_TEXT: &str = "It has hidden characters, marked like ⟨U+202E⟩.";

/// A text the user has to read in full.
pub fn code(lang: &str, source: &str) -> CardBlock {
    CardBlock::Code {
        lang: lang.into(),
        text: source.into(),
    }
}

/// One line per folder a card grants, with its mode.
pub fn folder_lines(folders: &[Folder]) -> Option<CardBlock> {
    let copy = grants::vault_copy();
    let lines: Vec<String> = folders
        .iter()
        .map(|f| {
            if grants::is_whole_vault(f) {
                copy.whole_vault_text.clone()
            } else if f.folder == copy.saved_results_row {
                copy.saved_results_text.clone()
            } else if f.folder == copy.chat_temp_row {
                copy.chat_temp_text.clone()
            } else {
                f.describe()
            }
        })
        .collect();
    (!lines.is_empty()).then(|| text(format!("Folders:\n{}", lines.join("\n"))))
}

/// The folders of a card the user can make read-only.
pub fn writable(folders: &[Folder]) -> Vec<String> {
    folders
        .iter()
        .filter(|f| f.mode == Mode::ReadWrite)
        .map(|f| f.folder.clone())
        .collect()
}

pub const READ_ONLY_LABEL: &str = "allow, folders read-only";

// ------------------------------------------------------------------------------- permission

fn permission_card(cx: &CardCx<'_>, e: &AgentEvent) -> Option<OpenCard> {
    let AgentEvent::PermissionRequest {
        request_id,
        tool,
        input,
        description,
        suggestions,
        by,
        ..
    } = e
    else {
        return None;
    };
    let tools = cx.session.backend().tools();
    let shell = tools.is_shell(tool);
    let mut blocks = Vec::new();
    if let Some(by) = by {
        blocks.push(text(format!("Asked by: {by}")));
    }
    if let Some(said) = description
        .as_deref()
        .map(str::trim)
        .filter(|d| !d.is_empty())
    {
        blocks.push(CardBlock::AgentSays { text: said.into() });
    }
    let shown = match input.get("command").and_then(Value::as_str) {
        Some(command) if shell => command.to_string(),
        _ => serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string()),
    };
    blocks.push(code("", &shown));
    let lasting = cx.session.offered(&Request {
        tool,
        input,
        suggestions,
    });
    let mut offers = vec![offer(CardChoice::Yes, "allow once")];
    if lasting.chat.is_some() {
        offers.push(offer(CardChoice::ForChat, "allow in this chat"));
    }
    if lasting.project.is_some() {
        offers.push(offer(CardChoice::Always, "always allow in this project"));
    }
    // what a lasting answer saves; two lines when the two save different rules
    let mut rules: Vec<String> = [&lasting.chat, &lasting.project]
        .into_iter()
        .flatten()
        .filter(|c| !c.shown.is_empty())
        .map(|c| c.shown.join(", "))
        .collect();
    rules.dedup();
    for rule in rules {
        blocks.push(text(format!("Without asking again: {rule}")));
    }
    offers.push(offer(CardChoice::No, "deny"));
    Some(OpenCard {
        kind: CardKind::Permission,
        id: request_id.clone(),
        view: CardView {
            title: format!("Permission: {tool}"),
            blocks,
            offers,
            wants: Vec::new(),
        },
        questions: Vec::new(),
        shell,
        input: input.clone(),
    })
}

/// `lasting` was asked for: done, or allowed once when it cannot be saved. A card is never left
/// open for a store that refuses, since the user said yes.
fn or_once(
    lasting: Result<(), String>,
    done: CardEnd,
    once: impl FnOnce() -> Result<(), String>,
) -> Result<CardEnd, String> {
    match lasting {
        Ok(()) => Ok(done),
        Err(_) => {
            let given = once();
            log::warn!(
                target: "agent",
                "agent: {}",
                if given.is_ok() {
                    "an approval could not be kept, allowed once"
                } else {
                    "an approval was not taken: the card may be over"
                }
            );
            given.map(|()| CardEnd::AllowedOnce)
        }
    }
}

fn answer_permission(
    cx: &CardCx<'_>,
    e: &AgentEvent,
    reply: &CardReply,
) -> Result<CardEnd, String> {
    let AgentEvent::PermissionRequest {
        request_id,
        tool,
        input,
        suggestions,
        ..
    } = e
    else {
        return Err(NOT_OFFERED.into());
    };
    let lasting = cx.session.offered(&Request {
        tool,
        input,
        suggestions,
    });
    let give = |decision, persist: Option<PermissionPersist>| {
        // the rules the card showed, as it showed them, and no other of the request
        let rules = match persist {
            Some(PermissionPersist::Session) => lasting.chat.clone(),
            Some(_) => lasting.project.clone(),
            None => None,
        }
        .map(|c| c.shown);
        cx.sessions
            .permission(
                cx.label,
                cx.chat(),
                request_id,
                decision,
                persist,
                rules,
                None,
            )
            .map_err(|e| e.0)
    };
    let allow = |persist| give(PermissionDecision::Allow, persist);
    match reply {
        CardReply::Chose(CardChoice::Yes) => allow(None).map(|()| CardEnd::Allowed),
        CardReply::Chose(CardChoice::ForChat) => or_once(
            allow(Some(PermissionPersist::Session)),
            CardEnd::AllowedForChat,
            || allow(None),
        ),
        CardReply::Chose(CardChoice::Always) => or_once(
            allow(Some(PermissionPersist::Project)),
            CardEnd::AlwaysAllowed,
            || allow(None),
        ),
        CardReply::Chose(CardChoice::No) => {
            give(PermissionDecision::Deny, None).map(|()| CardEnd::Denied)
        }
        _ => Err(NOT_OFFERED.into()),
    }
}

// ------------------------------------------------------------------------------- question

/// The most options of a question that have a choice of their own; the others are typed.
pub const MAX_OPTIONS: usize = 10;

/// One question as a card: several in one request are asked one after the other (`step` of `of`).
pub fn question_view(q: &Question, step: usize, of: usize) -> CardView {
    let options: Vec<String> = q
        .options
        .iter()
        .enumerate()
        .map(|(i, o)| {
            let about = o.description.trim();
            let about = if about.is_empty() {
                String::new()
            } else {
                format!(" — {about}")
            };
            format!("{}. {}{about}", i + 1, o.label)
        })
        .collect();
    let mut offers: Vec<CardOffer> = q
        .options
        .iter()
        .take(MAX_OPTIONS)
        .enumerate()
        .map(|(i, o)| offer(CardChoice::Option(i as u8 + 1), &o.label))
        .collect();
    if q.multi_select {
        offers.push(offer(CardChoice::Yes, "done"));
    }
    offers.push(offer(CardChoice::No, "skip"));
    CardView {
        title: if of > 1 {
            format!("Question {step} of {of}: {}", q.header)
        } else {
            format!("Question: {}", q.header)
        },
        blocks: vec![text(q.question.clone()), text(options.join("\n"))],
        offers,
        wants: Vec::new(),
    }
    .marked()
}

fn question_card(_: &CardCx<'_>, e: &AgentEvent) -> Option<OpenCard> {
    let AgentEvent::QuestionRequest {
        request_id,
        questions,
        ..
    } = e
    else {
        return None;
    };
    Some(OpenCard {
        kind: CardKind::Question,
        id: request_id.clone(),
        view: question_view(questions.first()?, 1, questions.len()),
        questions: questions.clone(),
        shell: false,
        input: Value::Null,
    })
}

fn answers_text(answers: &[QuestionAnswer]) -> String {
    let all: Vec<String> = answers.iter().map(|a| a.answers.join(", ")).collect();
    mark(&all.join("; ")).0
}

/// The labels of the picked options, one entry per question: every question has one, a question that
/// takes one has exactly one, and each is an option there is.
fn picked_answers(
    questions: &[Question],
    picked: &[Vec<u32>],
) -> Result<Vec<QuestionAnswer>, String> {
    if picked.len() != questions.len() {
        return Err(NOT_OFFERED.into());
    }
    questions
        .iter()
        .zip(picked)
        .map(|(q, picks)| {
            if picks.is_empty() || (!q.multi_select && picks.len() > 1) {
                return Err(NOT_OFFERED.to_string());
            }
            let answers = picks
                .iter()
                .map(|i| q.options.get(*i as usize).map(|o| o.label.clone()))
                .collect::<Option<Vec<_>>>()
                .ok_or(NOT_OFFERED)?;
            Ok(QuestionAnswer {
                question: q.question.clone(),
                answers,
            })
        })
        .collect()
}

fn answer_question(cx: &CardCx<'_>, e: &AgentEvent, reply: &CardReply) -> Result<CardEnd, String> {
    let AgentEvent::QuestionRequest {
        request_id,
        questions,
        ..
    } = e
    else {
        return Err(NOT_OFFERED.into());
    };
    let answers = match reply {
        CardReply::Chose(CardChoice::No) => None,
        CardReply::Chose(CardChoice::Option(n)) if questions.len() == 1 && *n > 0 => {
            Some(picked_answers(questions, &[vec![u32::from(*n) - 1]])?)
        }
        CardReply::Picked(picked) => Some(picked_answers(questions, picked)?),
        CardReply::Chose(_) => return Err(NOT_OFFERED.into()),
    };
    let end = answers
        .as_deref()
        .map_or(CardEnd::Skipped, |a| CardEnd::Answered {
            text: answers_text(a),
        });
    cx.sessions
        .answer_question(cx.label, cx.chat(), request_id, answers)
        .map_err(|e| e.0)?;
    Ok(end)
}

// ------------------------------------------------------------------------------- Python run

/// The words of a list a call carries as an array or one text ("a, b").
fn listed(input: &Value, key: &str) -> Vec<String> {
    match input.get(key) {
        Some(Value::String(s)) => s
            .split(['\n', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

fn run_card(_: &CardCx<'_>, e: &AgentEvent) -> Option<OpenCard> {
    let AgentEvent::SecretRunRequest {
        request_id,
        secrets,
        folders,
        online,
        input,
        via_shell,
    } = e
    else {
        return None;
    };
    let approved = approved_rows(folders);
    let title = if !secrets.is_empty() {
        format!("Python run uses {}", secrets.join(", "))
    } else if *online {
        "Python run uses the network".into()
    } else if approved
        .iter()
        .any(|f| f.mode == Mode::ReadWrite && f.folder.starts_with(grants::VAULT_PREFIX))
    {
        grants::vault_copy().card_title.clone()
    } else {
        "Python run reads folders".into()
    };
    let mut blocks = Vec::new();
    if *online {
        blocks.push(text(if secrets.is_empty() {
            "The script can send the files it reads to any host."
        } else {
            "The script can send it to any host."
        }));
    }
    blocks.extend(folder_lines(folders));
    for (key, name) in [("dependencies", "Packages"), ("files", "Files")] {
        let listed = listed(input, key);
        if !listed.is_empty() {
            blocks.push(text(format!("{name}: {}", listed.join(", "))));
        }
    }
    match input.get("code").and_then(Value::as_str) {
        Some(source) => blocks.push(code("python", source)),
        // nothing the user can read: what the call holds, whole
        None => blocks.push(code(
            "json",
            &serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string()),
        )),
    }
    let guarded = !secrets.is_empty() || !approved.is_empty();
    let mut offers = vec![offer(CardChoice::Yes, "allow once")];
    if !writable(&approved).is_empty() {
        offers.push(offer(CardChoice::YesStricter, READ_ONLY_LABEL));
    }
    if guarded {
        offers.push(offer(CardChoice::ForChat, "allow in this chat"));
        if *via_shell {
            blocks.push(text(grants::vault_copy().shell_chat_note.clone()));
        }
    } else if !via_shell {
        offers.push(offer(CardChoice::Always, "always allow in this project"));
    }
    offers.push(offer(CardChoice::No, "deny"));
    Some(OpenCard {
        kind: CardKind::Run,
        id: request_id.clone(),
        view: CardView {
            title,
            blocks,
            offers,
            wants: Vec::new(),
        },
        questions: Vec::new(),
        shell: false,
        input: Value::Null,
    })
}

/// The rows an approval covers: the information ones are shown only.
fn approved_rows(folders: &[Folder]) -> Vec<Folder> {
    let copy = grants::vault_copy();
    folders
        .iter()
        .filter(|f| f.folder != copy.saved_results_row && f.folder != copy.chat_temp_row)
        .cloned()
        .collect()
}

fn answer_run(cx: &CardCx<'_>, e: &AgentEvent, reply: &CardReply) -> Result<CardEnd, String> {
    let AgentEvent::SecretRunRequest {
        request_id,
        folders,
        ..
    } = e
    else {
        return Err(NOT_OFFERED.into());
    };
    let give = |answer, read_only: &[String]| {
        cx.sessions
            .answer_secret_run(cx.label, cx.chat(), request_id, answer, read_only)
            .map_err(|e| e.0)
    };
    match reply {
        CardReply::Chose(CardChoice::Yes) => {
            give(SecretRunAnswer::Once, &[]).map(|()| CardEnd::Allowed)
        }
        CardReply::Chose(CardChoice::YesStricter) => {
            give(SecretRunAnswer::Once, &writable(folders)).map(|()| CardEnd::Allowed)
        }
        CardReply::Chose(CardChoice::ForChat) => or_once(
            give(SecretRunAnswer::ForChat, &[]),
            CardEnd::AllowedForChat,
            || give(SecretRunAnswer::Once, &[]),
        ),
        CardReply::Chose(CardChoice::Always) => or_once(
            give(SecretRunAnswer::Always, &[]),
            CardEnd::AlwaysAllowed,
            || give(SecretRunAnswer::Once, &[]),
        ),
        CardReply::Chose(CardChoice::No) => {
            give(SecretRunAnswer::Deny, &[]).map(|()| CardEnd::Denied)
        }
        _ => Err(NOT_OFFERED.into()),
    }
}

// ------------------------------------------------------------------------------- secrets

/// Where a value is entered: never in a room, and never in a pane that follows a server.
pub const ENTER_ON_DESKTOP: &str =
    "Enter it in Writer: Settings > Server > Secrets. Never send it here.";

/// A row that needs a value from the user: one the host does not hold, or one to be replaced.
fn needs_value(row: &SecretRow) -> bool {
    !row.exists || row.update
}

/// The rows of a request nobody answered yet: one that was stored is answered.
fn open_rows<'e>(cx: &CardCx<'_>, id: &str, rows: &'e [SecretRow]) -> Vec<&'e SecretRow> {
    rows.iter()
        .filter(|r| cx.session.open_secret_row(id, &r.name).is_ok())
        .collect()
}

fn secret_card(cx: &CardCx<'_>, e: &AgentEvent) -> Option<OpenCard> {
    let AgentEvent::SecretRequest {
        request_id,
        secrets,
    } = e
    else {
        return None;
    };
    let secrets = open_rows(cx, request_id, secrets);
    if secrets.is_empty() {
        return None;
    }
    let names: Vec<&str> = secrets.iter().map(|s| s.name.as_str()).collect();
    let wants: Vec<String> = secrets
        .iter()
        .filter(|s| needs_value(s))
        .map(|s| s.name.clone())
        .collect();
    let mut blocks = Vec::new();
    for row in &secrets {
        let mut said = Vec::new();
        if !row.reason.trim().is_empty() {
            said.push(row.reason.trim());
        }
        if let Some(hint) = row.hint.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            said.push(hint);
        }
        if !said.is_empty() {
            blocks.push(CardBlock::AgentSays {
                text: format!("{}: {}", row.name, said.join(" ")),
            });
        }
    }
    if !wants.is_empty() {
        blocks.push(text(ENTER_ON_DESKTOP));
    }
    let mut offers = Vec::new();
    if wants.is_empty() {
        offers.push(offer(CardChoice::Yes, "let the agent use it"));
    }
    offers.push(offer(CardChoice::No, "not now"));
    offers.push(offer(CardChoice::Mute, "don't ask again in this chat"));
    Some(OpenCard {
        kind: CardKind::Secret,
        id: request_id.clone(),
        view: CardView {
            title: format!("The agent needs {}", names.join(", ")),
            blocks,
            offers,
            wants,
        },
        questions: Vec::new(),
        shell: false,
        input: Value::Null,
    })
}

fn answer_secret(cx: &CardCx<'_>, e: &AgentEvent, reply: &CardReply) -> Result<CardEnd, String> {
    let AgentEvent::SecretRequest {
        request_id,
        secrets,
    } = e
    else {
        return Err(NOT_OFFERED.into());
    };
    match reply {
        CardReply::Chose(CardChoice::Yes) => {
            for row in open_rows(cx, request_id, secrets) {
                cx.sessions
                    .grant_secret_row(cx.label, cx.chat(), request_id, &row.name)
                    .map_err(|e| e.0)?;
            }
            Ok(CardEnd::Saved)
        }
        CardReply::Chose(CardChoice::No) => cx
            .sessions
            .decline_secrets(cx.label, cx.chat(), request_id)
            .map(|_| CardEnd::Skipped)
            .map_err(|e| e.0),
        CardReply::Chose(CardChoice::Mute) => cx
            .sessions
            .mute_secret_asks(cx.label, cx.chat(), request_id)
            .map(|_| CardEnd::Skipped)
            .map_err(|e| e.0),
        _ => Err(NOT_OFFERED.into()),
    }
}

// ------------------------------------------------------------------------------- a feature's review

fn waiting_command(e: &AgentEvent) -> Option<(&str, &str)> {
    match e {
        AgentEvent::CardWaiting {
            card_id,
            command: Some(command),
            ..
        } => Some((card_id, command)),
        _ => None,
    }
}

/// What the feature behind a review says of it now; a card nobody knows is over. `None` for an event
/// that opened no card of a feature.
pub(super) fn look(session: &Session, opened: &AgentEvent) -> Option<CardLook> {
    let (id, command) = waiting_command(opened)?;
    Some(
        session
            .ask(&CARD_VIEW, &query(session, id, command))
            .unwrap_or(CardLook::Ended(CardEnd::Gone)),
    )
}

fn review_card(cx: &CardCx<'_>, e: &AgentEvent) -> Option<OpenCard> {
    let (id, _) = waiting_command(e)?;
    let CardLook::Open(view) = look(cx.session, e)? else {
        return None;
    };
    Some(OpenCard {
        kind: CardKind::Review,
        id: id.to_string(),
        view,
        questions: Vec::new(),
        shell: false,
        input: Value::Null,
    })
}

fn answer_review(cx: &CardCx<'_>, e: &AgentEvent, reply: &CardReply) -> Result<CardEnd, String> {
    let (id, command) = waiting_command(e).ok_or(NOT_OFFERED)?;
    let CardReply::Chose(choice) = reply else {
        return Err(NOT_OFFERED.into());
    };
    cx.session
        .ask(
            &CARD_ANSWER,
            &CardAnswerAsk {
                card: query(cx.session, id, command),
                label: cx.label.to_string(),
                choice: *choice,
            },
        )
        .unwrap_or_else(|| Err(ALREADY_ANSWERED.into()))
}

#[cfg(test)]
#[path = "cards_tests.rs"]
mod tests;
