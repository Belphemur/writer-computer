//! A paired desktop writes to a chat the host runs, with pictures and PDFs, over the real control
//! channel (ADR 2026-12-31, lane C): what the agent gets, what is refused and leaves nothing, and what
//! a lost connection does. The agent is the fake `claude`.

use super::agent_files_tests::{assets, block, has_block, know_models, received, text_of, ASSETS};
use super::agent_host_tests::{agent_host, AgentHost};
use super::feature_tests::wait_for;
use crate::agent::host_chats::{ChatNews, ChatSink, HostChat, HostChats, HostMessage, Look};
use crate::agent::session::SessionOrigin;
use crate::agent::{chat_store, files};
use crate::control::client::{Connected, ControlClient};
use crate::control::commands::ControlHost;
use crate::control::protocol::{
    ChatFileDropArgs, ChatFileGetArgs, ChatFileGetReply, ChatFilePutArgs, ChatFilePutReply,
    ChatSendArgs, ChatSendReply, ChatTakes, ControlError, ControlErrorCode, ControlFrame,
    FollowSnapshot, FollowSubscribeArgs, Hello,
};
use crate::control::server::{ControlServer, ServerLimits};
use crate::control::uploads::Uploads;
use crate::control::{devices, identity};
use crate::features::HostGuard;
use crate::ipc::protocol::{from_wire, to_wire};
use serde::{de::DeserializeOwned, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

/// In the names and in the bytes of the files here: nothing that is said about them may have it.
const MARKER: &str = "zqDESKTOPzq";
const PATIENCE: Duration = crate::test_script::PATIENCE;

pub(crate) fn picture() -> Vec<u8> {
    [b"\x89PNG\r\n\x1a\n", MARKER.as_bytes()].concat()
}

pub(crate) fn pdf() -> Vec<u8> {
    [b"%PDF-1.7\n", MARKER.as_bytes()].concat()
}

/// The control listener of a real host, on a free port, until it is dropped.
pub(crate) struct Listening {
    pub(crate) addr: SocketAddr,
    pub(crate) pin: String,
    pub(crate) token: String,
    /// The store of files of each connection there was.
    stores: Arc<parking_lot::Mutex<Vec<Arc<Uploads>>>>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listening {
    /// With the paired device `desk-1`.
    pub(crate) fn of(h: &AgentHost, limits: ServerLimits) -> Self {
        let served = &h.served;
        let inner = Arc::new(served.host.clone());
        let host = ControlHost::over(inner, served.data.clone(), served.root.clone());
        let stores = Arc::clone(&host.stores);
        let identity = identity::load_or_create(&served.data).unwrap();
        let token = devices::new_token();
        devices::add(&served.data, "desk-1", "Desk", &token, 1).unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let (bound, addr) = std::sync::mpsc::channel();
        let pin = identity.pin.clone();
        // the host's own kind goes with its thread
        let run = HostGuard::carried(move || {
            runtime().block_on(async move {
                let any = "127.0.0.1:0".parse().unwrap();
                let server = ControlServer::bind(any, Arc::new(host), limits, &identity).unwrap();
                bound.send(server.local_addr()).unwrap();
                let ended = async move {
                    let _ = stopped.await;
                };
                server.run(ended).await.unwrap();
            })
        });
        let thread = std::thread::spawn(run);
        Self {
            addr: addr.recv().unwrap(),
            pin,
            token,
            stores,
            stop: Some(stop),
            thread: Some(thread),
        }
    }
}

impl Listening {
    /// The files that wait for their message, on every connection there was.
    fn held(&self) -> usize {
        self.stores.lock().iter().map(|s| s.held_bytes()).sum()
    }
}

impl Drop for Listening {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// One connection of the desktop.
struct Desk {
    runtime: tokio::runtime::Runtime,
    client: ControlClient,
}

impl Desk {
    fn connect(host: &Listening) -> Result<Self, ControlError> {
        let runtime = runtime();
        let hello = Hello::with_token("desk-1", "Desk", &host.token);
        let connected = runtime.block_on(ControlClient::connect(
            host.addr, &host.pin, "host", hello, PATIENCE,
        ))?;
        let Connected::Welcome { client, .. } = connected else {
            panic!("the device is paired");
        };
        Ok(Self { runtime, client })
    }

    fn call<T: DeserializeOwned>(
        &mut self,
        command: &str,
        args: &impl Serialize,
    ) -> Result<T, ControlError> {
        let reply = self
            .runtime
            .block_on(self.client.call_with(command, args))?;
        Ok(from_wire(reply).unwrap())
    }

    /// Brings a whole file in pieces of `each` bytes, the last answer.
    fn put(
        &mut self,
        message: &ChatSendArgs,
        (id, name, bytes): (&str, &str, &[u8]),
        each: usize,
    ) -> Result<ChatFilePutReply, ControlError> {
        let mut last = ChatFilePutReply::More;
        for (at, piece) in bytes.chunks(each).enumerate() {
            assert_eq!(last, ChatFilePutReply::More);
            last = self.call(
                "chat.file.put",
                &piece_of(message, id, name, bytes.len(), at * each, piece),
            )?;
        }
        Ok(last)
    }

    fn follow(&mut self, chat: &HostChat) -> FollowSnapshot {
        let args = FollowSubscribeArgs {
            chat_id: chat.chat_id.clone(),
            after_seq: None,
            stream: None,
        };
        self.call("follow.subscribe", &args).unwrap()
    }

    /// Follows the chat for good: [`Self::told`] is what comes after the first snapshot.
    fn subscribe(&mut self, chat: &HostChat) -> FollowSnapshot {
        let args = FollowSubscribeArgs {
            chat_id: chat.chat_id.clone(),
            after_seq: None,
            stream: None,
        };
        let asked = self.client.subscribe("follow", to_wire(&args).unwrap());
        from_wire(self.runtime.block_on(asked).unwrap().1).unwrap()
    }

    /// The next snapshot that the host sends by itself.
    #[track_caller]
    fn told(&mut self) -> FollowSnapshot {
        let next = async {
            loop {
                match self.client.next_frame().await.unwrap() {
                    Some(ControlFrame::Subscribed(s)) => {
                        return Some(from_wire(s.snapshot).unwrap())
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        };
        let told = self
            .runtime
            .block_on(async { tokio::time::timeout(PATIENCE, next).await });
        told.ok().flatten().expect("a snapshot nobody asked for")
    }
}

fn piece_of(
    message: &ChatSendArgs,
    id: &str,
    name: &str,
    size: usize,
    offset: usize,
    bytes: &[u8],
) -> ChatFilePutArgs {
    ChatFilePutArgs {
        chat_id: message.chat_id.clone(),
        message_id: message.message_id.clone(),
        upload_id: id.into(),
        name: name.into(),
        size: size as u64,
        offset: offset as u64,
        bytes: bytes.to_vec(),
    }
}

fn message(chat: &HostChat, text: &str, files: &[&str]) -> ChatSendArgs {
    ChatSendArgs {
        chat_id: chat.chat_id.clone(),
        message_id: uuid::Uuid::new_v4().to_string(),
        text: text.into(),
        prompt: None,
        context: Vec::new(),
        files: files.iter().map(|id| id.to_string()).collect(),
    }
}

fn whole(id: &str) -> ChatFilePutReply {
    ChatFilePutReply::Whole { file_id: id.into() }
}

fn refused(message: &str) -> ChatFilePutReply {
    ChatFilePutReply::Refused {
        message: message.into(),
    }
}

/// The picture and the PDF are in the chat once, natively; the same id again, on another connection
/// and without its files, is answered and sends nothing; who follows is told what the chat takes.
#[test]
fn a_desktops_message_brings_its_files_once() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    assert_eq!(desk.follow(&chat).takes, Some(Default::default()));

    let (_, note) = chat_store::load(&h.served.root, &chat.chat_id).unwrap();
    let before = chat_store::meta_from_text(&note).unwrap().unwrap();
    let owner = (before.owner, before.owner_epoch);
    let sent = message(&chat, "look at these", &["b", "a"]);
    let (image, paper) = (format!("{MARKER}.png"), format!("{MARKER}.pdf"));
    let put = desk.put(&sent, ("a", &image, &picture()), 7).unwrap();
    assert_eq!(put, whole("a"));
    let put = desk.put(&sent, ("b", &paper, &pdf()), 9).unwrap();
    assert_eq!(put, whole("b"));
    assert_eq!(assets(&h), [""; 0], "nothing is written before the message");
    let taken: ChatSendReply = desk.call("chat.send", &sent).unwrap();
    assert_eq!(taken, ChatSendReply::Taken);
    let note = h.written(&chat, "FAKE-CLAUDE-REPLY: look at these");

    // the chat is still the host's, as it was
    let now = chat_store::meta_from_text(&note).unwrap().unwrap();
    assert_eq!((now.owner, now.owner_epoch), owner);

    drop(desk);
    let mut desk = Desk::connect(&host).unwrap();
    let again: ChatSendReply = desk.call("chat.send", &sent).unwrap();
    assert_eq!(again, ChatSendReply::Taken);
    wait_for("idle", || !h.chats().turn(&chat.chat_id).running);
    // the host knows a message of its note too, as after a restart
    let before = ChatSendArgs {
        message_id: uuid::Uuid::new_v4().to_string(),
        ..sent.clone()
    };
    edit_note(&h, &chat, &|note| {
        note.replace(&sent.message_id, &before.message_id)
    });
    let again: ChatSendReply = desk.call("chat.send", &before).unwrap();
    assert_eq!(again, ChatSendReply::Taken);
    // also when the chat was put away since
    let later = uuid::Uuid::new_v4().to_string();
    edit_note(&h, &chat, &|note| {
        let note = note.replace(&before.message_id, &later);
        note.replacen("---\n", "---\nwriter-chat-archived-at: 5\n", 1)
    });
    let late = ChatSendArgs {
        message_id: later,
        ..sent.clone()
    };
    let again: ChatSendReply = desk.call("chat.send", &late).unwrap();
    assert_eq!(again, ChatSendReply::Taken);
    let got = received(&h);
    assert_eq!(got.len(), 1);
    assert!(has_block(&got[0], &block("image", "image/png", &picture())));
    assert!(has_block(
        &got[0],
        &block("document", "application/pdf", &pdf())
    ));
    assert_eq!(text_of(&got[0]).matches("<references>").count(), 1);
    assert_eq!(assets(&h), [paper.clone(), image.clone()]);
    for name in [&image, &paper] {
        assert_eq!(note.matches(&format!("![[{ASSETS}/{name}]]")).count(), 1);
    }

    // what the chat shows is fetched by the path its note has, and nothing else is
    let get = |desk: &mut Desk, path: &str, offset: u64| {
        let args = ChatFileGetArgs {
            chat_id: chat.chat_id.clone(),
            path: path.into(),
            offset,
        };
        desk.call::<ChatFileGetReply>("chat.file.get", &args)
    };
    let path = format!("{ASSETS}/{image}");
    let all = get(&mut desk, &path, 0).unwrap();
    assert_eq!((all.size, all.bytes), (picture().len() as u64, picture()));
    assert_eq!(
        get(&mut desk, &path, 5).unwrap().bytes,
        picture()[5..].to_vec()
    );
    std::fs::write(h.served.root.join("other.png"), picture()).unwrap();
    for path in [
        "other.png",
        "Words.md",
        &format!("{ASSETS}/../assets/{image}"),
        &format!("{}/{path}", h.served.root.display()),
    ] {
        let why = get(&mut desk, path, 0).unwrap_err();
        assert_eq!(why.code, ControlErrorCode::NotFound, "{path}");
        assert!(!why.to_string().contains(MARKER), "{why}");
    }
    let file = h.served.root.join(&path);
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(h.served.root.join("other.png"), &file).unwrap();
    let why = get(&mut desk, &path, 0).unwrap_err();
    assert_eq!(
        why.code,
        ControlErrorCode::NotFound,
        "a link is not followed"
    );

    // the watcher's diagnostics name the path of any file event of the vault, below the app's level
    let watching = |target: &str| target == "watcher" || target.starts_with("notify");
    let records = crate::logging::test_records_where(|target| !watching(target));
    let told = records.iter().find(|line| line.contains(MARKER));
    assert_eq!(told, None, "no log has a name or a byte");
}

/// A file the chat cannot have is refused with the user's sentence before it is brought, and a
/// message that is refused can go again with another id.
#[test]
fn what_the_chat_cannot_take_is_refused_with_its_sentence() {
    let Some(h) = agent_host() else { return };
    know_models(&h);
    let chat = h.chat();
    set_model(&h, &chat, "words");
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let takes = desk.follow(&chat).takes.unwrap();
    assert_eq!(takes.no_images.as_deref(), Some("words cannot read images"));
    assert_eq!(takes.no_pdfs.as_deref(), Some("words cannot read PDFs"));

    let sent = message(&chat, "look", &["a"]);
    let put = desk.put(&sent, ("a", "a.png", &picture()), 1000).unwrap();
    assert_eq!(put, refused("words cannot read images"));
    set_model(&h, &chat, "quiet");
    let takes = desk.follow(&chat).takes.unwrap();
    assert_eq!(takes, Default::default(), "it does not say: it is offered");

    // over the limit by what it says it has, and another type by its bytes
    let much = piece_of(&sent, "a", "a.png", 21 * 1024 * 1024, 0, &picture());
    let put: ChatFilePutReply = desk.call("chat.file.put", &much).unwrap();
    let why = crate::agent::files::limits()
        .refuse_declared(&[(crate::agent::files::FileKind::Image, much.size)])
        .unwrap_err();
    assert_eq!(put, refused(&why.to_string()));
    let put = desk.put(&sent, ("a", "a.png", b"only words"), 4).unwrap();
    let why = crate::agent::files::FileRefused::Unsupported.to_string();
    assert_eq!(put, refused(&why));

    // a part that is not the next one
    let first = piece_of(&sent, "a", "a.png", picture().len(), 0, &picture()[..4]);
    let more: ChatFilePutReply = desk.call("chat.file.put", &first).unwrap();
    assert_eq!(more, ChatFilePutReply::More);
    let wrong = piece_of(&sent, "a", "a.png", picture().len(), 8, &picture()[8..]);
    let why = desk
        .call::<ChatFilePutReply>("chat.file.put", &wrong)
        .unwrap_err();
    assert_eq!(why.code, ControlErrorCode::Conflict, "it starts over");
    // a message never goes with fewer files than it names
    let why = desk.call::<ChatSendReply>("chat.send", &sent).unwrap_err();
    assert_eq!(why.code, ControlErrorCode::Conflict);
    let untouched = |why: &str| {
        assert_eq!(assets(&h), [""; 0], "{why}");
        assert!(received(&h).is_empty(), "{why}");
    };
    untouched("refused");

    // the message itself is refused: its sentence, and the same id keeps its answer
    let mut outside = message(&chat, "look", &[]);
    outside.context = vec![crate::agent::events::ContextRef::Note {
        path: "../secret.md".into(),
    }];
    let why: ChatSendReply = desk.call("chat.send", &outside).unwrap();
    assert!(matches!(why, ChatSendReply::Refused { .. }), "{why:?}");
    let again: ChatSendReply = desk.call("chat.send", &outside).unwrap();
    assert_eq!(again, why);

    // one that is put away takes nothing, and one another device has is not this host's to write
    let owner = |id: &str| format!("{}: {id}\n", chat_store::K_OWNER);
    let own = owner(&crate::device::existing_id(&h.served.data).unwrap());
    let edits: [(&str, Edit); 2] = [
        ("put away", &|note| {
            note.replacen("---\n", "---\nwriter-chat-archived-at: 5\n", 1)
        }),
        ("another's", &|note| {
            let note = note.replace("writer-chat-archived-at: 5\n", "");
            assert!(note.contains(&own), "{note}");
            note.replace(&own, &owner("another"))
        }),
    ];
    for (which, edit) in edits {
        edit_note(&h, &chat, edit);
        let why = desk
            .put(&sent, ("a", "a.png", &picture()), 1000)
            .unwrap_err();
        assert_eq!(why.code, ControlErrorCode::BadRequest, "{which}");
        let words = message(&chat, "words", &[]);
        let why = desk.call::<ChatSendReply>("chat.send", &words).unwrap_err();
        assert_eq!(why.code, ControlErrorCode::BadRequest, "{which}");
        untouched(which);
    }
}

/// A message waits for the running turn, as the room's do.
#[test]
fn a_desktops_message_waits_for_the_running_turn() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let said = h.send(&chat, "[fake:slow] think");
    wait_for("the turn runs", || said.lock().contains("think"));
    let sent = message(&chat, "and this", &["a"]);
    desk.put(&sent, ("a", "a.png", &picture()), 1000).unwrap();
    let taken: ChatSendReply = desk.call("chat.send", &sent).unwrap();
    assert_eq!(taken, ChatSendReply::Taken);
    h.written(&chat, "FAKE-CLAUDE-REPLY: and this");
    assert!(said.lock().contains("and this"), "its room hears it too");
    let last = received(&h).pop().unwrap();
    assert!(has_block(&last, &block("image", "image/png", &picture())));
}

/// What the pane sends with a message: a prompt with its own list of references, and notes this vault
/// may not have yet. The agent gets one list, the note only what was typed. While the chat is being
/// handed over the agent is sent nothing: the note has the message marked unsent, with its file.
#[test]
fn the_panes_own_prompt_and_picks_go_with_the_files() {
    use crate::agent::events::ContextRef;
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let listed = |path: &str| ContextRef::Document { path: path.into() };
    let prompt = files::with_file_lines("look at @Plan.md", &[listed("papers/old.pdf")], None);
    let with_picks = |text: &str| ChatSendArgs {
        prompt: Some(prompt.replace("look at @Plan.md", text)),
        context: vec![ContextRef::Note {
            path: "not/here-yet.md".into(),
        }],
        ..message(&chat, text, &["a"])
    };
    let sent = with_picks("look at @Plan.md");
    desk.put(&sent, ("a", "a.png", &picture()), 1000).unwrap();
    let taken: ChatSendReply = desk.call("chat.send", &sent).unwrap();
    assert_eq!(taken, ChatSendReply::Taken);
    let note = h.written(&chat, "FAKE-CLAUDE-REPLY: look at @Plan.md");
    wait_for("idle", || !h.chats().turn(&chat.chat_id).running);
    let got = received(&h).pop().unwrap();
    let text = text_of(&got);
    assert_eq!(text.matches("<references>").count(), 1, "{text}");
    assert_eq!(text.matches("old.pdf").count(), 1, "{text}");
    assert_eq!(text.matches("a.png").count(), 1, "{text}");
    assert!(has_block(&got, &block("image", "image/png", &picture())));
    let asked = note.split("## assistant").next().unwrap();
    assert!(asked.contains("look at @Plan.md"), "{note}");
    assert!(!asked.contains("<references>"), "{note}");

    let handoff = h.chats().sessions().begin_handoff(&chat.chat_id).unwrap();
    let late = with_picks("and now");
    desk.put(&late, ("a", "b.png", &picture()), 1000).unwrap();
    let why: ChatSendReply = desk.call("chat.send", &late).unwrap();
    let ChatSendReply::Refused { message } = why else {
        panic!("taken during a handoff");
    };
    assert!(
        message.contains(chat_store::handoff_in_progress_message()),
        "{message}"
    );
    drop(handoff);
    let note = || chat_store::load(&h.served.root, &chat.chat_id).unwrap().1;
    wait_for("the note has it", || note().contains("and now"));
    assert_eq!(note().matches("\"unsent\":true").count(), 1);
    assert_eq!(assets(&h), ["a.png", "b.png"]);
    assert_eq!(received(&h).len(), 1);
}

/// The files of a message that never comes go with time, with the connection and with the device.
#[test]
fn files_nobody_sends_go_with_time_the_connection_and_the_device() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(
        &h,
        ServerLimits {
            file_idle: Duration::from_millis(300),
            ..ServerLimits::default()
        },
    );
    let gone = |desk: &mut Desk, sent: &ChatSendArgs| {
        let why = desk.call::<ChatSendReply>("chat.send", sent).unwrap_err();
        assert_eq!(why.code, ControlErrorCode::Conflict);
    };
    let mut desk = Desk::connect(&host).unwrap();
    let sent = message(&chat, "look", &["a"]);
    let image = picture();
    let file = ("a", "a.png", image.as_slice());
    assert_eq!(desk.put(&sent, file, 1000).unwrap(), whole("a"));
    std::thread::sleep(Duration::from_millis(900));
    gone(&mut desk, &sent);

    assert_eq!(desk.put(&sent, file, 1000).unwrap(), whole("a"));
    let mut other = Desk::connect(&host).unwrap();
    gone(&mut other, &sent);
    assert_eq!(host.held(), image.len());
    drop(desk);
    wait_for("what it brought is gone", || host.held() == 0);

    // taken back: nothing waits for the time to pass
    assert_eq!(other.put(&sent, file, 1000).unwrap(), whole("a"));
    let back = ChatFileDropArgs {
        chat_id: sent.chat_id.clone(),
        message_id: sent.message_id.clone(),
    };
    let _: serde_json::Value = other.call("chat.file.drop", &back).unwrap();
    assert_eq!(host.held(), 0);
    gone(&mut other, &sent);

    assert_eq!(other.put(&sent, file, 1000).unwrap(), whole("a"));
    assert!(devices::revoke(&h.served.data, "desk-1").unwrap());
    let why = other.call::<ChatSendReply>("chat.send", &sent).unwrap_err();
    assert!(
        matches!(
            why.code,
            ControlErrorCode::Unauthorized | ControlErrorCode::Unavailable
        ),
        "{why}"
    );
    assert!(Desk::connect(&host).is_err());
    wait_for("what it brought is gone", || host.held() == 0);
    // a call of it that is still at work there finds the store closed
    let store = host.stores.lock().last().cloned().unwrap();
    let late = crate::control::uploads::Piece {
        chat_id: sent.chat_id.clone(),
        message_id: sent.message_id.clone(),
        upload_id: "a".into(),
        name: "a.png".into(),
        size: image.len() as u64,
        offset: 0,
        bytes: image.clone(),
    };
    assert!(store.put(late, |_| Ok(())).is_err());
    assert_eq!(assets(&h), [""; 0]);
    assert!(received(&h).is_empty());
}

type Edit<'a> = &'a dyn Fn(&str) -> String;

fn edit_note(h: &AgentHost, chat: &HostChat, edit: Edit) {
    let (summary, note) = chat_store::load(&h.served.root, &chat.chat_id).unwrap();
    std::fs::write(h.served.root.join(&summary.path), edit(&note)).unwrap();
}

/// The chat's model, as its note says it.
fn set_model(h: &AgentHost, chat: &HostChat, model: &str) {
    edit_note(h, chat, &|note| {
        let others = note.lines().filter(|l| !l.starts_with(chat_store::K_MODEL));
        let note = others.map(|l| format!("{l}\n")).collect::<String>();
        let line = format!("---\n{}: \"{model}\"\n", chat_store::K_MODEL);
        note.replacen("---\n", &line, 1)
    });
}

/// What is printed of the calls has no name, no byte and no word of the user.
#[test]
fn the_debug_of_the_calls_says_sizes_only() {
    let sent = ChatSendArgs {
        chat_id: "chat".into(),
        message_id: "message".into(),
        text: MARKER.into(),
        prompt: Some(MARKER.into()),
        context: vec![crate::agent::events::ContextRef::Note {
            path: MARKER.into(),
        }],
        files: vec!["a".into()],
    };
    let piece = piece_of(&sent, "a", MARKER, 99, 0, MARKER.as_bytes());
    let get = ChatFileGetArgs {
        chat_id: "chat".into(),
        path: MARKER.into(),
        offset: 0,
    };
    let got = ChatFileGetReply {
        size: 99,
        bytes: MARKER.as_bytes().to_vec(),
    };
    let bytes = format!("{:?}", MARKER.as_bytes());
    for debug in [
        format!("{sent:?}"),
        format!("{piece:?}"),
        format!("{get:?}"),
        format!("{got:?}"),
    ] {
        assert!(
            !debug.contains(MARKER) && !debug.contains(&bytes),
            "{debug}"
        );
    }
    // the bytes cross as bytes, never as text
    let wire = to_wire(&piece).unwrap();
    let rmpv::Value::Map(fields) = &wire else {
        panic!("a map");
    };
    let bytes = fields.iter().find(|(k, _)| k.as_str() == Some("bytes"));
    assert!(matches!(bytes, Some((_, rmpv::Value::Binary(_)))));
    assert_eq!(from_wire::<ChatFilePutArgs>(wire).unwrap(), piece);
}

/// What the chat's model reads changes: who follows it is told without asking.
#[test]
fn who_follows_is_told_when_the_model_or_what_it_reads_changes() {
    let Some(h) = agent_host() else { return };
    know_models(&h);
    let chat = h.chat();
    set_model(&h, &chat, "words");
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    assert!(desk.subscribe(&chat).takes.unwrap().no_images.is_some());
    let on = |model: &str| HostChat {
        model: Some(model.into()),
        ..chat.clone()
    };
    h.chats().set_model(&on("quiet")).unwrap();
    let told = desk.told();
    assert!(told.resync);
    assert_eq!(told.takes, Some(ChatTakes::default()));

    h.chats().set_model(&on("words")).unwrap();
    assert!(desk.subscribe(&chat).takes.unwrap().no_images.is_some());
    // the list of now has no model that says no
    let listed = serde_json::json!({"type": "control_response", "response": {
        "subtype": "success", "request_id": "models", "response": {
            "models": [{"value": "opus", "displayName": "Opus"}]}}});
    let program = h.log.with_file_name("claude");
    let lists = format!("#!/bin/sh\nread line\necho '{listed}'\n");
    crate::test_script::write_program(&program, &lists);
    h.chats().fetch_models("claude").unwrap();
    assert_eq!(desk.told().takes, Some(ChatTakes::default()));
    // the same list again says nothing new
    let mut other = Desk::connect(&host).unwrap();
    other.subscribe(&chat);
    let hub = h.chats().sessions().follow_hub();
    assert_eq!(hub.followed().len(), 1);
    h.chats().fetch_models("claude").unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(hub.subscriber_count(&chat.chat_id), 1, "it follows on");
}

/// With the agents off nothing can be sent, and the follower knows before it tries.
#[test]
fn a_server_whose_agents_are_off_takes_no_message() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    h.served.switch("agent", false);
    let why = desk.follow(&chat).takes.unwrap().no_messages.unwrap();
    let sent = message(&chat, "look", &[]);
    let refused = desk.call::<ChatSendReply>("chat.send", &sent).unwrap_err();
    assert_eq!(refused.code, ControlErrorCode::Unavailable);
    assert!(refused.to_string().contains(&why), "{refused}");
}

/// The host stopped between writing the message down and giving it to the agent: the same message again
/// has one turn and one copy of its file.
#[test]
fn a_message_the_note_has_unsent_is_sent_in_its_place() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let image = || files::NewFile {
        name: "a.png".into(),
        bytes: picture(),
    };
    let look = HostMessage {
        files: vec![image()],
        ..HostMessage::text("look")
    };
    let handoff = h.chats().sessions().begin_handoff(&chat.chat_id).unwrap();
    let first = h
        .chats()
        .send(&chat, SessionOrigin::HostControl, None, look.clone());
    assert!(first.is_err());
    drop(handoff);
    h.chats().close_vault(crate::serve::SERVE_LABEL);
    assert_eq!(h.note(&chat).matches("\"unsent\":true").count(), 1);
    assert_eq!(assets(&h), ["a.png"]);

    let again = HostChats::new(
        Arc::new(h.served.host.clone()),
        crate::serve::SERVE_LABEL,
        Arc::clone(h.chats().sessions()),
        crate::features::scope::Spawner::detached(),
    );
    // where its file is, is said of the copy that was there too
    let door = SessionOrigin::HostControl;
    let files = again.send_saving(&chat, door, None, look.clone());
    let path = format!("{ASSETS}/a.png");
    let at = crate::agent::events::ContextRef::Image { path };
    assert_eq!(files, Ok(vec![at]));
    let note = h.written(&chat, "FAKE-CLAUDE-REPLY: look");
    let turns = note.matches(&format!("\"id\":\"{}\"", look.id)).count();
    assert_eq!(turns, 1, "{note}");
    assert!(!note.contains("\"unsent\":true"), "{note}");
    assert_eq!(note.matches(&format!("![[{ASSETS}/a.png]]")).count(), 1);
    assert_eq!(assets(&h), ["a.png"]);
    let got = received(&h);
    assert_eq!(got.len(), 1);
    assert!(has_block(&got[0], &block("image", "image/png", &picture())));
    again.shutdown();
}

/// A repeat on a new connection, which has none of the files, comes while the first is on its way: it
/// waits for that one's answer.
#[test]
fn a_repeat_waits_for_the_message_that_has_its_files() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let mut other = Desk::connect(&host).unwrap();
    let sent = message(&chat, "look", &["a"]);
    desk.put(&sent, ("a", "a.png", &picture()), 1000).unwrap();
    let (at, held) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let (at, wait) = (parking_lot::Mutex::new(at), parking_lot::Mutex::new(wait));
    chats.set_ready_hook(Some(Arc::new(move || {
        at.lock().send(()).unwrap();
        let _ = wait.lock().recv_timeout(PATIENCE);
    })));
    let answers = std::thread::scope(|s| {
        let first = s.spawn(|| desk.call::<ChatSendReply>("chat.send", &sent));
        held.recv_timeout(PATIENCE).unwrap();
        let second = s.spawn(|| other.call::<ChatSendReply>("chat.send", &sent));
        std::thread::sleep(Duration::from_millis(200));
        assert!(!second.is_finished(), "it waits");
        go.send(()).unwrap();
        [first.join().unwrap(), second.join().unwrap()]
    });
    chats.set_ready_hook(None);
    for answer in answers {
        assert_eq!(answer.unwrap(), ChatSendReply::Taken);
    }
    h.written(&chat, "FAKE-CLAUDE-REPLY: look");
    assert_eq!(received(&h).len(), 1);
}

/// Between looking and sending nobody else has the message: a repeat then waits, and when the first
/// finds nothing to send the repeat looks itself.
#[test]
fn a_look_that_finds_nothing_leaves_the_message_to_the_next_one() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let id = uuid::Uuid::new_v4().to_string();
    let once = |look: &dyn Fn() -> Result<Look, &'static str>| {
        chats.send_once(&chat.chat_id, &id, SessionOrigin::HostControl, None, look)
    };
    let (at, held) = std::sync::mpsc::channel();
    let (go, wait) = std::sync::mpsc::channel::<()>();
    let looked = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        let once = &once;
        let first = s.spawn(move || {
            once(&|| {
                at.send(()).unwrap();
                let _ = wait.recv_timeout(PATIENCE);
                Err("no files")
            })
        });
        held.recv_timeout(PATIENCE).unwrap();
        let second = s.spawn(|| {
            once(&|| {
                looked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Look::Delivered)
            })
        });
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(looked.load(std::sync::atomic::Ordering::SeqCst), 0);
        go.send(()).unwrap();
        assert_eq!(first.join().unwrap(), Err("no files"));
        assert_eq!(second.join().unwrap(), Ok(Ok(Vec::new())));
    });
    assert_eq!(
        once(&|| Err("not asked")),
        Ok(Ok(Vec::new())),
        "it is remembered"
    );
}

/// A chat that is handed over while a message for it is on its way gets no session here, by whatever
/// door the message came.
#[test]
fn a_chat_handed_over_under_a_message_starts_nothing_here() {
    let Some(h) = agent_host() else { return };
    let (chat, chats) = (h.chat(), h.chats());
    let own = crate::device::existing_id(&h.served.data).unwrap();
    let to = |id: &str| format!("{}: {id}\n", chat_store::K_OWNER);
    let hand_over = || {
        edit_note(&h, &chat, &|note| {
            assert!(note.contains(&to(&own)), "{note}");
            note.replace(&to(&own), &to("another"))
        });
    };
    let look = || HostMessage {
        files: vec![files::NewFile {
            name: "a.png".into(),
            bytes: picture(),
        }],
        ..HostMessage::text("look")
    };
    let door = SessionOrigin::HostGateway;
    // one that was handed over before is not even written down
    hand_over();
    let why = chats.send(&chat, door, None, look()).unwrap_err();
    assert_eq!(why.to_string(), "another device owns the chat");
    assert_eq!(assets(&h), [""; 0]);

    // after every check, right before its session starts; `given`: the note had the message by then, so
    // the other device has its file too
    for given in [false, true] {
        edit_note(&h, &chat, &|note| note.replace(&to("another"), &to(&own)));
        let (root, id) = (h.served.root.clone(), chat.chat_id.clone());
        let (from, into) = (to(&own), to("another"));
        let of_hook = Arc::clone(&chats);
        chats.set_start_hook(Some(Arc::new(move || {
            if given {
                of_hook.flush(&id).unwrap();
            }
            let (summary, note) = chat_store::load(&root, &id).unwrap();
            std::fs::write(root.join(&summary.path), note.replace(&from, &into)).unwrap();
        })));
        let why = chats.send(&chat, door, None, look()).unwrap_err();
        chats.set_start_hook(None);
        assert_eq!(why.to_string(), "another device owns the chat");
        wait_for("no session is left", || {
            chats.sessions().by_chat(&chat.chat_id).is_none()
        });
        assert!(received(&h).is_empty());
        assert_eq!(assets(&h), vec!["a.png"; usize::from(given)]);
        assert_eq!(h.note(&chat).contains("a.png"), given);
    }
}

/// Who listens to the chat (its room) hears of a message by whatever door it came, once it is taken.
#[test]
fn who_listens_hears_of_a_desktops_message() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let heard = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let into = Arc::clone(&heard);
    let sink: ChatSink = Arc::new(move |news| {
        if let ChatNews::Sent {
            origin,
            message_id,
            text,
            files,
        } = news
        {
            let said = (
                origin,
                message_id.to_string(),
                text.to_string(),
                files.to_vec(),
            );
            into.lock().push(said);
        }
    });
    h.chats().set_sink(&chat.chat_id, sink);
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let sent = message(&chat, "look", &["a"]);
    desk.put(&sent, ("a", "a.png", &picture()), 1000).unwrap();
    for _ in 0..2 {
        let taken: ChatSendReply = desk.call("chat.send", &sent).unwrap();
        assert_eq!(taken, ChatSendReply::Taken);
    }
    let mut wrong = message(&chat, "no", &[]);
    wrong.context = vec![crate::agent::events::ContextRef::Note {
        path: "../secret.md".into(),
    }];
    let _: ChatSendReply = desk.call("chat.send", &wrong).unwrap();
    let door = SessionOrigin::HostControl;
    assert_eq!(
        *heard.lock(),
        [(
            door,
            sent.message_id,
            "look".to_string(),
            vec![files::FileKind::Image]
        )]
    );
}

/// The files of a message together, over the channel and not only in the store.
#[test]
fn files_over_the_total_are_refused_over_the_channel() {
    let Some(h) = agent_host() else { return };
    let chat = h.chat();
    let host = Listening::of(&h, ServerLimits::default());
    let mut desk = Desk::connect(&host).unwrap();
    let limits = files::limits();
    let each = limits.file_max_bytes(files::FileKind::Image);
    let sent = message(&chat, "look", &[]);
    let mut image = picture();
    image.resize(each as usize, 7);
    let fit = limits.max_received_bytes / each;
    for n in 0..fit {
        let id = n.to_string();
        let put = desk.put(
            &sent,
            (&id, "a.png", &image),
            crate::control::uploads::PIECE_BYTES,
        );
        assert_eq!(put.unwrap(), whole(&id));
    }
    let left = limits.max_received_bytes - fit * each;
    let over = piece_of(&sent, "over", "a.png", left as usize + 1, 0, &picture());
    let put: ChatFilePutReply = desk.call("chat.file.put", &over).unwrap();
    let all = vec![(files::FileKind::Image, each); fit as usize];
    let all = [all, vec![(files::FileKind::Image, left + 1)]].concat();
    let why = limits.refuse_declared(&all).unwrap_err();
    assert_eq!(put, refused(&why.to_string()));
    assert_eq!(host.held() as u64, fit * each);
}
