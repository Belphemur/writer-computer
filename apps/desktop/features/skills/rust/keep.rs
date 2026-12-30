//! "Keep these changes?": what an approved skill run changed in its own `references/` and
//! `assets/` is kept with no card when the run's approval holds that yes, else asked once, in that
//! same call, before the copy-back writes anything (ADR 2026-12-12 addendum, decided with the
//! maintainer on 2026-12-15: "Ask when it writes"). The card is a review like the others: the one
//! review store, the one wait (`ipc::wait_on_card`, `CARD_WAIT`), the one answer path
//! (`core::answer_review`), which records the yes for this chat or this project.

use super::review::{self, Preview, ReviewFile};
use super::run_allow;
use super::trust::{CardReason, RunCard};
use crate::pysandbox::secrets::{DataChange, KeepData};
use crate::pysandbox::writeback::Kind;
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// What an approved run needs to answer "Keep these changes?" (`write::Approved`).
#[derive(Debug, Clone)]
pub struct DataAsk {
    /// The run's approval holds the yes: kept with no card.
    pub granted: bool,
    pub root: PathBuf,
    pub name: String,
    /// `vault` or the project's folder, as the run card says it.
    pub place: String,
    /// The skill's folder, vault-relative.
    pub folder: String,
    /// The approval the run went on, where a yes for that same place adds the flag; `None`: only
    /// this time is offered.
    pub keep: Option<run_allow::Approving>,
    /// This run's own: in the card's digest, so one yes never covers two runs.
    pub nonce: String,
    /// When the call that runs this must have answered (its tool limit, less the margin): the
    /// card waits no longer than that, or [`crate::ipc::CARD_WAIT`].
    pub deadline: Option<Instant>,
}

impl DataAsk {
    /// The ask of an approved run in the vault at `root`; `deadline`: when its call must answer.
    pub fn of(
        approved: &super::write::Approved,
        root: &std::path::Path,
        deadline: Option<Instant>,
    ) -> DataAsk {
        DataAsk {
            granted: approved.data_writes,
            root: root.to_path_buf(),
            name: approved.outcome.name.clone(),
            place: approved.outcome.place.clone(),
            folder: approved.skill_view.clone().unwrap_or_default(),
            keep: approved.keep.clone(),
            nonce: uuid::Uuid::new_v4().to_string(),
            deadline,
        }
    }
}

/// The least time a "Keep these changes?" card is given: a run approved with no card that cannot
/// leave this much in its call runs after the call instead (`ipc::leaves_room`).
pub const KEEP_FLOOR: Duration = Duration::from_secs(20);

/// Why the changes were not kept, as the run's result says it.
pub const SAID_NO: &str = "the user chose not to keep them; don't retry";
pub const NO_ANSWER: &str = "nobody answered in time; ask the user before running it again";
pub const CHAT_ENDED: &str = "the chat ended before an answer; don't retry";
pub const NO_CARD: &str = "a Writer server cannot ask the user to keep them; don't retry";
pub const STOPPED: &str = "the turn was stopped before an answer; don't retry";
pub const STOPPED_AFTER_ANSWER: &str =
    "the turn was stopped; the changes were not kept; don't retry";

/// The card: the changed files by their path in the skill, what happened to each and its size,
/// the line, and the scopes the run card offers when a remembered approval let the run go.
pub fn preview(ask: &DataAsk, changes: &[DataChange]) -> Preview {
    let prefix = format!("{}/", ask.folder);
    let files = changes
        .iter()
        .map(|c| ReviewFile {
            note: Some(
                match c.kind {
                    Kind::Created => "added",
                    Kind::Modified => "changed",
                    Kind::Deleted => "deleted",
                }
                .to_string(),
            ),
            ..ReviewFile::data(
                c.path.strip_prefix(&prefix).unwrap_or(&c.path),
                usize::try_from(c.size).unwrap_or(usize::MAX),
            )
        })
        .collect();
    Preview {
        kind: "keep".into(),
        tool: "skill_run".into(),
        name: ask.name.clone(),
        place: ask.place.clone(),
        folder: ask.folder.clone(),
        files,
        secrets: Vec::new(),
        folders: Vec::new(),
        hints: Vec::new(),
        args: Vec::new(),
        reads: Vec::new(),
        online: false,
        was_online: false,
        info: Vec::new(),
        online_blocked: None,
        user_written: false,
        run: Some(RunCard {
            reason: CardReason::KeepData,
            always: ask.keep.is_some(),
            // the place of the approval the run went on, and no other
            only: ask.keep.as_ref().map(|k| k.origin),
        }),
        writes_data: true,
        timeout_secs: None,
        was_timeout_secs: None,
        script: None,
    }
}

/// The card's digest, in its own domain: its ticket can never pass for a run's approval.
pub fn digest(ask: &DataAsk, changes: &[DataChange]) -> String {
    let listed: Vec<String> = changes
        .iter()
        .map(|c| format!("{:?}\0{}\0{}", c.kind, c.path, c.size))
        .collect();
    crate::plugin_store::sha256_hex(
        format!("keep\0{}\0{}\0{}", ask.nonce, ask.folder, listed.join("\n")).as_bytes(),
    )
}

/// What a yes for this chat or this project changes: the flag on the approval the run went on.
pub(crate) fn flag(ask: &DataAsk) -> Option<review::KeepFlag> {
    ask.keep.as_ref().map(|k| review::KeepFlag {
        key: run_allow::key(&ask.root, &ask.folder),
        approving: k.clone(),
    })
}

/// Asks, waits, answers: kept on a yes (the answer path recorded it at the scope the user picked),
/// else not kept with why. A card nobody answered in time is taken back.
pub(crate) async fn ask(
    chat: &std::sync::Arc<dyn crate::ipc::ChatHandle>,
    ask: &DataAsk,
    changes: &[DataChange],
) -> KeepData {
    if ask.granted {
        return KeepData::Kept;
    }
    let digest = digest(ask, changes);
    let id = review::global().submit_keep(
        &ask.root,
        &chat.id(),
        &digest,
        preview(ask, changes),
        flag(ask),
        Instant::now(),
    );
    let left = ask
        .deadline
        .map(|d| d.saturating_duration_since(Instant::now()));
    let cap = cap(chat.card_wait(), left);
    let root = ask.root.clone();
    let chat_id = chat.id();
    let still_open = || {
        review::global()
            .get(&id, &root, Some(&chat_id), Instant::now())
            .is_ok()
    };
    match super::ipc::wait_on_card(chat, &id, "skill_run", None, still_open, Some(cap)).await {
        // the yes is spent here, this run's own ticket (the nonce): none spent is no yes
        super::ipc::Reviewed::Approved => spend(&root, &digest, &chat_id),
        // every other end takes the card back in one step (a Stop, the chat's end, a newer card,
        // the wait's bound): an answer that came first stands, else nothing is kept, and the card
        // settles to "not kept" so a later Keep changes nothing
        super::ipc::Reviewed::Said { text, .. } => {
            let why = if text == crate::ipc::CHAT_ENDED_TEXT {
                CHAT_ENDED
            } else if text == crate::ipc::STOPPED_TEXT {
                STOPPED
            } else if text == crate::ipc::NO_CARDS_TEXT {
                NO_CARD
            } else {
                SAID_NO
            };
            let withdrawn = review::global().withdraw(&id);
            // a Stop is the user's last word on this run: the card is taken back (so pressing Keep
            // on a card that is still on screen mints nothing) and the changes are dropped, never
            // applied by an answer that raced it; one answered in that instant is not "before an
            // answer"
            if why == STOPPED {
                return KeepData::Discarded(
                    match withdrawn {
                        review::Withdrawn::Answered => STOPPED_AFTER_ANSWER,
                        _ => STOPPED,
                    }
                    .into(),
                );
            }
            match withdrawn {
                review::Withdrawn::Answered => spend(&root, &digest, &chat_id),
                // still open: not the user's own no (a newer card took its place, say)
                review::Withdrawn::Pending if why == SAID_NO => {
                    KeepData::Discarded(NO_ANSWER.into())
                }
                _ => KeepData::Discarded(why.into()),
            }
        }
        super::ipc::Reviewed::Pending(_waiter) => match review::global().withdraw(&id) {
            review::Withdrawn::Answered => spend(&root, &digest, &chat_id),
            review::Withdrawn::Pending | review::Withdrawn::Gone => {
                KeepData::Discarded(NO_ANSWER.into())
            }
        },
    }
}

/// A yes is kept only when this run's ticket is there to spend: a denial leaves none.
fn spend(root: &std::path::Path, digest: &str, chat: &str) -> KeepData {
    match review::global().consume(root, digest, Some(chat), Instant::now()) {
        Some(_) => KeepData::Kept,
        None => KeepData::Discarded(SAID_NO.into()),
    }
}

/// The longest a "Keep these changes?" card may wait in a call with `left` before its limit.
pub fn cap(card_wait: Duration, left: Option<Duration>) -> Duration {
    left.map_or(card_wait, |l| l.min(card_wait))
}
