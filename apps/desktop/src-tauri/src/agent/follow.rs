//! Live follow ([`SPECs/server-mode-spec.md`](https://example.invalid) §4.4): the one event fan-out
//! from the session pump to control followers. The session sink stays the single ordered source
//! (the [`super::session::EventLog`] pump merges consecutive text deltas and numbers `seq`); the
//! hub only clones each envelope to the subscribers of that chat. A slow follower is bounded by
//! [`FollowQueue`] and told once that it has to read the note again.

use super::events::AgentEventEnvelope;
use super::session::Sink;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// The per-subscription bounded queue cap (events not yet written to the connection).
pub const FOLLOW_QUEUE_CAP: usize = 256;

/// One follower's bounded in-flight count: the server sink pushes an event only while the
/// connection has fewer than [`FOLLOW_QUEUE_CAP`] events waiting to be written. A full queue
/// drops the subscription and tells the connection, so the pump thread never blocks.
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
    /// The last seq published of each chat: one that does not go up is a new log's.
    last_seq: HashMap<String, u64>,
}

struct Follower {
    chat_id: String,
    sink: Sink,
    over: StreamOver,
}

/// Why a follower subscribes again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Over {
    /// What follows is not the stream it has been reading. One that has read nothing yet goes on.
    Replaced,
    /// The stream goes on, but what its snapshot said of the chat does not hold any more.
    SnapshotOld,
}

pub type StreamOver = Arc<dyn Fn(Over) + Send + Sync>;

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

    /// Add a subscriber for `chat_id`; returns its subscription handle. `over` is called
    /// when it has to subscribe again ([`Self::restart`], [`Self::refresh`]).
    pub fn subscribe(&self, chat_id: &str, sink: Sink, over: StreamOver) -> u64 {
        let mut g = self.inner.lock();
        g.next = g.next.wrapping_add(1).max(1);
        let id = g.next;
        g.subs.insert(
            id,
            Follower {
                chat_id: chat_id.to_string(),
                sink,
                over,
            },
        );
        id
    }

    /// The chat's stream ended for its followers: it got a new log, or it left this host. Each is
    /// told, so it reads the note and subscribes again.
    pub fn restart(&self, chat_id: &str) {
        self.inner.lock().last_seq.remove(chat_id);
        self.tell(chat_id, Over::Replaced);
    }

    /// What the snapshots of this chat say beside its events (what its model reads) has changed.
    pub fn refresh(&self, chat_id: &str) {
        self.tell(chat_id, Over::SnapshotOld);
    }

    fn tell(&self, chat_id: &str, why: Over) {
        let told: Vec<_> = {
            let g = self.inner.lock();
            let of_chat = g.subs.values().filter(|f| f.chat_id == chat_id);
            of_chat.map(|f| Arc::clone(&f.over)).collect()
        };
        for over in told {
            over(why);
        }
    }

    /// The chats somebody follows now.
    pub fn followed(&self) -> std::collections::BTreeSet<String> {
        let g = self.inner.lock();
        g.subs.values().map(|f| f.chat_id.clone()).collect()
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
            Arc::new(|_| {}),
        );
        let other = Arc::new(AtomicUsize::new(0));
        let other_count = Arc::clone(&other);
        let other_id = hub.subscribe(
            "chat-b",
            Arc::new(move |_| {
                other_count.fetch_add(1, Ordering::SeqCst);
            }),
            Arc::new(|_| {}),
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
    fn the_event_log_merges_deltas_and_numbers_in_order() {
        use crate::agent::session::HeldLog;
        let delta = |text: &str| AgentEvent::TextDelta {
            message_id: "m1".into(),
            block_index: 0,
            text: text.into(),
        };
        let notice = |text: &str| AgentEvent::Notice {
            text: text.into(),
            lasting: false,
        };
        // only deltas that wait together are merged: the pump is held while they are pushed
        let held = HeldLog::new("chat-a", notice("first"));
        let log = &held.log;
        log.push(delta("a"));
        log.push(delta("b"));
        log.push(notice("n"));
        held.release();
        let sent = [held.next(), held.next(), held.next()];
        assert_eq!(sent.each_ref().map(|e| e.seq), [1, 2, 3]);
        match &sent[1].event {
            AgentEvent::TextDelta { text, .. } => assert_eq!(text, "ab"),
            other => panic!("expected merged delta, got {other:?}"),
        }
        let after = |seq: u64| {
            let (events, gap) = log.snapshot_with_gap(seq);
            (events.iter().map(|e| e.seq).collect::<Vec<_>>(), gap)
        };
        assert_eq!(after(0), (vec![1, 2, 3], false));
        assert_eq!(after(2), (vec![3], false));
        assert_eq!(after(3), (vec![], false));
        assert!(after(4).1, "a follower ahead of the host needs a resync");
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
