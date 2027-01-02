//! The line of the control room about a chat that waits for its user where nobody sees it: the chat
//! has no room and no desktop follows it (ADR 2026-12-31, "Where a card is shown"). It names the
//! chat and nothing of the card. Pure: the engine looks from time to time and does what is said.

use super::cards::{CardKey, CardRef};
use super::render::escape_md;
use std::collections::BTreeMap;

/// How often the engine looks.
pub const LOOK_MS: u64 = 3_000;
/// A desktop whose connection drops comes back within this: no line for that.
pub const ALONE_MS: u64 = 10_000;

/// A card that waits for its user and is in no room they read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaitingCard {
    pub chat_id: String,
    pub card_id: String,
    /// A desktop shows the chat now.
    pub followed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Line {
    /// Send it to the control room of each user.
    Tell {
        key: CardKey,
        text: String,
    },
    Edit {
        line: CardRef,
        text: String,
    },
}

#[derive(Default)]
struct Row {
    /// What was told; empty until then.
    text: String,
    alone_since: Option<u64>,
    told: bool,
    /// Lines on their way, and where the others are.
    sending: usize,
    lines: Vec<CardRef>,
    over: bool,
}

#[derive(Default)]
pub(crate) struct Waiting {
    rows: BTreeMap<CardKey, Row>,
}

fn over(row: &Row, line: CardRef) -> Line {
    Line::Edit {
        line,
        text: format!("{}\n\nAnswered", row.text),
    }
}

fn needs_answer(title: &str) -> String {
    let title = title.lines().next().unwrap_or_default().trim();
    let chat = if title.is_empty() {
        "A chat".to_string()
    } else {
        format!("\"{}\"", escape_md(title))
    };
    format!("{chat} needs an answer: open it in Writer.")
}

impl Waiting {
    /// `cards` are all that wait now. `title` reads a chat's title: asked once for a card, and only
    /// when there is something to say.
    pub fn look(
        &mut self,
        cards: Vec<WaitingCard>,
        now: u64,
        title: impl Fn(&str) -> String,
    ) -> Vec<Line> {
        let mut out = Vec::new();
        let mut here = Vec::new();
        for card in cards {
            let key = (card.chat_id, card.card_id);
            here.push(key.clone());
            let row = self.rows.entry(key.clone()).or_default();
            if card.followed {
                row.alone_since = None;
                continue;
            }
            let since = *row.alone_since.get_or_insert(now);
            if !row.told && now.saturating_sub(since) >= ALONE_MS {
                row.told = true;
                row.text = needs_answer(&title(&key.0));
                out.push(Line::Tell {
                    key,
                    text: row.text.clone(),
                });
            }
        }
        for (key, row) in &mut self.rows {
            if !here.contains(key) {
                row.over = true;
                let lines = std::mem::take(&mut row.lines);
                out.extend(lines.into_iter().map(|line| over(row, line)));
            }
        }
        self.forget();
        out
    }

    /// A row stays while its card waits, or a line about it is on its way.
    fn forget(&mut self) {
        self.rows.retain(|_, row| !row.over || row.sending > 0);
    }

    /// `n` lines about `key` were queued.
    pub fn sending(&mut self, key: &CardKey, n: usize) {
        if let Some(row) = self.rows.get_mut(key) {
            row.sending += n;
        }
    }

    /// A line about `key` is in a control room (`line`), or was given up.
    pub fn settled(&mut self, key: &CardKey, line: Option<CardRef>) -> Option<Line> {
        let row = self.rows.get_mut(key)?;
        row.sending = row.sending.saturating_sub(1);
        let edit = match line {
            Some(line) if row.over => Some(over(row, line)),
            Some(line) => {
                row.lines.push(line);
                None
            }
            None => None,
        };
        self.forget();
        edit
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(followed: bool) -> WaitingCard {
        WaitingCard {
            chat_id: "c".into(),
            card_id: "k".into(),
            followed,
        }
    }

    fn line(n: u8) -> CardRef {
        CardRef {
            room: "!ctrl".into(),
            event_id: format!("$l{n}"),
        }
    }

    #[test]
    fn a_card_nobody_sees_gets_one_line_and_it_is_edited_at_the_end() {
        let key: CardKey = ("c".into(), "k".into());
        let reads = std::cell::Cell::new(0);
        let title = |chat: &str| {
            assert_eq!(chat, "c");
            reads.set(reads.get() + 1);
            "Plans *for* spring".to_string()
        };
        struct Titled<F>(Waiting, F);
        impl<F: Fn(&str) -> String> Titled<F> {
            fn look(&mut self, cards: Vec<WaitingCard>, now: u64) -> Vec<Line> {
                self.0.look(cards, now, &self.1)
            }
        }
        let mut w = Titled(Waiting::default(), title);
        assert!(w.look(vec![card(true)], 0).is_empty());
        // the last desktop went away: a short absence says nothing
        assert!(w.look(vec![card(false)], 1_000).is_empty());
        assert!(w.look(vec![card(true)], 5_000).is_empty());
        assert!(w.look(vec![card(false)], 6_000).is_empty());
        assert!(w.look(vec![card(false)], 6_000 + ALONE_MS - 1).is_empty());
        assert_eq!(reads.get(), 0, "no note is read before there is a line");
        let out = w.look(vec![card(false)], 6_000 + ALONE_MS);
        let text = "\"Plans \\*for\\* spring\" needs an answer: open it in Writer.";
        assert_eq!(
            out,
            [Line::Tell {
                key: key.clone(),
                text: text.into()
            }]
        );
        w.0.sending(&key, 3);
        assert_eq!(w.0.settled(&key, Some(line(1))), None);
        for followed in [false, true, false] {
            assert!(w.look(vec![card(followed)], 1_000_000).is_empty(), "once");
        }
        let done = |n| Line::Edit {
            line: line(n),
            text: format!("{text}\n\nAnswered"),
        };
        assert_eq!(w.look(Vec::new(), 1_000_001), [done(1)]);
        assert!(w.look(Vec::new(), 1_000_002).is_empty());
        // the lines of two other users were still on their way, and one never got there
        assert_eq!(w.0.settled(&key, Some(line(2))), Some(done(2)));
        assert_eq!(w.0.settled(&key, None), None);
        assert!(w.0.rows.is_empty());
        assert_eq!(reads.get(), 1, "once for the card");
    }

    #[test]
    fn a_card_that_was_answered_in_time_says_nothing() {
        let mut w = Waiting::default();
        let title = |_: &str| -> String { panic!("no line, no title") };
        assert!(w.look(vec![card(false)], 0, title).is_empty());
        assert!(w.look(Vec::new(), ALONE_MS * 2, title).is_empty());
        assert!(w.rows.is_empty());
    }
}
