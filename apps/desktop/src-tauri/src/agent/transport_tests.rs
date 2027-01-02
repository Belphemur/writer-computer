//! The `Session` state machine against a fake in-memory [`Transport`]: no process, no pipes, no
//! `claude`. It proves the seam of spec `SPECs/opencode-backend-spec.md` section 5: send, steer,
//! queue, unqueue with its answer, interrupt, permission, question and the end of the connection
//! are decided by the `Session` from what the transport says, and the words of a failure are the
//! transport's. The fake follows the real contract (generation-tagged inbound messages, one
//! channel, a final `Ended`); the real transport is tested against the fake `claude` in
//! `runner_tests.rs`.

use super::events::*;
use super::files::Outgoing;
use super::permission_update::updated_permissions;
use super::runner::Session;
use super::session::{AgentSessions, Sink, Timing};
use super::transport::{
    Close, Delivery, Ended, Inbound, LaunchConfig, LiveChange, Mapped, Message, ModelChange,
    Outbound, PermissionReply, Phrases, Receipt, SpawnError, StartRequest, Transport,
    TransportInit, Unanswered,
};
use parking_lot::Mutex;
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

static FAKE_PHRASES: Phrases = Phrases {
    not_found: "fake: not found",
    exited_idle: "fake: ended while idle",
    connection_lost: "fake: connection lost",
    ended_in_turn: "fake: ended in the turn",
    keeps_exiting: "fake: keeps ending",
    no_answer: "fake: no answer",
};

/// What the `Session` asked of the transport.
#[derive(Debug, Clone, PartialEq)]
enum Call {
    Start {
        resume: bool,
        session: String,
    },
    Send {
        text: String,
        delivery: String,
    },
    Unqueue(String),
    Discard(String),
    Interrupt,
    Permission {
        id: String,
        allow: bool,
        text: String,
    },
    Question {
        id: String,
        answered: bool,
    },
    Model(Option<String>),
    Mode(AgentPermissionMode),
    Close(Close),
}

struct Fake {
    calls: Mutex<Vec<Call>>,
    inbound: Sender<Inbound>,
    gen: AtomicU64,
    /// What `unqueue` answers.
    unqueue: Mutex<Result<bool, Unanswered>>,
    /// Whether `answer_question` knows the question.
    knows_question: Mutex<bool>,
    /// What `set_model` answers.
    model: Mutex<LiveChange>,
    /// The chat the fake serves, to check the locking contract of the trait.
    session: Mutex<Weak<Session>>,
    /// Makes the next `start` announce itself (first channel) and wait to be released (second).
    hold_start: Mutex<Option<(Sender<()>, Receiver<()>)>>,
    /// Makes the next `start` fail.
    fail_start: Mutex<Option<SpawnError>>,
    /// A connection exists (`start` returned `Ok`): `close` has something to signal.
    up: AtomicBool,
    /// What `holds_own_process` answers (`false`: a chat on a shared server, like OpenCode's).
    own_process: bool,
    /// The process exits the next time this chat's place is counted.
    exit_when_counted: AtomicBool,
    /// Each start's denied tools, in order.
    denied: Mutex<Vec<Vec<String>>>,
}

impl Fake {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().clone()
    }

    fn count(&self, pred: impl Fn(&Call) -> bool) -> usize {
        self.calls.lock().iter().filter(|c| pred(c)).count()
    }

    /// The backend says something, in the generation of the last start.
    fn say(&self, message: Message) {
        let gen = self.gen.load(Ordering::SeqCst);
        self.inbound.send(Inbound { gen, message }).unwrap();
    }

    fn events(&self, events: Vec<AgentEvent>) {
        self.say(Message::Mapped(Mapped {
            events,
            ..Mapped::default()
        }));
    }

    fn taken(&self, receipt: &str) {
        self.say(Message::Mapped(Mapped {
            taken: Some(receipt.into()),
            ..Mapped::default()
        }));
    }

    fn ended(&self, code: i32) {
        self.say(Message::Ended(Ended {
            code: Some(code),
            signal: None,
            session_unknown: false,
        }));
    }

    fn record(&self, call: Call) {
        self.calls.lock().push(call);
    }

    /// `start` and `unqueue` may block, so the `Session` must call them without its lock.
    fn assert_session_unlocked(&self, method: &str) {
        if let Some(s) = self.session.lock().upgrade() {
            assert!(!s.lock_is_held(), "{method} was called with the lock held");
        }
    }
}

impl Transport for Fake {
    fn phrases(&self) -> &'static Phrases {
        &FAKE_PHRASES
    }

    fn start(&self, req: &StartRequest<'_>) -> Result<(), SpawnError> {
        self.assert_session_unlocked("start");
        self.gen.store(req.gen, Ordering::SeqCst);
        self.up.store(false, Ordering::SeqCst);
        self.record(Call::Start {
            resume: req.resume,
            session: req.session_id.into(),
        });
        self.denied
            .lock()
            .push(req.launch.settings.disallowed_tools.clone());
        let hold = self.hold_start.lock().take();
        if let Some((entered, release)) = hold {
            entered.send(()).unwrap();
            release.recv().unwrap();
        }
        if let Some(e) = self.fail_start.lock().take() {
            return Err(e);
        }
        self.up.store(true, Ordering::SeqCst);
        Ok(())
    }

    fn send(&self, msg: &Outbound<'_>) -> Receipt {
        let (delivery, id) = match msg.delivery {
            Delivery::Start { .. } => ("start".to_string(), String::new()),
            Delivery::Steer { receipt } => ("steer".to_string(), receipt.to_string()),
            Delivery::Queued { receipt } => ("queued".to_string(), receipt.to_string()),
        };
        self.record(Call::Send {
            text: msg.text.into(),
            delivery,
        });
        Receipt {
            message_id: id.clone(),
            backend_id: id,
        }
    }

    fn unqueue(&self, receipt: &str, _wait: Duration) -> Result<bool, Unanswered> {
        self.assert_session_unlocked("unqueue");
        self.record(Call::Unqueue(receipt.into()));
        let answer = self.unqueue.lock().clone();
        if answer == Ok(true) {
            // the contract: a confirmation is also said in order with the rest
            self.say(Message::Unqueued {
                receipt: receipt.into(),
            });
        }
        answer
    }

    fn discard(&self, receipt: &str) {
        self.record(Call::Discard(receipt.into()));
    }

    fn interrupt(&self) {
        self.record(Call::Interrupt);
    }

    fn answer_permission(&self, request_id: &str, reply: PermissionReply<'_>) {
        let (allow, text) = match reply {
            PermissionReply::Allow {
                persist,
                suggestions,
                ..
            } => (
                true,
                format!(
                    "{} updates",
                    updated_permissions(suggestions, persist, None).len()
                ),
            ),
            PermissionReply::Deny { message } => (false, message.to_string()),
        };
        self.record(Call::Permission {
            id: request_id.into(),
            allow,
            text,
        });
    }

    fn answer_question(&self, request_id: &str, answers: Option<&[QuestionAnswer]>) -> bool {
        let known = *self.knows_question.lock();
        if known {
            self.record(Call::Question {
                id: request_id.into(),
                answered: answers.is_some(),
            });
        }
        known
    }

    fn set_model(&self, change: &ModelChange) -> LiveChange {
        self.record(Call::Model(change.model.clone()));
        *self.model.lock()
    }

    fn set_permission_mode(&self, mode: AgentPermissionMode) {
        self.record(Call::Mode(mode));
    }

    fn close(&self, how: Close) {
        // like a real connection: nothing to signal before `start` returned
        if self.up.load(Ordering::SeqCst) {
            self.record(Call::Close(how));
        }
    }

    fn holds_own_process(&self) -> bool {
        if self.exit_when_counted.swap(false, Ordering::SeqCst) {
            let session = self.session.lock().upgrade().unwrap();
            self.ended(143);
            wait_for("the counted process is gone", || !session.is_live());
        }
        self.own_process
    }
}

struct Rig {
    _dir: tempfile::TempDir,
    _sessions: AgentSessions,
    session: Arc<Session>,
    fake: Arc<Fake>,
    _rx: Receiver<AgentEventEnvelope>,
}

fn timing() -> Timing {
    Timing {
        cancel_grace: Duration::from_millis(500),
        close_grace: Duration::from_secs(60),
        term_to_kill: Duration::from_secs(60),
        idle_after: Duration::from_secs(1800),
        reaper_every: Duration::from_secs(60),
        config_debounce: Duration::from_millis(150),
        mcp_backoff: [Duration::from_millis(200); 3],
        mcp_probe_timeout: Duration::from_secs(5),
        steer_ack: Duration::from_millis(400),
        unqueue_ack: Duration::from_millis(1500),
        route_grace: Duration::from_secs(300),
        hook_answer_wait: Duration::from_secs(10),
        turn_started_limit: Duration::from_secs(10),
    }
}

const CHAT: &str = "11111111-1111-4111-8111-111111111111";

fn settings() -> AgentSettings {
    AgentSettings {
        binary_path: None,
        model: None,
        effort: None,
        permission_mode: AgentPermissionMode::Manual,
        allowed_tools: vec![],
        disallowed_tools: vec![],
        orchestrate: false,
        show_thinking: false,
        auto_reload: true,
        memory: AgentMemory::Default,
        tier_models: Default::default(),
    }
}

fn launch_config(model: Option<&str>, effort: Option<Effort>) -> LaunchConfig {
    let mut settings = settings();
    settings.model = model.map(str::to_string);
    settings.effort = effort;
    LaunchConfig {
        program: None,
        cli_version: None,
        system_prompt: None,
        routes: Default::default(),
        add_dirs: Vec::new(),
        agents: None,
        cli_dir: None,
        memory_dir: None,
        mcp: None,
        skills: Vec::new(),
        user_skills: None,
        denied_skills: Vec::new(),
        mcp_servers: None,
        shell_gate: None,
        origin: crate::agent::session::SessionOrigin::Desktop,
        settings,
        restart_on_config_change: false,
        hook_answer_wait: Duration::from_secs(10),
        injected_env: Vec::new(),
    }
}

impl Rig {
    fn new() -> Rig {
        Self::with_backend(super::backend::claude_shared(), CHAT)
    }

    /// A rig on another backend, whose own session id is `session_id`.
    fn with_backend(backend: Arc<super::backend::Backend>, session_id: &str) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let sessions = AgentSessions::with_timing(timing());
        let (tx, rx) = channel();
        let tx = Mutex::new(tx);
        let sink: Sink = Arc::new(move |e| {
            let _ = tx.lock().send(e);
        });
        let (session, fake) = open_fake(
            &sessions,
            backend,
            FakeChat {
                label: "w",
                chat_id: CHAT,
                session_id,
            },
            &root,
            sink,
            true,
        );
        Rig {
            _dir: dir,
            _sessions: sessions,
            session,
            fake,
            _rx: rx,
        }
    }

    fn send(&self, text: &str) {
        self.session.send(Outgoing::text(text)).unwrap();
    }

    /// The chat's state and events, polled until `pred` holds.
    fn until(
        &self,
        what: &str,
        pred: impl Fn(AgentSessionState, &[AgentEvent]) -> bool,
    ) -> Vec<AgentEvent> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let (state, envelopes) = self.session.snapshot(0);
            let events: Vec<AgentEvent> = envelopes.into_iter().map(|e| e.event).collect();
            if pred(state, &events) {
                return events;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {state:?} {events:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn idle(&self) {
        self.until("idle", |s, _| s == AgentSessionState::Idle);
    }
}

/// The string identity of a chat opened on a [`Fake`] connection.
struct FakeChat<'a> {
    label: &'a str,
    chat_id: &'a str,
    session_id: &'a str,
}

/// A chat of window `w` on a [`Fake`] connection; `own_process`: what `holds_own_process` says.
fn open_fake(
    sessions: &AgentSessions,
    backend: Arc<super::backend::Backend>,
    chat: FakeChat<'_>,
    root: &std::path::Path,
    sink: Sink,
    own_process: bool,
) -> (Arc<Session>, Arc<Fake>) {
    let FakeChat {
        label,
        chat_id,
        session_id,
    } = chat;
    let slot: Arc<Mutex<Option<Arc<Fake>>>> = Arc::default();
    let keep = Arc::clone(&slot);
    let session = sessions
        .open_on_backend(
            backend,
            chat_id,
            label,
            root,
            session_id,
            sink,
            settings(),
            move |init: TransportInit| {
                let fake = Arc::new(Fake {
                    calls: Mutex::new(Vec::new()),
                    inbound: init.inbound,
                    gen: AtomicU64::new(0),
                    unqueue: Mutex::new(Ok(true)),
                    knows_question: Mutex::new(true),
                    model: Mutex::new(LiveChange::Applied),
                    session: Mutex::new(Weak::new()),
                    hold_start: Mutex::new(None),
                    fail_start: Mutex::new(None),
                    up: AtomicBool::new(false),
                    own_process,
                    exit_when_counted: AtomicBool::new(false),
                    denied: Mutex::default(),
                });
                *keep.lock() = Some(Arc::clone(&fake));
                Ok(fake as Arc<dyn Transport>)
            },
        )
        .unwrap();
    let fake = slot.lock().take().unwrap();
    *fake.session.lock() = Arc::downgrade(&session);
    (session, fake)
}

/// A session on the fake transport for another module's test (no process starts).
pub(crate) fn open_test_session(
    sessions: &AgentSessions,
    label: &str,
    chat_id: &str,
    root: &std::path::Path,
    sink: Sink,
) -> Arc<Session> {
    let (session, _fake) = open_fake(
        sessions,
        super::backend::claude_shared(),
        FakeChat {
            label,
            chat_id,
            session_id: chat_id,
        },
        root,
        sink,
        true,
    );
    session
}

fn started() -> AgentEvent {
    AgentEvent::SessionStarted {
        session_id: CHAT.into(),
        model: Some("m".into()),
        cwd: "/v".into(),
        permission_mode: None,
        tools: vec![],
        slash_commands: vec![],
        skills: vec![],
        mcp_servers: vec![],
        cli_version: None,
    }
}

fn finished(reason: TurnFinishReason) -> AgentEvent {
    AgentEvent::TurnFinished {
        reason,
        duration_ms: 1,
        api_duration_ms: None,
        num_turns: Some(1),
        is_error: reason == TurnFinishReason::Error,
        result: None,
        session_id: Some(CHAT.into()),
        errors: vec![],
        turn_id: None,
    }
}

fn text(t: &str) -> AgentEvent {
    AgentEvent::Text {
        message_id: "m1".into(),
        block_index: 0,
        text: t.into(),
    }
}

fn permission(id: &str) -> AgentEvent {
    AgentEvent::PermissionRequest {
        request_id: id.into(),
        tool_call_id: Some("call1".into()),
        tool: "any".into(),
        display_name: None,
        input: json!({"x": 1}),
        description: None,
        decision_reason: None,
        suggestions: vec![
            json!({"type":"addRules","behavior":"allow","rules":[{"toolName":"any","ruleContent":"x"}]}),
        ],
        by: None,
        foreign: false,
    }
}

fn question(id: &str) -> AgentEvent {
    AgentEvent::QuestionRequest {
        request_id: id.into(),
        tool_call_id: Some("call2".into()),
        questions: vec![Question {
            question: "Which?".into(),
            header: "Pick".into(),
            multi_select: false,
            options: vec![QuestionOption {
                label: "A".into(),
                description: String::new(),
                preview: None,
            }],
        }],
        by: None,
    }
}

fn send_call(text: &str, delivery: &str) -> Call {
    Call::Send {
        text: text.into(),
        delivery: delivery.into(),
    }
}

#[test]
fn a_send_starts_the_transport_hands_the_message_over_and_the_turn_ends_idle() {
    let r = Rig::new();
    r.send("hello");
    assert_eq!(
        r.fake.calls(),
        vec![
            Call::Start {
                resume: false,
                session: CHAT.into()
            },
            send_call("hello", "start"),
        ]
    );
    // the first event of the backend says it is working
    assert_eq!(r.session.state(), AgentSessionState::Starting);
    r.fake.events(vec![started(), text("hi")]);
    r.fake.events(vec![finished(TurnFinishReason::Completed)]);
    let events = r.until("the turn's end", |s, _| s == AgentSessionState::Idle);
    assert!(events.contains(&text("hi")));
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::TurnFinished { .. })));
}

#[test]
fn a_message_sent_during_a_turn_waits_in_the_queue_and_goes_when_the_turn_ends() {
    let r = Rig::new();
    r.send("one");
    r.send("two");
    assert_eq!(r.fake.count(|c| matches!(c, Call::Send { .. })), 1);
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| matches!(c, Call::Send { .. })) < 2 {
        assert!(Instant::now() < deadline, "the queued message never went");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(r.fake.calls().last(), Some(&send_call("two", "start")));
}

#[test]
fn a_steer_goes_at_once_and_the_backend_taking_it_settles_it() {
    let r = Rig::new();
    r.send("work");
    r.session
        .steer(
            Outgoing::text("change course"),
            "22222222-2222-4222-8222-222222222222",
        )
        .unwrap();
    assert_eq!(
        r.fake.calls().last(),
        Some(&send_call("change course", "steer"))
    );
    r.fake.taken("22222222-2222-4222-8222-222222222222");
    // past the receipt time: nothing is reported undelivered
    std::thread::sleep(timing().steer_ack * 2);
    let (_, envelopes) = r.session.snapshot(0);
    assert!(!envelopes
        .iter()
        .any(|e| matches!(e.event, AgentEvent::SteerUndelivered { .. })));
}

#[test]
fn a_steer_the_backend_never_takes_is_reported_undelivered() {
    let r = Rig::new();
    r.send("work");
    let id = "22222222-2222-4222-8222-222222222222";
    r.session
        .steer(Outgoing::text("change course"), id)
        .unwrap();
    let events = r.until("the report", |_, ev| {
        ev.iter()
            .any(|e| matches!(e, AgentEvent::SteerUndelivered { .. }))
    });
    assert!(events.contains(&AgentEvent::SteerUndelivered {
        message_id: id.into()
    }));
}

/// The receipt time runs out while the process is being replaced: the message waits for the exit,
/// which sends it to the new process, instead of being given up in between.
#[test]
fn a_receipt_overdue_during_a_restart_is_left_to_the_new_process() {
    let r = Rig::new();
    r.send("work");
    r.session
        .steer(
            Outgoing::text("change course"),
            "22222222-2222-4222-8222-222222222222",
        )
        .unwrap();
    r.session
        .rebind("55555555-5555-4555-8555-555555555555".into());
    assert_eq!(terminated(&r.fake), 1);
    std::thread::sleep(timing().steer_ack * 2);
    r.fake.ended(143);
    let events = r.until("the new process", |_, _| sent(&r.fake).len() == 3);
    assert_eq!(sent(&r.fake), ["work", "change course", "change course"]);
    assert!(!events
        .iter()
        .any(|e| matches!(e, AgentEvent::SteerUndelivered { .. })));
}

#[test]
fn a_queued_message_is_received_when_the_backend_takes_it() {
    let r = Rig::new();
    r.send("work");
    let id = "33333333-3333-4333-8333-333333333333";
    r.session
        .queue_line(Outgoing::text("also this"), id)
        .unwrap();
    assert_eq!(
        r.fake.calls().last(),
        Some(&send_call("also this", "queued"))
    );
    r.fake.taken(id);
    r.until("the receipt", |_, ev| {
        ev.contains(&AgentEvent::MessageReceived {
            message_id: id.into(),
        })
    });
}

#[test]
fn unqueueing_waits_for_the_backends_answer_and_never_invents_one() {
    let r = Rig::new();
    r.send("work");
    let id = "33333333-3333-4333-8333-333333333333";
    r.session
        .queue_line(Outgoing::text("also this"), id)
        .unwrap();
    // the backend took it first: not cancelled, still tracked
    *r.fake.unqueue.lock() = Ok(false);
    assert!(!r.session.unqueue(id).unwrap());
    // no answer: an error in the transport's words, the line stays tracked
    *r.fake.unqueue.lock() = Err(Unanswered);
    match r.session.unqueue(id) {
        Err(SpawnError::Invalid(m)) => assert_eq!(m, "fake: no answer"),
        other => panic!("{other:?}"),
    }
    // the backend confirms: gone, and the turn no longer waits for it
    *r.fake.unqueue.lock() = Ok(true);
    assert!(r.session.unqueue(id).unwrap());
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    r.idle();
    assert_eq!(r.fake.count(|c| matches!(c, Call::Unqueue(_))), 3);
}

#[test]
fn an_interrupt_asks_the_transport_and_the_interrupted_turn_ends_idle() {
    let r = Rig::new();
    r.send("long work");
    r.fake.events(vec![started()]);
    r.session.cancel();
    assert_eq!(r.fake.count(|c| *c == Call::Interrupt), 1);
    assert_eq!(r.session.state(), AgentSessionState::Cancelling);
    r.fake.events(vec![finished(TurnFinishReason::Interrupted)]);
    r.idle();
    // the backend ended it: the watchdog finds nothing to kill, even past its grace
    std::thread::sleep(timing().cancel_grace * 2);
    assert_eq!(r.fake.count(|c| matches!(c, Call::Close(_))), 0);
}

#[test]
fn an_interrupt_the_backend_ignores_is_escalated_to_a_kill_after_the_grace() {
    let r = Rig::new();
    r.send("long work");
    r.fake.events(vec![started()]);
    r.until("init seen", |s, _| s == AgentSessionState::Running);
    r.session.cancel();
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| *c == Call::Close(Close::Kill)) < 1 {
        assert!(Instant::now() < deadline, "the watchdog never killed it");
        std::thread::sleep(Duration::from_millis(10));
    }
    r.fake.ended(137);
    let events = r.until("the end of the process", |_, ev| {
        ev.iter()
            .any(|e| matches!(e, AgentEvent::SessionEnded { .. }))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionEnded {
            reason: SessionEndReason::Killed,
            ..
        }
    )));
    assert_eq!(r.session.state(), AgentSessionState::Idle);
}

#[test]
fn a_stop_that_lands_during_a_slow_start_is_applied_when_start_returns() {
    let r = Rig::new();
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel();
    *r.fake.hold_start.lock() = Some((entered_tx, release_rx));
    let session = Arc::clone(&r.session);
    let sending = std::thread::spawn(move || session.send(Outgoing::text("work")));
    entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
    // the connection does not exist yet: the stop has nothing to signal
    r.session.shutdown();
    assert_eq!(r.fake.count(|c| matches!(c, Call::Close(_))), 0);
    release_tx.send(()).unwrap();
    sending.join().unwrap().unwrap();
    assert_eq!(
        r.fake
            .calls()
            .iter()
            .filter(|c| matches!(c, Call::Close(Close::Kill)))
            .count(),
        1
    );
    // the connection ends, and the chat ends with it
    r.fake.ended(137);
    let events = r.until("the end", |s, _| s == AgentSessionState::Ended);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionEnded {
            reason: SessionEndReason::VaultSwitched,
            ..
        }
    )));
}

#[test]
fn a_start_that_fails_to_run_the_program_is_an_error_and_nothing_is_sent() {
    let r = Rig::new();
    *r.fake.fail_start.lock() = Some(SpawnError::Failed {
        kind: AgentErrorKind::SpawnFailed,
        message: "fake: permission denied".into(),
        retryable: true,
    });
    r.send("work");
    let events = r.until("the error", |s, _| s == AgentSessionState::Error);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::Error { kind: AgentErrorKind::SpawnFailed, message, retryable: true }
            if message == "fake: permission denied"
    )));
    assert_eq!(r.fake.count(|c| matches!(c, Call::Send { .. })), 0);
}

#[test]
fn a_confirmed_unqueue_ordered_before_the_turns_end_does_not_hold_the_turn() {
    let r = Rig::new();
    r.send("work");
    let id = "33333333-3333-4333-8333-333333333333";
    r.session
        .queue_line(Outgoing::text("also this"), id)
        .unwrap();
    r.fake.events(vec![started()]);
    // the order the real transport guarantees: the confirmation, then the result right behind it
    assert!(r.session.unqueue(id).unwrap());
    r.fake.events(vec![finished(TurnFinishReason::Completed)]);
    r.idle();
}

#[test]
fn a_permission_is_answered_through_the_transport() {
    let r = Rig::new();
    r.send("work");
    r.fake.events(vec![started(), permission("p1")]);
    r.until("the card", |s, _| {
        s == AgentSessionState::AwaitingPermission
    });
    r.session
        .permission(
            "p1",
            PermissionDecision::Allow,
            Some(PermissionPersist::Project),
            None,
            None,
        )
        .unwrap();
    assert_eq!(
        r.fake.calls().last(),
        Some(&Call::Permission {
            id: "p1".into(),
            allow: true,
            text: "1 updates".into()
        })
    );
    assert_eq!(r.session.state(), AgentSessionState::Running);
    // a deny carries the user's reason, else the default words
    r.fake.events(vec![permission("p2")]);
    r.until("the second card", |s, _| {
        s == AgentSessionState::AwaitingPermission
    });
    r.session
        .permission(
            "p2",
            PermissionDecision::Deny,
            None,
            None,
            Some("  not now ".into()),
        )
        .unwrap();
    assert_eq!(
        r.fake.calls().last(),
        Some(&Call::Permission {
            id: "p2".into(),
            allow: false,
            text: "not now".into()
        })
    );
    assert!(r
        .session
        .permission("p2", PermissionDecision::Allow, None, None, None)
        .is_err());
}

#[test]
fn a_question_is_answered_through_the_transport_and_an_unknown_one_is_refused() {
    let r = Rig::new();
    r.send("work");
    r.fake.events(vec![started(), question("q1")]);
    r.until("the card", |s, _| {
        s == AgentSessionState::AwaitingPermission
    });
    // the transport does not know it: the card stays open
    *r.fake.knows_question.lock() = false;
    assert!(r.session.answer_question("q1", None).is_err());
    *r.fake.knows_question.lock() = true;
    r.session
        .answer_question(
            "q1",
            Some(vec![QuestionAnswer {
                question: "Which?".into(),
                answers: vec!["A".into()],
            }]),
        )
        .unwrap();
    assert_eq!(
        r.fake.calls().last(),
        Some(&Call::Question {
            id: "q1".into(),
            answered: true
        })
    );
    let events = r.until("resolved", |_, ev| {
        ev.iter()
            .any(|e| matches!(e, AgentEvent::QuestionResolved { .. }))
    });
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::QuestionResolved {
            resolution: QuestionResolution::Answered,
            ..
        }
    )));
}

#[test]
fn a_connection_that_ends_during_a_turn_is_resumed_in_the_transports_words() {
    let r = Rig::new();
    r.send("work");
    r.fake.events(vec![started()]);
    r.until("init seen", |s, _| s == AgentSessionState::Running);
    r.fake.ended(1);
    let events = r.until("the notice", |_, ev| {
        ev.iter().any(|e| {
            matches!(e, AgentEvent::Error { message, .. } if message == "fake: connection lost")
        })
    });
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::TurnFinished { errors, .. } if errors == &vec!["fake: ended in the turn".to_string()]
    )));
    // the Session starts the transport again, resuming the session
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| matches!(c, Call::Start { .. })) < 2 {
        assert!(Instant::now() < deadline, "no second start");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        r.fake
            .calls()
            .into_iter()
            .rfind(|c| matches!(c, Call::Start { .. })),
        Some(Call::Start {
            resume: true,
            session: CHAT.into()
        })
    );
}

#[test]
fn a_message_the_connection_lost_before_it_was_taken_is_not_lost() {
    let r = Rig::new();
    r.send("work");
    // ended before any init: the message goes again to the next start
    r.fake.ended(1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| matches!(c, Call::Send { .. })) < 2 {
        assert!(Instant::now() < deadline, "the message was not sent again");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(r.fake.calls().last(), Some(&send_call("work", "start")));
}

#[test]
fn closing_asks_the_transport_gracefully_and_its_end_ends_the_chat() {
    let r = Rig::new();
    r.send("work");
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    r.idle();
    r.session.close();
    assert_eq!(r.fake.calls().last(), Some(&Call::Close(Close::Graceful)));
    r.fake.ended(0);
    let events = r.until("the end", |s, _| s == AgentSessionState::Ended);
    assert!(events.iter().any(|e| matches!(
        e,
        AgentEvent::SessionEnded {
            reason: SessionEndReason::Closed,
            ..
        }
    )));
    assert!(r.session.is_terminal());
}

#[test]
fn what_only_a_restart_can_apply_restarts_the_connection_when_idle() {
    let r = Rig::new();
    r.send("work");
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    r.idle();
    // a model switch the transport can only apply by restarting
    *r.fake.model.lock() = LiveChange::Restart;
    r.session.set_model(Some("other".into()), None);
    assert!(r.fake.calls().contains(&Call::Model(Some("other".into()))));
    assert_eq!(r.fake.calls().last(), Some(&Call::Close(Close::Terminate)));
    // a live change the backend then refused restarts too (nothing running now: at once)
    let r = Rig::new();
    r.send("work");
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    r.idle();
    r.session
        .set_permission_mode(AgentPermissionMode::AcceptEdits);
    assert_eq!(
        r.fake.calls().last(),
        Some(&Call::Mode(AgentPermissionMode::AcceptEdits))
    );
    r.fake.say(Message::Refused);
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| *c == Call::Close(Close::Terminate)) < 1 {
        assert!(Instant::now() < deadline, "no restart");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_start_with_a_new_model_on_a_live_ready_session_switches_it_live() {
    let r = Rig::new();
    r.send("work");
    r.fake
        .events(vec![started(), finished(TurnFinishReason::Completed)]);
    r.idle();
    r.session
        .configure(launch_config(Some("other"), Some(Effort::High)));
    assert!(r.fake.calls().contains(&Call::Model(Some("other".into()))));
    // a live start with the same selection sends nothing again
    r.fake.calls.lock().clear();
    r.session
        .configure(launch_config(Some("other"), Some(Effort::High)));
    assert!(!r.fake.calls().iter().any(|c| matches!(c, Call::Model(_))));
}

#[test]
fn a_message_of_a_replaced_connection_is_dropped() {
    let r = Rig::new();
    r.send("work");
    r.fake.events(vec![started()]);
    r.until("init seen", |s, _| s == AgentSessionState::Running);
    // the connection ends mid-turn and the Session starts the next one (a new generation)
    r.fake.ended(1);
    let deadline = Instant::now() + Duration::from_secs(10);
    while r.fake.count(|c| matches!(c, Call::Start { .. })) < 2 {
        assert!(Instant::now() < deadline, "no second start");
        std::thread::sleep(Duration::from_millis(10));
    }
    let current = r.fake.gen.load(Ordering::SeqCst);
    // the replaced connection's messages arrive late: dropped
    r.fake
        .inbound
        .send(Inbound {
            gen: current - 1,
            message: Message::Mapped(Mapped {
                events: vec![text("ghost")],
                ..Mapped::default()
            }),
        })
        .unwrap();
    r.fake.events(vec![text("real")]);
    let events = r.until("the real text", |_, ev| ev.contains(&text("real")));
    assert!(!events.contains(&text("ghost")));
}

#[test]
fn a_backend_that_is_gone_ends_the_session_for_good_with_one_error() {
    let r = Rig::new();
    *r.fake.fail_start.lock() = Some(SpawnError::Gone);
    r.send("work");
    let events = r.until("the end", |s, _| s == AgentSessionState::Ended);
    assert!(r.session.is_terminal(), "a gone backend is terminal");
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, AgentEvent::Error { .. }))
            .count(),
        1,
        "{events:?}"
    );
    assert!(events
        .iter()
        .any(|e| matches!(e, AgentEvent::SessionEnded { .. })));
    assert_eq!(r.fake.count(|c| matches!(c, Call::Send { .. })), 0);
}

/// ADR 2026-12-02: a backend session id is a way to a chat only for a backend whose ONE server
/// serves every chat of a vault (the plugin's call names the session). A Claude chat is never
/// reached by its session id or its chat id, an unknown id is nothing, and a chat that ended is
/// gone (the app's glue then also asks `is_live`).
#[test]
fn a_backend_session_id_resolves_only_a_live_chat_on_a_shared_server() {
    use super::backend::Backend;
    use super::mcp_wiring::FakeAdapter;
    // OpenCode's shape: one server for every chat
    let shared = Rig::with_backend(
        Arc::new(Backend::new(
            "shared",
            &FakeAdapter::SHARED,
            Arc::new(super::runner_tests::FakeBackendOps),
        )),
        "ses_shared_1",
    );
    let found = shared._sessions.by_backend_session("ses_shared_1");
    assert!(
        found.is_some_and(|s| Arc::ptr_eq(&s, &shared.session)),
        "the shared-server session resolves"
    );
    // not by the chat's id, not an unknown id, not an empty one
    for wrong in [CHAT, "ses_unknown", ""] {
        assert!(
            shared._sessions.by_backend_session(wrong).is_none(),
            "{wrong:?}"
        );
    }
    // a chat that ended no longer resolves
    shared.session.close();
    shared.until("the chat ended", |s, _| s == AgentSessionState::Ended);
    assert!(shared
        ._sessions
        .by_backend_session("ses_shared_1")
        .is_none());

    // a Claude chat (one server per chat) is reached by neither id, whatever session it has
    let claude = Rig::with_backend(super::backend::claude_shared(), "ses_claude_1");
    for id in ["ses_claude_1", CHAT] {
        assert!(
            claude._sessions.by_backend_session(id).is_none(),
            "a Claude chat is not a shared-server session: {id}"
        );
    }
}

/// A chat on a shared server (OpenCode's shape: `holds_own_process` is false) takes no place in
/// its window: it neither counts toward `agent.max-concurrent-chats` nor is refused by it, and it
/// is never ended to make room. Chats with a process of their own count, and only they.
#[test]
fn chats_on_a_shared_server_take_no_place_in_the_window() {
    use super::backend::Backend;
    use super::mcp_wiring::FakeAdapter;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let sessions = AgentSessions::with_timing(timing());
    sessions
        .ports()
        .set_settings(super::runner_tests::Limit::new(Some(1.0)));
    let sink: Sink = Arc::new(|_| {});
    let shared = Arc::new(Backend::new(
        "shared",
        &FakeAdapter::SHARED,
        Arc::new(super::runner_tests::FakeBackendOps),
    ));
    let open = |chat: &str, own: bool| {
        let backend = if own {
            super::backend::claude_shared()
        } else {
            Arc::clone(&shared)
        };
        let id = if own {
            chat.to_string()
        } else {
            format!("ses_{chat}")
        };
        open_fake(
            &sessions,
            backend,
            FakeChat {
                label: "w",
                chat_id: chat,
                session_id: &id,
            },
            &root,
            Arc::clone(&sink),
            own,
        )
    };
    // four chats on the shared server: none counts, so the limit of one stays free
    let mut on_server = Vec::new();
    for i in 0..4 {
        let (s, fake) = open(&format!("22222222-2222-4222-8222-22222222222{i}"), false);
        s.ensure_process().unwrap();
        assert!(s.is_live());
        on_server.push((s, fake));
    }
    assert_eq!(sessions.live_count("w"), 0);
    // they do not block a chat with its own process
    let (own, _own_fake) = open("33333333-3333-4333-8333-333333333331", true);
    own.send(Outgoing::text("work")).unwrap();
    assert_eq!(sessions.live_count("w"), 1);
    // the window is full now and its one chat is in use (a turn): a second one is refused, and
    // no chat of the shared server is ended to make room for it
    let (second, _) = open("33333333-3333-4333-8333-333333333332", true);
    assert_eq!(second.ensure_process(), Err(SpawnError::Busy { limit: 1 }));
    // a chat on the shared server is still not refused with the window full
    let (late, _) = open("22222222-2222-4222-8222-222222222229", false);
    late.ensure_process().unwrap();
    for (s, fake) in &on_server {
        assert!(s.is_live());
        assert_eq!(fake.count(|c| matches!(c, Call::Close(_))), 0);
    }
    assert_eq!(sessions.live_count("w"), 1);
}

// ---------------------------------------------------------------------------------------------
// Making room at the window's limit (ADR 2026-12-16), over `Fake` connections: a test says when a
// process exits (`Fake::ended`), so every interleaving is chosen, not timed.

/// A window of chats that hold their own process, at `limit`, whose closes are quick: a start
/// waits at most `close_grace + 2 * term_to_kill + 1 s` (1.6 s) for an exit.
struct Window {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    sessions: AgentSessions,
    limit: Arc<super::runner_tests::Limit>,
}

impl Window {
    fn new(limit: f64) -> Window {
        Self::with_timing(limit, |_| {})
    }

    fn with_timing(limit: f64, tune: impl FnOnce(&mut Timing)) -> Window {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut t = timing();
        t.close_grace = Duration::from_millis(200);
        t.term_to_kill = Duration::from_millis(200);
        tune(&mut t);
        let sessions = AgentSessions::with_timing(t);
        let limit = super::runner_tests::Limit::new(Some(limit));
        sessions.ports().set_settings(limit.clone());
        Window {
            _dir: dir,
            root,
            sessions,
            limit,
        }
    }

    /// A chat of the window, not started.
    fn chat(&self, n: u8) -> (Arc<Session>, Arc<Fake>) {
        let id = format!("44444444-4444-4444-8444-4444444444{n:02}");
        open_fake(
            &self.sessions,
            super::backend::claude_shared(),
            FakeChat {
                label: "w",
                chat_id: &id,
                session_id: &id,
            },
            &self.root,
            Arc::new(|_| {}),
            true,
        )
    }

    /// A chat whose process is up and idle (a start with no message); the next one is more
    /// recently active.
    fn idle_chat(&self, n: u8) -> (Arc<Session>, Arc<Fake>) {
        let (s, fake) = self.chat(n);
        s.ensure_process().unwrap();
        assert!(s.idle_since().is_some(), "idle");
        std::thread::sleep(Duration::from_millis(5));
        (s, fake)
    }
}

fn terminated(fake: &Fake) -> usize {
    fake.count(|c| *c == Call::Close(Close::Terminate))
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !cond() {
        assert!(Instant::now() < deadline, "timed out: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The chat ended to make room is sent a message while it closes and comes back at once (its
/// respawn competes for the place it freed). The waiting start follows that process by its
/// generation, not by the chat being live: whichever of the two takes the freed place, the other
/// ends the next idle chat, and the start runs well inside the exit deadline (1.6 s).
#[test]
fn a_victim_that_comes_back_at_once_does_not_hold_the_start_up() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (_c, fc) = w.idle_chat(2);
    let (b, _) = w.chat(3);
    let started = Instant::now();
    let starting = std::thread::spawn(move || b.ensure_process());
    wait_for("the oldest ended", || terminated(&fa) == 1);
    a.send(Outgoing::text("again")).unwrap();
    fa.ended(143);
    wait_for("the next idle one ended", || terminated(&fc) == 1);
    fc.ended(143);
    assert_eq!(starting.join().unwrap(), Ok(()));
    assert!(
        started.elapsed() < Duration::from_millis(1200),
        "{:?}",
        started.elapsed()
    );
    wait_for("the victim is back too", || a.is_live());
    assert_eq!(w.sessions.live_count("w"), 2);
    // and its message was written to the process that came back, once
    wait_for("the victim's message was written", || {
        sent(&fa) == ["again".to_string()]
    });
}

/// A chat whose message is being sent (`send` announces the turn before it queues it) is in use:
/// it is not ended to make room.
#[test]
fn a_chat_whose_message_is_being_sent_is_not_ended_to_make_room() {
    use crate::agent::api;
    let w = Window::new(1.0);
    let (a, fa) = w.idle_chat(1);
    let (announced_tx, announced) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    let (announced_tx, release_rx) = (Mutex::new(announced_tx), Mutex::new(release_rx));
    let chat = a.chat_id.clone();
    w.sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "hold", move |t| {
            if t.chat_id == chat {
                let _ = announced_tx.lock().send(());
                let _ = release_rx.lock().recv();
            }
        });
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("x")));
    announced.recv().unwrap();
    let (b, _) = w.chat(2);
    assert_eq!(b.ensure_process(), Err(SpawnError::Busy { limit: 1 }));
    assert_eq!(terminated(&fa), 0, "the sending chat was not ended");
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
}

/// With no chat idle but one closing (here ended as idle, as during a burst of config restarts),
/// a start waits for its exit instead of being refused.
#[test]
fn a_start_waits_for_a_closing_chat_instead_of_being_refused() {
    let w = Window::new(1.0);
    let (a, fa) = w.idle_chat(1);
    assert!(a.end_if_idle(Duration::ZERO).is_some());
    let (b, _) = w.chat(2);
    let starting = std::thread::spawn(move || b.ensure_process());
    std::thread::sleep(Duration::from_millis(100));
    assert!(!starting.is_finished(), "it waits");
    fa.ended(143);
    assert_eq!(starting.join().unwrap(), Ok(()));
}

/// The closing chat exits just after its place was counted: the count was full and no chat is
/// closing any more, and the start takes the place that is free now.
#[test]
fn a_chat_that_exits_while_the_places_are_counted_is_not_a_refusal() {
    let w = Window::new(1.0);
    let (a, fa) = w.idle_chat(1);
    assert!(a.end_if_idle(Duration::ZERO).is_some());
    fa.exit_when_counted.store(true, Ordering::SeqCst);
    let (b, _) = w.chat(2);
    assert_eq!(b.ensure_process(), Ok(()));
    assert_eq!(w.sessions.live_count("w"), 1);
}

/// The same for the chat this start ended itself: its place is free, so no second chat is ended.
#[test]
fn a_chat_that_exits_while_the_places_are_counted_costs_no_other_chat() {
    let w = Window::new(2.0);
    let (_a, fa) = w.idle_chat(1);
    let (_c, fc) = w.idle_chat(2);
    let (b, _) = w.chat(3);
    let (d, _) = w.chat(4);
    let starting = std::thread::spawn(move || b.ensure_process());
    wait_for("the oldest ended", || terminated(&fa) == 1);
    // wakes the waiting start, which counts again while every place is still held
    fa.exit_when_counted.store(true, Ordering::SeqCst);
    d.place_freed();
    assert_eq!(starting.join().unwrap(), Ok(()));
    assert_eq!(terminated(&fc), 0, "the other idle chat was not ended");
}

/// A chat ended for room that does not exit in time: the start is refused and holds no place.
#[test]
fn a_start_refused_at_the_exit_deadline_holds_no_place() {
    let w = Window::new(1.0);
    let (_a, fa) = w.idle_chat(1);
    let (b, _) = w.chat(2);
    assert_eq!(b.ensure_process(), Err(SpawnError::Busy { limit: 1 }));
    assert_eq!(terminated(&fa), 1);
    assert!(!b.is_live());
    assert_eq!(w.sessions.live_count("w"), 1);
}

/// Two starts at the limit at once each end their own idle chat, and both start.
#[test]
fn two_starts_at_the_limit_each_end_a_different_chat() {
    let w = Window::new(2.0);
    let (_a, fa) = w.idle_chat(1);
    let (_c, fc) = w.idle_chat(2);
    let (b, _) = w.chat(3);
    let (d, _) = w.chat(4);
    let one = std::thread::spawn(move || b.ensure_process());
    let two = std::thread::spawn(move || d.ensure_process());
    wait_for("both ended", || {
        terminated(&fa) == 1 && terminated(&fc) == 1
    });
    fa.ended(143);
    fc.ended(143);
    assert_eq!(one.join().unwrap(), Ok(()));
    assert_eq!(two.join().unwrap(), Ok(()));
    assert_eq!(w.sessions.live_count("w"), 2);
}

/// The restart Writer makes itself when an idle chat's config changes (`ReloadWhy::Config`).
fn config_reload(s: &Session) {
    s.set_restart_on_config_change_for_test(true);
    assert!(s.config_changed(super::config_sync::Reason::Skill("x".into())));
    s.settle();
}

fn has(events: &[AgentEventEnvelope], pred: impl Fn(&AgentEvent) -> bool) -> bool {
    events.iter().any(|e| pred(&e.event))
}

/// A config reload with nothing to send that the process manager refuses (full across every
/// window) stays down as quietly as one the window has no place for: no error on an idle chat,
/// no "session reloaded" for a process that never started, and no other chat ended for it.
#[test]
fn a_reload_refused_across_windows_stays_down_without_an_error() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (c, fc) = w.idle_chat(2);
    config_reload(&a);
    wait_for("the reload stopped it", || terminated(&fa) == 1);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    fa.ended(143);
    wait_for("it stayed down", || {
        !a.is_live() && a.state() == AgentSessionState::Idle && fa.fail_start.lock().is_none()
    });
    let (_, events) = a.snapshot(0);
    assert!(
        !has(&events, |e| matches!(e, AgentEvent::Error { .. })),
        "{events:?}"
    );
    assert!(
        !has(&events, |e| matches!(e, AgentEvent::SessionReloaded { .. })),
        "{events:?}"
    );
    assert!(c.is_live());
    assert_eq!(terminated(&fc), 0);
}

/// The user's "Reload session" that finds no room says so in a lasting notice, not a send error
/// (whose Retry would send the last message again); it still ends no other chat.
#[test]
fn a_reload_the_user_asked_for_says_why_it_could_not_start() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (c, fc) = w.idle_chat(2);
    assert_eq!(a.reload().unwrap(), ReloadOutcome::Started);
    wait_for("the reload stopped it", || terminated(&fa) == 1);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    fa.ended(143);
    wait_for("the notice", || {
        has(&a.snapshot(0).1, |e| matches!(e, AgentEvent::Notice { .. }))
    });
    let (_, events) = a.snapshot(0);
    assert!(has(&events, |e| matches!(
        e,
        AgentEvent::Notice { text, lasting: true } if *text == super::session::full_text()
    )));
    assert!(
        !has(&events, |e| matches!(e, AgentEvent::Error { .. })),
        "{events:?}"
    );
    assert!(!has(&events, |e| matches!(
        e,
        AgentEvent::SessionReloaded { .. }
    )));
    assert!(!a.is_live());
    assert!(c.is_live());
    assert_eq!(terminated(&fc), 0);
}

/// A message sent while a quiet restart is starting is queued for that start; when the start is
/// then refused, the message starts its own process instead of waiting in a queue with none.
#[test]
fn a_message_sent_while_a_quiet_restart_starts_is_not_left_queued() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    config_reload(&a);
    wait_for("the reload stopped it", || terminated(&fa) == 1);
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    *fa.hold_start.lock() = Some((entered_tx, release_rx));
    *fa.fail_start.lock() = Some(SpawnError::Full);
    fa.ended(143);
    entered.recv().unwrap();
    a.send(Outgoing::text("while it starts")).unwrap();
    release.send(()).unwrap();
    wait_for("the message went out", || {
        fa.count(|c| matches!(c, Call::Send { text, .. } if text.contains("while it starts"))) == 1
    });
    assert!(a.is_live());
    // the second start did restart it: one notice, ahead of that process's events
    fa.events(vec![text("an answer")]);
    wait_for("the answer", || {
        has(&a.snapshot(0).1, |e| matches!(e, AgentEvent::Text { .. }))
    });
    let (_, events) = a.snapshot(0);
    let reloaded: Vec<usize> = (0..events.len())
        .filter(|i| matches!(events[*i].event, AgentEvent::SessionReloaded { .. }))
        .collect();
    let answer = events
        .iter()
        .position(|e| matches!(e.event, AgentEvent::Text { .. }))
        .unwrap();
    assert_eq!(reloaded.len(), 1, "{events:?}");
    assert!(reloaded[0] < answer);
}

/// A turn `send` announced (it read the chat as stale and idle) whose message then waits for the
/// restart that comes first is finished once when that restart's start is refused and the message
/// is dropped: `agent.turn-finished` pairs every `agent.turn-started`.
#[test]
fn an_announced_turn_whose_start_is_refused_is_finished_once() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    a.set_restart_on_config_change_for_test(true);
    assert!(a.config_changed(super::config_sync::Reason::Skill("x".into())));
    // the chat is stale and idle: the restart comes first, the message waits for it
    a.send(Outgoing::text("x")).unwrap();
    wait_for("the restart stopped it", || terminated(&fa) == 1);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    fa.ended(143);
    wait_for("the turn finished", || finished.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(started.load(Ordering::SeqCst), 1);
    assert_eq!(finished.load(Ordering::SeqCst), 1);
    assert!(!a.is_live());
}

/// One start in flight per chat: while a start runs (held), another start or a send of the same
/// chat does not begin a second one, and after it fails the queued message gets exactly one.
#[test]
fn a_chat_has_one_start_in_flight() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (entered_tx, entered) = channel();
    let (release, release_rx) = channel();
    *fa.hold_start.lock() = Some((entered_tx, release_rx));
    *fa.fail_start.lock() = Some(SpawnError::Invalid("no".into()));
    let starter = Arc::clone(&a);
    let first = std::thread::spawn(move || starter.ensure_process());
    entered.recv().unwrap();
    assert_eq!(a.ensure_process(), Ok(()), "a start is already running");
    a.send(Outgoing::text("x")).unwrap();
    let starts = || fa.count(|c| matches!(c, Call::Start { .. }));
    assert_eq!(starts(), 1);
    release.send(()).unwrap();
    assert!(first.join().unwrap().is_err());
    a.send(Outgoing::text("again")).unwrap();
    wait_for("its own start", || starts() == 2);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(starts(), 2);
}

/// A config reload that a send overtakes (the process is started by the message before the
/// restart gets to it): one "session reloaded", ahead of that process's events.
#[test]
fn a_reload_overtaken_by_a_send_says_so_once_ahead_of_its_events() {
    for _ in 0..20 {
        let w = Window::new(2.0);
        let (a, fa) = w.idle_chat(1);
        config_reload(&a);
        wait_for("the reload stopped it", || terminated(&fa) == 1);
        fa.ended(143);
        wait_for("it exited", || !a.is_closing());
        a.send(Outgoing::text("x")).unwrap();
        wait_for("the message went out", || {
            fa.count(|c| matches!(c, Call::Send { .. })) == 1
        });
        fa.events(vec![text("an answer")]);
        wait_for("the answer", || {
            has(&a.snapshot(0).1, |e| matches!(e, AgentEvent::Text { .. }))
        });
        std::thread::sleep(Duration::from_millis(20));
        let (_, events) = a.snapshot(0);
        let reloaded: Vec<usize> = (0..events.len())
            .filter(|i| matches!(events[*i].event, AgentEvent::SessionReloaded { .. }))
            .collect();
        let answer = events
            .iter()
            .position(|e| matches!(e.event, AgentEvent::Text { .. }))
            .unwrap();
        assert_eq!(reloaded.len(), 1, "{events:?}");
        assert!(reloaded[0] < answer, "{events:?}");
    }
}

/// A start that fails gives its place back at once: a start waiting for room counts again
/// without sleeping to its deadline (1.6 s). Both failures: `start` returning an error, and a
/// `StartFailed` the transport reports after `start` returned.
#[test]
fn a_failed_start_frees_its_place_for_a_waiting_start() {
    for reported_later in [false, true] {
        let w = Window::new(2.0);
        let (c, fc) = w.idle_chat(1);
        let (a, fa) = w.chat(2);
        let (entered_tx, entered) = channel();
        let (release, release_rx) = channel();
        let starting_a = if reported_later {
            // up and in use (a turn), so it is not the one ended for room
            a.ensure_process().unwrap();
            a.send(Outgoing::text("work")).unwrap();
            None
        } else {
            *fa.hold_start.lock() = Some((entered_tx, release_rx));
            *fa.fail_start.lock() = Some(SpawnError::Invalid("no".into()));
            let starter = Arc::clone(&a);
            let t = std::thread::spawn(move || starter.ensure_process());
            entered.recv().unwrap();
            Some(t)
        };
        let (b, _) = w.chat(3);
        let starting = std::thread::spawn(move || b.ensure_process());
        // the idle one is ended for room and never exits; the failure frees the other place
        wait_for("the idle one ended", || terminated(&fc) == 1);
        let failed_at = Instant::now();
        if let Some(t) = starting_a {
            release.send(()).unwrap();
            assert!(t.join().unwrap().is_err());
        } else {
            fa.say(Message::StartFailed {
                kind: AgentErrorKind::SpawnFailed,
                message: "no".into(),
                retryable: true,
            });
        }
        assert_eq!(starting.join().unwrap(), Ok(()));
        assert!(
            failed_at.elapsed() < Duration::from_millis(800),
            "woken by the failure, not the deadline: {:?}",
            failed_at.elapsed()
        );
        assert!(c.is_live(), "still closing");
    }
}

/// With the window over a lowered limit, one start for a message ends idle chats one after the
/// other until it fits, each with its own time to exit (here 0.6 s each, 1.8 s in all, past one
/// exit deadline of 1.6 s).
#[test]
fn a_lowered_limit_gives_each_chat_ended_its_own_time_to_exit() {
    let w = Window::new(3.0);
    let chats: Vec<_> = (1..=3).map(|n| w.idle_chat(n)).collect();
    w.limit.set(Some(1.0));
    let (b, _) = w.chat(9);
    let starting = std::thread::spawn(move || b.ensure_process());
    for (_, fake) in &chats {
        wait_for("ended for room", || terminated(fake) == 1);
        std::thread::sleep(Duration::from_millis(600));
        fake.ended(143);
    }
    assert_eq!(starting.join().unwrap(), Ok(()));
    assert_eq!(w.sessions.live_count("w"), 1);
}

fn starts(fake: &Fake) -> usize {
    fake.count(|c| matches!(c, Call::Start { .. }))
}

/// Refused app-wide, a start for a message ends an idle chat and tries again (`Full`): the retry
/// reads the MCP switches again, so a server turned off during the wait is denied in the process
/// that starts.
#[test]
fn a_start_retried_for_room_reads_the_switches_again() {
    let w = Window::new(8.0);
    let (_v, fv) = w.idle_chat(1);
    let (a, fa) = w.chat(2);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    let sender = Arc::clone(&a);
    let send = std::thread::spawn(move || sender.send(Outgoing::text("x")).unwrap());
    wait_for("the idle chat was ended for room", || terminated(&fv) == 1);
    w.limit.switch_off(&["my.srv"]);
    fv.ended(143);
    send.join().unwrap();
    let denied = fa.denied.lock().clone();
    assert_eq!(denied.len(), 2, "{denied:?}");
    assert!(
        !denied[0].iter().any(|t| t == "mcp__my_srv__*"),
        "{denied:?}"
    );
    assert!(
        denied[1].iter().any(|t| t == "mcp__my_srv__*"),
        "{denied:?}"
    );
}

/// A chat shut down (window closed, vault switched) while its start waits for room in another
/// chat starts no process: it ends, with no error.
#[test]
fn a_chat_shut_down_while_it_waits_for_room_starts_no_process() {
    let w = Window::new(8.0);
    let (_v, fv) = w.idle_chat(1);
    let (a, fa) = w.chat(2);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    let sender = Arc::clone(&a);
    let send = std::thread::spawn(move || sender.send(Outgoing::text("x")).unwrap());
    wait_for("the idle chat was ended for room", || terminated(&fv) == 1);
    a.shutdown();
    fv.ended(143);
    send.join().unwrap();
    assert_eq!(starts(&fa), 1, "{:?}", fa.calls());
    assert!(!a.is_live());
    assert_eq!(a.state(), AgentSessionState::Ended);
    let (_, events) = a.snapshot(0);
    assert!(
        !has(&events, |e| matches!(e, AgentEvent::Error { .. })),
        "{events:?}"
    );
    assert!(
        has(&events, |e| matches!(
            e,
            AgentEvent::SessionEnded {
                reason: SessionEndReason::VaultSwitched,
                ..
            }
        )),
        "{events:?}"
    );
}

// ---------------------------------------------------------------------------------------------
// A message sent in a chat (spec `SPECs/native-agent-spec.md`): the announced turn is the chat's
// until the message is written or the user stops it, whatever the hook, a reload or Stop does.

/// Makes `agent.turn-started` block for `chat_id`: the first channel says the hook is entered,
/// sending on the second releases it.
fn hold_turn_started(sessions: &AgentSessions, chat_id: &str) -> (Receiver<()>, Sender<()>) {
    use super::api;
    let (entered_tx, entered) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    let (entered_tx, release_rx) = (Mutex::new(entered_tx), Mutex::new(release_rx));
    let chat = chat_id.to_string();
    sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "hold", move |t| {
            if t.chat_id == chat {
                let _ = entered_tx.lock().send(());
                let _ = release_rx.lock().recv();
            }
        });
    (entered, release)
}

fn sent(fake: &Fake) -> Vec<String> {
    fake.calls()
        .into_iter()
        .filter_map(|c| match c {
            Call::Send { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

/// The 15:27 report: a chat whose `agent.turn-started` hook is slow read as idle to the config
/// restart, which ended its process under the message being sent. A chat announcing its turn is in
/// motion: the restart waits and the message is written once the hook returns.
#[test]
fn a_chat_announcing_its_turn_is_not_restarted_as_idle() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("hello")));
    entered.recv().unwrap();
    config_reload(&a);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        terminated(&fa),
        0,
        "the chat was restarted under its message"
    );
    assert!(sent(&fa).is_empty());
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
    // the message found the chat stale and idle: the restart comes first, then it is written
    wait_for("the restart", || terminated(&fa) == 1);
    fa.ended(143);
    wait_for("the message was written", || {
        sent(&fa) == ["hello".to_string()]
    });
}

/// Counts the announced and the finished turns of `chat_id` (the two agent points).
fn count_turn_points(
    sessions: &AgentSessions,
    chat_id: &str,
) -> (
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<std::sync::atomic::AtomicUsize>,
) {
    use super::api;
    use std::sync::atomic::AtomicUsize;
    let (started, finished) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let (s, c) = (Arc::clone(&started), chat_id.to_string());
    sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "count-started", move |t| {
            if t.chat_id == c {
                s.fetch_add(1, Ordering::SeqCst);
            }
        });
    let (f, c) = (Arc::clone(&finished), chat_id.to_string());
    sessions
        .points()
        .extend_raw(&api::TURN_FINISHED, "count-finished", move |t| {
            if t.chat_id == c {
                f.fetch_add(1, Ordering::SeqCst);
            }
        });
    (started, finished)
}

fn finished_event(reason: TurnFinishReason) -> AgentEvent {
    finished(reason)
}

fn interrupted_turns(session: &Session) -> usize {
    let (_, events) = session.snapshot(0);
    events
        .iter()
        .filter(|e| {
            matches!(
                e.event,
                AgentEvent::TurnFinished {
                    reason: TurnFinishReason::Interrupted,
                    ..
                }
            )
        })
        .count()
}

/// Stop while the hook of the message's turn runs: the message is never written, the pane hears
/// the turn is over, and the announced turn is finished once.
#[test]
fn stop_during_the_turn_started_hook_drops_the_message() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("hello")));
    entered.recv().unwrap();
    assert!(a.cancel().stopped, "a turn whose hook runs is stopped");
    assert_eq!(interrupted_turns(&a), 1, "the pane leaves Stopping");
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
    assert!(sent(&fa).is_empty(), "a stopped message is not written");
    assert_eq!(started.load(Ordering::SeqCst), 1);
    wait_for("the announced turn finished", || {
        finished.load(Ordering::SeqCst) == 1
    });
    assert_eq!(a.state(), AgentSessionState::Idle);
    // the chat takes its next message
    a.send(Outgoing::text("again")).unwrap();
    wait_for("it was written", || sent(&fa) == ["again".to_string()]);
}

/// Stop on a chat that shows no turn (idle, or never started) marks no interruption that never
/// happened: nothing is added to its transcript or note.
#[test]
fn stop_with_no_turn_shown_marks_no_interruption() {
    let w = Window::new(2.0);
    let (a, _fa) = w.idle_chat(1);
    assert!(!a.cancel().stopped, "nothing to stop");
    assert_eq!(interrupted_turns(&a), 0);
    assert_eq!(a.state(), AgentSessionState::Idle);
    let (b, _fb) = w.chat(2);
    assert!(!b.cancel().stopped);
    assert_eq!(interrupted_turns(&b), 0);
}

/// What Stop answers the pane: a running turn is stopped (`true`, the interrupt goes out).
#[test]
fn stop_answers_true_for_a_running_turn() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    assert!(a.cancel().stopped);
    assert!(fa.calls().contains(&Call::Interrupt));
}

/// Stop on a chat whose process is still starting (the pane shows "Starting…"): it answers, so
/// "Stopping…" ends.
#[test]
fn stop_while_the_process_is_starting_answers() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (entered_tx, entered) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    *fa.hold_start.lock() = Some((entered_tx, release_rx));
    let starter = Arc::clone(&a);
    let starting = std::thread::spawn(move || starter.ensure_process());
    entered.recv().unwrap();
    assert!(
        a.cancel().stopped,
        "a start in progress is a turn the pane shows"
    );
    assert_eq!(interrupted_turns(&a), 1);
    assert_eq!(a.state(), AgentSessionState::Idle);
    release.send(()).unwrap();
    starting.join().unwrap().unwrap();
}

/// Stop while the start of the process the message waits for is still going: the queue is
/// dropped and the announced turn finished (it used to be left announced for good).
#[test]
fn stop_while_the_start_waits_finishes_the_announced_turn() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    let (entered_tx, entered) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    *fa.hold_start.lock() = Some((entered_tx, release_rx));
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("hello")));
    entered.recv().unwrap();
    a.cancel();
    assert_eq!(started.load(Ordering::SeqCst), 1);
    wait_for("the announced turn finished once", || {
        finished.load(Ordering::SeqCst) == 1
    });
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(sent(&fa).is_empty(), "the stopped message was not written");
    assert_eq!(finished.load(Ordering::SeqCst), 1);
}

/// A contributor that never returns holds the send only for `turn_started_limit`: the message
/// goes on without it.
#[test]
fn a_turn_started_hook_that_never_returns_does_not_hold_the_send() {
    let w = Window::with_timing(2.0, |t| t.turn_started_limit = Duration::from_millis(200));
    let (a, fa) = w.idle_chat(1);
    let (_entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let began = Instant::now();
    a.send(Outgoing::text("hello")).unwrap();
    assert!(began.elapsed() < Duration::from_secs(5));
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    let _ = release.send(());
}

/// Sequence (b): the web starts the process (`agent_start`), a config change restarts the idle
/// process before `agent_send` arrives, and the message then goes to the new process.
#[test]
fn a_send_after_a_start_and_a_restart_in_between_is_written_to_the_new_process() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    config_reload(&a);
    wait_for("the restart stopped it", || terminated(&fa) == 1);
    fa.ended(143);
    wait_for("the new process is up", || {
        a.is_live() && a.idle_since().is_some()
    });
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
}

/// Sequence (b), the message arriving while the restart is under way: it waits in the queue and
/// the exit of the old process writes it to the new one (never stranded).
#[test]
fn a_message_sent_while_the_process_is_being_restarted_is_written_to_the_new_one() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    config_reload(&a);
    wait_for("the restart stopped it", || terminated(&fa) == 1);
    a.send(Outgoing::text("hello")).unwrap();
    assert!(
        sent(&fa).is_empty(),
        "nothing is written to a process that is stopping"
    );
    fa.ended(143);
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
}

/// Sequence (c): a message sent while a start of the chat is in flight is queued, and written when
/// that process is up.
#[test]
fn a_message_sent_while_a_start_is_in_flight_is_written_when_it_is_up() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (entered_tx, entered) = channel::<()>();
    let (release, release_rx) = channel::<()>();
    *fa.hold_start.lock() = Some((entered_tx, release_rx));
    let starter = Arc::clone(&a);
    let starting = std::thread::spawn(move || starter.ensure_process());
    entered.recv().unwrap();
    a.send(Outgoing::text("hello")).unwrap();
    assert!(sent(&fa).is_empty());
    release.send(()).unwrap();
    starting.join().unwrap().unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
}

/// Sequence (c): a reload that begins in the gap after the hook returned and before the message
/// is pushed cannot happen (the chat is in motion for the whole send); one that begins with the
/// message already queued is the send's own "restart first", and the restart writes the queue.
#[test]
fn a_reload_asked_while_a_message_is_running_is_refused() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    assert_eq!(a.reload().ok(), Some(ReloadOutcome::Busy), "a turn runs");
}

/// Closing a chat whose turn never finishes (the pane stuck on "Working") does not wait for a
/// `turn-finished`: the process is asked to close at once and ended after the grace, and the chat
/// leaves the window.
#[test]
fn closing_a_chat_does_not_wait_for_a_turn_that_never_finishes() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    w.sessions.close("w", &a.chat_id).unwrap();
    assert!(fa.calls().contains(&Call::Close(Close::Graceful)));
    wait_for("the process was ended after the grace", || {
        terminated(&fa) == 1
    });
    fa.ended(143);
    wait_for("the chat is gone", || {
        w.sessions.get("w", &a.chat_id).is_err()
    });
}

/// A Stop during one message's hook and a new message before it returns: the new one waits for the
/// hook, then takes over the announced turn, which finishes once, when it ends.
#[test]
fn a_stop_then_a_new_message_during_a_hook_leaves_the_finish_to_the_new_turn() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("A")));
    entered.recv().unwrap();
    a.cancel();
    a.send(Outgoing::text("C")).unwrap();
    assert!(sent(&fa).is_empty(), "written during the hook");
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
    wait_for("C was written", || sent(&fa) == ["C".to_string()]);
    assert_eq!(*seen.lock(), vec![("started", 1)], "C's turn is running");
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("C's turn finished", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
    assert_eq!(sent(&fa), ["C".to_string()], "A was never written");
}

/// A turn whose process died under it and that resumed with nothing to replay is finished once;
/// a Stop while the chat reconnects finishes it too.
#[test]
fn a_turn_that_lost_its_process_is_finished_once_whether_it_resumes_or_is_stopped() {
    for stopped in [false, true] {
        let w = Window::new(2.0);
        let (a, fa) = w.idle_chat(1);
        let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
        a.send(Outgoing::text("hello")).unwrap();
        wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
        fa.events(vec![started()]);
        let (entered_tx, entered) = channel::<()>();
        let (release, release_rx) = channel::<()>();
        if stopped {
            *fa.hold_start.lock() = Some((entered_tx, release_rx));
        }
        fa.ended(1);
        if stopped {
            entered.recv().unwrap();
            a.cancel();
            release.send(()).unwrap();
        }
        wait_for("the turn finished", || finished.load(Ordering::SeqCst) == 1);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            finished.load(Ordering::SeqCst),
            1,
            "once (stopped: {stopped})"
        );
    }
}

/// A hook that overran its limit and is still running when its turn ends: the finish waits for
/// it, so a contributor never sees the end before the start.
#[test]
fn a_turn_finish_waits_for_a_start_hook_that_is_still_running() {
    let w = Window::with_timing(2.0, |t| t.turn_started_limit = Duration::from_secs(5));
    let (a, fa) = w.idle_chat(1);
    let (started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    let (_entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        finished.load(Ordering::SeqCst),
        0,
        "the start is still being recorded"
    );
    release.send(()).unwrap();
    wait_for("the finish came after it", || {
        finished.load(Ordering::SeqCst) == 1
    });
    assert_eq!(started.load(Ordering::SeqCst), 1);
}

/// A message dropped by a Stop during its hook gives its secret notes back: the next message
/// carries them.
#[test]
fn a_stopped_message_gives_its_secret_notes_back() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.restore_secret_notes(vec!["The user granted TOKEN.".into()]);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| w.sessions.send("w", &a.chat_id, "m", "A".into(), &[]));
        entered.recv().unwrap();
        a.cancel();
        release.send(()).unwrap();
        sending.join().unwrap().unwrap();
    });
    assert!(sent(&fa).is_empty());
    w.sessions
        .send("w", &a.chat_id, "m", "next".into(), &[])
        .unwrap();
    wait_for("the next message was written", || sent(&fa).len() == 1);
    assert!(
        sent(&fa)[0].contains("[Writer] The user granted TOKEN."),
        "{:?}",
        sent(&fa)
    );
}

/// A Stop for a chat the backend has no session for (the send is still before its start) finds
/// nothing to stop: `Ok(false)`, not an error. Another window's chat stays an error.
#[test]
fn a_stop_for_a_chat_without_a_session_finds_nothing_to_stop() {
    let w = Window::new(2.0);
    assert!(!w.sessions.cancel("w", "never-started").unwrap().stopped);
    let (a, _fa) = w.idle_chat(1);
    assert!(w.sessions.cancel("other", &a.chat_id).is_err());
}

/// Stop during the hook, then a new message whose start fails once A's hook returns: it is
/// reported, and the turn A announced is finished once, not left to Git as running.
#[test]
fn a_stop_then_a_message_whose_spawn_fails_still_finishes_the_announced_turn() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(message("A")));
    entered.recv().unwrap();
    a.cancel();
    a.send(message("C")).unwrap();
    *fa.fail_start.lock() = Some(SpawnError::Failed {
        kind: AgentErrorKind::SpawnFailed,
        message: "no".into(),
        retryable: true,
    });
    release.send(()).unwrap();
    assert_eq!(sending.join().unwrap().unwrap().dropped, ["A"]);
    assert_eq!(undelivered(&a), ["C"]);
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

/// A turn whose process died and whose respawn finds no room is finished once.
#[test]
fn a_turn_whose_respawn_has_no_room_is_finished_once() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    fa.events(vec![started()]);
    *fa.fail_start.lock() = Some(SpawnError::Full);
    fa.ended(1);
    wait_for("the turn finished", || finished.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(finished.load(Ordering::SeqCst), 1);
}

/// A finish names the turn it ends (the chat's turn sequence the start announced).
#[test]
fn a_finish_names_the_turn_the_start_announced() {
    use super::api;
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = Arc::new(Mutex::new(Vec::<(&'static str, u64)>::new()));
    let (s, c) = (Arc::clone(&seen), a.chat_id.clone());
    w.sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "t-started", move |t| {
            if t.chat_id == c {
                s.lock()
                    .push(("started", super::runner::turn_in_session(t.turn)));
            }
        });
    let (s, c) = (Arc::clone(&seen), a.chat_id.clone());
    w.sessions
        .points()
        .extend_raw(&api::TURN_FINISHED, "t-finished", move |t| {
            if t.chat_id == c {
                s.lock()
                    .push(("finished", super::runner::turn_in_session(t.turn)));
            }
        });
    for n in 1..=2u64 {
        a.send(Outgoing::text("m")).unwrap();
        wait_for("written", || sent(&fa).len() as u64 == n);
        fa.events(vec![finished_event(TurnFinishReason::Completed)]);
        wait_for("finished", || seen.lock().len() as u64 == 2 * n);
    }
    assert_eq!(
        *seen.lock(),
        vec![
            ("started", 1),
            ("finished", 1),
            ("started", 2),
            ("finished", 2)
        ]
    );
}

/// Records the turn number every `agent.turn-started` / `agent.turn-finished` of `chat_id` names.
fn record_turn_numbers(
    sessions: &AgentSessions,
    chat_id: &str,
) -> Arc<Mutex<Vec<(&'static str, u64)>>> {
    use super::api;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (s, c) = (Arc::clone(&seen), chat_id.to_string());
    sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "n-started", move |t| {
            if t.chat_id == c {
                s.lock()
                    .push(("started", super::runner::turn_in_session(t.turn)));
            }
        });
    let (s, c) = (Arc::clone(&seen), chat_id.to_string());
    sessions
        .points()
        .extend_raw(&api::TURN_FINISHED, "n-finished", move |t| {
            if t.chat_id == c {
                s.lock()
                    .push(("finished", super::runner::turn_in_session(t.turn)));
            }
        });
    seen
}

/// A turn that ends while the next message waits in the queue names its own number: the queued
/// message starts turn 2 inside the same step, and that must not be the turn the finish names.
#[test]
fn a_finish_names_its_turn_when_a_queued_message_starts_the_next() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    a.send(Outgoing::text("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    a.send(Outgoing::text("second")).unwrap();
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("the queued message starts turn 2", || sent(&fa).len() == 2);
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

/// A chat closed while its first `turn-started` hook runs: the send ends, and the finish names
/// the announced turn (1), not the chat's sequence before it (0).
#[test]
fn a_send_refused_for_a_closed_chat_finishes_the_turn_it_announced_by_number() {
    let w = Window::new(2.0);
    let (a, _fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(Outgoing::text("hello")));
    entered.recv().unwrap();
    a.close();
    release.send(()).unwrap();
    assert!(sending.join().unwrap().is_err(), "a closed chat refuses");
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

/// Stop lands after the process died under a turn and before the respawn queues the replay: the
/// stopped message is not sent again, and one a Stop did not touch is. The exit goes through
/// `settle_exit`, which decides what the respawn replays.
#[test]
fn a_stop_between_an_exit_and_its_respawn_voids_the_replay() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    a.send(message("stopped")).unwrap();
    wait_for("it was written", || sent(&fa) == ["stopped".to_string()]);
    // the process died before it took the message: the exit replays it
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(false))
        .unwrap();
    assert_eq!(a.cancel().dropped, ["stopped"]);
    run_respawn(&a, restart);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sent(&fa).len(), 1, "the stopped message went out again");

    let (b, fb) = w.chat(2);
    b.send(Outgoing::text("kept")).unwrap();
    wait_for("it was written", || sent(&fb) == ["kept".to_string()]);
    let restart = b
        .settle_exit(fb.gen.load(Ordering::SeqCst), killed(false))
        .unwrap();
    run_respawn(&b, restart);
    wait_for("the replay is written", || {
        sent(&fb) == ["kept".to_string(), "kept".to_string()]
    });
}

/// The same Stop when the exit is "this conversation is unknown" (a resume that found nothing):
/// the turn the replay would have run is finished once, by the Stop's respawn, not left to Git as
/// running.
#[test]
fn a_stop_after_a_resume_that_found_no_conversation_finishes_its_turn_once() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    // a session the CLI is asked to resume
    a.rebind("55555555-5555-4555-8555-555555555555".into());
    a.send(Outgoing::text("hello")).unwrap();
    wait_for("it was written", || sent(&fa) == ["hello".to_string()]);
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(true))
        .unwrap();
    assert!(
        restart.replaced_from.is_some(),
        "a new session replaces the unknown one"
    );
    a.cancel();
    run_respawn(&a, restart);
    wait_for("the turn finished", || finished.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(finished.load(Ordering::SeqCst), 1, "once");
    assert_eq!(sent(&fa).len(), 1, "the stopped message went out again");
}

fn killed(session_unknown: bool) -> Ended {
    Ended {
        code: Some(1),
        signal: None,
        session_unknown,
    }
}

fn run_respawn(session: &Arc<Session>, r: super::runner::Respawn) {
    session.respawn(r.replaced_from, r.user_reload);
}

// ---- what the backend took and what it dropped (`HandOff`), and the turn numbers -------------

/// A message the pane knows as `id`, whose text is `id`.
fn message(id: &str) -> Outgoing {
    Outgoing {
        message_id: Some(id.into()),
        ..Outgoing::text(id)
    }
}

fn undelivered(session: &Session) -> Vec<String> {
    let (_, events) = session.snapshot(0);
    events
        .into_iter()
        .filter_map(|e| match e.event {
            AgentEvent::SteerUndelivered { message_id } => Some(message_id),
            _ => None,
        })
        .collect()
}

/// A send stopped during its hook answers its own id as dropped, and burns the number it
/// announced: the next turn never carries it.
#[test]
fn a_send_stopped_during_its_hook_says_so_and_burns_its_turn_number() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(message("one")));
    entered.recv().unwrap();
    let stop = a.cancel();
    assert!(stop.stopped);
    assert!(stop.dropped.is_empty(), "the send answers for its message");
    release.send(()).unwrap();
    assert_eq!(sending.join().unwrap().unwrap().dropped, ["one"]);
    wait_for("the finish", || seen.lock().len() >= 2);
    release.send(()).unwrap();
    assert!(a.send(message("two")).unwrap().dropped.is_empty());
    wait_for("written", || sent(&fa) == ["two".to_string()]);
    assert_eq!(
        *seen.lock(),
        vec![("started", 1), ("finished", 1), ("started", 2)]
    );
}

/// A Stop or a close while the process starts answers the queued message's id; the announced
/// number goes with it.
#[test]
fn stop_and_close_answer_the_ids_they_dropped() {
    for close in [false, true] {
        let w = Window::new(2.0);
        let (a, fa) = w.chat(1);
        let seen = record_turn_numbers(&w.sessions, &a.chat_id);
        let (entered_tx, entered) = channel::<()>();
        let (release, release_rx) = channel::<()>();
        *fa.hold_start.lock() = Some((entered_tx, release_rx));
        let sender = Arc::clone(&a);
        let sending = std::thread::spawn(move || sender.send(message("held")));
        entered.recv().unwrap();
        let answer = if close { a.close() } else { a.cancel() };
        assert_eq!(answer.dropped, ["held"], "close: {close}");
        release.send(()).unwrap();
        let _ = sending.join().unwrap();
        wait_for("the finish", || seen.lock().len() >= 2);
        assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
        assert!(sent(&fa).is_empty());
        if !close {
            a.send(message("next")).unwrap();
            wait_for("written", || sent(&fa) == ["next".to_string()]);
            assert_eq!(seen.lock().last(), Some(&("started", 2)));
        }
    }
}

/// A close answers what was written and not taken: a steer before its echo, and the first message
/// of the chat's own process before `init`. The exit that follows tells nothing again.
#[test]
fn a_close_answers_the_written_messages_nobody_took_once() {
    for (init_seen, own_process) in [(false, true), (true, true), (false, false)] {
        let case = format!("init_seen: {init_seen}, own_process: {own_process}");
        let w = Window::new(2.0);
        let id = "44444444-4444-4444-8444-444444444401";
        let (a, fa) = open_fake(
            &w.sessions,
            super::backend::claude_shared(),
            FakeChat {
                label: "w",
                chat_id: id,
                session_id: id,
            },
            &w.root,
            Arc::new(|_| {}),
            own_process,
        );
        a.ensure_process().unwrap();
        a.send(message("first")).unwrap();
        wait_for("written", || sent(&fa).len() == 1);
        let seen = |want: fn(&AgentEvent) -> bool| a.snapshot(0).1.iter().any(|e| want(&e.event));
        if init_seen {
            fa.events(vec![started()]);
            wait_for("init", || {
                seen(|e| matches!(e, AgentEvent::SessionStarted { .. }))
            });
        }
        let line = Outgoing {
            message_id: Some(QUEUED.into()),
            ..Outgoing::text("turn left")
        };
        a.steer(line, QUEUED).unwrap();
        let want: &[&str] = if !init_seen && own_process {
            &["first", QUEUED]
        } else {
            &[QUEUED]
        };
        assert_eq!(a.close().dropped, want, "{case}");
        assert!(
            fa.calls()
                .iter()
                .any(|c| matches!(c, Call::Discard(id) if id == QUEUED)),
            "taken out of the CLI's queue"
        );
        die(&a, &fa);
        assert!(
            seen(|e| matches!(e, AgentEvent::SessionEnded { .. })),
            "the exit was settled"
        );
        assert!(undelivered(&a).is_empty(), "told once, by the answer");
    }
}

/// A start that fails drops the message in the answer of its own send.
#[test]
fn a_send_whose_start_fails_says_it_dropped_the_message() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    *fa.fail_start.lock() = Some(SpawnError::Failed {
        kind: AgentErrorKind::SpawnFailed,
        message: "no".into(),
        retryable: true,
    });
    assert_eq!(a.send(message("lost")).unwrap().dropped, ["lost"]);
    assert!(undelivered(&a).is_empty(), "told once, by the answer");
}

/// A message dropped after its send answered (the restart of the process fails) is told as an
/// event: no command is left to answer it.
#[test]
fn a_message_dropped_with_no_command_to_answer_is_told_as_undelivered() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    fa.events(vec![started()]);
    assert!(a.send(message("waiting")).unwrap().dropped.is_empty());
    *fa.fail_start.lock() = Some(SpawnError::Failed {
        kind: AgentErrorKind::SpawnFailed,
        message: "no".into(),
        retryable: true,
    });
    fa.ended(1);
    wait_for("told", || undelivered(&a) == ["waiting".to_string()]);
}

/// Runs a turn of `s` that edits `note` (`Edit`, then the write the tool would do) and leaves it
/// open.
fn edit_in_turn(s: &Arc<Session>, fake: &Fake, note: &std::path::Path, after: &str) {
    wait_for("written", || !sent(fake).is_empty());
    fake.events(vec![
        started(),
        AgentEvent::ToolCallStarted {
            tool_call_id: "ed".into(),
            tool: "Edit".into(),
            parent_tool_call_id: None,
            message_id: "m1".into(),
            foreign: false,
        },
        AgentEvent::ToolCallInput {
            tool_call_id: "ed".into(),
            input: json!({"file_path": note}),
            writer_command: None,
        },
    ]);
    // inbound is read in order: the pre-image is taken once the next line is in
    fake.events(vec![text("edited")]);
    wait_for("the edit", || {
        has(&s.snapshot(0).1, |e| matches!(e, AgentEvent::Text { .. }))
    });
    std::fs::write(note, after).unwrap();
}

fn cards(s: &Session) -> Vec<TurnChangesSummary> {
    let (_, events) = s.snapshot(0);
    events
        .into_iter()
        .filter_map(|e| match e.event {
            AgentEvent::TurnChanges(c) => Some(c),
            _ => None,
        })
        .collect()
}

/// A turn that ends with its process closes its change record there: it gets its own card, the
/// next turn's card does not hold its files, and its Undo never takes back a later edit.
#[test]
fn a_turn_that_ends_with_its_process_gets_its_own_card() {
    for killed_after_stop in [false, true] {
        let w = Window::new(2.0);
        let (a, fa) = w.idle_chat(1);
        let note = w.root.join("n.md");
        std::fs::write(&note, "original\n").unwrap();
        a.send(message("one")).unwrap();
        edit_in_turn(&a, &fa, &note, "agent\n");
        if killed_after_stop {
            a.cancel();
            wait_for("the kill", || {
                fa.count(|c| *c == Call::Close(Close::Kill)) == 1
            });
        }
        die(&a, &fa);
        let dead = cards(&a);
        assert_eq!(dead.len(), 1, "killed={killed_after_stop}: {dead:?}");
        assert_eq!(dead[0].files[0].path, "n.md");

        let mine = std::fs::read_to_string(&note).unwrap() + "MY OWN EDIT\n";
        std::fs::write(&note, &mine).unwrap();
        a.send(message("two")).unwrap();
        wait_for("written", || sent(&fa).len() == 2);
        fa.events(vec![finished_event(TurnFinishReason::Completed)]);
        wait_for("idle", || a.state() == AgentSessionState::Idle);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(cards(&a).len(), 1, "the second turn changed nothing");

        let out = w
            .sessions
            .changes()
            .revert(&a.chat_id, &dead[0].turn_id, &w.root, &["n.md".into()])
            .unwrap();
        assert_eq!(out[0].result, RevertResult::ChangedSince);
        assert_eq!(std::fs::read_to_string(&note).unwrap(), mine);
    }
}

const QUEUED: &str = "33333333-3333-4333-8333-333333333333";

/// A line queued into a process that dies before `init` goes to the next one, once, and is not
/// reported as dropped. The same holds for a resume that found no conversation.
#[test]
fn a_queued_line_that_is_replayed_is_not_reported_dropped() {
    for resume_missing in [false, true] {
        let w = Window::new(2.0);
        let (a, fa) = if resume_missing {
            w.chat(1)
        } else {
            w.idle_chat(1)
        };
        if resume_missing {
            a.rebind("55555555-5555-4555-8555-555555555555".into());
        }
        a.send(message("first")).unwrap();
        wait_for("written", || sent(&fa).len() == 1);
        let line = Outgoing {
            message_id: Some(QUEUED.into()),
            ..Outgoing::text("also")
        };
        a.queue_line(line, QUEUED).unwrap();
        assert_eq!(sent(&fa), ["first", "also"]);
        let restart = a
            .settle_exit(fa.gen.load(Ordering::SeqCst), killed(resume_missing))
            .unwrap();
        run_respawn(&a, restart);
        wait_for("the replay", || sent(&fa).len() == 3);
        fa.events(vec![finished_event(TurnFinishReason::Completed)]);
        wait_for("the line", || sent(&fa).len() == 4);
        assert_eq!(sent(&fa), ["first", "also", "first", "also"]);
        assert!(
            undelivered(&a).is_empty(),
            "resume_missing={resume_missing}: {:?}",
            undelivered(&a)
        );
    }
}

/// A steer written after `init` and never echoed is lost with the process: it is reported, once.
#[test]
fn a_steer_lost_with_its_process_is_reported() {
    let w = Window::with_timing(2.0, |t| t.steer_ack = Duration::from_secs(60));
    let (a, fa) = w.idle_chat(1);
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    fa.events(vec![started()]);
    wait_for("init", || {
        has(&a.snapshot(0).1, |e| {
            matches!(e, AgentEvent::SessionStarted { .. })
        })
    });
    let steer = Outgoing {
        message_id: Some(QUEUED.into()),
        ..Outgoing::text("turn left")
    };
    a.steer(steer, QUEUED).unwrap();
    die(&a, &fa);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(undelivered(&a), [QUEUED]);
    assert_eq!(sent(&fa), ["first", "turn left"], "not replayed");
}

/// A line the watchdog reported undelivered before `init` is out of the replay: the process dying
/// afterwards sends the turn's message again, not the reported one (`HandOff`: never both).
#[test]
fn a_line_reported_undelivered_before_init_is_never_replayed() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    let line = Outgoing {
        message_id: Some(QUEUED.into()),
        ..Outgoing::text("turn left")
    };
    a.steer(line, QUEUED).unwrap();
    wait_for("the report", || undelivered(&a) == [QUEUED]);
    die(&a, &fa);
    wait_for("the replay", || sent(&fa).len() == 3);
    // a replayed line waits behind the turn's message: finish that turn to see it go
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(sent(&fa), ["first", "turn left", "first"]);
    assert_eq!(undelivered(&a), [QUEUED]);
}

/// A process that dies by itself after Stop, before the watchdog's kill, is that kill: before
/// `init` nothing was taken, so nothing runs again and every written message is reported.
#[test]
fn an_exit_after_stop_before_init_never_runs_the_stopped_message_again() {
    for resume_missing in [false, true] {
        let w = Window::with_timing(2.0, |t| t.cancel_grace = Duration::from_secs(60));
        let (a, fa) = if resume_missing {
            w.chat(1)
        } else {
            w.idle_chat(1)
        };
        if resume_missing {
            a.rebind("55555555-5555-4555-8555-555555555555".into());
        }
        let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
        a.send(message("first")).unwrap();
        wait_for("written", || sent(&fa).len() == 1);
        let line = Outgoing {
            message_id: Some(QUEUED.into()),
            ..Outgoing::text("turn left")
        };
        a.queue_line(line, QUEUED).unwrap();
        a.cancel();
        let restart = a.settle_exit(fa.gen.load(Ordering::SeqCst), killed(resume_missing));
        assert!(restart.is_none(), "resume_missing={resume_missing}");
        wait_for("the finish", || finished.load(Ordering::SeqCst) == 1);
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(sent(&fa), ["first", "turn left"], "not replayed");
        assert_eq!(undelivered(&a), [QUEUED, "first"]);
        assert_eq!(a.state(), AgentSessionState::Idle);
        assert_eq!(finished.load(Ordering::SeqCst), 1, "once");
    }
}

/// After `init` the message was taken: the same exit settles the turn as stopped, with no respawn,
/// no "connection lost" and nothing reported.
#[test]
fn an_exit_after_stop_settles_the_turn_as_stopped() {
    let w = Window::with_timing(2.0, |t| t.cancel_grace = Duration::from_secs(60));
    let (a, fa) = w.idle_chat(1);
    let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    fa.events(vec![started()]);
    wait_for("init", || {
        has(&a.snapshot(0).1, |e| {
            matches!(e, AgentEvent::SessionStarted { .. })
        })
    });
    a.cancel();
    let restart = a.settle_exit(fa.gen.load(Ordering::SeqCst), killed(false));
    assert!(restart.is_none());
    wait_for("the finish", || finished.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(finished.load(Ordering::SeqCst), 1, "once");
    assert_eq!(sent(&fa), ["first"]);
    assert!(undelivered(&a).is_empty());
    assert_eq!(a.state(), AgentSessionState::Idle);
    let events = a.snapshot(0).1;
    assert!(!has(&events, |e| matches!(e, AgentEvent::Error { .. })));
    assert!(has(&events, |e| matches!(
        e,
        AgentEvent::SessionEnded {
            reason: SessionEndReason::Killed,
            ..
        }
    )));
}

/// Stop forgets a steer the backend has not echoed: it is taken back and reported, once.
#[test]
fn a_steer_pending_at_stop_is_discarded_and_reported() {
    let r = Rig::new();
    r.send("work");
    r.fake.events(vec![started()]);
    r.until("init seen", |s, _| s == AgentSessionState::Running);
    let id = "22222222-2222-4222-8222-222222222222";
    r.session
        .steer(Outgoing::text("change course"), id)
        .unwrap();
    r.session.cancel();
    assert_eq!(r.fake.count(|c| *c == Call::Discard(id.into())), 1);
    r.fake.events(vec![finished(TurnFinishReason::Interrupted)]);
    r.idle();
    assert_eq!(undelivered(&r.session), [id]);
}

/// While a new session waits for the history it must carry (`reseeding`), a second exit and a
/// Stop both leave one account of the message: sent again once, or dropped and answered.
#[test]
fn a_second_exit_while_the_history_is_still_to_be_replayed_keeps_the_message_once() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    a.rebind("55555555-5555-4555-8555-555555555555".into());
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(true))
        .unwrap();
    // the history is not replayed yet; a process started for it meanwhile dies too
    a.ensure_process().unwrap();
    let again = a.settle_exit(fa.gen.load(Ordering::SeqCst), killed(false));
    assert_eq!(sent(&fa).len(), 1, "nothing goes out before the history");
    assert!(undelivered(&a).is_empty());
    run_respawn(&a, restart);
    if let Some(r) = again {
        run_respawn(&a, r);
    }
    wait_for("the replay", || sent(&fa) == ["first", "first"]);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sent(&fa).len(), 2, "once");
    assert!(undelivered(&a).is_empty());
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("the finish", || finished.load(Ordering::SeqCst) == 1);
}

#[test]
fn a_stop_while_the_history_is_still_to_be_replayed_drops_the_message_and_answers_it() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    let (_started, finished) = count_turn_points(&w.sessions, &a.chat_id);
    a.rebind("55555555-5555-4555-8555-555555555555".into());
    a.send(message("first")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(true))
        .unwrap();
    assert_eq!(a.cancel().dropped, ["first"]);
    run_respawn(&a, restart);
    wait_for("the finish", || finished.load(Ordering::SeqCst) == 1);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(sent(&fa).len(), 1);
    assert_eq!(finished.load(Ordering::SeqCst), 1, "once");
    assert!(undelivered(&a).is_empty(), "told once, by the answer");
}

/// A turn whose process died before it took the message is replayed under the number its start
/// was told, and finished once, under that number.
#[test]
fn a_replayed_turn_keeps_its_announced_number() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    a.send(message("again")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    fa.ended(1);
    wait_for("replayed", || sent(&fa).len() == 2);
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

// ---- a process that dies, a start that fails, a second message during the hook ---------------

/// Ends the process of `s` and runs the restart its exit asks for, on this thread.
fn die(s: &Arc<Session>, fake: &Fake) {
    if let Some(r) = s.settle_exit(fake.gen.load(Ordering::SeqCst), killed(false)) {
        run_respawn(s, r);
    }
}

/// A Git-like `agent.turn-baseline` and its turn hooks: it vouches for `before` only while the
/// asked turn is the one whose start it saw and whose finish it has not. Answers with the turn
/// numbers it was asked for.
fn git_like_baseline(w: &Window, before: &'static [u8]) -> Arc<Mutex<Vec<u64>>> {
    use super::api;
    let recorded: Arc<Mutex<Option<u64>>> = Arc::default();
    let asked: Arc<Mutex<Vec<u64>>> = Arc::default();
    let start = Arc::clone(&recorded);
    w.sessions
        .points()
        .extend_raw(&api::TURN_STARTED, "git-started", move |t| {
            *start.lock() = Some(t.turn);
        });
    let finish = Arc::clone(&recorded);
    w.sessions
        .points()
        .extend_raw(&api::TURN_FINISHED, "git-finished", move |t| {
            let mut r = finish.lock();
            if r.is_some_and(|n| n <= t.turn) {
                *r = None;
            }
        });
    let log = Arc::clone(&asked);
    w.sessions
        .points()
        .provide_raw(&api::TURN_BASELINE, "git-baseline", move |q| {
            log.lock().push(super::runner::turn_in_session(q.turn));
            (*recorded.lock() == Some(q.turn)).then(|| {
                q.paths
                    .iter()
                    .map(|_| Some(api::Baseline::Bytes(before.to_vec())))
                    .collect()
            })
        });
    asked
}

/// A crash in a turn the process had taken leaves nothing to replay: that turn is over there, so
/// the queued message takes a number of its own. Under the dead turn's number Git would still
/// vouch for the text from before the user's edit, and Undo would erase the edit.
#[test]
fn a_message_after_a_crash_mid_turn_never_runs_under_the_dead_turns_number() {
    let w = Window::new(2.0);
    let asked = git_like_baseline(&w, b"before\n");
    let (a, fa) = w.idle_chat(1);
    let note = w.root.join("n.md");
    std::fs::write(&note, "before\n").unwrap();
    a.send(message("one")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    fa.events(vec![started()]);
    wait_for("init", || {
        has(&a.snapshot(0).1, |e| {
            matches!(e, AgentEvent::SessionStarted { .. })
        })
    });
    // the user edits the note in Writer during the turn
    std::fs::write(&note, "the user's edit\n").unwrap();
    a.own_paths_written(std::slice::from_ref(&note));
    a.send(message("two")).unwrap();
    die(&a, &fa);
    wait_for("the queued message is written", || sent(&fa).len() == 2);
    fa.events(vec![
        AgentEvent::ToolCallStarted {
            tool_call_id: "sh".into(),
            tool: "Bash".into(),
            parent_tool_call_id: None,
            message_id: "m2".into(),
            foreign: false,
        },
        AgentEvent::ToolCallInput {
            tool_call_id: "sh".into(),
            input: json!({"command": "make"}),
            writer_command: None,
        },
    ]);
    wait_for("the command", || {
        has(&a.snapshot(0).1, |e| {
            matches!(e, AgentEvent::ToolCallInput { .. })
        })
    });
    std::fs::write(&note, "the user's edit\nand the command's\n").unwrap();
    a.vault_paths_changed(std::slice::from_ref(&note), Instant::now());
    assert_eq!(*asked.lock(), [2], "asked for the dead turn");
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("the card", || {
        has(&a.snapshot(0).1, |e| {
            matches!(e, AgentEvent::TurnChanges(_))
        })
    });
    let turn_id = a
        .snapshot(0)
        .1
        .iter()
        .find_map(|e| match &e.event {
            AgentEvent::TurnChanges(s) => Some(s.turn_id.clone()),
            _ => None,
        })
        .unwrap();
    let _ = w
        .sessions
        .changes()
        .revert(&a.chat_id, &turn_id, &w.root, &["n.md".into()]);
    // (the turn's end stamps the note: the body is what Undo must leave)
    let now = std::fs::read_to_string(&note).unwrap();
    assert!(
        now.ends_with("the user's edit\nand the command's\n"),
        "Undo erased the user's edit: {now:?}"
    );
}

fn call_started(id: &str, tool: &str) -> AgentEvent {
    AgentEvent::ToolCallStarted {
        tool_call_id: id.into(),
        tool: tool.into(),
        parent_tool_call_id: None,
        message_id: "m2".into(),
        foreign: false,
    }
}

/// The turn is open as soon as what the watcher reports can be a command's: the call is announced (or
/// allowed), and its input comes in an event of its own.
#[test]
fn a_change_reported_before_the_commands_input_is_the_turns() {
    for asked in [false, true] {
        let w = Window::new(2.0);
        let (a, fa) = w.idle_chat(1);
        let note = w.root.join("n.md");
        a.send(message("one")).unwrap();
        wait_for("written", || sent(&fa).len() == 1);
        if asked {
            let mut card = permission("p1");
            if let AgentEvent::PermissionRequest {
                tool, tool_call_id, ..
            } = &mut card
            {
                *tool = "Bash".into();
                *tool_call_id = Some("sh".into());
            }
            fa.events(vec![started(), card, call_started("sh", "Bash")]);
            wait_for("the card", || {
                let allow = PermissionDecision::Allow;
                a.permission("p1", allow, None, None, None).is_ok()
            });
        } else {
            fa.events(vec![started(), call_started("sh", "Bash")]);
        }
        let changes = w.sessions.changes();
        wait_for("the turn is open", || {
            changes.open_turn_id(&a.chat_id).is_some()
        });
        std::fs::write(&note, "the command's\n").unwrap();
        a.vault_paths_changed(std::slice::from_ref(&note), Instant::now());
        fa.events(vec![finished_event(TurnFinishReason::Completed)]);
        wait_for("the card of the turn", || !cards(&a).is_empty());
        assert_eq!(cards(&a)[0].files[0].path, "n.md", "asked={asked}");
    }
}

/// After a lost stream one batch can say a whole turn: nothing of it is left open for the next one.
#[test]
fn a_batch_that_ends_the_turn_leaves_none_open() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let note = w.root.join("n.md");
    std::fs::write(&note, "before\n").unwrap();
    a.send(message("one")).unwrap();
    wait_for("written", || sent(&fa).len() == 1);
    let input = |id: &str, input: serde_json::Value| AgentEvent::ToolCallInput {
        tool_call_id: id.into(),
        input,
        writer_command: None,
    };
    fa.events(vec![
        started(),
        call_started("ed", "Edit"),
        input("ed", json!({"file_path": note})),
        call_started("sh", "Bash"),
        input("sh", json!({"command": "make"})),
        finished_event(TurnFinishReason::Completed),
    ]);
    fa.events(vec![text("after")]);
    wait_for("the next line", || {
        has(&a.snapshot(0).1, |e| matches!(e, AgentEvent::Text { .. }))
    });
    assert!(w.sessions.changes().open_turn_id(&a.chat_id).is_none());
    // (what the user does then is in no turn)
    std::fs::write(&note, "the user's\n").unwrap();
    a.send(message("two")).unwrap();
    wait_for("written", || sent(&fa).len() == 2);
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("the second end", || {
        let ends = |e: &&AgentEventEnvelope| matches!(e.event, AgentEvent::TurnFinished { .. });
        a.snapshot(0).1.iter().filter(ends).count() == 2
    });
    assert!(cards(&a).is_empty(), "{:?}", cards(&a));
}

/// A process that keeps exiting before it takes the message: the message is reported as not
/// sent, and its secret notes go back to the chat.
#[test]
fn a_process_that_keeps_exiting_reports_the_message_it_was_replaying() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let mut out = message("m");
    out.notes = vec!["The user granted TOKEN.".into()];
    a.send(out).unwrap();
    for _ in 0..3 {
        die(&a, &fa);
    }
    assert_eq!(sent(&fa).len(), 3, "written and replayed twice");
    assert_eq!(undelivered(&a), ["m"]);
    assert_eq!(a.claim_secret_notes(), ["The user granted TOKEN."]);
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

/// A close between an exit and its restart drops the replay in its own answer.
#[test]
fn a_close_between_an_exit_and_its_respawn_answers_the_replay() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    a.send(message("m")).unwrap();
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(false))
        .unwrap();
    assert_eq!(a.close().dropped, ["m"]);
    run_respawn(&a, restart);
    assert_eq!(sent(&fa).len(), 1);
}

/// A message sent between a resume that found nothing and the new session's start goes behind
/// the replay, which waits for the history it must carry.
#[test]
fn a_message_sent_before_the_history_is_replayed_waits_behind_the_replay() {
    let w = Window::new(2.0);
    let (a, fa) = w.chat(1);
    a.rebind("55555555-5555-4555-8555-555555555555".into());
    a.send(message("first")).unwrap();
    let restart = a
        .settle_exit(fa.gen.load(Ordering::SeqCst), killed(true))
        .unwrap();
    a.send(message("second")).unwrap();
    assert_eq!(sent(&fa), ["first"], "written before the history");
    run_respawn(&a, restart);
    wait_for("the replay", || sent(&fa) == ["first", "first"]);
}

/// The process is replaced after the message was written and the replacement cannot start: the
/// message is reported and its turn finished, once.
#[test]
fn a_start_that_fails_after_the_message_was_written_finishes_its_turn() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let mut out = message("m");
    out.notes = vec!["The user granted TOKEN.".into()];
    a.send(out).unwrap();
    fa.say(Message::StartFailed {
        kind: AgentErrorKind::SpawnFailed,
        message: "no".into(),
        retryable: true,
    });
    wait_for("told", || undelivered(&a) == ["m"]);
    wait_for("the finish", || seen.lock().len() >= 2);
    assert_eq!(a.claim_secret_notes(), ["The user granted TOKEN."]);
    assert_eq!(*seen.lock(), vec![("started", 1), ("finished", 1)]);
}

/// A second message while the first one's `turn-started` hook runs only joins the queue: the
/// agent gets nothing while the hook's contributors still read the vault, and gets the two in the
/// order they were sent.
#[test]
fn a_message_sent_during_the_hook_waits_behind_the_one_that_announced() {
    let w = Window::new(2.0);
    let (a, fa) = w.idle_chat(1);
    let seen = record_turn_numbers(&w.sessions, &a.chat_id);
    let (entered, release) = hold_turn_started(&w.sessions, &a.chat_id);
    let sender = Arc::clone(&a);
    let sending = std::thread::spawn(move || sender.send(message("A")));
    entered.recv().unwrap();
    assert!(a.send(message("B")).unwrap().dropped.is_empty());
    assert!(sent(&fa).is_empty(), "written during the hook");
    release.send(()).unwrap();
    sending.join().unwrap().unwrap();
    wait_for("A was written", || sent(&fa) == ["A"]);
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    wait_for("then B", || sent(&fa) == ["A", "B"]);
    fa.events(vec![finished_event(TurnFinishReason::Completed)]);
    // B's turn was never announced (it joined the queue); its end still names its number
    wait_for("both finishes", || seen.lock().len() >= 3);
    assert_eq!(
        *seen.lock(),
        vec![("started", 1), ("finished", 1), ("finished", 2)]
    );
}
