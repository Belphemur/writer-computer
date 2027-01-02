//! Take over of a chat the host still works on (`SPECs/server-mode-spec.md` §3.3): the real
//! `ownership.take` command over the gateway's agent and the fake `claude`.

use super::core::agent::{AgentNotification, AgentOpen, AgentPort, AgentSink, HostMessage};
use super::core::test_support::bare_host_with;
use super::host_agent::HostAgent;
use super::tests::{fake_claude_test_wrapper, host_owned_fixture_note};
use crate::agent::chat_fold::{self, Role};
use crate::agent::chat_note_writer::ChatNoteWriter;
use crate::agent::chat_store::{self, Writes};
use crate::config::ConfigValue;
use crate::control::commands::{control_ctx, find, ControlHost, OwnershipTakeCmd};
use crate::control::protocol::{OwnershipTakeArgs, OwnershipTakeReply};
use crate::features::scope::Spawner;
use crate::ipc::protocol::IpcError;
use crate::ipc::registry::{Call, Origin, Rpc as _};
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A host with one chat of its own, open in the gateway.
struct TakingHost {
    host: crate::serve::ServeHost,
    agent: Arc<HostAgent>,
    device: String,
    root: PathBuf,
    chat: String,
    heard: Receiver<AgentNotification>,
    log: Mutex<Vec<AgentNotification>>,
    data: tempfile::TempDir,
    _vault: tempfile::TempDir,
    _g: parking_lot::MutexGuard<'static, ()>,
}

/// `None`: the fake agent needs `node`, which is not installed.
fn taking_host() -> Option<TakingHost> {
    if !crate::test_script::installed("node") {
        eprintln!("skipped: node not installed");
        return None;
    }
    let guard = crate::device::lock_globals();
    let data = tempfile::tempdir().unwrap();
    let vault = tempfile::tempdir().unwrap();
    let root = vault.path().canonicalize().unwrap();
    let program = fake_claude_test_wrapper(data.path(), None);
    let host = bare_host_with(
        data.path(),
        &root,
        &[
            (
                "agent.binary-path",
                ConfigValue::String(program.to_string_lossy().into_owned()),
            ),
            ("features.gateway.enabled", ConfigValue::Bool(true)),
        ],
    );
    let runtime = super::runtime(&host).expect("the gateway runtime started");
    let agent = runtime
        .inner
        .lock()
        .host_agent
        .clone()
        .expect("the host agent");
    let device = crate::device::existing_id(data.path()).unwrap();
    let chat = host_owned_fixture_note(&root, data.path(), &device);
    let (tx, heard) = channel();
    let sink: AgentSink = Arc::new(move |n| {
        let _ = tx.send(n);
    });
    agent.open(
        AgentOpen {
            root: root.clone(),
            label: crate::serve::SERVE_LABEL.to_string(),
            chat_id: chat.clone(),
            project_path: None,
            backend: Some("claude".into()),
            model: None,
        },
        sink,
    );
    Some(TakingHost {
        host,
        agent,
        device,
        root,
        chat,
        heard,
        log: Mutex::new(Vec::new()),
        data,
        _vault: vault,
        _g: guard,
    })
}

impl TakingHost {
    /// Waits until the chat's room has heard something `wanted` accepts.
    fn hears(&self, what: &str, wanted: impl Fn(&AgentNotification) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !self.log.lock().iter().any(&wanted) {
            let left = deadline.saturating_duration_since(Instant::now());
            let heard = self
                .heard
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("never heard: {what}"));
            self.log.lock().push(heard);
        }
    }

    /// What the room was told about saving so far: `true` for "it is not saved".
    fn saving(&self) -> Vec<bool> {
        self.log.lock().extend(self.heard.try_iter());
        self.log
            .lock()
            .iter()
            .filter_map(|n| match n {
                AgentNotification::Saving { problem } => Some(problem.is_some()),
                _ => None,
            })
            .collect()
    }

    fn take(&self) -> Result<OwnershipTakeReply, IpcError> {
        let control = Arc::new(ControlHost::new(
            Arc::new(self.host.clone()),
            self.data.path().to_path_buf(),
            self.root.clone(),
            Vec::new(),
        ));
        let ctx = control_ctx(&control, self.root.clone(), find("ownership.take").unwrap());
        let call = Call::from_ctx(
            ctx,
            rmpv::Value::Nil,
            Origin::Control {
                device_id: "desk-1".into(),
            },
        );
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(OwnershipTakeCmd.call(
                call,
                OwnershipTakeArgs {
                    chat_id: self.chat.clone(),
                    request_id: None,
                },
            ))
    }

    fn note(&self) -> String {
        chat_store::load(&self.root, &self.chat).unwrap().1
    }

    fn close(self) {
        let until = Instant::now() + crate::close::CLOSE_TOTAL;
        crate::workspace::close_host(
            &self.host,
            crate::serve::SERVE_LABEL,
            &self.root,
            crate::close::Limit::until(until),
        );
        crate::features::lifecycle::exit_until(&self.host, until);
    }
}

#[test]
fn taking_a_chat_mid_turn_keeps_the_partial_answer_and_the_waiting_message() {
    let Some(t) = taking_host() else { return };
    t.agent
        .send(&t.chat, HostMessage::text("[fake:slow] half an answer"))
        .unwrap();
    t.hears("the streamed answer", |n| {
        matches!(n, AgentNotification::Text { .. })
    });
    t.agent
        .send(&t.chat, HostMessage::text("sent while you worked"))
        .unwrap();
    assert!(!t.note().contains("FAKE-CLAUDE-REPLY"));

    let taken = t.take().unwrap().markdown;
    assert!(
        taken.contains("FAKE-CLAUDE-REPLY: half an answer"),
        "the stopped turn is not in the note handed over: {taken}"
    );
    let note = chat_fold::parse_note(&taken).unwrap();
    let waiting: Vec<_> = note
        .messages
        .iter()
        .filter(|m| m.role == Role::User && m.text == "sent while you worked")
        .collect();
    assert_eq!(waiting.len(), 1, "{taken}");
    assert!(waiting[0].unsent, "it was never answered: {taken}");
    // the new owner's agent starts from the turn that was running too
    let summary = note.handoff.expect("the handoff comment").summary;
    assert!(summary.contains("half an answer"), "{summary}");
    t.close();
}

/// What the room's "Your last message was not run." is read from: the take-over ends the turn
/// before it closes the chat, so by then no message waits any more.
#[test]
fn a_message_given_back_by_a_take_over_is_remembered_until_the_next_one() {
    let Some(t) = taking_host() else { return };
    t.agent
        .send(&t.chat, HostMessage::text("[fake:slow] half an answer"))
        .unwrap();
    t.hears("the streamed answer", |n| {
        matches!(n, AgentNotification::Text { .. })
    });
    t.agent
        .send(&t.chat, HostMessage::text("sent while you worked"))
        .unwrap();
    let state = || t.agent.turn_state(&t.chat);
    assert!(state().waiting && !state().unsent);
    let agent = t.agent.running().unwrap();
    let sessions = agent.sessions();
    assert!(sessions.quiesce(crate::serve::SERVE_LABEL, &t.chat));
    assert!(!state().waiting && state().unsent);
    t.agent.send(&t.chat, HostMessage::text("again")).unwrap();
    assert!(!state().unsent);
    t.close();
}

#[test]
fn a_chat_the_host_cannot_save_is_not_handed_over() {
    let Some(t) = taking_host() else { return };
    let fail = Arc::new(AtomicBool::new(true));
    let failing = Arc::clone(&fail);
    t.agent.running().unwrap().set_note_writer(
        &t.root,
        Arc::new(ChatNoteWriter::with_spawner(
            Spawner::detached(),
            t.root.clone(),
            Duration::from_millis(20),
            Arc::new(move |_: &str| {
                let fail = Arc::clone(&failing);
                let writes: Arc<dyn Writes + Send + Sync> = Arc::new(move |_: &Path| {
                    assert!(!fail.load(Ordering::SeqCst), "the disk refuses");
                });
                writes
            }),
            Arc::new(chat_store::now_ms),
            Some(t.device.clone()),
        )),
    );
    t.agent
        .send(&t.chat, HostMessage::text("the last message"))
        .unwrap();
    t.hears("the turn's end", |n| {
        matches!(n, AgentNotification::TurnFinished { .. })
    });
    let before = t.note();
    let refused = t.take().unwrap_err();
    assert_eq!(refused.message, "the chat could not be saved on the server");
    assert_eq!(t.note(), before, "still the host's, at the same epoch");
    assert!(t.agent.has_session(&t.chat));
    // its room hears it once, and once when it is over
    t.hears("that the chat is not saved", |n| {
        matches!(n, AgentNotification::Saving { problem: Some(_) })
    });
    fail.store(false, Ordering::SeqCst);
    t.hears("that the chat is saved again", |n| {
        matches!(n, AgentNotification::Saving { problem: None })
    });
    assert_eq!(t.saving(), [true, false]);
    let taken = t.take().unwrap().markdown;
    assert!(taken.contains("the last message") && taken.contains("FAKE-CLAUDE-REPLY"));
    t.close();
}

#[test]
fn a_chat_whose_note_cannot_be_read_tells_its_room_once() {
    let Some(t) = taking_host() else { return };
    let path = chat_store::find(&t.root, &t.chat).unwrap().unwrap();
    let before = std::fs::read(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    for text in ["hello", "again"] {
        let _ = t.agent.send(&t.chat, HostMessage::text(text));
    }
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(t.saving(), [true]);
    // the note is back, without what was said meanwhile: a take says so instead of handing it over
    std::fs::write(&path, before).unwrap();
    let refused = t.take().unwrap_err();
    assert_eq!(refused.message, "the chat could not be saved on the server");
    t.close();
}
