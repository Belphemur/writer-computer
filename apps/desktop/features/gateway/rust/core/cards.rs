//! The cards of a chat in its room (ADR 2026-12-30 "show every approval card in the Matrix room",
//! amended by ADR 2026-12-31): what a card looks like as a message, which reactions it has and what
//! each means, and the cards that are open. Pure: every step gives back what is to be done
//! ([`Effect`]) and the engine does it. Nothing here asks what raised a card.

use super::agent::NotAnswered;
use super::render::{
    card_edit_body, escape_md, fits_message, safe_fence, split_whole, MAX_MESSAGE_BYTES, MAX_PARTS,
};
use super::transport::EventId;
use crate::agent::cards::{
    question_view, CardBlock, CardChoice, CardEnd, CardOffer, CardPlace, CardReply, CardView,
    ClosedCard, OpenCard, MAX_OPTIONS,
};
use crate::agent::events::Question;
use crate::visible_chars::mark;
use std::collections::{BTreeMap, VecDeque};

/// A card up to this many characters is one message; a longer one goes ahead of its card in parts.
pub const CARD_MAX_CHARS: usize = 8_000;
const ABOVE: &str = "The full request is above.";
pub const TRUNCATED: &str = "truncated — deny or use the desktop";
const PICK_FIRST: &str = "Pick a number first.";
const PICK_NUMBER: &str = "Reply with the option numbers shown.";
const WHICH_CARD: &str = "More than one card is open: react on the one you mean.";
/// A word that was sent before the only cards it could be for were in the room.
const HAD_CLOSED: &str = "That card had already closed.";
/// Another place answers the card at this moment.
const BUSY: &str = "This card is being answered elsewhere. Try again if it stays open.";
/// The echoes kept for cards whose send has not come back yet.
const ECHOES: usize = 256;
/// What is said when an answer could not be carried out and the card still waits.
pub const NOT_DONE: &str = "That could not be done. Try again, or answer in Writer.";

/// A reaction: the answer it gives, and the words that can be typed for it.
struct Face {
    choice: CardChoice,
    emoji: &'static str,
    words: &'static [&'static str],
}

const fn face(choice: CardChoice, emoji: &'static str, words: &'static [&'static str]) -> Face {
    Face {
        choice,
        emoji,
        words,
    }
}

/// The one vocabulary, in the order the reactions are put on a card. Nothing else names an emoji.
static FACES: &[Face] = &[
    face(CardChoice::Option(1), "1\u{fe0f}\u{20e3}", &["1"]),
    face(CardChoice::Option(2), "2\u{fe0f}\u{20e3}", &["2"]),
    face(CardChoice::Option(3), "3\u{fe0f}\u{20e3}", &["3"]),
    face(CardChoice::Option(4), "4\u{fe0f}\u{20e3}", &["4"]),
    face(CardChoice::Option(5), "5\u{fe0f}\u{20e3}", &["5"]),
    face(CardChoice::Option(6), "6\u{fe0f}\u{20e3}", &["6"]),
    face(CardChoice::Option(7), "7\u{fe0f}\u{20e3}", &["7"]),
    face(CardChoice::Option(8), "8\u{fe0f}\u{20e3}", &["8"]),
    face(CardChoice::Option(9), "9\u{fe0f}\u{20e3}", &["9"]),
    face(CardChoice::Option(10), "\u{1f51f}", &["10"]),
    face(CardChoice::Yes, "\u{2705}", &["yes", "allow"]),
    face(CardChoice::YesStricter, "\u{1f512}", &["stricter"]),
    face(CardChoice::ForChat, "\u{1f4ac}", &["chat"]),
    face(CardChoice::Always, "\u{267e}\u{fe0f}", &["always"]),
    face(CardChoice::No, "\u{274c}", &["no", "deny", "skip"]),
    face(CardChoice::Mute, "\u{1f515}", &["mute"]),
];

/// A key without the presentation selector: a client may write an emoji with it or without.
fn bare(key: &str) -> String {
    key.chars().filter(|c| *c != '\u{fe0f}').collect()
}

fn of_key(key: &str) -> Option<CardChoice> {
    let key = bare(key);
    FACES
        .iter()
        .find(|f| bare(f.emoji) == key)
        .map(|f| f.choice)
}

/// The answer a message is, when it is nothing but one of the words (or an emoji).
fn of_word(text: &str) -> Option<CardChoice> {
    let word = text.trim().to_lowercase();
    FACES
        .iter()
        .find(|f| f.words.contains(&word.as_str()))
        .map(|f| f.choice)
        .or_else(|| of_key(text.trim()))
}

/// Is this message nothing but the word of a card? No such word is a secret.
pub(crate) fn is_word(text: &str) -> bool {
    of_word(text).is_some()
}

fn emoji(choice: CardChoice) -> Option<&'static str> {
    FACES.iter().find(|f| f.choice == choice).map(|f| f.emoji)
}

/// The reactions of a card, in the order of the table.
fn reactions(offers: &[CardOffer]) -> Vec<&'static str> {
    FACES
        .iter()
        .filter(|f| offers.iter().any(|o| o.choice == f.choice))
        .map(|f| f.emoji)
        .collect()
}

// ------------------------------------------------------------------------------- as a message

/// The last line of a card: what each reaction does.
fn legend(offers: &[CardOffer], question: Option<&Question>) -> String {
    let mut out = Vec::new();
    let options = offers
        .iter()
        .filter(|o| matches!(o.choice, CardChoice::Option(_)))
        .count();
    if options > 0 {
        let from = emoji(CardChoice::Option(1)).unwrap_or_default();
        let to = emoji(CardChoice::Option(options as u8)).unwrap_or_default();
        out.push(if options == 1 {
            format!("{from} pick")
        } else {
            format!("{from} to {to} pick")
        });
        if question.is_some_and(|q| q.options.len() > MAX_OPTIONS) {
            out.push("type any other number".into());
        }
    }
    for f in FACES
        .iter()
        .filter(|f| !matches!(f.choice, CardChoice::Option(_)))
    {
        if let Some(o) = offers.iter().find(|o| o.choice == f.choice) {
            out.push(format!("{} {}", f.emoji, escape_md(&o.label)));
        }
    }
    out.join(" · ")
}

/// Plain lines stay lines once they are rendered.
fn lines(text: &str) -> String {
    escape_md(text).replace('\n', "  \n")
}

fn block(b: &CardBlock) -> String {
    match b {
        CardBlock::Text { text } => lines(text),
        CardBlock::AgentSays { text } => format!("Agent's words:  \n{}", lines(text)),
        CardBlock::Code { lang, text } => safe_fence(lang, text).trim_end().to_string(),
    }
}

/// A card as messages: the last one is the card, the others are what it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    lead: Vec<String>,
    body: String,
    offers: Vec<CardOffer>,
}

fn show(view: &CardView, question: Option<&Question>) -> Shown {
    let title = escape_md(view.title.lines().next().unwrap_or_default());
    let whole = std::iter::once(title.clone())
        .chain(view.blocks.iter().map(block))
        .collect::<Vec<_>>()
        .join("\n\n");
    let last = legend(&view.offers, question);
    let one = format!("{whole}\n\n{last}");
    if one.chars().count() <= CARD_MAX_CHARS && fits_message(&one) {
        return Shown {
            lead: Vec::new(),
            body: one,
            offers: view.offers.clone(),
        };
    }
    let short: String = title.chars().take(200).collect();
    let lead = split_whole(&whole, MAX_MESSAGE_BYTES);
    if lead.len() <= MAX_PARTS {
        return Shown {
            lead,
            body: format!("{short}\n\n{ABOVE}\n\n{last}"),
            offers: view.offers.clone(),
        };
    }
    // nobody approves what they could not see
    let offers: Vec<CardOffer> = view
        .offers
        .iter()
        .filter(|o| o.choice == CardChoice::No)
        .cloned()
        .collect();
    let last = legend(&offers, None);
    let first = split_whole(&whole, MAX_MESSAGE_BYTES / 4);
    // without its part marker: the first line is the card's title
    let head = first
        .first()
        .and_then(|part| part.split_once('\n'))
        .map_or("", |(_, body)| body.trim_end());
    Shown {
        lead: Vec::new(),
        body: format!("{head}\n\n{TRUNCATED}\n\n{last}"),
        offers,
    }
}

/// How a closed card ends: the outcome, and where it was answered when that was not here.
fn outcome(end: &CardEnd, place: Option<&CardPlace>) -> String {
    match place {
        Some(place @ CardPlace::Device { .. }) => format!("{} · {}", end.text(), place.text()),
        _ => end.text(),
    }
}

// ------------------------------------------------------------------------------- open cards

/// A card by its chat and its own id.
pub type CardKey = (String, String);

/// A posted card: its message, and the first line that stays when it closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CardRef {
    pub room: String,
    pub event_id: EventId,
}

/// What is to be done for a card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Send the card: the last part is the card itself.
    Post {
        key: CardKey,
        room: String,
        parts: Vec<String>,
    },
    /// The card is in the room.
    Posted {
        chat_id: String,
        card: CardRef,
    },
    React {
        card: CardRef,
        emojis: Vec<&'static str>,
    },
    /// Change the card's message; `closes`: it takes no answer any more.
    Edit {
        card: CardRef,
        body: String,
        closes: bool,
    },
    /// Give the agent an answer; `user`: one the user gave in the room.
    Answer {
        key: CardKey,
        reply: CardReply,
        user: bool,
    },
    Say {
        room: String,
        text: &'static str,
    },
}

enum Post {
    /// On its way. `ended`: the card closed meanwhile, and closes in the room once it is there.
    Sending {
        ended: Option<String>,
    },
    Open(EventId),
    /// The agent has the user's answer: the event that closes the card says what came of it.
    /// `lost` is when to say that nothing did.
    Answering {
        event_id: EventId,
        lost: Option<u64>,
    },
    /// It could not be sent: the room does not show it, and it waits for an answer elsewhere.
    Undelivered,
}

/// Whether the card's message is behind us in the room's timeline. A typed word answers only a card
/// that was there when it was sent; the homeserver's own order says so, never a clock.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Echo {
    No,
    /// Not yet, and a sync began since it was sent: it is in that sync, or in what it left out.
    Due,
    Heard,
}

struct Pending {
    room: String,
    card: OpenCard,
    /// The question asked now, and the picks of those before it.
    step: usize,
    picked: Vec<Vec<u32>>,
    /// What is picked of this question, each with the reaction that did it.
    picks: BTreeMap<u32, EventId>,
    shown: Shown,
    post: Post,
    echo: Echo,
}

impl Pending {
    fn question(&self) -> Option<&Question> {
        self.card.questions.get(self.step)
    }

    fn render(&self) -> Shown {
        match self.question() {
            Some(q) => show(
                &question_view(q, self.step + 1, self.card.questions.len()),
                Some(q),
            ),
            None => show(&self.card.view, None),
        }
    }

    fn offers(&self, choice: CardChoice) -> bool {
        self.shown.offers.iter().any(|o| o.choice == choice)
    }

    fn at(&self) -> Option<&EventId> {
        match &self.post {
            Post::Open(event_id) | Post::Answering { event_id, .. } => Some(event_id),
            Post::Sending { .. } | Post::Undelivered => None,
        }
    }

    fn card_ref(&self) -> Option<CardRef> {
        self.at().map(|event_id| CardRef {
            room: self.room.clone(),
            event_id: event_id.clone(),
        })
    }

    fn post(&self, key: &CardKey) -> Effect {
        let mut parts = self.shown.lead.clone();
        parts.push(self.shown.body.clone());
        Effect::Post {
            key: key.clone(),
            room: self.room.clone(),
            parts,
        }
    }

    /// The closing edit of its message, when it has one.
    fn closing(&self, status: &str) -> Option<Effect> {
        self.card_ref().map(|card| Effect::Edit {
            card,
            body: card_edit_body(&self.shown.body, status),
            closes: true,
        })
    }
}

/// What a typed message is for the cards of a chat.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Typed {
    /// Nothing: it goes to the agent.
    Message,
    Card(Vec<Effect>),
}

/// The open cards of every room.
#[derive(Default)]
pub(crate) struct RoomCards {
    cards: BTreeMap<CardKey, Pending>,
    /// Messages of the bot that came by before their send was known to have worked.
    echoes: VecDeque<EventId>,
}

impl RoomCards {
    /// `card` opened, or what it shows changed (a secret it asks for was stored).
    pub fn open(&mut self, chat_id: &str, room: &str, card: OpenCard) -> Vec<Effect> {
        let key = (chat_id.to_string(), card.id.clone());
        if let Some(p) = self.cards.get_mut(&key) {
            p.card = card;
            return Self::refresh(p);
        }
        let mut p = Pending {
            room: room.to_string(),
            card,
            step: 0,
            picked: Vec::new(),
            picks: BTreeMap::new(),
            shown: Shown {
                lead: Vec::new(),
                body: String::new(),
                offers: Vec::new(),
            },
            post: Post::Sending { ended: None },
            echo: Echo::No,
        };
        p.shown = p.render();
        let post = p.post(&key);
        self.cards.insert(key, p);
        vec![post]
    }

    /// The card's message says what the card says now.
    fn refresh(p: &mut Pending) -> Vec<Effect> {
        let (Post::Open(_), Some(card)) = (&p.post, p.card_ref()) else {
            return Vec::new();
        };
        let now = p.render();
        if now == p.shown {
            return Vec::new();
        }
        let had = reactions(&p.shown.offers);
        let emojis: Vec<_> = reactions(&now.offers)
            .into_iter()
            .filter(|e| !had.contains(e))
            .collect();
        p.shown = now;
        let mut out = vec![Effect::Edit {
            card: card.clone(),
            body: p.shown.body.clone(),
            closes: false,
        }];
        if !emojis.is_empty() {
            out.push(Effect::React { card, emojis });
        }
        out
    }

    /// The card's message is in the room as `event_id`: it is open from now on.
    pub fn delivered(&mut self, key: &CardKey, event_id: EventId) -> Vec<Effect> {
        let Some(p) = self.cards.get_mut(key) else {
            return Vec::new();
        };
        let ended = match &mut p.post {
            Post::Sending { ended } => ended.take(),
            _ => None,
        };
        if self.echoes.contains(&event_id) {
            p.echo = Echo::Heard;
        }
        p.post = Post::Open(event_id);
        if let Some(status) = ended {
            let edit = p.closing(&status);
            self.cards.remove(key);
            return edit.into_iter().collect();
        }
        let card = p.card_ref().expect("it was just posted");
        let mut out = vec![Effect::Posted {
            chat_id: key.0.clone(),
            card: card.clone(),
        }];
        let emojis = reactions(&p.shown.offers);
        out.push(Effect::React { card, emojis });
        // it changed while it was on its way
        out.extend(Self::refresh(p));
        out
    }

    /// The card could not be sent. It is not refused for that: a desktop can answer it, and the
    /// control room says that the chat waits.
    pub fn not_delivered(&mut self, key: &CardKey) {
        let Some(p) = self.cards.get_mut(key) else {
            return;
        };
        if matches!(p.post, Post::Sending { ended: Some(_) }) {
            self.cards.remove(key);
        } else {
            p.post = Post::Undelivered;
        }
    }

    /// A message of the bot came by in the timeline of its room.
    pub fn echoed(&mut self, event_id: &str) {
        if let Some(p) = self
            .cards
            .values_mut()
            .find(|p| p.at().is_some_and(|at| at == event_id))
        {
            p.echo = Echo::Heard;
            return;
        }
        if self.echoes.len() == ECHOES {
            self.echoes.pop_front();
        }
        self.echoes.push_back(event_id.to_string());
    }

    /// A sync begins: the message of every card that is posted by now is in what it brings.
    pub fn sync_begins(&mut self) {
        for p in self.cards.values_mut() {
            if p.echo == Echo::No && p.at().is_some() {
                p.echo = Echo::Due;
            }
        }
    }

    /// The sync left out older messages of `room`: what was due and did not come is among them.
    pub fn echoes_skipped(&mut self, room: &str) {
        for p in self.cards.values_mut() {
            if p.echo == Echo::Due && p.room == room {
                p.echo = Echo::Heard;
            }
        }
    }

    /// The card closed, wherever it was answered.
    pub fn closed(&mut self, chat_id: &str, closed: &ClosedCard) -> Vec<Effect> {
        let key = (chat_id.to_string(), closed.id.clone());
        self.end(&key, outcome(&closed.end, closed.place.as_ref()))
    }

    fn end(&mut self, key: &CardKey, status: String) -> Vec<Effect> {
        let Some(p) = self.cards.get_mut(key) else {
            return Vec::new();
        };
        if let Post::Sending { ended } = &mut p.post {
            ended.get_or_insert(status);
            return Vec::new();
        }
        let edit = p.closing(&status);
        self.cards.remove(key);
        edit.into_iter().collect()
    }

    /// No card of the chat is answered in this room any more. The cards themselves, for the room
    /// the chat has next.
    pub fn close_chat(&mut self, chat_id: &str) -> (Vec<OpenCard>, Vec<Effect>) {
        let keys: Vec<CardKey> = self.of_chat(chat_id).map(|(k, _)| k.clone()).collect();
        let mut cards = Vec::new();
        let mut out = Vec::new();
        for key in keys {
            if let Some(Pending {
                post: Post::Sending { ended: Some(_) },
                ..
            }) = self.cards.get(&key)
            {
                continue;
            }
            cards.push(self.cards[&key].card.clone());
            out.extend(self.end(&key, CardEnd::Gone.text()));
        }
        (cards, out)
    }

    /// A card that was never sent leaves without a trace.
    pub fn withdrawn(&mut self, key: &CardKey) {
        self.cards.remove(key);
    }

    /// Refuse the shell commands that wait: the switch that lets them be asked for is off.
    pub fn refuse_shell(&mut self) -> Vec<Effect> {
        let keys: Vec<CardKey> = self
            .cards
            .iter()
            .filter(|(_, p)| p.card.shell)
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .flat_map(|key| {
                let mut out = self.end(&key, CardEnd::Denied.text());
                out.push(refusal(key));
                out
            })
            .collect()
    }

    fn of_chat<'a>(
        &'a self,
        chat_id: &'a str,
    ) -> impl Iterator<Item = (&'a CardKey, &'a Pending)> + 'a {
        self.cards.iter().filter(move |((c, _), _)| c == chat_id)
    }

    /// The chats that wait for their user.
    pub fn waiting_chats(&self) -> impl Iterator<Item = &str> {
        self.cards
            .iter()
            .filter(|(_, p)| !matches!(p.post, Post::Sending { ended: Some(_) }))
            .map(|((chat, _), _)| chat.as_str())
    }

    /// The secrets that open cards of the chat ask for.
    pub fn wanted(&self, chat_id: &str) -> Vec<String> {
        self.of_chat(chat_id)
            .filter(|(_, p)| !matches!(p.post, Post::Sending { ended: Some(_) }))
            .flat_map(|(_, p)| p.card.view.wants.iter().cloned())
            .collect()
    }

    /// The cards that are in a room or on their way there, each with its room.
    pub fn in_rooms(&self) -> impl Iterator<Item = (&CardKey, &str)> {
        self.cards
            .iter()
            .filter(|(_, p)| !matches!(p.post, Post::Undelivered))
            .map(|(k, p)| (k, p.room.as_str()))
    }

    /// The user's reaction `event_id` on a message. `None` when it answers nothing.
    pub fn reacted(
        &mut self,
        chat_id: &str,
        room: &str,
        target: &str,
        key: &str,
        event_id: &str,
    ) -> Option<Vec<Effect>> {
        let choice = of_key(key)?;
        let card = self
            .of_chat(chat_id)
            .find(|(_, p)| {
                p.room == room && matches!(&p.post, Post::Open(at) if at.as_str() == target)
            })
            .map(|(k, _)| k.clone())?;
        self.chosen(&card, choice, event_id)
    }

    /// The user took back something they sent: a pick of a question goes with its reaction.
    pub fn removed(&mut self, chat_id: &str, room: &str, event_id: &str) -> bool {
        self.cards
            .iter_mut()
            .filter(|((c, _), p)| c == chat_id && p.room == room)
            .any(|(_, p)| {
                let before = p.picks.len();
                p.picks.retain(|_, by| by != event_id);
                p.picks.len() != before
            })
    }

    /// What a message of the user means for the chat's cards: only one whose message came before it
    /// in the room's timeline can be answered by it.
    pub fn typed(&mut self, chat_id: &str, text: &str) -> Typed {
        let open: Vec<CardKey> = self
            .of_chat(chat_id)
            .filter(|(_, p)| matches!(p.post, Post::Open(_)) && p.echo == Echo::Heard)
            .map(|(k, _)| k.clone())
            .collect();
        let say = |room: &str, text| {
            Typed::Card(vec![Effect::Say {
                room: room.to_string(),
                text,
            }])
        };
        let numbers = numbers(text);
        let word = of_word(text);
        match open.as_slice() {
            // an answer, and no card it can be for: the one it was meant for is over
            [] if word.is_some() || numbers.is_some() => {
                let unseen = self
                    .of_chat(chat_id)
                    .find(|(_, p)| {
                        !matches!(p.post, Post::Undelivered | Post::Sending { ended: Some(_) })
                    })
                    .map(|(_, p)| p.room.clone());
                unseen.map_or(Typed::Message, |room| say(&room, HAD_CLOSED))
            }
            [] => Typed::Message,
            [key] => {
                let p = &self.cards[key];
                let Some(q) = p.question() else {
                    return match word.filter(|c| p.offers(*c)) {
                        Some(choice) => self
                            .chosen(key, choice, "")
                            .map_or(Typed::Message, Typed::Card),
                        None => Typed::Message,
                    };
                };
                if let Some(picks) = numbers.and_then(|n| picks_of(q, &n)) {
                    return Typed::Card(self.answered(key, picks));
                }
                match word.filter(|c| !matches!(c, CardChoice::Option(_)) && p.offers(*c)) {
                    Some(choice) => self
                        .chosen(key, choice, "")
                        .map_or(Typed::Message, Typed::Card),
                    None => say(&p.room, PICK_NUMBER),
                }
            }
            [first, ..] => {
                let room = &self.cards[first].room;
                if word.is_some() || numbers.is_some() {
                    return say(room, WHICH_CARD);
                }
                match open.iter().any(|k| self.cards[k].question().is_some()) {
                    true => say(room, PICK_NUMBER),
                    false => Typed::Message,
                }
            }
        }
    }

    /// The user's choice on an open card. `None`: the card does not take it.
    fn chosen(&mut self, key: &CardKey, choice: CardChoice, event_id: &str) -> Option<Vec<Effect>> {
        let p = self.cards.get_mut(key)?;
        if !p.offers(choice) {
            return None;
        }
        let Some(q) = p.question() else {
            return Some(self.give(key, CardReply::Chose(choice)));
        };
        match choice {
            CardChoice::Option(n) => {
                let pick = u32::from(n) - 1;
                if q.multi_select {
                    p.picks.insert(pick, event_id.to_string());
                    return Some(Vec::new());
                }
                Some(self.answered(key, vec![pick]))
            }
            CardChoice::Yes => {
                let picks: Vec<u32> = p.picks.keys().copied().collect();
                if picks.is_empty() {
                    return Some(vec![Effect::Say {
                        room: p.room.clone(),
                        text: PICK_FIRST,
                    }]);
                }
                Some(self.answered(key, picks))
            }
            other => Some(self.give(key, CardReply::Chose(other))),
        }
    }

    /// This question has its picks: the next one is asked, or the agent gets them all.
    fn answered(&mut self, key: &CardKey, picks: Vec<u32>) -> Vec<Effect> {
        let Some(p) = self.cards.get_mut(key) else {
            return Vec::new();
        };
        let labels: Vec<&str> = p.question().map_or_else(Vec::new, |q| {
            picks
                .iter()
                .filter_map(|i| q.options.get(*i as usize).map(|o| o.label.as_str()))
                .collect()
        });
        let end = CardEnd::Answered {
            text: mark(&labels.join(", ")).0,
        };
        p.picked.push(picks);
        p.picks.clear();
        if p.step + 1 == p.card.questions.len() {
            let picked = p.picked.clone();
            return self.give(key, CardReply::Picked(picked));
        }
        let mut out: Vec<Effect> = p.closing(&end.text()).into_iter().collect();
        p.step += 1;
        p.shown = p.render();
        p.post = Post::Sending { ended: None };
        p.echo = Echo::No;
        out.push(p.post(key));
        out
    }

    fn give(&mut self, key: &CardKey, reply: CardReply) -> Vec<Effect> {
        if let Some(p) = self.cards.get_mut(key) {
            if let Some(event_id) = p.at().cloned() {
                p.post = Post::Answering {
                    event_id,
                    lost: None,
                };
            }
        }
        vec![Effect::Answer {
            key: key.clone(),
            reply,
            user: true,
        }]
    }

    /// The agent did not take an answer. A card that is closed has the event that says so on its way;
    /// `lost_at` is when to say it never came. Every other one takes the next answer.
    pub fn refused(&mut self, key: &CardKey, why: NotAnswered, lost_at: u64) -> Vec<Effect> {
        let Some(p) = self.cards.get_mut(key) else {
            return Vec::new();
        };
        let Post::Answering { event_id, lost } = &mut p.post else {
            return Vec::new();
        };
        let text = match why {
            NotAnswered::Closed => {
                *lost = Some(lost_at);
                return Vec::new();
            }
            NotAnswered::Busy => BUSY,
            NotAnswered::Waits => NOT_DONE,
        };
        p.post = Post::Open(event_id.clone());
        p.picked.truncate(p.step);
        vec![Effect::Say {
            room: p.room.clone(),
            text,
        }]
    }

    /// The cards whose answer was lost: closed, and their rooms told `text`.
    pub fn lost(&mut self, now: u64, text: &'static str) -> Vec<Effect> {
        let keys: Vec<CardKey> = self
            .cards
            .iter()
            .filter(|(_, p)| matches!(p.post, Post::Answering { lost: Some(at), .. } if now >= at))
            .map(|(k, _)| k.clone())
            .collect();
        keys.into_iter()
            .flat_map(|key| {
                let room = self.cards[&key].room.clone();
                let mut out = self.end(&key, CardEnd::Gone.text());
                out.push(Effect::Say { room, text });
                out
            })
            .collect()
    }
}

/// The answer of the gateway itself to a card it does not show.
pub(crate) fn refusal(key: CardKey) -> Effect {
    Effect::Answer {
        key,
        reply: CardReply::Chose(CardChoice::No),
        user: false,
    }
}

/// The numbers a message is made of, when it is nothing else.
fn numbers(text: &str) -> Option<Vec<usize>> {
    let all: Option<Vec<usize>> = text
        .split([' ', ',', '\n', '\t'])
        .filter(|t| !t.is_empty())
        .map(|t| t.parse().ok())
        .collect();
    all.filter(|n| !n.is_empty())
}

/// The picks of a question for typed numbers: options there are, once each, one where one is asked.
fn picks_of(q: &Question, numbers: &[usize]) -> Option<Vec<u32>> {
    if !q.multi_select && numbers.len() > 1 {
        return None;
    }
    let mut picks = Vec::new();
    for n in numbers {
        let pick = u32::try_from(n.checked_sub(1)?).ok()?;
        if *n > q.options.len() || picks.contains(&pick) {
            return None;
        }
        picks.push(pick);
    }
    Some(picks)
}

#[cfg(test)]
#[path = "cards_tests.rs"]
mod tests;
