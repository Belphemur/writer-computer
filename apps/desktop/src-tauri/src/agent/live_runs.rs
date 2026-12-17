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
    count: Mutex<usize>,
    log: Arc<EventLog>,
}

impl LiveRuns {
    pub fn new(log: Arc<EventLog>) -> Arc<LiveRuns> {
        Arc::new(LiveRuns {
            count: Mutex::new(0),
            log,
        })
    }

    /// One more place, or the sentence the agent reads. The returned closure gives it back.
    pub fn take(self: &Arc<Self>) -> Result<impl FnOnce() + Send + 'static, String> {
        let mut n = self.count.lock();
        if *n >= MAX_RUNS_IN_FLIGHT {
            return Err(too_many_runs());
        }
        *n += 1;
        self.announce(*n);
        let me = Arc::clone(self);
        Ok(move || {
            let mut n = me.count.lock();
            *n = n.saturating_sub(1);
            me.announce(*n);
        })
    }

    /// The runs in flight now (a resync's snapshot reads it).
    pub fn count(&self) -> usize {
        *self.count.lock()
    }

    // under the count's lock, so the events keep the order of the counts
    fn announce(&self, count: usize) {
        self.log.push(AgentEvent::RunsInFlight {
            count: count as u32,
        });
    }
}
