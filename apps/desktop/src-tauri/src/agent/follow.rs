//! Live follow ([`SPECs/server-mode-spec.md`](https://example.invalid) §4.4): the one event fan-out
//! from the session pump to control followers. The session sink stays the single ordered source
//! (the [`super::session::EventLog`] pump merges consecutive text deltas and numbers `seq`); the
//! hub only clones each envelope to the subscribers of that chat. A slow follower is bounded by
//! [`FollowQueue`] and marked lagged so its next subscribe answers `resync: true`.

use super::events::AgentEventEnvelope;
use super::session::Sink;
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// The per-subscription bounded queue cap (events not yet written to the connection).
pub const FOLLOW_QUEUE_CAP: usize = 256;

/// One follower's bounded in-flight count: the server sink pushes an event only while the
/// connection has fewer than [`FOLLOW_QUEUE_CAP`] events waiting to be written. A full queue
/// drops the subscription and marks the chat lagged, so the pump thread never blocks.
#[derive(Debug, Default)]
pub struct FollowQueue {
    pending: AtomicU64,
}

impl FollowQueue {
    /// Try to take one slot; `false` when the queue is full (the caller drops the follower).
    pub fn try_push(&self) -> bool {
        let mut current = self.pending.load(Ordering::Acquire);
        loop {
            if current as usize >= FOLLOW_QUEUE_CAP {
                return false;
            }
            match self.pending.compare_exchange_weak(
                current,
                current + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return true,
                Err(actual) => current = actual,
            }
        }
    }

    /// One queued event was written.
    pub fn done(&self) {
        let mut current = self.pending.load(Ordering::Acquire);
        loop {
            if current == 0 {
                return;
            }
            match self.pending.compare_exchange_weak(
                current,
                current - 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub fn pending(&self) -> u64 {
        self.pending.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct HubInner {
    next: u64,
    subs: HashMap<u64, Follower>,
    lagged: HashSet<String>,
    /// The last seq published of each chat: one that does not go up is a new log's.
    last_seq: HashMap<String, u64>,
}

struct Follower {
    chat_id: String,
    sink: Sink,
    restarted: Arc<dyn Fn() + Send + Sync>,
}

/// The per-`AgentSessions` follow subscribers, keyed by chat. One hub is shared by every session
/// the registry starts; `publish` runs on the pump thread after the envelope's seq is assigned.
pub struct FollowHub {
    inner: Mutex<HubInner>,
}

impl FollowHub {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(HubInner::default()),
        }
    }

    /// Add a subscriber for `chat_id`; returns its subscription handle. `restarted` is called
    /// when what follows is not the stream the subscriber has been reading ([`Self::restart`]).
    pub fn subscribe(
        &self,
        chat_id: &str,
        sink: Sink,
        restarted: Arc<dyn Fn() + Send + Sync>,
    ) -> u64 {
        let mut g = self.inner.lock();
        g.next = g.next.wrapping_add(1).max(1);
        let id = g.next;
        g.subs.insert(
            id,
            Follower {
                chat_id: chat_id.to_string(),
                sink,
                restarted,
            },
        );
        id
    }

    /// The chat's stream ended for its followers: it got a new log, or it left this host. Each is
    /// told, so it reads the note and subscribes again.
    pub fn restart(&self, chat_id: &str) {
        let told: Vec<_> = {
            let mut g = self.inner.lock();
            g.last_seq.remove(chat_id);
            g.subs
                .values()
                .filter(|f| f.chat_id == chat_id)
                .map(|f| Arc::clone(&f.restarted))
                .collect()
        };
        for restarted in told {
            restarted();
        }
    }

    pub fn unsubscribe(&self, id: u64) {
        self.inner.lock().subs.remove(&id);
    }

    /// Deliver one envelope to every subscriber of its chat. Sinks are cloned under the lock so
    /// a slow or re-entrant callback can never hold the hub lock (the pump thread keeps moving).
    /// A seq that does not go up comes from a new log of the chat: its followers hear of the
    /// restart first.
    pub fn publish(&self, envelope: &AgentEventEnvelope) {
        let new_log = self
            .inner
            .lock()
            .last_seq
            .get(&envelope.chat_id)
            .is_some_and(|last| envelope.seq <= *last);
        if new_log {
            self.restart(&envelope.chat_id);
        }
        let targets: Vec<Sink> = {
            let mut g = self.inner.lock();
            g.last_seq.insert(envelope.chat_id.clone(), envelope.seq);
            g.subs
                .values()
                .filter(|f| f.chat_id == envelope.chat_id)
                .map(|f| Arc::clone(&f.sink))
                .collect()
        };
        for sink in targets {
            sink(envelope.clone());
        }
    }

    /// A follower of `chat_id` was dropped (slow or write failure): its next subscribe answers
    /// `resync: true`.
    pub fn mark_lagged(&self, chat_id: &str) {
        self.inner.lock().lagged.insert(chat_id.to_string());
    }

    /// Consume the lagged mark of `chat_id` (one resync per lagging gap).
    pub fn take_lagged(&self, chat_id: &str) -> bool {
        self.inner.lock().lagged.remove(chat_id)
    }

    pub fn subscriber_count(&self, chat_id: &str) -> usize {
        self.inner
            .lock()
            .subs
            .values()
            .filter(|f| f.chat_id == chat_id)
            .count()
    }
}

impl Default for FollowHub {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::events::{AgentEvent, AgentEventEnvelope};
    use std::sync::atomic::AtomicUsize;

    fn env(chat: &str, seq: u64) -> AgentEventEnvelope {
        AgentEventEnvelope {
            chat_id: chat.to_string(),
            seq,
            event: AgentEvent::Notice {
                text: format!("{seq}"),
                lasting: false,
            },
        }
    }

    #[test]
    fn subscribers_receive_only_their_chat_in_publish_order_and_unsubscribe_stops() {
        let hub = FollowHub::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_a = Arc::clone(&seen);
        let id = hub.subscribe(
            "chat-a",
            Arc::new(move |e| seen_a.lock().push((e.chat_id.clone(), e.seq))),
            Arc::new(|| {}),
        );
        let other = Arc::new(AtomicUsize::new(0));
        let other_count = Arc::clone(&other);
        let other_id = hub.subscribe(
            "chat-b",
            Arc::new(move |_| {
                other_count.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(|| {}),
        );
        for seq in 1..=3 {
            hub.publish(&env("chat-a", seq));
            hub.publish(&env("chat-b", seq));
        }
        assert_eq!(
            *seen.lock(),
            vec![
                ("chat-a".to_string(), 1),
                ("chat-a".to_string(), 2),
                ("chat-a".to_string(), 3)
            ]
        );
        assert_eq!(other.load(Ordering::SeqCst), 3);
        assert_eq!(hub.subscriber_count("chat-a"), 1);
        hub.unsubscribe(id);
        hub.unsubscribe(other_id);
        hub.publish(&env("chat-a", 4));
        assert_eq!(seen.lock().len(), 3);
        assert_eq!(hub.subscriber_count("chat-a"), 0);
        assert_eq!(hub.subscriber_count("chat-b"), 0);
    }

    #[test]
    fn a_lagged_mark_is_consumed_once_by_the_next_subscribe() {
        let hub = FollowHub::new();
        assert!(!hub.take_lagged("chat-a"));
        hub.mark_lagged("chat-a");
        assert!(hub.take_lagged("chat-a"));
        assert!(!hub.take_lagged("chat-a"));
        hub.mark_lagged("chat-b");
        assert!(!hub.take_lagged("chat-a"));
        assert!(hub.take_lagged("chat-b"));
    }

    #[test]
    fn the_event_log_merges_deltas_and_numbers_in_order() {
        use crate::agent::session::EventLog;
        let (tx, rx) = std::sync::mpsc::channel();
        let log = EventLog::new(
            "chat-a".into(),
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
            &crate::features::scope::Spawner::detached(),
        )
        .unwrap();
        log.push(AgentEvent::TextDelta {
            message_id: "m1".into(),
            block_index: 0,
            text: "a".into(),
        });
        log.push(AgentEvent::TextDelta {
            message_id: "m1".into(),
            block_index: 0,
            text: "b".into(),
        });
        log.push(AgentEvent::Notice {
            text: "n".into(),
            lasting: false,
        });
        let first = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        let second = rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        assert_eq!(first.seq, 1);
        assert_eq!(second.seq, 2);
        match first.event {
            AgentEvent::TextDelta { text, .. } => assert_eq!(text, "ab"),
            other => panic!("expected merged delta, got {other:?}"),
        }
        let (events, gap) = log.snapshot_with_gap(0);
        assert!(!gap);
        assert_eq!(events.len(), 2);
        assert_eq!((events[0].seq, events[1].seq), (1, 2));
        let (events, gap) = log.snapshot_with_gap(1);
        assert!(!gap);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].seq, 2);
        let (events, gap) = log.snapshot_with_gap(2);
        assert!(!gap && events.is_empty());
        let (_, gap) = log.snapshot_with_gap(3);
        assert!(gap, "a follower ahead of the host needs a resync");
        log.close();
    }

    #[test]
    fn a_trimmed_ring_answers_resync_on_the_next_subscribe() {
        use crate::agent::session::{EventLog, RING_CAP};
        let (tx, rx) = std::sync::mpsc::channel();
        let log = EventLog::new(
            "chat-b".into(),
            Arc::new(move |e| {
                let _ = tx.send(e);
            }),
            &crate::features::scope::Spawner::detached(),
        )
        .unwrap();
        let total = RING_CAP + 2;
        for i in 0..total {
            log.push(AgentEvent::Notice {
                text: format!("{i}"),
                lasting: false,
            });
        }
        // wait until the pump has moved every event into the ring
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut delivered = 0;
        loop {
            delivered += rx.try_iter().count();
            if delivered == total {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "pump did not drain (delivered {delivered})"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (events, gap) = log.snapshot_with_gap(1);
        assert!(gap, "seq 2 was trimmed from the ring");
        assert_eq!(events.first().unwrap().seq, 3);
        assert_eq!(events.last().unwrap().seq, total as u64);
        assert_eq!(events.len(), RING_CAP);
        assert!(!log.snapshot_with_gap(total as u64).1);
        log.close();
    }

    #[test]
    fn the_follow_queue_is_bounded_and_releases_on_write() {
        let queue = FollowQueue::default();
        for _ in 0..FOLLOW_QUEUE_CAP {
            assert!(queue.try_push());
        }
        assert!(!queue.try_push(), "the queue refuses past its cap");
        assert_eq!(queue.pending(), FOLLOW_QUEUE_CAP as u64);
        queue.done();
        assert_eq!(queue.pending(), FOLLOW_QUEUE_CAP as u64 - 1);
        assert!(queue.try_push());
        assert!(!queue.try_push());
        for _ in 0..FOLLOW_QUEUE_CAP + 1 {
            queue.done();
        }
        assert_eq!(queue.pending(), 0);
        queue.done();
        assert_eq!(queue.pending(), 0, "a stray done never underflows");
    }
}
