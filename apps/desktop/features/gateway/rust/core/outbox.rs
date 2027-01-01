//! The engine's one queue of I/O actions, with the one retry rule for everything that goes to a
//! room: messages, card edits, joins and leaves. A room whose action failed is held for a
//! backoff, so its later actions keep their order behind the failed one while other rooms and the
//! agent go on. Nothing for a room is attempted while the homeserver is known to be away
//! ([`Outbox::set_paused`]), so an outage never uses up the attempts.
//!
//! The reactions the bot puts on a card wait in a second queue, taken only when nothing else can
//! run: a homeserver that slows the bot down never delays a message for them.

use super::cards::{CardKey, CardRef};
use super::engine::{DeliverHook, EngineAction, JoinHook, LeaveHook, Reader};
use std::collections::{HashMap, HashSet, VecDeque};

/// The most actions the outbox keeps. A newer one is dropped on overflow; the newest answerable
/// message already queued makes room for one failure line to its own room/reader, once per room
/// while the outbox stays full. Structural actions are never evicted.
pub(crate) const OUTBOX_MAX: usize = 1024;
/// The one line telling a requester a message was dropped because too many are pending.
pub(crate) const OUTBOX_FULL_LINE: &str =
    "Too many messages are pending; that one could not be sent.";
/// Attempts of one round of a message, made without a pause between them.
const SEND_BURST: u32 = 3;
/// Rounds of a message, an edit or a leave before it is given up.
pub(crate) const RETRY_ROUNDS_MAX: u32 = 8;
/// Rounds of a join: the invite is declined after them.
pub(crate) const JOIN_ROUNDS_MAX: u32 = 5;
const BACKOFF_MS: u64 = 400;
const BACKOFF_CAP_MS: u64 = 30_000;

fn backoff_ms(round: u32) -> u64 {
    let shift = round.saturating_sub(1).min(6);
    BACKOFF_MS.saturating_mul(1u64 << shift).min(BACKOFF_CAP_MS)
}

/// What a failed room action does next.
pub(crate) enum Retry {
    /// It stays queued at the head of its room.
    Queued,
    /// Its attempts are used up: the caller settles it.
    GaveUp(Box<EngineAction>),
}

#[derive(Default)]
pub(crate) struct Outbox {
    queue: VecDeque<EngineAction>,
    /// `room -> when its next attempt may run`.
    holds: HashMap<String, u64>,
    /// Reactions to put on cards, and until when none is tried in a room.
    reactions: VecDeque<EngineAction>,
    reaction_holds: HashMap<String, u64>,
    paused: bool,
    /// Rooms told that the outbox was full in this overflow episode (cleared once it drains).
    told_full: HashSet<String>,
    /// Actions dropped since the outbox last drained, for the logged count.
    dropped: u64,
}

/// The room, attempts made, attempts per round and rounds of a retried action.
fn retry_of(action: &mut EngineAction) -> Option<(&str, &mut u32, u32, u32)> {
    match action {
        EngineAction::Deliver {
            room,
            attempts,
            hook,
            ..
        } => {
            // the failure line is the last word on a message: tried once, never followed by
            // another line
            let rounds = if matches!(hook, DeliverHook::GivenUp) {
                1
            } else {
                RETRY_ROUNDS_MAX
            };
            Some((room, attempts, SEND_BURST, rounds))
        }
        EngineAction::EditCard { room, attempts, .. }
        | EngineAction::LeaveRoom { room, attempts, .. }
        | EngineAction::TrustPairingDevice { room, attempts, .. }
        | EngineAction::ForgetPairingDevice {
            user: room,
            attempts,
            ..
        } => {
            // a device that is forgotten has no room: its user stands for one
            Some((room, attempts, 1, RETRY_ROUNDS_MAX))
        }
        EngineAction::JoinRoom { room, attempts, .. } => Some((room, attempts, 1, JOIN_ROUNDS_MAX)),
        _ => None,
    }
}

fn room_of(action: &EngineAction) -> Option<&str> {
    match action {
        EngineAction::Deliver { room, .. }
        | EngineAction::EditCard { room, .. }
        | EngineAction::React { room, .. }
        | EngineAction::LeaveRoom { room, .. }
        | EngineAction::JoinRoom { room, .. }
        | EngineAction::TrustPairingDevice { room, .. }
        | EngineAction::ForgetPairingDevice { user: room, .. } => Some(room),
        _ => None,
    }
}

/// The user a message or an edit is written for.
fn reader_of(action: &EngineAction) -> Option<&str> {
    match action {
        EngineAction::Deliver {
            to: Reader::User(user),
            ..
        }
        | EngineAction::EditCard {
            to: Reader::User(user),
            ..
        } => Some(user),
        _ => None,
    }
}

/// Who a dropped action would have answered, when it was a message to a room.
fn overflow_reader(action: &EngineAction) -> Option<(String, Reader)> {
    match action {
        EngineAction::Deliver { room, to, .. } if !matches!(to, Reader::Nobody) => {
            Some((room.clone(), to.clone()))
        }
        _ => None,
    }
}

impl Outbox {
    /// `false`: it is full, and `action` was dropped.
    pub fn push(&mut self, action: EngineAction) -> bool {
        if self.queue.len() >= OUTBOX_MAX {
            self.dropped += 1;
            if self.dropped == 1 || self.dropped.is_multiple_of(256) {
                log::warn!(
                    target: "gateway",
                    "gateway: outbox is full ({}), {} action(s) dropped",
                    OUTBOX_MAX,
                    self.dropped
                );
            }
            // A structural action or a silent message is only itself dropped; nothing queued is
            // touched for a line nobody can read.
            if overflow_reader(&action).is_none() {
                return false;
            }
            // Only an answerable message ever makes room for the failure line, and it is the
            // newest one: the leave, card, join or pairing action behind it always survives.
            let Some(at) = self.queue.iter().rposition(|queued| {
                matches!(
                    queued,
                    EngineAction::Deliver { to, .. } if !matches!(to, Reader::Nobody)
                )
            }) else {
                return false;
            };
            let (room, to) = match &self.queue[at] {
                EngineAction::Deliver { room, to, .. } => (room.clone(), to.clone()),
                _ => unreachable!("picked a Deliver above"),
            };
            if !self.told_full.insert(room.clone()) {
                return false;
            }
            // Tell the evicted message's own room/reader, replacing it in place so the queue
            // stays at the cap without popping an arbitrary action.
            self.queue[at] = EngineAction::Deliver {
                room,
                to,
                parts: [OUTBOX_FULL_LINE.to_string()].into(),
                txn: uuid::Uuid::new_v4().to_string(),
                attempts: 0,
                hook: DeliverHook::GivenUp,
            };
            return false;
        }
        self.queue.push_back(action);
        true
    }

    /// Put an action in front: the next part of a message just sent, or what the queued messages
    /// need to be readable.
    pub fn push_front(&mut self, action: EngineAction) {
        self.queue.push_front(action);
    }

    /// Hold every room action: logged out, or the last sync failed.
    pub fn set_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    /// The first action that may run now. A message for a user whose device is still to be trusted
    /// could not be read there, so it waits, and so does everything queued behind it in its room
    /// (a leave would take the bot out before its last line); only the trust itself goes ahead.
    fn first_ready(&self) -> Option<usize> {
        let untrusted: HashSet<&str> = self
            .queue
            .iter()
            .filter_map(|a| match a {
                EngineAction::TrustPairingDevice { user, .. } => Some(user.as_str()),
                _ => None,
            })
            .collect();
        let mut waiting_rooms: HashSet<&str> = HashSet::new();
        self.queue.iter().position(|action| {
            let room = room_of(action);
            if reader_of(action).is_some_and(|user| untrusted.contains(user)) {
                waiting_rooms.extend(room);
                return false;
            }
            let trusts = matches!(action, EngineAction::TrustPairingDevice { .. });
            room.is_none_or(|room| {
                !self.paused
                    && !self.holds.contains_key(room)
                    && (trusts || !waiting_rooms.contains(room))
            })
        })
    }

    fn first_reaction(&self) -> Option<usize> {
        if self.paused {
            return None;
        }
        let free = |room: &str| {
            !self.reaction_holds.contains_key(room)
                // a card nobody can read yet is not worth a reaction
                && !self.holds.contains_key(room)
        };
        self.reactions
            .iter()
            .position(|a| room_of(a).is_some_and(free))
    }

    pub fn has_ready(&self) -> bool {
        self.first_ready().is_some() || self.first_reaction().is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty() && self.reactions.is_empty()
    }

    /// Queue the reactions of a card, in order. Past the cap they are left out: the card can be
    /// answered without them.
    pub fn react(&mut self, card: &CardRef, to: &Reader, emojis: &[&'static str]) {
        for emoji in emojis {
            if self.reactions.len() >= OUTBOX_MAX {
                return;
            }
            self.reactions.push_back(EngineAction::React {
                room: card.room.clone(),
                to: to.clone(),
                event_id: card.event_id.clone(),
                emoji,
                txn: uuid::Uuid::new_v4().to_string(),
                attempts: 0,
            });
        }
    }

    /// The card takes no answer any more: what is not on it yet is not put there.
    pub fn drop_reactions(&mut self, card: &CardRef) {
        self.reactions.retain(|a| {
            !matches!(a, EngineAction::React { room, event_id, .. }
                if *room == card.room && *event_id == card.event_id)
        });
    }

    /// A reaction was not taken: it is tried again after its queue's own pause, a few times.
    pub fn retry_reaction(&mut self, mut action: EngineAction, now: u64) {
        let EngineAction::React { room, attempts, .. } = &mut action else {
            return;
        };
        *attempts += 1;
        if *attempts >= RETRY_ROUNDS_MAX {
            return;
        }
        let at = now.saturating_add(backoff_ms(*attempts));
        self.reaction_holds.insert(room.clone(), at);
        self.reactions.push_front(action);
    }

    /// The next action that may run now, in order inside each room.
    pub fn pop(&mut self) -> Option<EngineAction> {
        let Some(at) = self.first_ready() else {
            return self
                .first_reaction()
                .and_then(|at| self.reactions.remove(at));
        };
        let action = self.queue.remove(at);
        if self.queue.is_empty() {
            self.told_full.clear();
            self.dropped = 0;
        }
        action
    }

    /// The one retry rule: count the failed attempt and put the action back, holding its room
    /// for the backoff once a round is used up.
    pub fn retry(&mut self, mut action: EngineAction, now: u64) -> Retry {
        let Some((room, attempts, burst, rounds)) = retry_of(&mut action) else {
            return Retry::GaveUp(Box::new(action));
        };
        *attempts += 1;
        if *attempts >= burst * rounds {
            return Retry::GaveUp(Box::new(action));
        }
        if (*attempts).is_multiple_of(burst) {
            let at = now.saturating_add(backoff_ms(*attempts / burst));
            self.holds.insert(room.to_string(), at);
        }
        self.queue.push_front(action);
        Retry::Queued
    }

    /// Let the rooms whose backoff has passed go on.
    pub fn release(&mut self, now: u64) {
        self.holds.retain(|_, at| now < *at);
        self.reaction_holds.retain(|_, at| now < *at);
    }

    /// Is this room's backoff over (or was it never held)?
    pub fn due(&self, room: &str, now: u64) -> bool {
        self.holds.get(room).is_none_or(|at| now >= *at)
    }

    /// Remove the queued actions `drop` picks. A room with nothing left is no longer held.
    fn take(&mut self, pick: impl Fn(&EngineAction) -> bool) -> Vec<EngineAction> {
        let (taken, kept): (Vec<_>, Vec<_>) = self.queue.drain(..).partition(|a| pick(a));
        self.queue = kept.into();
        for room in taken.iter().filter_map(room_of) {
            if !self.queue.iter().any(|a| room_of(a) == Some(room)) {
                self.holds.remove(room);
            }
        }
        if self.queue.is_empty() {
            self.told_full.clear();
            self.dropped = 0;
        }
        taken
    }

    /// Withdraw the queued archive/delete notice of a chat, whatever its stage; `false` when
    /// nothing of it was still queued.
    pub fn withdraw_notice(&mut self, chat_id: &str) -> bool {
        !self
            .take(|a| match a {
                EngineAction::Deliver {
                    hook: DeliverHook::Notice { chat_id: c, .. },
                    ..
                } => c == chat_id,
                EngineAction::LeaveRoom {
                    hook: LeaveHook::Notice { chat_id: c },
                    ..
                } => c == chat_id,
                _ => false,
            })
            .is_empty()
    }

    /// Is an answer of this chat still on its way to its room?
    pub fn has_answer(&self, chat_id: &str) -> bool {
        self.queue.iter().any(|a| {
            matches!(a, EngineAction::Deliver { hook: DeliverHook::Answer { chat_id: c }, .. } if c == chat_id)
        })
    }

    /// Withdraw the trust of pairing devices that has not run yet (the crypto store changed).
    pub fn withdraw_trusts(&mut self) {
        self.take(|a| matches!(a, EngineAction::TrustPairingDevice { .. }));
    }

    /// Withdraw the devices still to be forgotten that `pick` chooses, by user and device.
    pub fn withdraw_forgets(&mut self, pick: impl Fn(&str, &str) -> bool) {
        self.take(|a| {
            matches!(a, EngineAction::ForgetPairingDevice { user, device, .. } if pick(user, device))
        });
    }

    /// Withdraw the queued join of a pairing room that is no longer wanted.
    pub fn withdraw_pairing_join(&mut self, room_id: &str) {
        self.take(|a| {
            matches!(a, EngineAction::JoinRoom { room, hook: JoinHook::Pairing { .. }, .. } if room == room_id)
        });
    }

    /// Withdraw the cards `which` picks that were not sent yet.
    pub fn take_cards(&mut self, which: impl Fn(&CardKey) -> bool) -> Vec<CardKey> {
        self.take(|a| {
            matches!(a, EngineAction::Deliver { hook: DeliverHook::Card { key, .. }, .. } if which(key))
        })
        .into_iter()
        .filter_map(|a| match a {
            EngineAction::Deliver {
                hook: DeliverHook::Card { key },
                ..
            } => Some(key),
            _ => None,
        })
        .collect()
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.queue.len()
    }

    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }
}
