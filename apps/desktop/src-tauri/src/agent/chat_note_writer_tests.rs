use super::*;
use crate::agent::chat_fold::{self, BuildChat, SessionFacts};
use crate::agent::chat_store::{
    self, ExpectedWriter, HandoffComment, HandoffSource, Quiet, Writes,
};
use crate::agent::events::{AgentEvent, TurnFinishReason};
use crate::features::scope::Spawner;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use tempfile::TempDir;

const ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";
const T0: i64 = 1_794_906_725_123;

fn vault() -> (TempDir, PathBuf) {
    let d = TempDir::new().unwrap();
    let root = d.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
    (d, root)
}

fn fixture(name: &str) -> String {
    let p = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/fixtures/agent-chat-notes")
        .join(name);
    std::fs::read_to_string(p).unwrap()
}

fn chat_facts(with_session: bool) -> BuildChat {
    BuildChat {
        title: "Plan the review".into(),
        project_path: Some("Projects/Demo".into()),
        backend_id: Some("claude".into()),
        session: with_session.then(|| SessionFacts {
            session_id: ID.into(),
            cli_version: Some("2.1.325".into()),
            model: Some("claude-sonnet-5-5".into()),
        }),
        resume_session_id: None,
        reported_model: None,
    }
}

fn fresh_state() -> chat_fold::NoteState {
    chat_fold::new_note_state(ID, Some("Projects/Demo"), T0, "claude")
}

struct RecordingWrites {
    paths: Mutex<Vec<PathBuf>>,
    window: String,
}

impl Writes for RecordingWrites {
    fn wrote(&self, path: &Path) {
        self.paths.lock().unwrap().push(path.to_path_buf());
    }
    fn window(&self) -> &str {
        &self.window
    }
}

fn recording(label: &str) -> (Arc<RecordingWrites>, WritesFor) {
    let rec = Arc::new(RecordingWrites {
        paths: Mutex::new(Vec::new()),
        window: label.to_string(),
    });
    let r = Arc::clone(&rec);
    let f: WritesFor = Arc::new(move |_label| {
        let b: Arc<dyn Writes + Send + Sync> = r.clone();
        b
    });
    (rec, f)
}

fn text_ev(id: &str, text: &str) -> AgentEvent {
    AgentEvent::Text {
        message_id: id.into(),
        block_index: 0,
        text: text.into(),
    }
}

fn turn_finished() -> AgentEvent {
    AgentEvent::TurnFinished {
        reason: TurnFinishReason::Completed,
        duration_ms: 10,
        api_duration_ms: None,
        num_turns: Some(1),
        is_error: false,
        result: None,
        session_id: None,
        errors: Vec::new(),
        turn_id: None,
    }
}

fn session_started(session_id: &str, cli_version: &str, model: Option<&str>) -> AgentEvent {
    AgentEvent::SessionStarted {
        session_id: session_id.into(),
        model: model.map(str::to_string),
        cwd: "/v".into(),
        permission_mode: None,
        tools: Vec::new(),
        slash_commands: Vec::new(),
        skills: Vec::new(),
        mcp_servers: Vec::new(),
        cli_version: Some(cli_version.into()),
    }
}

fn msg(id: &str, text: &str) -> SentMessage {
    SentMessage {
        message_id: id.into(),
        text: text.into(),
        context: Vec::new(),
        ts: T0,
    }
}

fn wait_until(flag: &(Mutex<bool>, Condvar), what: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut g = flag.0.lock().unwrap();
    while !*g {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for {what}");
        let (next, timeout) = flag.1.wait_timeout(g, left).unwrap();
        g = next;
        if timeout.timed_out() && !*g {
            panic!("timed out waiting for {what}");
        }
    }
}

#[test]
fn a_send_and_turn_finished_coalesce_into_one_write_with_the_writes_mark() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Hello."));
    writer.event(ID, &text_ev("a1", "Hi there."), T0 + 100, None);
    writer.event(ID, &turn_finished(), T0 + 200, None);
    writer.flush_all();
    let paths = rec.paths.lock().unwrap().clone();
    assert_eq!(paths.len(), 1, "one coalesced write: {paths:?}");
    let note_path = chat_store::find(&root, ID).unwrap().unwrap();
    assert_eq!(
        paths[0], note_path,
        "the writer's own-write mark was told the path"
    );
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Hello."));
    assert!(md.contains("Hi there."));
    assert!(md.contains("## assistant"));
}

#[test]
fn a_burst_of_streaming_deltas_saves_nothing() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Hello."));
    let _ = writer.flush(ID);
    let baseline = rec.paths.lock().unwrap().len();
    assert_eq!(baseline, 1);
    chat_fold::reset_note_state_clones();
    for i in 0..50 {
        writer.event(
            ID,
            &AgentEvent::TextDelta {
                message_id: "a1".into(),
                block_index: 0,
                text: format!("delta {i} "),
            },
            T0 + 100 + i,
            None,
        );
    }
    let _ = writer.flush(ID);
    assert_eq!(
        chat_fold::note_state_clones(),
        0,
        "streaming deltas never clone the note state"
    );
    assert_eq!(
        rec.paths.lock().unwrap().len(),
        baseline,
        "text deltas never schedule a write"
    );
    let state = writer.note(ID).unwrap();
    assert_eq!(
        state.messages.len(),
        1,
        "the streamed turn is still pending"
    );
    assert!(!state.pending.is_empty());
}

struct BlockingWrites {
    calls: AtomicUsize,
    paths: Mutex<Vec<PathBuf>>,
    window: String,
    entered: (Mutex<bool>, Condvar),
    release: (Mutex<bool>, Condvar),
}

impl Writes for BlockingWrites {
    fn wrote(&self, path: &Path) {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            {
                let mut g = self.entered.0.lock().unwrap();
                *g = true;
                self.entered.1.notify_all();
            }
            let mut g = self.release.0.lock().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !*g {
                let left = deadline.saturating_duration_since(Instant::now());
                assert!(!left.is_zero(), "timed out waiting for the release");
                let (next, timeout) = self.release.1.wait_timeout(g, left).unwrap();
                g = next;
                if timeout.timed_out() && !*g {
                    panic!("timed out waiting for the release");
                }
            }
        }
        self.paths.lock().unwrap().push(path.to_path_buf());
    }
    fn window(&self) -> &str {
        &self.window
    }
}

#[test]
fn a_change_during_an_in_flight_write_schedules_exactly_one_follow_up() {
    let (_d, root) = vault();
    let blocking = Arc::new(BlockingWrites {
        calls: AtomicUsize::new(0),
        paths: Mutex::new(Vec::new()),
        window: "main".into(),
        entered: (Mutex::new(false), Condvar::new()),
        release: (Mutex::new(false), Condvar::new()),
    });
    let b = Arc::clone(&blocking);
    let writes: WritesFor = Arc::new(move |_label| {
        let w: Arc<dyn Writes + Send + Sync> = b.clone();
        w
    });
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Hello."));
    // wait for the first save to be in flight (blocked in its own-write mark)
    wait_until(
        &blocking.entered,
        "the first save to enter the own-write mark",
    );
    // change the note while that write is in flight
    writer.event(ID, &text_ev("a1", "Answered."), T0 + 100, None);
    writer.event(ID, &turn_finished(), T0 + 200, None);
    {
        let mut g = blocking.release.0.lock().unwrap();
        *g = true;
        blocking.release.1.notify_all();
    }
    writer.flush_all();
    assert_eq!(
        blocking.calls.load(Ordering::SeqCst),
        2,
        "the change during the write caused exactly one follow-up write"
    );
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Answered."), "the follow-up saved the new turn");
}

#[test]
fn session_started_replaces_the_handoff_comment_and_writes_the_session_id() {
    let (_d, root) = vault();
    chat_store::save(&root, ID, &fixture("basic.md"), None).unwrap();
    chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let disk = chat_store::load(&root, ID).unwrap().1;
    let meta = chat_store::meta_from_text(&disk).unwrap().unwrap();
    let (final_md, _epoch) = chat_store::handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        HandoffComment {
            from: "dev-a".into(),
            from_name: Some("Studio Mac".into()),
            to: "dev-b".into(),
            epoch: 0,
            at: 0,
            source: HandoffSource::Agent,
            reason: None,
            summary: "Goal: carry on.".into(),
        },
        5000,
        &Quiet,
    )
    .unwrap();
    let state = chat_fold::parse_note(&final_md).unwrap();
    assert!(state.handoff.is_some());
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-b".into()),
    );
    writer.open(
        ID,
        "main",
        chat_facts(false),
        state,
        Some("dev-b".into()),
        Some(2),
    );
    writer.event(
        ID,
        &session_started("ses-new", "2.1.346", Some("claude-opus-5")),
        6000,
        None,
    );
    writer.flush_all();
    let (meta, body) = chat_store::parse_note(&chat_store::load(&root, ID).unwrap().1).unwrap();
    assert_eq!(meta.session_id.as_deref(), Some("ses-new"));
    assert_eq!(meta.cli_version.as_deref(), Some("2.1.346"));
    assert_eq!(meta.model.as_deref(), Some("claude-opus-5"));
    assert!(body.handoff.is_none(), "the comment is gone from disk");
    let kept = writer.note(ID).unwrap();
    assert!(kept.handoff.is_none(), "the fold state cleared it");
    let paths = rec.paths.lock().unwrap().clone();
    assert_eq!(paths, vec![chat_store::find(&root, ID).unwrap().unwrap()]);
    // the expected owner/epoch fence was used: the note is still dev-b/2
    assert_eq!(meta.owner.as_deref(), Some("dev-b"));
    assert_eq!(meta.owner_epoch, Some(2));
}

#[test]
fn a_stale_writer_expectation_refuses_and_leaves_the_note_untouched() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    // the note on disk is owned by dev-b at epoch 2, the writer thinks it is dev-a/1
    chat_store::save(&root, ID, &fixture("basic.md"), None).unwrap();
    chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let disk = chat_store::load(&root, ID).unwrap().1;
    let meta = chat_store::meta_from_text(&disk).unwrap().unwrap();
    let (final_md, _) = chat_store::handoff(
        &root,
        ID,
        &ExpectedWriter::from_meta(&meta),
        "dev-b",
        HandoffComment {
            from: "dev-a".into(),
            from_name: None,
            to: "dev-b".into(),
            epoch: 0,
            at: 0,
            source: HandoffSource::Agent,
            reason: None,
            summary: "Goal: carry on.".into(),
        },
        5000,
        &Quiet,
    )
    .unwrap();
    let state = chat_fold::parse_note(&final_md).unwrap();
    writer.open(
        ID,
        "main",
        chat_facts(false),
        state,
        Some("dev-a".into()),
        Some(1),
    );
    writer.send(ID, &msg("m-u1", "Should not land."));
    writer.flush_all();
    assert_eq!(chat_store::load(&root, ID).unwrap().1, final_md);
    assert!(
        matches!(
            writer.last_error(ID),
            Some(chat_store::ChatStoreError::OwnershipChanged { .. })
        ),
        "the writer surfaces the typed ownership-changed error, not a generic one"
    );
}

#[test]
fn a_blank_writer_device_id_refuses_a_new_chat_before_any_write() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    for bad in ["", "   ", "\t "] {
        let writer = ChatNoteWriter::with_clock(
            root.clone(),
            Duration::from_secs(30),
            writes.clone(),
            Arc::new(|| T0),
            Some(bad.into()),
        );
        writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
        writer.send(ID, &msg("m-u1", "Should not land."));
        writer.flush_all();
        assert_eq!(
            chat_store::find(&root, ID).unwrap(),
            None,
            "no note for {bad:?}"
        );
        assert!(
            matches!(
                writer.last_error(ID),
                Some(chat_store::ChatStoreError::OwnershipChanged { .. })
            ),
            "{bad:?}: {:?}",
            writer.last_error(ID)
        );
    }
    assert!(
        rec.paths.lock().unwrap().is_empty(),
        "nothing was marked written"
    );
}

#[test]
fn close_flushes_and_drops_the_slot() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Hello."));
    let _ = writer.close(ID);
    assert!(writer.note(ID).is_none(), "the slot is removed");
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Hello."), "the pending write flushed first");
}

#[test]
fn reopening_a_dirty_slot_flushes_the_pending_write_first() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Old message."));
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(
        md.contains("Old message."),
        "the replaced dirty slot's write landed"
    );
    assert!(writer.note(ID).unwrap().messages.is_empty());
}

#[test]
fn flush_and_shutdown_return_when_the_worker_failed_to_start() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_spawner(
        Spawner::refusing(),
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "Never written."));
    let _ = writer.flush(ID);
    writer.flush_all();
    writer.shutdown();
}

fn blocking_writes() -> Arc<BlockingWrites> {
    Arc::new(BlockingWrites {
        calls: AtomicUsize::new(0),
        paths: Mutex::new(Vec::new()),
        window: "main".into(),
        entered: (Mutex::new(false), Condvar::new()),
        release: (Mutex::new(false), Condvar::new()),
    })
}

fn release_blocking_write(b: &BlockingWrites) {
    let mut g = b.release.0.lock().unwrap();
    *g = true;
    b.release.1.notify_all();
}

/// Keep sending probe messages until a transition refuses one (returns its id); every accepted
/// probe id is pushed to `accepted`.
fn probe_until_refused(writer: &ChatNoteWriter, accepted: &mut Vec<String>) -> String {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut i = 0usize;
    loop {
        let id = format!("probe-{i}");
        if writer.send(ID, &msg(&id, &format!("Message {id}."))) {
            accepted.push(id);
        } else {
            return id;
        }
        i += 1;
        assert!(
            Instant::now() < deadline,
            "the transition never refused a send"
        );
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn open_refuses_new_sends_while_replacing_and_flushes_every_accepted_one() {
    let (_d, root) = vault();
    let blocking = blocking_writes();
    let b = Arc::clone(&blocking);
    let writes: WritesFor = Arc::new(move |_label| {
        let w: Arc<dyn Writes + Send + Sync> = b.clone();
        w
    });
    let writer = Arc::new(ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(1),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    ));
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    assert!(writer.send(ID, &msg("m-u1", "Accepted before replace.")));
    wait_until(
        &blocking.entered,
        "the first save to enter the own-write mark",
    );
    let w2 = Arc::clone(&writer);
    let opener = std::thread::spawn(move || {
        w2.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    });
    let mut accepted = Vec::new();
    let refused = probe_until_refused(&writer, &mut accepted);
    release_blocking_write(&blocking);
    opener.join().unwrap();
    writer.flush_all();
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Accepted before replace."), "{md}");
    for id in &accepted {
        assert!(
            md.contains(&format!("Message {id}.")),
            "accepted {id} was lost from {md}"
        );
    }
    assert!(!md.contains(&format!("Message {refused}.")));
    assert!(
        writer.note(ID).unwrap().messages.is_empty(),
        "the replacement slot holds no old messages"
    );
}

#[test]
fn close_refuses_new_sends_while_closing_and_flushes_every_accepted_one() {
    let (_d, root) = vault();
    let blocking = blocking_writes();
    let b = Arc::clone(&blocking);
    let writes: WritesFor = Arc::new(move |_label| {
        let w: Arc<dyn Writes + Send + Sync> = b.clone();
        w
    });
    let writer = Arc::new(ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(1),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    ));
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    assert!(writer.send(ID, &msg("m-u1", "Accepted before close.")));
    wait_until(
        &blocking.entered,
        "the first save to enter the own-write mark",
    );
    let w2 = Arc::clone(&writer);
    let closer = std::thread::spawn(move || {
        let _ = w2.close(ID);
    });
    let mut accepted = Vec::new();
    let refused = probe_until_refused(&writer, &mut accepted);
    release_blocking_write(&blocking);
    closer.join().unwrap();
    writer.flush_all();
    assert!(writer.note(ID).is_none(), "the slot is removed");
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Accepted before close."), "{md}");
    for id in &accepted {
        assert!(
            md.contains(&format!("Message {id}.")),
            "accepted {id} was lost from {md}"
        );
    }
    assert!(!md.contains(&format!("Message {refused}.")));
}

#[test]
fn after_shutdown_updates_are_refused_and_close_flush_are_harmless_no_ops() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    assert!(writer.open(ID, "main", chat_facts(true), fresh_state(), None, None));
    assert!(writer.send(ID, &msg("m-u1", "Saved.")));
    let _ = writer.flush(ID);
    let writes_before = rec.paths.lock().unwrap().len();
    assert_eq!(writes_before, 1);
    let before = writer.note(ID).unwrap();
    writer.shutdown();
    // never accepted and silently dropped after shutdown: every update is refused
    assert!(!writer.send(ID, &msg("m-u2", "Dropped.")));
    assert!(!writer.steer(ID, &msg("m-u3", "Dropped.")));
    assert!(!writer.mark_delivered(ID, "m-u1"));
    assert!(!writer.unrecord_send(ID, "m-u1"));
    assert!(!writer.event(ID, &text_ev("a1", "Late."), T0 + 100, None));
    assert!(!writer.event(ID, &turn_finished(), T0 + 200, None));
    assert!(!writer.open(ID, "main", chat_facts(true), fresh_state(), None, None));
    // close/flush after shutdown are harmless no-ops
    let _ = writer.close(ID);
    let _ = writer.flush(ID);
    writer.flush_all();
    assert_eq!(
        rec.paths.lock().unwrap().len(),
        writes_before,
        "nothing was written after shutdown"
    );
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Saved."));
    assert!(!md.contains("Dropped.") && !md.contains("Late."));
    // the refused open did not replace the slot's state
    assert_eq!(writer.note(ID).unwrap(), before);
}

#[test]
fn a_writer_identity_for_another_device_refuses_and_drops_the_slot() {
    let (_d, root) = vault();
    chat_store::save(&root, ID, &fixture("basic.md"), None).unwrap();
    chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let before = chat_store::load(&root, ID).unwrap().1;
    let state = chat_fold::parse_note(&before).unwrap();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-b".into()),
    );
    writer.open(
        ID,
        "main",
        chat_facts(false),
        state,
        Some("dev-a".into()),
        Some(1),
    );
    writer.send(ID, &msg("m-u1", "Foreign write."));
    writer.flush_all();
    assert_eq!(
        chat_store::load(&root, ID).unwrap().1,
        before,
        "the foreign-owned note is untouched"
    );
    assert!(
        matches!(
            writer.last_error(ID),
            Some(chat_store::ChatStoreError::OwnershipChanged { .. })
        ),
        "the writer surfaces OwnershipChanged"
    );
    assert!(writer.note(ID).is_none(), "the refused slot is dropped");
    assert!(
        rec.paths.lock().unwrap().is_empty(),
        "nothing was marked written"
    );
}

#[test]
fn a_resolved_message_received_schedules_one_debounced_write() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    let lookup = |id: &str| match id {
        "m-u1" => Some(chat_fold::SentLine {
            text: "Accepted one.".into(),
            context: Vec::new(),
        }),
        "m-u2" => Some(chat_fold::SentLine {
            text: "Accepted two.".into(),
            context: Vec::new(),
        }),
        _ => None,
    };
    assert!(writer.event(
        ID,
        &AgentEvent::MessageReceived {
            message_id: "m-u1".into()
        },
        T0 + 100,
        Some(&lookup),
    ));
    assert!(writer.event(
        ID,
        &AgentEvent::MessageReceived {
            message_id: "m-u2".into()
        },
        T0 + 150,
        Some(&lookup),
    ));
    assert_eq!(
        writer.note(ID).unwrap().messages.len(),
        2,
        "both accepted messages are in the in-memory note"
    );
    let _ = writer.flush(ID);
    let paths = rec.paths.lock().unwrap().clone();
    assert_eq!(paths.len(), 1, "one coalesced debounced write: {paths:?}");
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(
        md.contains("Accepted one.") && md.contains("Accepted two."),
        "{md}"
    );
}

#[test]
fn an_unresolved_receipt_or_undelivered_steer_writes_nothing() {
    let (_d, root) = vault();
    let (rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_secs(30),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    let none = |_: &str| None::<chat_fold::SentLine>;
    assert!(writer.event(
        ID,
        &AgentEvent::MessageReceived {
            message_id: "unknown".into()
        },
        T0 + 100,
        Some(&none),
    ));
    assert!(writer.event(
        ID,
        &AgentEvent::SteerUndelivered {
            message_id: "unknown".into()
        },
        T0 + 150,
        None,
    ));
    let _ = writer.flush(ID);
    assert!(
        rec.paths.lock().unwrap().is_empty(),
        "no note change schedules no write"
    );
    assert!(chat_store::find(&root, ID).unwrap().is_none());
}

#[test]
fn a_failed_write_is_retried_after_the_obstacle_clears_and_reports_its_error() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    // make the chats folder a file so the first write fails
    let folder = root.join("Projects/Demo/.chats");
    std::fs::write(&folder, "blocked").unwrap();
    writer.send(ID, &msg("m-u1", "Hello after retry."));
    let first = writer.flush(ID);
    assert!(first.is_some(), "the blocked write reports its error");
    assert!(writer.last_error(ID).is_some(), "the error is kept");
    std::fs::remove_file(&folder).unwrap();
    // the failed write stays dirty and retries after the obstacle clears
    let second = writer.flush(ID);
    assert!(second.is_none(), "{second:?}");
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Hello after retry."), "{md}");
}

struct PanicOnceWrites {
    calls: AtomicUsize,
    window: String,
}

impl Writes for PanicOnceWrites {
    fn wrote(&self, _path: &Path) {
        if self.calls.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("writes panic on the first write");
        }
    }
    fn window(&self) -> &str {
        &self.window
    }
}

#[test]
fn a_panicking_write_becomes_a_failed_write_and_the_worker_recovers() {
    let (_d, root) = vault();
    let recorder = Arc::new(PanicOnceWrites {
        calls: AtomicUsize::new(0),
        window: "main".into(),
    });
    let rec = Arc::clone(&recorder);
    let writes: WritesFor = Arc::new(move |_label| {
        let b: Arc<dyn Writes + Send + Sync> = rec.clone();
        b
    });
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    writer.send(ID, &msg("m-u1", "After the panic."));
    let first = writer.flush(ID);
    assert!(first.is_some(), "a panicking write is reported as failed");
    let second = writer.flush(ID);
    assert!(second.is_none(), "{second:?}");
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("After the panic."), "{md}");
    let _ = writer.close(ID);
}

#[test]
fn shutdown_returns_when_the_only_pending_write_fails_persistently() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = Arc::new(ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    ));
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    // make the chats folder a file so every save keeps failing
    let folder = root.join("Projects/Demo/.chats");
    std::fs::write(&folder, "blocked").unwrap();
    assert!(writer.send(ID, &msg("m-u1", "Never saved.")));
    let first = writer.flush(ID);
    assert!(first.is_some(), "the blocked write reports its error");
    assert!(writer.last_error(ID).is_some(), "the error is kept");
    let (tx, rx) = std::sync::mpsc::channel();
    let w = Arc::clone(&writer);
    let stopper = std::thread::spawn(move || {
        w.shutdown();
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(2))
        .expect("shutdown waits for a persistently failing slot to flush");
    stopper.join().unwrap();
    assert!(
        writer.shared.lock().worker_done,
        "the writer worker exited on stop"
    );
}

#[test]
fn shutdown_flushes_a_transiently_failed_write_before_stopping() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    let folder = root.join("Projects/Demo/.chats");
    std::fs::write(&folder, "blocked").unwrap();
    writer.send(ID, &msg("m-u1", "Saved on stop."));
    let first = writer.flush(ID);
    assert!(first.is_some(), "the blocked write reports its error");
    std::fs::remove_file(&folder).unwrap();
    writer.shutdown();
    assert!(
        writer.shared.lock().worker_done,
        "the writer worker exited on stop"
    );
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Saved on stop."), "{md}");
}

#[test]
fn close_keeps_a_dirty_slot_when_the_final_flush_fails_and_writes_later() {
    let (_d, root) = vault();
    let (_rec, writes) = recording("main");
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    writer.open(ID, "main", chat_facts(true), fresh_state(), None, None);
    let folder = root.join("Projects/Demo/.chats");
    std::fs::write(&folder, "blocked").unwrap();
    assert!(writer.send(ID, &msg("m-u1", "Survives a failed close.")));
    let err = writer.close(ID);
    assert!(err.is_some(), "the blocked final flush reports its error");
    assert!(
        writer.note(ID).is_some(),
        "a transient write failure keeps the dirty slot instead of losing the note"
    );
    // the kept slot is Open again and accepts the next accepted message
    assert!(writer.send(ID, &msg("m-u2", "Second message.")));
    std::fs::remove_file(&folder).unwrap();
    let flushed = writer.flush(ID);
    assert!(flushed.is_none(), "{flushed:?}");
    writer.shutdown();
    let (_, md) = chat_store::load(&root, ID).unwrap();
    assert!(md.contains("Survives a failed close."), "{md}");
    assert!(md.contains("Second message."), "{md}");
}

// ----- round 3: deleted notes, flush errors, the save report -----

/// An owned note on disk ("dev-a", epoch 1), its writer slot open, and a switch that makes every
/// write fail while it is set. `attempts` counts the writes the worker tried.
struct Owned {
    _dir: TempDir,
    root: PathBuf,
    writer: ChatNoteWriter,
    fail: Arc<std::sync::atomic::AtomicBool>,
    attempts: Arc<AtomicUsize>,
}

struct FailingWrites(Arc<std::sync::atomic::AtomicBool>);

impl Writes for FailingWrites {
    fn wrote(&self, _path: &Path) {
        assert!(!self.0.load(Ordering::SeqCst), "the disk refuses");
    }
    fn window(&self) -> &str {
        "main"
    }
}

fn owned() -> Owned {
    let (dir, root) = vault();
    chat_store::save(&root, ID, &fixture("basic.md"), None).unwrap();
    chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &Quiet).unwrap();
    let state = chat_fold::parse_note(&chat_store::load(&root, ID).unwrap().1).unwrap();
    let fail = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let attempts = Arc::new(AtomicUsize::new(0));
    let writes: WritesFor = {
        let (fail, attempts) = (Arc::clone(&fail), Arc::clone(&attempts));
        Arc::new(move |_label| {
            attempts.fetch_add(1, Ordering::SeqCst);
            let w: Arc<dyn Writes + Send + Sync> = Arc::new(FailingWrites(Arc::clone(&fail)));
            w
        })
    };
    let writer = ChatNoteWriter::with_clock(
        root.clone(),
        Duration::from_millis(10),
        writes,
        Arc::new(|| T0),
        Some("dev-a".into()),
    );
    assert!(writer.open(
        ID,
        "main",
        chat_facts(true),
        state,
        Some("dev-a".into()),
        Some(1)
    ));
    Owned {
        _dir: dir,
        root,
        writer,
        fail,
        attempts,
    }
}

#[test]
fn a_note_deleted_under_a_dirty_slot_is_dropped_on_close() {
    let o = owned();
    let path = chat_store::find(&o.root, ID).unwrap().unwrap();
    std::fs::remove_file(&path).unwrap();
    o.writer.send(ID, &msg("m-u9", "One more thing."));
    let closed = o.writer.close(ID);
    let after_close = o.attempts.load(Ordering::SeqCst);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        matches!(closed, Some(ChatStoreError::NotFound(_))),
        "{closed:?}"
    );
    assert!(
        o.writer.note(ID).is_none(),
        "the slot of a deleted note is dropped"
    );
    assert_eq!(
        o.attempts.load(Ordering::SeqCst),
        after_close,
        "nothing retries it"
    );
    assert!(!path.exists());
}

#[test]
fn an_open_chat_whose_note_stays_deleted_stops_retrying_until_its_next_change() {
    let o = owned();
    let path = chat_store::find(&o.root, ID).unwrap().unwrap();
    let text = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    o.writer.send(ID, &msg("m-u9", "Kept in memory."));
    let deadline = Instant::now() + Duration::from_secs(20);
    while o.attempts.load(Ordering::SeqCst) < GONE_AFTER as usize {
        assert!(
            Instant::now() < deadline,
            "a file gone for a moment is waited for"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(2_500));
    assert_eq!(o.attempts.load(Ordering::SeqCst), GONE_AFTER as usize);
    // the file is back (a sync): the next change writes all of it
    std::fs::write(&path, text).unwrap();
    o.writer.send(ID, &msg("m-u10", "And this."));
    assert!(o.writer.flush(ID).is_none());
    let md = chat_store::load(&o.root, ID).unwrap().1;
    assert!(md.contains("Kept in memory.") && md.contains("And this."));
}

#[test]
fn a_flush_answers_for_its_own_write_never_for_an_older_failure() {
    let o = owned();
    o.fail.store(true, Ordering::SeqCst);
    o.writer.send(ID, &msg("m-last", "THE LAST MESSAGE"));
    assert!(o.writer.flush(ID).is_some());
    o.fail.store(false, Ordering::SeqCst);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    std::thread::scope(|scope| {
        let (stopped, shared) = (Arc::clone(&stop), Arc::clone(&o.writer.shared));
        // other chats' news wakes the flush again and again before its write ran
        scope.spawn(move || {
            while !stopped.load(Ordering::SeqCst) {
                shared.cv.notify_all();
            }
        });
        let flushed = o.writer.flush(ID);
        stop.store(true, Ordering::SeqCst);
        assert!(flushed.is_none(), "{flushed:?}");
    });
    assert!(chat_store::load(&o.root, ID)
        .unwrap()
        .1
        .contains("THE LAST MESSAGE"));
}

#[test]
fn a_chat_that_cannot_be_saved_is_reported_once_and_once_when_it_can_again() {
    let o = owned();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&reports);
    o.writer.set_report(Arc::new(move |chat, failed| {
        assert_eq!(chat, ID);
        seen.lock()
            .unwrap()
            .push(failed.map(|e| e.save_reason().to_string()));
    }));
    o.writer.send(ID, &msg("m-u1", "Saved at once."));
    assert!(o.writer.flush(ID).is_none());
    assert!(reports.lock().unwrap().is_empty(), "a good save is no news");
    o.fail.store(true, Ordering::SeqCst);
    o.writer.send(ID, &msg("m-u2", "Not saved."));
    let tried = o.attempts.load(Ordering::SeqCst);
    let deadline = Instant::now() + Duration::from_secs(20);
    while o.attempts.load(Ordering::SeqCst) < tried + REPORT_AFTER as usize + 2 {
        assert!(Instant::now() < deadline, "the write is retried");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(
        *reports.lock().unwrap(),
        [Some("the chat note could not be written".to_string())]
    );
    o.fail.store(false, Ordering::SeqCst);
    assert!(o.writer.flush(ID).is_none());
    o.writer.send(ID, &msg("m-u3", "Saved again."));
    assert!(o.writer.flush(ID).is_none());
    assert_eq!(reports.lock().unwrap().len(), 2, "one report each way");
    assert_eq!(reports.lock().unwrap()[1], None);
}

/// A chat whose note could not be opened has no slot, and its text is lost: a take hears it.
#[test]
fn a_chat_reported_as_not_saved_fails_a_flush_until_a_write_succeeds() {
    let o = owned();
    let other = "11111111-2222-4333-8444-555555555555";
    assert!(o.writer.flush(other).is_none(), "nothing to lose");
    let unreadable = ChatStoreError::Io("unreadable".into());
    o.writer.cannot_save(other, &unreadable);
    assert!(matches!(o.writer.flush(other), Some(ChatStoreError::Io(_))));
    o.writer.cannot_save(ID, &unreadable);
    o.writer.send(ID, &msg("m-u1", "Saved."));
    assert!(o.writer.flush(ID).is_none());
    o.writer.close(ID);
    assert!(o.writer.flush(ID).is_none());
}

#[test]
fn a_save_reason_names_the_kind_and_never_the_path() {
    for (error, reason) in [
        (std::io::Error::from_raw_os_error(28), "no space left"),
        (
            std::io::Error::from_raw_os_error(30),
            "the disk is read-only",
        ),
        (
            std::io::Error::from_raw_os_error(13),
            "no permission to write",
        ),
        (
            std::io::Error::other("/vault/Secret plan.md"),
            "the chat note could not be written",
        ),
    ] {
        assert_eq!(ChatStoreError::from(error).save_reason(), reason);
    }
}

/// A vault can be away for hours, and each try looks through all of it.
#[test]
fn a_write_waits_longer_for_a_vault_that_is_away_than_for_a_busy_file() {
    let away = ChatStoreError::Io(chat_store::VAULT_UNREADABLE.into());
    let busy = ChatStoreError::Io("busy".into());
    for err in [&away, &busy] {
        assert_eq!(retry_after(err, 1), Duration::from_millis(50));
        assert_eq!(retry_after(err, 6), Duration::from_millis(1_600));
    }
    assert_eq!(retry_after(&busy, 7), Duration::from_secs(2));
    assert_eq!(retry_after(&away, 8), Duration::from_millis(6_400));
    for failures in [11, u32::MAX] {
        assert_eq!(retry_after(&away, failures), Duration::from_secs(30));
    }
}

/// A disk that was unplugged is no deleted note: what was said is kept, and written when it is
/// back, also by a chat that is closed meanwhile.
#[test]
fn a_vault_that_is_away_keeps_what_was_said_until_it_is_back() {
    let o = owned();
    let away = o.root.with_extension("unplugged");
    std::fs::rename(&o.root, &away).unwrap();
    o.writer.send(ID, &msg("m-u9", "Said while it was away."));
    let closed = o.writer.close(ID);
    let kept = o.writer.note(ID).is_some();
    std::fs::rename(&away, &o.root).unwrap();
    let error = closed.expect("the note was not written");
    assert!(matches!(error, ChatStoreError::Io(_)), "{error:?}");
    assert_eq!(error.save_reason(), chat_store::VAULT_UNREADABLE);
    assert!(kept, "the slot waits for the vault");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !chat_store::load(&o.root, ID)
        .unwrap()
        .1
        .contains("Said while it was away.")
    {
        assert!(Instant::now() < deadline, "it is written when it is back");
        std::thread::sleep(Duration::from_millis(20));
    }
}
