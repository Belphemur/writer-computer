//! The gateway over the host's one agent, on a real host started as `writer serve` starts it: the
//! feature itself is switched on and off (with no homeserver set it never reaches a network), and a
//! room is a sink that keeps what it hears.

use super::core::agent::{AgentNotification, AgentPort, AgentSink, SendFailure};
use super::host_agent::HostAgent;
use crate::features::host::Host;
use crate::features::lifecycle;
use crate::serve::agent_host_tests::{agent_host, AgentHost};
use crate::serve::feature_tests::wait_for;
use parking_lot::Mutex;
use std::sync::Arc;

/// The agent seam of the running gateway.
fn gateway(h: &AgentHost) -> Arc<HostAgent> {
    let runtime = super::runtime(&h.served.host).expect("the gateway is on");
    let agent = runtime.inner.lock().host_agent.clone();
    agent.unwrap()
}

fn room() -> (AgentSink, Arc<Mutex<Vec<AgentNotification>>>) {
    let heard = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&heard);
    (Arc::new(move |n| into.lock().push(n)), heard)
}

/// One store for the feature and the gateway, whatever is switched: turning the gateway off ends
/// the chats with a room, their notes whole, and no other.
#[test]
fn a_gateway_that_stops_and_starts_leaves_the_other_chats_of_the_host_alone() {
    let Some(h) = agent_host() else { return };
    let features = h.served.host.features().unwrap();
    let store = || crate::features::agent_sessions(&features).unwrap();
    let first = store();
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    assert!(Arc::ptr_eq(agent.running().unwrap().sessions(), &first));

    let (plain, with_room) = (h.chat(), h.chat());
    let (sink, heard) = room();
    agent.open(with_room.clone(), sink);
    agent
        .send(&with_room.chat_id, "[fake:slow] the one with a room")
        .unwrap();
    let reply = "FAKE-CLAUDE-REPLY: the one with a room";
    wait_for("the room hears its chat", || {
        heard
            .lock()
            .iter()
            .any(|n| matches!(n, AgentNotification::Text { text } if text.contains(reply)))
    });
    // the last to start, so its turn runs when the gateway goes
    h.send(&plain, "[fake:slow] the plain one");
    let session = |id: &str| first.by_chat(id).filter(|s| !s.is_terminal());
    let running = session(&plain.chat_id).unwrap();
    wait_for("its turn runs", || running.is_working());

    h.served.switch("gateway", false);
    assert!(!lifecycle::is_started(&features, "gateway"));
    assert!(session(&with_room.chat_id).is_none(), "it ended");
    assert!(
        h.note(&with_room).contains(reply),
        "its note was written before it went"
    );
    assert!(session(&plain.chat_id).is_some(), "the other goes on");
    h.written(&plain, "FAKE-CLAUDE-REPLY: the plain one");
    h.send(&plain, "with the gateway off");
    // (the fake never connects to Writer's tools, so its second message carries the note about it)
    wait_for("the second turn is over", || {
        h.note(&plain).matches("## assistant").count() == 2
    });

    h.served.switch("gateway", true);
    assert!(Arc::ptr_eq(&store(), &first), "the store was never rebuilt");
    let again = gateway(&h);
    assert!(!Arc::ptr_eq(&again, &agent));
    assert!(!again.is_open(&plain.chat_id));
    assert!(session(&plain.chat_id).is_some());
    let (sink, _heard) = room();
    again.open(with_room.clone(), sink);
    again.send(&with_room.chat_id, "back again").unwrap();
    h.written(&with_room, "FAKE-CLAUDE-REPLY: back again");
}

/// With the agent switched off a room hears the line it always had for that; switched on again,
/// the gateway finds the new store without a restart of its own.
#[test]
fn a_room_hears_that_the_agent_is_off_and_goes_on_when_it_is_back() {
    let Some(h) = agent_host() else { return };
    h.served.switch("gateway", true);
    let agent = gateway(&h);
    let chat = h.chat();
    let (sink, _heard) = room();
    agent.open(chat.clone(), sink);
    h.served.switch("agent", false);
    let why = agent.send(&chat.chat_id, "hello").unwrap_err();
    assert_eq!(SendFailure::of(&why), SendFailure::AgentOff, "{why}");
    assert!(agent.turn_state(&chat.chat_id) == Default::default());
    h.served.switch("agent", true);
    agent.send(&chat.chat_id, "hello again").unwrap();
    h.written(&chat, "FAKE-CLAUDE-REPLY: hello again");
}
