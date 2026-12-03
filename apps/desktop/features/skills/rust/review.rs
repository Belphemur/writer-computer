//! The user's approval of a skill write or run, kept in the app (ADR 2026-12-02 Addendum, spec
//! `SPECs/agent-skills-spec.md` "Approval"). Tauri-free.
//!
//! A tool call that is not yet approved does not write: the app records a **review** (what the
//! user will see, and the digest of exactly that) and tells the agent to call again. The card
//! shows the review; **Approve** mints a one-shot **ticket** bound to the vault and to the digest
//! the app computed itself, never to arguments a client sent; the agent's retried call computes
//! the digest again, consumes the ticket and writes. The backend's permission mode is never
//! consulted: every backend lets the call through, because nothing happens without a ticket.
//!
//! The ticket is bound to the chat the card was answered in, and the retried call must come from
//! that chat (the app resolves it: the MCP server's `chat` argument for Claude, the one running
//! chat for OpenCode's shared server). A side that does not know its chat fails closed: an answer
//! without a chat mints nothing ([`ReviewError::NoChat`]) and a call without one spends nothing.

use super::run_allow::Grant;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a card waits for an answer, and how long an approval waits for the agent's retry.
pub const PENDING_TTL: Duration = Duration::from_secs(30 * 60);
pub const TICKET_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_PENDING: usize = 32;

/// One file the card shows in full.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub path: String,
    pub text: String,
}

/// What the card shows: everything the call would write or run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// `create`, `update` or `run`.
    pub kind: String,
    pub name: String,
    /// `vault` or the project's folder.
    pub place: String,
    /// The skill's folder, vault-relative (the card's Open and Delete use it).
    pub folder: String,
    /// A write: every file the skill will hold after it, `SKILL.md` first (an update shows the
    /// text that will be on disk). A run: the script, in full.
    pub files: Vec<ReviewFile>,
    /// Secret names only.
    pub secrets: Vec<String>,
    pub hints: Vec<String>,
    /// A run: the arguments and whether the skill declares the network.
    pub args: Vec<String>,
    /// A run: the vault files it may read (as the call named them).
    pub reads: Vec<String>,
    pub online: bool,
    /// An update to a skill the user wrote: it always asks, in every mode.
    pub user_written: bool,
}

struct Pending {
    vault: PathBuf,
    digest: String,
    preview: Preview,
    /// A run: what "Always allow" records (`run_allow`'s key and the skill's hash).
    always: Option<Grant>,
    at: Instant,
}

struct Ticket {
    vault: PathBuf,
    digest: String,
    chat: Option<String>,
    at: Instant,
}

#[derive(Default)]
struct State {
    next: u64,
    pending: BTreeMap<String, Pending>,
    tickets: Vec<Ticket>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReviewError {
    /// No such card (answered, expired, or never made).
    Gone,
    /// The card belongs to another vault than the window that answered.
    OtherVault,
    /// An approval that does not say which chat it was given in cannot be bound to one.
    NoChat,
}

impl std::fmt::Display for ReviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReviewError::Gone => write!(f, "this review is gone: ask the agent to call again"),
            ReviewError::OtherVault => write!(f, "this review belongs to another vault"),
            ReviewError::NoChat => write!(f, "this review cannot tell which chat it is in"),
        }
    }
}

#[derive(Default)]
pub struct Reviews {
    st: Mutex<State>,
}

impl Reviews {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn expire(st: &mut State, now: Instant) {
        st.pending
            .retain(|_, p| now.duration_since(p.at) < PENDING_TTL);
        st.tickets.retain(|t| now.duration_since(t.at) < TICKET_TTL);
    }

    /// Is a review of exactly this already waiting (the agent called again before an answer)?
    pub fn is_pending(&self, vault: &Path, digest: &str, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        st.pending
            .values()
            .any(|p| p.vault == vault && p.digest == digest)
    }

    /// Records what the user is to review and answers its id. The same files asked for again
    /// (the agent called again before an answer) are the same review.
    pub fn submit(
        &self,
        vault: &Path,
        digest: &str,
        preview: Preview,
        always: Option<Grant>,
        now: Instant,
    ) -> String {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        if let Some((id, p)) = st
            .pending
            .iter_mut()
            .find(|(_, p)| p.vault == vault && p.digest == digest)
        {
            p.at = now;
            return id.clone();
        }
        // the oldest card goes when there are too many: a loop of calls must not grow this
        while st.pending.len() >= MAX_PENDING {
            let Some(oldest) = st
                .pending
                .iter()
                .min_by_key(|(_, p)| p.at)
                .map(|(id, _)| id.clone())
            else {
                break;
            };
            st.pending.remove(&oldest);
        }
        st.next += 1;
        let id = format!("review-{}-{}", st.next, &digest[..digest.len().min(8)]);
        st.pending.insert(
            id.clone(),
            Pending {
                vault: vault.to_path_buf(),
                digest: digest.to_string(),
                preview,
                always,
                at: now,
            },
        );
        id
    }

    /// What the card of review `id` shows, for the window of `vault`.
    pub fn get(&self, id: &str, vault: &Path, now: Instant) -> Result<Preview, ReviewError> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        let p = st.pending.get(id).ok_or(ReviewError::Gone)?;
        if p.vault != vault {
            return Err(ReviewError::OtherVault);
        }
        Ok(p.preview.clone())
    }

    /// The user's answer. Approving mints the one-shot ticket; either answer closes the review.
    /// `always` (a run's "Always allow") answers what the caller records for good, when the review
    /// offered it.
    pub fn answer(
        &self,
        id: &str,
        vault: &Path,
        chat: Option<String>,
        allow: bool,
        always: bool,
        now: Instant,
    ) -> Result<Option<Grant>, ReviewError> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        let p = st.pending.get(id).ok_or(ReviewError::Gone)?;
        if p.vault != vault {
            return Err(ReviewError::OtherVault);
        }
        if allow && chat.is_none() {
            return Err(ReviewError::NoChat);
        }
        let p = st.pending.remove(id).expect("it was just found");
        let recorded = p.always.clone().filter(|_| allow && always);
        if allow {
            st.tickets
                .retain(|t| !(t.vault == p.vault && t.digest == p.digest));
            st.tickets.push(Ticket {
                vault: p.vault,
                digest: p.digest,
                chat,
                at: now,
            });
        }
        Ok(recorded)
    }

    /// The retried call: `true` once for a ticket of this vault and these exact files, from the
    /// chat that approved it. A side that does not know its chat fails closed.
    pub fn consume(&self, vault: &Path, digest: &str, chat: Option<&str>, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        let at = st.tickets.iter().position(|t| {
            t.vault == vault
                && t.digest == digest
                && matches!((t.chat.as_deref(), chat), (Some(a), Some(b)) if a == b)
        });
        match at {
            Some(i) => {
                st.tickets.remove(i);
                true
            }
            None => false,
        }
    }

    #[cfg(test)]
    fn counts(&self) -> (usize, usize) {
        let st = self.lock();
        (st.pending.len(), st.tickets.len())
    }
}

/// The reviews of this process: the socket's handlers and the window's commands are separate
/// entry points into one app, and the app has one set of cards.
pub fn global() -> &'static Reviews {
    static ONE: std::sync::OnceLock<Reviews> = std::sync::OnceLock::new();
    ONE.get_or_init(Reviews::default)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn preview(name: &str) -> Preview {
        Preview {
            kind: "create".into(),
            name: name.into(),
            place: "vault".into(),
            folder: format!(".agents/skills/{name}"),
            files: vec![ReviewFile {
                path: "SKILL.md".into(),
                text: "x".into(),
            }],
            secrets: vec![],
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            user_written: false,
        }
    }

    #[test]
    fn an_approval_is_one_ticket_for_one_vault_and_one_set_of_files() {
        let r = Reviews::default();
        let (v, other) = (Path::new("/v"), Path::new("/w"));
        let now = Instant::now();
        let id = r.submit(v, "aaaa1111", preview("one"), None, now);
        // the call before any answer writes nothing
        assert!(!r.consume(v, "aaaa1111", Some("chat-1"), now));
        // the same files again are the same review, and another vault cannot answer it
        assert_eq!(r.submit(v, "aaaa1111", preview("one"), None, now), id);
        assert_eq!(
            r.answer(&id, other, None, true, false, now),
            Err(ReviewError::OtherVault)
        );
        assert_eq!(r.get(&id, other, now), Err(ReviewError::OtherVault));
        assert_eq!(r.get(&id, v, now).unwrap().name, "one");
        r.answer(&id, v, Some("chat-1".into()), true, false, now)
            .unwrap();
        // other files, or another vault, do not use it; the same files do, once
        assert!(!r.consume(v, "bbbb2222", None, now));
        assert!(!r.consume(other, "aaaa1111", None, now));
        assert!(
            !r.consume(v, "aaaa1111", Some("chat-2"), now),
            "another chat"
        );
        assert!(r.consume(v, "aaaa1111", Some("chat-1"), now));
        assert!(!r.consume(v, "aaaa1111", Some("chat-1"), now), "one use");
        // an approval that cannot say its chat is refused and the card stays
        let id2 = r.submit(v, "9999aaaa", preview("two"), None, now);
        assert_eq!(
            r.answer(&id2, v, None, true, false, now),
            Err(ReviewError::NoChat)
        );
        assert!(r.get(&id2, v, now).is_ok());
        // answering twice is gone
        assert_eq!(
            r.answer(&id, v, Some("c".into()), true, false, now),
            Err(ReviewError::Gone)
        );
    }

    #[test]
    fn a_denial_mints_nothing_and_an_unknown_chat_matches_none() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let id = r.submit(v, "dddd0000", preview("no"), None, now);
        r.answer(&id, v, None, false, false, now).unwrap();
        assert!(!r.consume(v, "dddd0000", None, now));
        assert_eq!(r.counts(), (0, 0));
        let id = r.submit(v, "eeee0000", preview("yes"), None, now);
        r.answer(&id, v, Some("c".into()), true, false, now)
            .unwrap();
        // a call that does not know its chat spends nothing, and the ticket stays for the chat
        assert!(!r.consume(v, "eeee0000", None, now));
        assert!(!r.consume(v, "eeee0000", Some("other"), now));
        assert!(r.consume(v, "eeee0000", Some("c"), now));
    }

    #[test]
    fn always_allow_is_answered_only_when_offered_and_approved() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let offer = Some(super::super::run_allow::grant(
            Path::new("/v"),
            ".agents/skills/x",
            "hash",
            &[],
        ));
        let id = r.submit(v, "11110000", preview("run"), offer.clone(), now);
        assert_eq!(
            r.answer(&id, v, Some("c".into()), true, true, now),
            Ok(offer.clone())
        );
        // not ticked, or denied: nothing to record
        let id = r.submit(v, "11110001", preview("run"), offer.clone(), now);
        assert_eq!(
            r.answer(&id, v, Some("c".into()), true, false, now),
            Ok(None)
        );
        let id = r.submit(v, "11110002", preview("run"), offer, now);
        assert_eq!(r.answer(&id, v, None, false, true, now), Ok(None));
        // a write offers none
        let id = r.submit(v, "11110003", preview("w"), None, now);
        assert_eq!(
            r.answer(&id, v, Some("c".into()), true, true, now),
            Ok(None)
        );
    }

    #[test]
    fn cards_and_tickets_expire_and_the_list_is_bounded() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let t0 = Instant::now();
        let id = r.submit(v, "ffff0000", preview("old"), None, t0);
        let later = t0 + PENDING_TTL + Duration::from_secs(1);
        assert_eq!(r.get(&id, v, later), Err(ReviewError::Gone));
        let id = r.submit(v, "ffff1111", preview("t"), None, t0);
        r.answer(&id, v, Some("c".into()), true, false, t0).unwrap();
        assert!(!r.consume(
            v,
            "ffff1111",
            None,
            t0 + TICKET_TTL + Duration::from_secs(1)
        ));
        for i in 0..(MAX_PENDING + 10) {
            r.submit(v, &format!("{i:08x}"), preview("n"), None, t0);
        }
        assert_eq!(r.counts().0, MAX_PENDING);
    }
}
