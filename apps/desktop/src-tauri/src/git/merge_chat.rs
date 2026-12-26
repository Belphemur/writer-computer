//! How a merge settles the properties of a chat note that no user can judge (server-mode spec 3.1).
//!
//! - **The owner keys** (owner, epoch, owner-at) are one fact, so they take one side together:
//!   the side that changed them, else the higher epoch. Two claims with one epoch (two devices
//!   claimed the chat while offline) follow the text: when the texts merge by themselves the
//!   earlier claim wins, then the smaller id, so both devices reach the same answer; when they do
//!   not, the user is asked once, because the owner must be the device whose messages are kept.
//! - **The updated time** is the later one.

use super::merge::{Picks, PropertyConflict, Side};
use crate::agent::api::{CHAT_OWNER, CHAT_OWNER_AT, CHAT_OWNER_EPOCH, CHAT_UPDATED};
use crate::index::patch;
use serde_json::Value as Json;

pub(super) const OWNER_KEYS: [&str; 3] = [CHAT_OWNER, CHAT_OWNER_EPOCH, CHAT_OWNER_AT];

/// One side's owner entries (`key: value` as written), in the order of [`OWNER_KEYS`].
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Owner<'a>([Option<&'a str>; 3]);

impl<'a> Owner<'a> {
    pub(super) fn of(entry: impl Fn(&str) -> Option<&'a str>) -> Self {
        Self(OWNER_KEYS.map(entry))
    }

    /// A side that names no epoch never owned the chat: it loses to one that does.
    fn epoch(&self) -> u64 {
        number(self.0[1]).unwrap_or(0)
    }

    fn id(&self) -> Option<String> {
        match value(self.0[0])? {
            Json::String(id) => Some(id),
            other => Some(other.to_string()),
        }
    }

    /// Sorts the claim that wins a tie first.
    fn claim(&self) -> (bool, u64, Option<String>) {
        let id = self.id();
        (id.is_none(), number(self.0[2]).unwrap_or(u64::MAX), id)
    }

    /// Whether the other side's owner replaces this one when this side's text is taken whole.
    pub(super) fn yields_to(&self, other: &Owner<'_>) -> bool {
        other.epoch() > self.epoch()
    }
}

/// The side that holds all three owner keys, or the one question to ask. `None`: both sides say
/// the same. `text_merges`: the bodies merge without a conflict.
pub(super) fn owner_side(
    base: Owner<'_>,
    mine: Owner<'_>,
    theirs: Owner<'_>,
    picks: Picks<'_>,
    text_merges: bool,
) -> Option<Result<Side, PropertyConflict>> {
    if mine == theirs {
        return None;
    }
    let theirs_when = |theirs: bool| Some(Ok(if theirs { Side::Theirs } else { Side::Mine }));
    if theirs == base || mine == base {
        return theirs_when(mine == base);
    }
    if mine.epoch() != theirs.epoch() {
        return theirs_when(mine.yields_to(&theirs));
    }
    if let Some(side) = picks(CHAT_OWNER) {
        return Some(Ok(side));
    }
    if text_merges || mine.id() == theirs.id() {
        return theirs_when(theirs.claim() < mine.claim());
    }
    // the sides in words: an id says nothing to the user
    let side = |name: &str| Some(format!("{CHAT_OWNER}: {name}\n"));
    Some(Err(PropertyConflict {
        name: CHAT_OWNER.into(),
        base: None,
        mine: side("this device"),
        theirs: side("the other device"),
    }))
}

/// The side with the later updated time, when `key` is that property and a side reads.
pub(super) fn updated_side(key: &str, mine: Option<&str>, theirs: Option<&str>) -> Option<Side> {
    if key != CHAT_UPDATED {
        return None;
    }
    let (mine, theirs) = (number(mine), number(theirs));
    mine.or(theirs)?;
    Some(if theirs > mine {
        Side::Theirs
    } else {
        Side::Mine
    })
}

fn value(entry: Option<&str>) -> Option<Json> {
    let entry = entry?.trim_end();
    let props = patch::read_properties(&format!("---\n{entry}\n---\n")).ok()?;
    props.into_iter().next().map(|p| p.value)
}

fn number(entry: Option<&str>) -> Option<u64> {
    match value(entry)? {
        Json::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f as u64)),
        Json::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}
