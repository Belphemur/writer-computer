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
//! A card belongs to the chat whose call raised it: only that chat shows it, answers it or opens
//! its secret entry (a card of another chat is [`ReviewError::OtherChat`]), and the agent asks
//! whether one waits for a chat ([`Reviews::has_open`], the `agent.cards-open` point) so that no
//! automatic reload of that chat's process dismisses it.
//!
//! The ticket is bound to the chat the card was answered in, and the retried call must come from
//! that chat (the app resolves it: the MCP server's `chat` argument for Claude, the one running
//! chat for OpenCode's shared server). A side that does not know its chat fails closed: an answer
//! without a chat mints nothing ([`ReviewError::NoChat`]) and a call without one spends nothing.

use super::run_allow::Grant;
use super::trust::RunCard;
use crate::skills_store::Current;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a card waits for an answer, and how long an approval waits for the agent's retry.
pub const PENDING_TTL: Duration = Duration::from_secs(30 * 60);
pub const TICKET_TTL: Duration = Duration::from_secs(10 * 60);
/// The most cards one chat has waiting.
const MAX_PENDING: usize = 32;
/// How a card the user can no longer answer settles, read by Rust and the web
/// (`shared/skill-review-gone.json`, `web/lib/review-errors.ts`): the word of "this review is
/// gone", and the word and text of a "Keep these changes?" card nobody answered in time.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Settled {
    pub word: String,
    pub not_kept_word: String,
    pub not_kept: String,
}

pub static SETTLED: std::sync::LazyLock<Settled> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../shared/skill-review-gone.json"))
        .expect("shared/skill-review-gone.json")
});

/// How a file on the card stands against the disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum FileChange {
    /// Not on disk: every file of a create, and a file an update adds.
    New,
    Changed,
    /// The update writes the text that is already there: the card lists the name only.
    Unchanged,
    /// Shown as it is, with nothing on disk to compare it to: a run's files.
    Shown,
    /// A run's file outside `SKILL.md` and `scripts/` (data: `references/`, `assets/`): staged
    /// with the run, listed by path and size, never its text (ADR 2026-12-12 addendum
    /// 2026-12-15, point 4).
    Data,
    /// A file or folder of the skill a run leaves out (what the vault view hides, code outside
    /// `scripts/`): its name only (review round of that addendum).
    LeftOut,
}

/// One file the card shows. `text` is always the whole planned text (what the approval covers);
/// `diff` is the same file against the disk for a changed file of an update, derived for the
/// view, never a second source of what is written. A changed file with no `diff` is shown whole,
/// and `note` says why in a word or two ("too large", "not text", "link", "long line", "line
/// endings"): a diff is given only when it shows every character of both texts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReviewFile {
    pub path: String,
    pub text: String,
    pub change: FileChange,
    pub diff: Option<crate::text_diff::TextDiff>,
    pub note: Option<String>,
    /// A [`FileChange::Data`] file's size in bytes; `None` for the others.
    pub size: Option<u32>,
}

impl ReviewFile {
    /// A file shown as it is: a run's script, or a file of a create (`FileChange::New`).
    pub fn whole(path: impl Into<String>, text: impl Into<String>, change: FileChange) -> Self {
        ReviewFile {
            path: path.into(),
            text: text.into(),
            change,
            diff: None,
            note: None,
            size: None,
        }
    }

    /// A run's data file: its path and size, no text.
    pub fn data(path: impl Into<String>, size: usize) -> Self {
        ReviewFile {
            size: Some(u32::try_from(size).unwrap_or(u32::MAX)),
            ..ReviewFile::whole(path, String::new(), FileChange::Data)
        }
    }

    /// A file of an update against what was on disk when it was planned (`Plan::disk`).
    pub fn against(path: impl Into<String>, text: impl Into<String>, was: &Current) -> Self {
        use crate::text_diff::NotExact;
        let text = text.into();
        let mut file = ReviewFile::whole(path, String::new(), FileChange::Changed);
        match was {
            Current::Absent => file.change = FileChange::New,
            Current::Text(old) if *old == text => file.change = FileChange::Unchanged,
            Current::Text(old) => match crate::text_diff::compare_exact(old, &text) {
                Ok(d) => file.diff = Some(d),
                Err(why) => {
                    file.note = Some(
                        match why {
                            NotExact::TooLarge => "too large",
                            NotExact::LongLine => "long line",
                            NotExact::LineEndings => "line endings",
                        }
                        .into(),
                    )
                }
            },
            Current::Opaque { why, .. } => file.note = Some(why.label().into()),
        }
        file.text = text;
        file
    }
}

/// What the card shows: everything the call would write or run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    /// `create`, `update` or `run`.
    pub kind: String,
    /// The tool the call came through (`skill_create`, `skill_update`, `skill_run`): what the
    /// agent is told the answer is for.
    pub tool: String,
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
    /// A run: the folders of the home folder the skill declares (ADR 2026-12-04), resolved: the
    /// real folder, the name when it was a link, and the mode; one row each on the card.
    pub folders: Vec<crate::pysandbox::grants::Folder>,
    /// A run: what it is also given that the card says in one row each and no approval holds
    /// (`grants::InfoRows`: the chat's temp folder), never part of `folders`, a digest, a key or
    /// an allowance.
    pub info: Vec<crate::pysandbox::grants::Folder>,
    pub hints: Vec<String>,
    /// A run: the arguments and whether the skill declares the network.
    pub args: Vec<String>,
    /// A run: the vault files it may read (as the call named them).
    pub reads: Vec<String>,
    /// A run: the skill declares the network. A write: the skill will (a card the user can refuse
    /// the network on).
    pub online: bool,
    /// An update: the skill used the network before this write.
    pub was_online: bool,
    /// The network is asked for and online runs are not available: the line the card says
    /// ("Online runs are off in Settings > Agent").
    pub online_blocked: Option<String>,
    /// An update to a skill the user wrote: it always asks, in every mode.
    pub user_written: bool,
    /// A run: why the card is there and whether approving it can be remembered.
    pub run: Option<RunCard>,
    /// Approving this card lets the skill's runs change its own `references/` and `assets/`: the
    /// card says so in one line (`trust::says_data_writes`).
    #[serde(default)]
    pub writes_data: bool,
    /// An update a script made (`skill_update`'s `code`, ADR 2026-12-16): its source, which the card
    /// offers behind a disclosure under "Made by a script". `None` for any other card.
    pub script: Option<String>,
    /// How long each run of the skill's scripts may take (`metadata.writer-timeout`) when it is not
    /// the default: a write that leaves it so, or the run itself. The card says it in one line.
    #[serde(default)]
    pub timeout_secs: Option<u32>,
    /// An update that changes the run time: the time before it, which the card says next to the new
    /// one (`timeout_secs`); on an update that leaves it, neither is set.
    #[serde(default)]
    pub was_timeout_secs: Option<u32>,
}

/// The order a card was opened in, from its id (`review-<n>-…`): ids sort as text, not by it.
fn sequence(id: &str) -> u64 {
    id.strip_prefix("review-")
        .and_then(|rest| rest.split('-').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

struct Pending {
    memo: Option<Memo>,
    vault: PathBuf,
    /// The chat whose call raised the card.
    chat: String,
    digest: String,
    preview: Preview,
    /// A run: what "Always allow" records (`run_allow`'s key and the skill's hash), or the trust
    /// of a skill without secrets that an approval records (`Grant::on_approval`).
    always: Option<Grant>,
    /// "Keep these changes?": the approval a yes adds `data_writes` to, never a record to insert.
    keep: Option<KeepFlag>,
    at: Instant,
}

/// What a yes on "Keep these changes?" for this chat or this project changes: `data_writes` on the
/// record at `key`, and only while it is still `approving.run` (a flag-only edit, never an insert).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeepFlag {
    pub key: String,
    pub approving: super::run_allow::Approving,
}

/// What [`Reviews::withdraw`] found of a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawn {
    /// Still waiting: taken back, a late answer finds it settled ("not kept: no answer in time").
    Pending,
    /// Already answered (its ticket is there): the answer stands.
    Answered,
    /// Neither (closed with its chat, or expired).
    Gone,
}

struct Ticket {
    memo: Option<Memo>,
    vault: PathBuf,
    digest: String,
    chat: Option<String>,
    /// The real folders the user made read-only on the card (stricter than the skill declares).
    read_only: Vec<String>,
    /// The real folders that had unix sockets allowed when the user answered (after the native
    /// dialog of "Allow sockets"): the snapshot the run is held to.
    sockets: Vec<String>,
    /// The user refused the network on the card: the skill is written without it.
    offline: bool,
    /// The card showed "Runs can change references/ and assets/" and the user approved it: this
    /// run keeps what it changes there with no second card.
    data_writes: bool,
    /// The review it came from.
    review: String,
    /// A call that waited on the card took the approval: its second pass or continuation spends
    /// the ticket, and a repeat of the call is told so. Released when no call took the answer.
    held: bool,
    at: Instant,
}

/// What the call that raised a card made it from, kept with the card and then its approval, and
/// gone with them (ADR 2026-12-16: a `code` call's result, so a repeat of the call is that card and
/// never a second run). `key` names the call; the value is the caller's.
#[derive(Clone)]
pub struct Memo {
    pub key: String,
    pub value: std::sync::Arc<dyn std::any::Any + Send + Sync>,
    /// The keys of the other calls that joined the card (the same review asked by another call):
    /// each finds this memo too, with the card and then its approval.
    joined: Vec<String>,
}

impl Memo {
    pub fn new(key: String, value: std::sync::Arc<dyn std::any::Any + Send + Sync>) -> Memo {
        Memo {
            key,
            value,
            joined: Vec::new(),
        }
    }

    fn names(&self, key: &str) -> bool {
        self.key == key || self.joined.iter().any(|k| k == key)
    }
}

impl std::fmt::Debug for Memo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Memo").field("key", &self.key).finish()
    }
}

/// What a consumed ticket carries from the card: the user's choices the run applies.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Choice {
    /// The real folders made read-only, stricter than the skill declares.
    pub read_only: Vec<String>,
    /// The real folders that had unix sockets allowed at the answer.
    pub sockets: Vec<String>,
    /// The user refused the network the skill asked for.
    pub offline: bool,
    /// The approved card said the run can change the skill's `references/` and `assets/`.
    pub data_writes: bool,
}

#[derive(Default)]
struct State {
    next: u64,
    pending: BTreeMap<String, Pending>,
    tickets: Vec<Ticket>,
    /// "Keep these changes?" cards taken back with no answer: their late answer is told so.
    withdrawn: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum ReviewError {
    /// No such card (answered, expired, or never made).
    Gone,
    /// The card belongs to another vault than the window that answered.
    OtherVault,
    /// The card belongs to another chat than the one that asked.
    OtherChat,
    /// A request that does not say which chat it comes from cannot be matched to a card.
    NoChat,
    /// A "Keep these changes?" card nobody answered in time: the run went on without its changes.
    NotKept,
}

impl std::fmt::Display for ReviewError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ReviewError::Gone => write!(f, "this review is gone: ask the agent to call again"),
            ReviewError::OtherVault => write!(f, "this review belongs to another vault"),
            ReviewError::OtherChat => write!(f, "this review belongs to another chat"),
            ReviewError::NoChat => write!(f, "this review cannot tell which chat it is in"),
            ReviewError::NotKept => write!(f, "{}", SETTLED.not_kept),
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

    /// Is a review of exactly this already waiting in this chat (the agent called again before an
    /// answer)?
    pub fn is_pending(&self, vault: &Path, chat: &str, digest: &str, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        st.pending
            .values()
            .any(|p| p.vault == vault && p.chat == chat && p.digest == digest)
    }

    /// The chat ended: its cards can never be answered, so they go.
    pub fn close_chat(&self, vault: &Path, chat: &str) {
        self.lock()
            .pending
            .retain(|_, p| !(p.vault == vault && p.chat == chat));
    }

    /// Takes back the card `id` that nobody answered in time (a "Keep these changes?" whose run
    /// went on without it), in one step under the lock: a later answer finds it settled
    /// ([`ReviewError::NotKept`]). An answer that came first stands, and says so.
    pub fn withdraw(&self, id: &str) -> Withdrawn {
        let mut st = self.lock();
        if st.pending.remove(id).is_some() {
            st.withdrawn.push(id.to_string());
            if st.withdrawn.len() > MAX_PENDING {
                st.withdrawn.remove(0);
            }
            Withdrawn::Pending
        } else if st.tickets.iter().any(|t| t.review == id) {
            Withdrawn::Answered
        } else {
            Withdrawn::Gone
        }
    }

    /// The flag a yes on the "Keep these changes?" card `id` sets (read before its answer closes
    /// it; recorded only once the answer is taken).
    pub fn keep_flag(&self, id: &str) -> Option<KeepFlag> {
        self.lock().pending.get(id).and_then(|p| p.keep.clone())
    }

    /// Does a card of this chat wait for the user (not answered, not expired)?
    pub fn has_open(&self, vault: &Path, chat: &str, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        st.pending
            .values()
            .any(|p| p.vault == vault && p.chat == chat)
    }

    /// The card `id` for the window of `vault` and the chat that asks: another vault's or another
    /// chat's card is refused, a request without a chat matches none.
    fn owned<'a>(
        st: &'a State,
        id: &str,
        vault: &Path,
        chat: Option<&str>,
    ) -> Result<&'a Pending, ReviewError> {
        let p = st.pending.get(id).ok_or_else(|| {
            if st.withdrawn.iter().any(|w| w == id) {
                ReviewError::NotKept
            } else {
                ReviewError::Gone
            }
        })?;
        if p.vault != vault {
            return Err(ReviewError::OtherVault);
        }
        match chat {
            None => Err(ReviewError::NoChat),
            Some(c) if c != p.chat => Err(ReviewError::OtherChat),
            Some(_) => Ok(p),
        }
    }

    /// Records what the user is to review, for the chat that raised it, and answers its id. The
    /// same files asked for again by the same chat (the agent called again before an answer) are
    /// the same review.
    #[cfg(test)]
    pub fn submit(
        &self,
        vault: &Path,
        chat: &str,
        digest: &str,
        preview: Preview,
        always: Option<Grant>,
        now: Instant,
    ) -> String {
        self.submit_with(vault, chat, digest, preview, always, None, None, now)
    }

    /// Records what the user is to review, for the chat that raised it, with what the call made
    /// it from ([`Memo`], kept with the card and its approval), and answers its id. The same files
    /// asked for again by the same chat are the same review.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_memo(
        &self,
        vault: &Path,
        chat: &str,
        digest: &str,
        preview: Preview,
        always: Option<Grant>,
        memo: Option<Memo>,
        now: Instant,
    ) -> String {
        self.submit_with(vault, chat, digest, preview, always, None, memo, now)
    }

    /// The memos under `key` of this chat's cards still waiting, newest first, then of the
    /// approvals this chat holds, newest first: the caller takes the first that still holds.
    pub fn memos(&self, vault: &Path, chat: &str, key: &str, now: Instant) -> Vec<Memo> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        let mine = |m: &Option<Memo>| m.as_ref().filter(|m| m.names(key)).cloned();
        let mut cards: Vec<_> = st
            .pending
            .iter()
            .filter(|(_, p)| p.vault == vault && p.chat == chat)
            .filter_map(|(id, p)| Some(((p.at, sequence(id)), mine(&p.memo)?)))
            .collect();
        cards.sort_by_key(|c| std::cmp::Reverse(c.0));
        // tickets are kept in the order they were made: the newest is the last
        let approvals = st
            .tickets
            .iter()
            .rev()
            .filter(|t| t.vault == vault && t.chat.as_deref() == Some(chat))
            .filter_map(|t| mine(&t.memo));
        cards.into_iter().map(|(_, m)| m).chain(approvals).collect()
    }

    /// The newest of [`Reviews::memos`].
    #[cfg(test)]
    pub fn memo(&self, vault: &Path, chat: &str, key: &str, now: Instant) -> Option<Memo> {
        self.memos(vault, chat, key, now).into_iter().next()
    }

    /// The "Keep these changes?" card: [`Reviews::submit`] with the flag a yes sets, and no record.
    pub fn submit_keep(
        &self,
        vault: &Path,
        chat: &str,
        digest: &str,
        preview: Preview,
        keep: Option<KeepFlag>,
        now: Instant,
    ) -> String {
        self.submit_with(vault, chat, digest, preview, None, keep, None, now)
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_with(
        &self,
        vault: &Path,
        chat: &str,
        digest: &str,
        preview: Preview,
        always: Option<Grant>,
        keep: Option<KeepFlag>,
        memo: Option<Memo>,
        now: Instant,
    ) -> String {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        if let Some((id, p)) = st
            .pending
            .iter_mut()
            .find(|(_, p)| p.vault == vault && p.chat == chat && p.digest == digest)
        {
            p.at = now;
            match (&mut p.memo, memo) {
                (None, memo) => p.memo = memo,
                // another call asks the same review: its key finds the card too
                (Some(kept), Some(new)) if !kept.names(&new.key) => kept.joined.push(new.key),
                _ => {}
            }
            return id.clone();
        }
        // the chat's oldest card goes when it has too many: a loop of calls must not grow this, nor
        // take a card the user is still to answer in another chat
        let own = || {
            st.pending
                .iter()
                .filter(|(_, p)| p.vault == vault && p.chat == chat)
        };
        if own().count() >= MAX_PENDING {
            let oldest = own()
                .min_by_key(|(id, p)| (p.at, sequence(id)))
                .map(|(id, _)| id.clone());
            st.pending.retain(|id, _| Some(id) != oldest.as_ref());
        }
        st.next += 1;
        let id = format!("review-{}-{}", st.next, &digest[..digest.len().min(8)]);
        st.pending.insert(
            id.clone(),
            Pending {
                memo,
                vault: vault.to_path_buf(),
                chat: chat.to_string(),
                digest: digest.to_string(),
                preview,
                always,
                keep,
                at: now,
            },
        );
        id
    }

    /// What the card of review `id` shows, for the window of `vault` and the chat it is in.
    pub fn get(
        &self,
        id: &str,
        vault: &Path,
        chat: Option<&str>,
        now: Instant,
    ) -> Result<Preview, ReviewError> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        Ok(Self::owned(&st, id, vault, chat)?.preview.clone())
    }

    /// [`Reviews::answer_with`] with no folder that had sockets allowed (the tests' short form).
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn answer(
        &self,
        id: &str,
        vault: &Path,
        chat: Option<String>,
        allow: bool,
        always: bool,
        now: Instant,
        read_only: &[String],
    ) -> Result<Option<Grant>, ReviewError> {
        self.answer_with(id, vault, chat, allow, always, now, read_only, &[], false)
    }

    /// The user's answer. Approving mints the one-shot ticket; either answer closes the review.
    /// `always` (a run's "Always allow") answers what the caller records for good, when the review
    /// offered it. `read_only` is the folders the user made read-only: the ticket keeps them for the
    /// run, and an "Always allow" is recorded with those modes. Only a folder of the card that
    /// asked to write counts. `offline` is the user's refusal of the network a write asked for:
    /// only a card that asked for it counts.
    #[allow(clippy::too_many_arguments)]
    pub fn answer_with(
        &self,
        id: &str,
        vault: &Path,
        chat: Option<String>,
        allow: bool,
        always: bool,
        now: Instant,
        read_only: &[String],
        sockets: &[String],
        offline: bool,
    ) -> Result<Option<Grant>, ReviewError> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        Self::owned(&st, id, vault, chat.as_deref())?;
        let p = st.pending.remove(id).expect("it was just found");
        // an "Always allow" needs the user's tick; the trust of a skill without secrets (minted from
        // what the card showed) is recorded by the approval itself
        let read_only = crate::pysandbox::grants::chosen_read_only(&p.preview.folders, read_only);
        let recorded = p
            .always
            .clone()
            .filter(|g| allow && (always || g.on_approval))
            // the trust of a write was minted for the skill without the network (the user's
            // refusal): a skill left online is never trusted silently
            .filter(|_| !(p.preview.kind != "run" && p.preview.online && !offline))
            .map(|mut g| {
                // the record holds what the user chose (its folders show in Settings as chosen) and
                // which of them had unix sockets allowed when they approved (the snapshot)
                if !p.preview.folders.is_empty() {
                    g.run.folders = crate::pysandbox::grants::snapshot_keys(
                        &crate::pysandbox::grants::with_read_only(&p.preview.folders, &read_only),
                        sockets,
                    );
                }
                g
            });
        if allow {
            st.tickets
                .retain(|t| !(t.vault == p.vault && t.digest == p.digest));
            st.tickets.push(Ticket {
                memo: p.memo,
                vault: p.vault,
                digest: p.digest,
                chat,
                read_only,
                sockets: crate::pysandbox::grants::sockets_in(&p.preview.folders, sockets),
                offline: offline && p.preview.kind != "run" && p.preview.online,
                data_writes: p.preview.writes_data,
                review: id.to_string(),
                // held until the answer path says whether a waiting call took it (`release`)
                held: true,
                at: now,
            });
        }
        Ok(recorded)
    }

    /// The retried call: once for a ticket of this vault and these exact files, from the chat that
    /// approved it, the folders the user made read-only on its card. A side that does not know its
    /// chat fails closed (`None`).
    pub fn consume(
        &self,
        vault: &Path,
        digest: &str,
        chat: Option<&str>,
        now: Instant,
    ) -> Option<Choice> {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        let at = st.tickets.iter().position(|t| {
            t.vault == vault
                && t.digest == digest
                && matches!((t.chat.as_deref(), chat), (Some(a), Some(b)) if a == b)
        });
        at.map(|i| {
            let t = st.tickets.remove(i);
            Choice {
                read_only: t.read_only,
                sockets: t.sockets,
                offline: t.offline,
                data_writes: t.data_writes,
            }
        })
    }

    /// Whether a ticket for this request is held by a call that waited on its card.
    pub fn is_held(&self, vault: &Path, digest: &str, chat: Option<&str>, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        st.tickets.iter().any(|t| {
            t.held
                && t.vault == vault
                && t.digest == digest
                && matches!((t.chat.as_deref(), chat), (Some(a), Some(b)) if a == b)
        })
    }

    /// Every ticket is the agent's own retry's (no call is waiting on any card): the tests' form of
    /// [`Reviews::release`].
    #[cfg(test)]
    pub fn release_all(&self) {
        for t in self.lock().tickets.iter_mut() {
            t.held = false;
        }
    }

    /// No call took the answer of review `id` (nobody waited, the chat is gone): its ticket is the
    /// agent's own retry's to spend.
    /// The approval of review `id` can no longer be written (its pass was refused): its ticket
    /// goes, so no retry meets it as held, and the next call is a new review.
    pub fn spend(&self, id: &str) {
        self.lock().tickets.retain(|t| t.review != id);
    }

    /// Is an approval of review `id` still there (held or not)?
    #[cfg(test)]
    pub fn has_ticket_of(&self, id: &str) -> bool {
        self.lock().tickets.iter().any(|t| t.review == id)
    }

    /// Is there an approval of this request for this chat, held or not (what a repeat of the call
    /// may be planned from, and what its pass then consumes or is told is held)?
    pub fn is_approved(&self, vault: &Path, digest: &str, chat: &str, now: Instant) -> bool {
        let mut st = self.lock();
        Self::expire(&mut st, now);
        st.tickets
            .iter()
            .any(|t| t.vault == vault && t.digest == digest && t.chat.as_deref() == Some(chat))
    }

    pub fn release(&self, id: &str) {
        let mut st = self.lock();
        for t in st.tickets.iter_mut().filter(|t| t.review == id) {
            t.held = false;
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
            tool: "skill_create".into(),
            name: name.into(),
            place: "vault".into(),
            folder: format!(".agents/skills/{name}"),
            files: vec![ReviewFile::whole("SKILL.md", "x", FileChange::New)],
            secrets: vec![],
            folders: Vec::new(),
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            was_online: false,
            info: Vec::new(),
            online_blocked: None,
            user_written: false,
            writes_data: false,
            timeout_secs: None,
            was_timeout_secs: None,
            run: None,
            script: None,
        }
    }

    /// A memo lives exactly as long as its card and then its approval: found while the card
    /// waits (however many other cards come, up to the store's own bound), then on the ticket the
    /// approval mints, and gone with the ticket; only in its own chat and vault.
    #[test]
    fn a_memo_lives_with_its_card_and_its_approval() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let memo = Memo::new("call".into(), std::sync::Arc::new(7u8));
        let id = r.submit_memo(
            v,
            "chat-1",
            "aaaa1111",
            preview("one"),
            None,
            Some(memo),
            now,
        );
        for i in 0..(MAX_PENDING - 1) {
            r.submit(
                v,
                "chat-1",
                &format!("other{i:04}"),
                preview("x"),
                None,
                now,
            );
        }
        let found = r.memo(v, "chat-1", "call", now).expect("with its card");
        assert_eq!(found.value.downcast_ref::<u8>(), Some(&7));
        assert!(r.memo(v, "chat-2", "call", now).is_none(), "another chat");
        assert!(
            r.memo(Path::new("/w"), "chat-1", "call", now).is_none(),
            "another vault"
        );
        r.answer(&id, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        assert!(
            r.memo(v, "chat-1", "call", now).is_some(),
            "with its approval"
        );
        assert!(r.consume(v, "aaaa1111", Some("chat-1"), now).is_some());
        assert!(r.memo(v, "chat-1", "call", now).is_none(), "gone with it");
    }

    /// Two of a chat's cards under one key: the repeat is of the newest, past ids that sort as
    /// text (`review-10` before `review-9`), and so is the approval's.
    #[test]
    fn the_newest_card_under_a_key_is_its_memo() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let memo = |n: u8| Some(Memo::new("call".into(), std::sync::Arc::new(n)));
        let value = |m: Option<Memo>| *m.unwrap().value.downcast_ref::<u8>().unwrap();
        let older = r.submit_memo(v, "chat-1", "aaaa1111", preview("a"), None, memo(1), now);
        r.submit_memo(v, "chat-1", "bbbb2222", preview("b"), None, memo(2), now);
        assert_eq!(value(r.memo(v, "chat-1", "call", now)), 2);
        for i in 0..7 {
            r.submit(v, "chat-1", &format!("pad{i:05}"), preview("x"), None, now);
        }
        let newest = r.submit_memo(v, "chat-1", "cccc3333", preview("c"), None, memo(3), now);
        assert!(newest.starts_with("review-10-"), "{newest}");
        assert_eq!(
            value(r.memo(v, "chat-1", "call", now)),
            3,
            "past text order"
        );
        r.answer(&older, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        r.answer(&newest, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        assert_eq!(
            value(r.memo(v, "chat-1", "call", now)),
            2,
            "a waiting card first"
        );
    }

    /// Every call that joins a card finds its memo, the card's and then its approval's; and every
    /// card under a key is offered, newest first, so a stale newest one does not hide an older one.
    #[test]
    fn each_call_that_joins_a_card_finds_it_and_older_cards_follow_the_newest() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let memo = |k: &str, n: u8| Some(Memo::new(k.into(), std::sync::Arc::new(n)));
        let value = |m: &Memo| *m.value.downcast_ref::<u8>().unwrap();
        let id = r.submit_memo(
            v,
            "chat-1",
            "aaaa1111",
            preview("a"),
            None,
            memo("t30", 1),
            now,
        );
        let joined = r.submit_memo(
            v,
            "chat-1",
            "aaaa1111",
            preview("a"),
            None,
            memo("t31", 2),
            now,
        );
        assert_eq!(joined, id, "one card");
        assert_eq!(value(&r.memo(v, "chat-1", "t31", now).expect("joined")), 1);
        r.answer(&id, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        assert!(
            r.memo(v, "chat-1", "t31", now).is_some(),
            "with the approval"
        );
        r.submit_memo(
            v,
            "chat-1",
            "bbbb2222",
            preview("b"),
            None,
            memo("t30", 3),
            now,
        );
        let all: Vec<u8> = r.memos(v, "chat-1", "t30", now).iter().map(value).collect();
        assert_eq!(all, [3, 1], "the card, then the older approval");
    }

    #[test]
    fn an_approval_is_one_ticket_for_one_vault_and_one_set_of_files() {
        let r = Reviews::default();
        let (v, other) = (Path::new("/v"), Path::new("/w"));
        let now = Instant::now();
        let id = r.submit(v, "chat-1", "aaaa1111", preview("one"), None, now);
        // the call before any answer writes nothing
        assert!(r.consume(v, "aaaa1111", Some("chat-1"), now).is_none());
        // the same files again are the same review, and another vault cannot answer it
        assert_eq!(
            r.submit(v, "chat-1", "aaaa1111", preview("one"), None, now),
            id
        );
        assert_eq!(
            r.answer(&id, other, None, true, false, now, &[]),
            Err(ReviewError::OtherVault)
        );
        assert_eq!(
            r.get(&id, other, Some("chat-1"), now),
            Err(ReviewError::OtherVault)
        );
        assert_eq!(r.get(&id, v, Some("chat-1"), now).unwrap().name, "one");
        r.answer(&id, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        // other files, or another vault, do not use it; the same files do, once
        assert!(r.consume(v, "bbbb2222", None, now).is_none());
        assert!(r.consume(other, "aaaa1111", None, now).is_none());
        assert!(
            r.consume(v, "aaaa1111", Some("chat-2"), now).is_none(),
            "another chat"
        );
        assert!(r.consume(v, "aaaa1111", Some("chat-1"), now).is_some());
        assert!(
            r.consume(v, "aaaa1111", Some("chat-1"), now).is_none(),
            "one use"
        );
        // an approval that cannot say its chat is refused and the card stays
        let id2 = r.submit(v, "chat-1", "9999aaaa", preview("two"), None, now);
        assert_eq!(
            r.answer(&id2, v, None, true, false, now, &[]),
            Err(ReviewError::NoChat)
        );
        assert!(r.get(&id2, v, Some("chat-1"), now).is_ok());
        // answering twice is gone
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), true, false, now, &[]),
            Err(ReviewError::Gone)
        );
    }

    #[test]
    fn a_card_belongs_to_the_chat_that_raised_it() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let id = r.submit(v, "chat-1", "aaaa1111", preview("one"), None, now);
        // another chat neither sees, answers nor opens it, and a request with no chat matches none
        assert_eq!(
            r.get(&id, v, Some("chat-2"), now),
            Err(ReviewError::OtherChat)
        );
        assert_eq!(r.get(&id, v, None, now), Err(ReviewError::NoChat));
        for allow in [true, false] {
            assert_eq!(
                r.answer(&id, v, Some("chat-2".into()), allow, false, now, &[]),
                Err(ReviewError::OtherChat)
            );
            assert_eq!(
                r.answer(&id, v, None, allow, false, now, &[]),
                Err(ReviewError::NoChat)
            );
        }
        assert!(r.has_open(v, "chat-1", now));
        // the same files asked by another chat are another card, not a view of the first
        let other = r.submit(v, "chat-2", "aaaa1111", preview("one"), None, now);
        assert_ne!(other, id);
        assert!(r.is_pending(v, "chat-2", "aaaa1111", now));
        assert!(!r.is_pending(v, "chat-3", "aaaa1111", now));
        // an answer closes only its own chat's card
        r.answer(&id, v, Some("chat-1".into()), false, false, now, &[])
            .unwrap();
        assert!(!r.has_open(v, "chat-1", now));
        assert!(r.has_open(v, "chat-2", now));
        assert!(!r.has_open(Path::new("/w"), "chat-2", now), "another vault");
        // an expired card is not open
        assert!(!r.has_open(v, "chat-2", now + PENDING_TTL + Duration::from_secs(1)));
    }

    #[test]
    fn a_chat_that_ended_takes_its_cards_with_it() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let gone = r.submit(v, "chat-1", "aaaa1111", preview("one"), None, now);
        r.submit(v, "chat-2", "bbbb2222", preview("two"), None, now);
        r.close_chat(v, "chat-1");
        assert!(!r.has_open(v, "chat-1", now));
        assert_eq!(r.get(&gone, v, Some("chat-1"), now), Err(ReviewError::Gone));
        assert!(r.has_open(v, "chat-2", now));
    }

    #[test]
    fn a_denial_mints_nothing_and_an_unknown_chat_matches_none() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let id = r.submit(v, "chat-1", "dddd0000", preview("no"), None, now);
        r.answer(&id, v, Some("chat-1".into()), false, false, now, &[])
            .unwrap();
        assert!(r.consume(v, "dddd0000", None, now).is_none());
        assert_eq!(r.counts(), (0, 0));
        let id = r.submit(v, "chat-1", "eeee0000", preview("yes"), None, now);
        r.answer(&id, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        // a call that does not know its chat spends nothing, and the ticket stays for the chat
        assert!(r.consume(v, "eeee0000", None, now).is_none());
        assert!(r.consume(v, "eeee0000", Some("other"), now).is_none());
        assert!(r.consume(v, "eeee0000", Some("chat-1"), now).is_some());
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
        let id = r.submit(v, "chat-1", "11110000", preview("run"), offer.clone(), now);
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), true, true, now, &[]),
            Ok(offer.clone())
        );
        // not ticked, or denied: nothing to record
        let id = r.submit(v, "chat-1", "11110001", preview("run"), offer.clone(), now);
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), true, false, now, &[]),
            Ok(None)
        );
        let id = r.submit(v, "chat-1", "11110002", preview("run"), offer, now);
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), false, true, now, &[]),
            Ok(None)
        );
        // a write offers none
        let id = r.submit(v, "chat-1", "11110003", preview("w"), None, now);
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), true, true, now, &[]),
            Ok(None)
        );
    }

    /// Taking a card back tells a card still waiting (settled: a late answer is told "not kept")
    /// from one already answered (its answer stands) and from one that is gone.
    #[test]
    fn withdrawing_a_card_says_whether_it_was_still_waiting() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let now = Instant::now();
        let id = r.submit(v, "chat-1", "aaaa0001", preview("k"), None, now);
        assert_eq!(r.withdraw(&id), Withdrawn::Pending);
        assert_eq!(
            r.get(&id, v, Some("chat-1"), now),
            Err(ReviewError::NotKept)
        );
        assert_eq!(
            r.answer(&id, v, Some("chat-1".into()), true, false, now, &[]),
            Err(ReviewError::NotKept)
        );
        let id = r.submit(v, "chat-1", "aaaa0002", preview("k"), None, now);
        r.answer(&id, v, Some("chat-1".into()), true, false, now, &[])
            .unwrap();
        assert_eq!(r.withdraw(&id), Withdrawn::Answered);
        assert!(r.consume(v, "aaaa0002", Some("chat-1"), now).is_some());
        assert_eq!(r.withdraw("review-none"), Withdrawn::Gone);
    }

    #[test]
    fn cards_and_tickets_expire_and_the_list_is_bounded() {
        let r = Reviews::default();
        let v = Path::new("/v");
        let t0 = Instant::now();
        let id = r.submit(v, "chat-1", "ffff0000", preview("old"), None, t0);
        let later = t0 + PENDING_TTL + Duration::from_secs(1);
        assert_eq!(r.get(&id, v, Some("chat-1"), later), Err(ReviewError::Gone));
        let id = r.submit(v, "chat-1", "ffff1111", preview("t"), None, t0);
        r.answer(&id, v, Some("chat-1".into()), true, false, t0, &[])
            .unwrap();
        assert!(r
            .consume(
                v,
                "ffff1111",
                None,
                t0 + TICKET_TTL + Duration::from_secs(1)
            )
            .is_none());
        for i in 0..(MAX_PENDING + 10) {
            r.submit(v, "chat-1", &format!("{i:08x}"), preview("n"), None, t0);
        }
        assert_eq!(r.counts().0, MAX_PENDING);
    }

    /// A loop of calls in one chat drops that chat's own oldest cards, never one the user is still
    /// to answer in another chat, or in the same chat's name in another vault.
    #[test]
    fn a_chat_that_opens_many_cards_takes_none_of_anothers() {
        let r = Reviews::default();
        let (v, w) = (Path::new("/v"), Path::new("/w"));
        let now = Instant::now();
        let waiting = [(v, "chat-1"), (w, "chat-2")].map(|(vault, chat)| {
            (
                r.submit(vault, chat, "aaaa1111", preview("one"), None, now),
                vault,
                chat,
            )
        });
        let own = r.submit(v, "chat-2", "aaaa1111", preview("own"), None, now);
        for i in 0..MAX_PENDING {
            let later = now + Duration::from_secs(1);
            r.submit(v, "chat-2", &format!("{i:08x}"), preview("n"), None, later);
        }
        for (id, vault, chat) in &waiting {
            assert!(r.get(id, vault, Some(chat), now).is_ok(), "{chat}");
        }
        assert_eq!(r.get(&own, v, Some("chat-2"), now), Err(ReviewError::Gone));
        assert_eq!(r.counts().0, MAX_PENDING + waiting.len());
    }
}
