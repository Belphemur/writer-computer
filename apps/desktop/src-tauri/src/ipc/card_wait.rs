//! A call that opens a Writer card waits for the user's answer (ADR 2026-12-02, "deliver Writer's
//! tools ...", addendum D8): `run_python` with secrets, a skill's review, `ask_user_for_secret`,
//! on every route (MCP, the shell's `writer`, OpenCode's plugin tool). The wait is one async
//! receiver per call, signalled from the one place that answers the card (the session owns the
//! senders): no polling loop and no thread held per waiting call. It lasts at most [`CARD_WAIT`];
//! after that the call answers "still waiting", the card stays, and the answer later reaches the
//! agent as a note (`agent::card_note`), as it did before the wait existed.
//!
//! Tauri-free, free of any feature and of the agent's own types: the session and the socket's
//! handlers share only this and `secret_request`.

use super::protocol::IpcError;
use std::time::Duration;
use tokio::sync::oneshot;

/// How long a call waits for the user. Below every backend's limit for a shell command: Claude's
/// Bash tool defaults to 120 s ([`SHELL_TOOL_LIMIT`]), and the call has to answer before that.
pub const CARD_WAIT: Duration = Duration::from_secs(100);

/// The shortest limit of a shell command of any backend (Claude's Bash tool: 120 s by default):
/// [`CARD_WAIT`] must stay under it, a test says so.
pub const SHELL_TOOL_LIMIT: Duration = Duration::from_secs(120);

/// What the socket gives a command that waits on a card and then does a short piece of work (a
/// skill's write, a request for secrets): the wait and some room. A run has its own, longer limit.
pub const CARD_COMMAND_TIMEOUT: Duration = Duration::from_secs(CARD_WAIT.as_secs() + 15);

/// What a call that was waiting is told when the chat ends under it: one text for the session
/// that releases it and the waiter whose sender went away.
pub const CHAT_ENDED_TEXT: &str = "The chat ended";

/// What a call that would open a card is told where nobody can answer it: a headless host shows
/// none yet (ADR 2026-12-30). Said by the one `CardsPort` of a host (`features/agent`), at once.
pub const NO_CARDS_TEXT: &str =
    "This needs the user's approval on a card, which a Writer server cannot show: don't retry.";

/// What every call waiting on a card is told when the user stops the turn.
pub const STOPPED_TEXT: &str = "Cancelled: the user stopped the turn";

/// Held by a call from the moment the user approved its run until it has its answer. If the call
/// is dropped first (the caller went away while the blocking run goes on, and nothing can abort
/// it), the run's output has nowhere to go, so the guard tells the chat once; a call that returns
/// disarms it ([`LateRun::disarm`]).
pub struct LateRun {
    lost: Option<Box<dyn FnOnce() + Send>>,
}

impl LateRun {
    /// Armed: `lost` runs when this is dropped without [`LateRun::disarm`].
    pub fn new(lost: impl FnOnce() + Send + 'static) -> LateRun {
        LateRun {
            lost: Some(Box::new(lost)),
        }
    }

    /// Armed for `chat`: the line "your approved run started after your call ended" is its note.
    pub fn for_chat(chat: &std::sync::Arc<dyn super::host::ChatHandle>) -> LateRun {
        let chat = std::sync::Arc::clone(chat);
        LateRun::new(move || chat.note_run_lost())
    }

    /// The call has its answer: nothing was lost.
    pub fn disarm(mut self) {
        self.lost = None;
    }
}

impl Drop for LateRun {
    fn drop(&mut self) {
        if let Some(lost) = self.lost.take() {
            lost();
        }
    }
}

/// The most a continuation waits for a card that has no lifetime of its own (a run's card), so
/// the task ends instead of waiting for ever; a skill's review passes its own (30 minutes).
/// What a repeat of a request hears while a call that waited on its card holds the approval and
/// does the work: no second card, no second run.
pub const CARD_HELD_TEXT: &str = "Writer is running it; you get the output in a message.";

/// What the agent hears when the card it was told to wait for expired unanswered.
pub const CARD_EXPIRED_TEXT: &str =
    "The card expired without an answer; nothing was done. Ask the user what they want instead.";

pub const LATE_WAIT: Duration = Duration::from_secs(60 * 60);

/// What a call leaves behind when it answers "still waiting" (the card stays open, the call is
/// over), or when the user approved with too little of the route's time left to do the work in
/// the call: the work itself. The chat's agent hears its outcome as a note that continues the
/// chat (`ChatHandle::note_late`), never "approved, call again" (skill `writer-cards`).
///
/// With a `wait` (the card's waiter and how long the card stays open; `on_expire` runs if it ran
/// out, to close a card that has no lifetime of its own), the continuation does the
/// work only if the user approves; a refusal or the chat's end is the note. The waiter is the
/// call's own, still registered ([`CardWaiter::wait_keeping`]) or one made now for the card, so
/// an answer that lands next is taken by it and no "call again" note is queued for the agent.
pub fn finish_later<Fut>(
    chat: &std::sync::Arc<dyn super::host::ChatHandle>,
    wait: Option<(CardWaiter, Duration)>,
    on_expire: impl FnOnce() + Send + 'static,
    work: impl FnOnce() -> Fut + Send + 'static,
) where
    // `None`: nothing to tell (a run the user stopped)
    Fut: std::future::Future<Output = Option<String>> + Send + 'static,
{
    let chat = std::sync::Arc::clone(chat);
    tokio::spawn(async move {
        let text = match wait {
            None => work().await,
            Some((w, open_for)) => match w.wait(open_for).await {
                Waited::Answered(CardAnswer::Approved) => work().await,
                Waited::Answered(CardAnswer::Said { text, .. }) => Some(text),
                // the card expired unanswered: the agent is told nothing was done
                // (`on_expire` closes the card itself when nothing else expires it)
                Waited::StillWaiting => {
                    on_expire();
                    Some(CARD_EXPIRED_TEXT.to_string())
                }
            },
        };
        if let Some(text) = text {
            chat.note_late(text);
        }
    });
}

/// Why a call answered that its run goes on after it. The agent's sentence is the reason, true
/// for the branch, and what it is to do: wait for the message, never call again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LateWhy {
    /// The run would not finish inside the time the call has left (no card, or a grant that
    /// needed none).
    TooLong,
    /// The user approved it during the call, with too little time left for it.
    ApprovedTooLong,
    /// The run fits, but not with the "Keep these changes?" card it may ask after it.
    NoRoomToKeep,
}

impl LateWhy {
    pub fn answer(self) -> String {
        let why = match self {
            LateWhy::TooLong => "This run would not finish inside the time this call has left",
            LateWhy::ApprovedTooLong => {
                "The user approved this run, but it would not finish inside the time this call has left"
            }
            LateWhy::NoRoomToKeep => {
                "This run would not leave time in this call to ask the user about its data changes"
            }
        };
        format!("{why}, so it runs now in Writer and you get its output in a message: do not call again.")
    }
}

/// What the agent hears when a run that went on after its call has ended, whatever the way it was
/// decided (the user's late approval, a remembered one, none needed): one text, claiming nothing
/// about who approved. A run that was stopped says nothing (`None`): Stop stops everything (the
/// maintainer's decision, 2026-12-17), and the one who stopped it knows. `ran` is the outcome, and
/// whether the script succeeded with its report.
pub fn late_run_note(what: &str, ran: Result<(bool, String), IpcError>) -> Option<String> {
    Some(match ran {
        Err(e) if crate::pysandbox::app_run::was_stopped(&e) => return None,
        Ok((succeeded, output)) => format!(
            "The run of {what} {}. Output:\n{}",
            if succeeded { "succeeded" } else { "failed" },
            crate::pysandbox::app_run::capped(&output)
        ),
        Err(e) => format!("The run of {what} did not run: {}", e.message),
    })
}

/// Room kept below a route's limit when a call that waited decides whether it can still do its
/// work inside it.
const BUDGET_MARGIN: Duration = Duration::from_secs(5);

/// The time a call has before its route gives up on it: a shell command (Claude's Bash tool, 120
/// s) is killed at its limit, so a run that starts after the wait must fit in what is left; the
/// agent's own tools (MCP, the plugin's) have no limit Writer has to respect. Started when the
/// call begins, asked after the user approved.
pub struct Budget {
    started: std::time::Instant,
    limit: Option<Duration>,
}

impl Budget {
    pub fn start(limit: Option<Duration>) -> Budget {
        Budget {
            started: std::time::Instant::now(),
            limit,
        }
    }

    /// Whether `work` still fits, with the margin.
    pub fn covers(&self, work: Duration) -> bool {
        self.covers_after(self.started.elapsed(), work)
    }

    /// What the call has left before its limit, with the margin; `None` for a call with none.
    pub fn left(&self) -> Option<Duration> {
        self.limit
            .map(|limit| limit.saturating_sub(self.started.elapsed() + BUDGET_MARGIN))
    }

    fn covers_after(&self, elapsed: Duration, work: Duration) -> bool {
        self.limit
            .is_none_or(|limit| elapsed + work + BUDGET_MARGIN <= limit)
    }
}

/// How a card the call waited on ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CardAnswer {
    /// The user approved: what the card was for is in place (a one-shot ticket, an allowance),
    /// and the call goes on and does it now.
    Approved,
    /// Anything else, as the call's own answer: a denial, the names of a secret request, "the user
    /// stopped the turn", "the chat ended". `ok` is false when the call did not do what it was
    /// asked.
    Said { text: String, ok: bool },
}

/// The session's end of one wait.
pub type CardSignal = oneshot::Sender<CardAnswer>;

/// What a wait came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Waited {
    Answered(CardAnswer),
    /// The bound passed with the card still open.
    StillWaiting,
}

/// A call's wait on a card: made by the session when the card is made (or found), consumed by
/// [`CardWaiter::wait`]. Dropping it (the call ended, the connection closed) tells the session
/// nobody waits any more.
pub struct CardWaiter {
    rx: oneshot::Receiver<CardAnswer>,
    /// Told when this wait ends without an answer (timed out, or dropped): the session shows the
    /// card as no longer waited on by a call.
    gone: Option<Box<dyn FnOnce() + Send>>,
    /// The card this wait is on, when its maker knows it (the session sets it).
    card: Option<String>,
}

impl CardWaiter {
    /// The wait is on card `id`.
    pub fn on_card(mut self, id: &str) -> CardWaiter {
        self.card = Some(id.to_string());
        self
    }

    /// The card this wait is on: what a continuation that gives up closes, and only that.
    pub fn card(&self) -> Option<&str> {
        self.card.as_deref()
    }

    pub fn new(gone: Box<dyn FnOnce() + Send>) -> (CardSignal, CardWaiter) {
        let (tx, rx) = oneshot::channel();
        (
            tx,
            CardWaiter {
                rx,
                gone: Some(gone),
                card: None,
            },
        )
    }

    /// A waiter that is already answered: for a card that closed before the call looked.
    pub fn answered(answer: CardAnswer) -> CardWaiter {
        let (tx, rx) = oneshot::channel();
        let _ = tx.send(answer);
        CardWaiter {
            rx,
            gone: None,
            card: None,
        }
    }

    /// Waits for the answer for at most `limit` and, when the bound passes, hands the waiter back
    /// still registered: the card is still waited on, by whoever continues with it
    /// ([`finish_later`]).
    pub async fn wait_keeping(mut self, limit: Duration) -> Result<CardAnswer, CardWaiter> {
        match tokio::time::timeout(limit, &mut self.rx).await {
            Ok(got) => {
                self.gone = None;
                Ok(got.unwrap_or(CardAnswer::Said {
                    text: CHAT_ENDED_TEXT.into(),
                    ok: false,
                }))
            }
            Err(_) => Err(self),
        }
    }

    /// Waits for the answer for at most `limit`. An answer that lands as the bound passes is not
    /// lost: the receiver is closed first and read once more, so a signal that was sent is always
    /// either taken here or reported as not taken to its sender.
    pub async fn wait(mut self, limit: Duration) -> Waited {
        let got = match tokio::time::timeout(limit, &mut self.rx).await {
            Ok(Ok(answer)) => Some(answer),
            // the session dropped the sender without an answer: it is gone
            Ok(Err(_)) => Some(CardAnswer::Said {
                text: CHAT_ENDED_TEXT.into(),
                ok: false,
            }),
            Err(_) => {
                self.rx.close();
                self.rx.try_recv().ok()
            }
        };
        match got {
            Some(answer) => {
                self.gone = None;
                Waited::Answered(answer)
            }
            None => Waited::StillWaiting,
        }
    }
}

impl Drop for CardWaiter {
    fn drop(&mut self) {
        if let Some(gone) = self.gone.take() {
            // closed first: the session counts the waits whose receiver is gone, and this one's
            // receiver is still alive until the fields drop after this
            self.rx.close();
            gone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_call_that_waited_runs_only_what_fits_in_its_limit() {
        let shell = Budget::start(Some(SHELL_TOOL_LIMIT));
        let run = Duration::from_secs(30);
        assert!(shell.covers_after(Duration::from_secs(10), run));
        assert!(!shell.covers_after(Duration::from_secs(99), run));
        // exactly the margin left is still enough, one second less is not
        assert!(shell.covers_after(Duration::from_secs(85), run));
        assert!(!shell.covers_after(Duration::from_secs(86), run));
        // a route with no limit always covers
        assert!(Budget::start(None).covers_after(Duration::from_secs(9999), run));
    }

    #[test]
    fn the_wait_is_below_the_shells_limit_and_the_command_timeout_above_the_wait() {
        assert!(CARD_WAIT < SHELL_TOOL_LIMIT);
        assert!(CARD_COMMAND_TIMEOUT > CARD_WAIT);
    }

    #[tokio::test]
    async fn an_answer_ends_the_wait_and_the_bound_leaves_the_card_open() {
        let (tx, w) = CardWaiter::new(Box::new(|| {}));
        tx.send(CardAnswer::Approved).unwrap();
        assert_eq!(
            w.wait(CARD_WAIT).await,
            Waited::Answered(CardAnswer::Approved)
        );
        let (_tx, w) = CardWaiter::new(Box::new(|| {}));
        assert_eq!(
            w.wait(Duration::from_millis(20)).await,
            Waited::StillWaiting
        );
    }

    /// The session counts the waits whose receiver is closed when it is told one is gone, so a
    /// waiter that is merely dropped (the caller went away) must already be closed then.
    #[test]
    fn a_dropped_waiter_is_closed_when_it_says_it_is_gone() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};
        let sender: Arc<Mutex<Option<CardSignal>>> = Arc::default();
        let closed_when_told = Arc::new(AtomicBool::new(false));
        let (seen, told) = (Arc::clone(&sender), Arc::clone(&closed_when_told));
        let (tx, waiter) = CardWaiter::new(Box::new(move || {
            let closed = seen.lock().unwrap().as_ref().is_some_and(|t| t.is_closed());
            told.store(closed, Ordering::SeqCst);
        }));
        *sender.lock().unwrap() = Some(tx);
        drop(waiter);
        assert!(closed_when_told.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_waiter_that_ends_unanswered_says_so_once_and_an_answered_one_does_not() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let gone = Arc::new(AtomicUsize::new(0));
        let g = Arc::clone(&gone);
        let (_tx, w) = CardWaiter::new(Box::new(move || {
            g.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(
            w.wait(Duration::from_millis(20)).await,
            Waited::StillWaiting
        );
        assert_eq!(gone.load(Ordering::SeqCst), 1);
        let g = Arc::clone(&gone);
        let (tx, w) = CardWaiter::new(Box::new(move || {
            g.fetch_add(1, Ordering::SeqCst);
        }));
        tx.send(CardAnswer::Approved).unwrap();
        w.wait(CARD_WAIT).await;
        assert_eq!(
            gone.load(Ordering::SeqCst),
            1,
            "an answered wait is not gone"
        );
        // dropped before it was awaited (the connection closed)
        let g = Arc::clone(&gone);
        let (_tx, w) = CardWaiter::new(Box::new(move || {
            g.fetch_add(1, Ordering::SeqCst);
        }));
        drop(w);
        assert_eq!(gone.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_late_run_tells_once_when_dropped_and_never_when_disarmed() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        let told = Arc::new(AtomicUsize::new(0));
        let t = Arc::clone(&told);
        let kept = LateRun::new(move || {
            t.fetch_add(1, Ordering::SeqCst);
        });
        kept.disarm();
        assert_eq!(told.load(Ordering::SeqCst), 0);
        let t = Arc::clone(&told);
        drop(LateRun::new(move || {
            t.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_late_run_is_told_in_one_neutral_text_and_a_stopped_one_says_nothing() {
        use crate::pysandbox::app_run::{RUN_STOPPED, STOPPED_BEFORE_START};
        let ok = late_run_note("run_python", Ok((true, "hi".into()))).unwrap();
        let failed = late_run_note("`s`", Ok((false, "boom".into()))).unwrap();
        let refused = late_run_note(
            "run_python",
            Err(IpcError::new(
                super::super::protocol::ErrorCode::Unavailable,
                "no place",
            )),
        )
        .unwrap();
        assert_eq!(ok, "The run of run_python succeeded. Output:\nhi");
        assert_eq!(failed, "The run of `s` failed. Output:\nboom");
        assert_eq!(refused, "The run of run_python did not run: no place");
        // it claims nobody approved anything: it may have been a remembered grant, or none needed
        for text in [&ok, &failed, &refused] {
            assert!(!text.contains("approved"), "{text}");
        }
        // Stop stops everything and the one who stopped it knows: nothing is told, whichever way
        // the stop reached the run
        for stopped in [RUN_STOPPED, STOPPED_BEFORE_START] {
            let e = IpcError::new(super::super::protocol::ErrorCode::Unavailable, stopped);
            assert_eq!(late_run_note("run_python", Err(e)), None);
        }
    }

    #[test]
    fn each_reason_a_run_goes_on_after_its_call_is_its_own_true_sentence() {
        let all = [
            LateWhy::TooLong,
            LateWhy::ApprovedTooLong,
            LateWhy::NoRoomToKeep,
        ];
        let texts: Vec<String> = all.iter().map(|w| w.answer()).collect();
        for t in &texts {
            assert!(
                t.ends_with("so it runs now in Writer and you get its output in a message: do not call again."),
                "{t}"
            );
        }
        // only a run the user approved in the call says so
        assert!(texts[1].starts_with("The user approved this run"));
        assert!(!texts[0].contains("approved") && !texts[2].contains("approved"));
        // only the keep card is about the data changes
        assert!(texts[2].contains("data changes") && !texts[0].contains("data changes"));
        assert_eq!(
            texts.len(),
            texts.iter().collect::<std::collections::HashSet<_>>().len()
        );
    }

    /// A sender whose receiver closed learns that nobody took the answer (the session then sends
    /// the note instead).
    #[tokio::test]
    async fn a_signal_to_a_dropped_waiter_is_not_taken() {
        let (tx, w) = CardWaiter::new(Box::new(|| {}));
        drop(w);
        assert!(tx.send(CardAnswer::Approved).is_err());
    }
}
