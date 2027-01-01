//! A paired desktop writes to a chat the host runs, with pictures and PDFs, over the real control
//! channel (ADR 2026-12-31, lane C): what the agent gets, what is refused and leaves nothing, and what
//! a lost connection does. The agent is the fake `claude`.

use super::agent_files_tests::{assets, block, has_block, know_models, received, text_of, ASSETS};
use super::agent_host_tests::{agent_host, AgentHost};
use super::feature_tests::wait_for;
use crate::agent::host_chats::HostChat;
use crate::agent::{chat_store, files};
use crate::control::client::{Connected, ControlClient};
use crate::control::commands::ControlHost;
use crate::control::protocol::{
    ChatFileGetArgs, ChatFileGetReply, ChatFilePutArgs, ChatFilePutReply, ChatSendArgs,
    ChatSendReply, ControlError, ControlErrorCode, FollowSnapshot, FollowSubscribeArgs, Hello,
};
use crate::control::server::{ControlServer, ServerLimits};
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
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Listening {
    /// With the paired device `desk-1`.
    pub(crate) fn of(h: &AgentHost, limits: ServerLimits) -> Self {
        let served = &h.served;
        let inner = Arc::new(served.host.clone());
        let host = ControlHost::over(inner, served.data.clone(), served.root.clone());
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
            stop: Some(stop),
            thread: Some(thread),
        }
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
    assert_eq!(why.code, ControlErrorCode::BadRequest);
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
    drop(desk);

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
