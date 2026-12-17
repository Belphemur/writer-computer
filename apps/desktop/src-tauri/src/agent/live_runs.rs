//! The runs a chat has in flight (a Python run, a skill's script): the one count and the one limit.
//!
//! A run holds a place from its start to its end ([`crate::ipc::RunLease`], made by
//! `Session::begin_run`), however it ended, so the count is never a second tally of anything: it
//! is what the leases alive say. The pane reads it through the event [`AgentEvent::RunsInFlight`]
//! and the resync snapshot, so a chat whose turn is over but whose late run goes on still shows
//! Stop, and Stop stops it (the maintainer's decision, 2026-12-17: Stop stops every run in flight).
//! At most [`MAX_RUNS_IN_FLIGHT`] at a time: one loop of calls on the shell route must not start
//! any number of half-hour sandboxed processes.

use super::events::AgentEvent;
use super::session::EventLog;
use parking_lot::Mutex;
use std::sync::Arc;

/// The most runs one chat has going at once, python and skill runs together.
pub const MAX_RUNS_IN_FLIGHT: usize = 4;

/// What a call is told when the chat has no place left for one more run: it says what to do.
pub fn too_many_runs() -> String {
    format!("{MAX_RUNS_IN_FLIGHT} runs are already going in this chat; wait for one to finish")
}

/// The chat's live runs, counted.
pub struct LiveRuns {
    count: Mutex<Count>,
    log: Arc<EventLog>,
}

#[derive(Default)]
struct Count {
    live: usize,
    /// The chat ended ([`LiveRuns::end`]): its runs are being stopped and the pane was told none
    /// is in flight, so a later change of the count says nothing.
    ended: bool,
}

impl LiveRuns {
    pub fn new(log: Arc<EventLog>) -> Arc<LiveRuns> {
        Arc::new(LiveRuns {
            count: Mutex::new(Count::default()),
            log,
        })
    }

    /// One more place, or the sentence the agent reads. The returned closure gives it back.
    pub fn take(self: &Arc<Self>) -> Result<impl FnOnce() + Send + 'static, String> {
        let mut n = self.count.lock();
        if n.live >= MAX_RUNS_IN_FLIGHT {
            return Err(too_many_runs());
        }
        n.live += 1;
        self.announce(&n);
        let me = Arc::clone(self);
        Ok(move || {
            let mut n = me.count.lock();
            n.live = n.live.saturating_sub(1);
            me.announce(&n);
        })
    }

    /// The chat ends: its runs are stopped with it but give their places back after the session's
    /// log closed, where no event is heard. So the count is made true here, before the end is
    /// announced: none in flight, and nothing more is said. The one place the pane's count is
    /// settled for an end (the reducer does not guess it).
    pub fn end(&self) {
        let mut n = self.count.lock();
        n.ended = true;
        self.log.push(AgentEvent::RunsInFlight { count: 0 });
    }

    /// The runs in flight now (a resync's snapshot reads it).
    pub fn count(&self) -> usize {
        self.count.lock().live
    }

    // under the count's lock, so the events keep the order of the counts
    fn announce(&self, n: &Count) {
        if !n.ended {
            self.log.push(AgentEvent::RunsInFlight {
                count: n.live as u32,
            });
        }
    }
}
