//! A message from the pane to a chat a server runs, with its pictures and PDFs (ADR 2026-12-31,
//! images in a server's chats): the files are read from the window's vault here and go to the server
//! in pieces, then the message that names them. A connection that is lost on the way costs nothing:
//! the same message is asked about again under its own id, and the server answers what the first one
//! came to. No name and no byte of a file is logged.

use super::commands::{control_err, ensure_connection};
use super::connection::PersistentClient;
use crate::agent::events::ContextRef;
use crate::agent::files::{self, FileKind, FileRefused};
use crate::commands::blocking;
use crate::control::commands::CHAT_SEND_TIMEOUT;
use crate::control::protocol::{
    ChatFileDropArgs, ChatFileGetArgs, ChatFileGetReply, ChatFilePutArgs, ChatFilePutReply,
    ChatSendArgs, ChatSendReply, ControlError, ControlErrorCode,
};
use crate::error::AppError;
use base64::Engine as _;
use parking_lot::{Condvar, Mutex};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, UNIX_EPOCH};
use tauri::{Emitter, Manager, Runtime};

pub(crate) const SEND_PROGRESS: &str = "server:chat-send-progress";

/// The server is from before a desktop could write to its chats.
const TOO_OLD: &str = "Update the server to reply from here.";
/// What one call carries. Less than the server takes (`uploads::PIECE_BYTES`): a call is written within
/// the connection's write limit, on a slow line too, and the progress moves.
const PIECE: usize = 256 * 1024;
const PUT_WAIT: Duration = Duration::from_secs(30);
const DROP_WAIT: Duration = Duration::from_secs(5);
/// A whole picture, however slowly its pieces come.
const PICTURE_WAIT: Duration = Duration::from_secs(120);
/// How many cancels are kept for a message that is not known yet.
const EARLY_CANCELS: usize = 8;
/// The server's own limit and an answer.
const SEND_WAIT: Duration = CHAT_SEND_TIMEOUT.saturating_add(Duration::from_secs(5));
/// How often in a row a message is tried without an answer. A call made while there is no connection
/// waits for the next one.
const TRIES: u32 = 3;
const BEFORE_RETRY: Duration = Duration::from_millis(if cfg!(test) { 5 } else { 500 });

/// The message as the pane gives it.
#[derive(Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatMessage {
    pub chat_id: String,
    /// A UUID. The same one again never sends twice.
    pub message_id: String,
    pub text: String,
    pub prompt: Option<String>,
    /// What it names in the vault, its pictures and PDFs aside.
    pub context: Vec<ContextRef>,
    /// The vault paths of its pictures and PDFs.
    pub files: Vec<String>,
    /// The answer to this same message was lost before: the server is asked what it came to first.
    pub again: bool,
}

/// What became of a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(
    tag = "state",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ChatSent {
    Taken,
    /// The user took it back before it was sent.
    Cancelled,
    /// The server did not take it. Another try is another message, with an id of its own.
    Refused {
        message: String,
    },
    /// No answer came: the server may have taken it. The same id asks again.
    Unknown {
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatSendProgress {
    pub message_id: String,
    pub sent: u64,
    pub total: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Its files are on their way: a cancel means that it never goes.
    Before,
    Cancelled,
    /// The server was asked to send it.
    Out,
}

/// The messages on their way to a server.
#[derive(Default)]
pub(crate) struct Sends {
    going: Mutex<Going>,
    changed: Condvar,
}

#[derive(Default)]
struct Going {
    stages: HashMap<String, Stage>,
    /// The hosts a message brings files to: a connection holds those of one message.
    busy: HashSet<String>,
    /// Cancelled before their send was seen here: the two calls of the page can come in either order.
    early: VecDeque<String>,
}

/// One message on its way, until it is dropped.
struct Sending {
    sends: Arc<Sends>,
    message_id: String,
    /// The host whose place for files it has.
    place: Option<String>,
}

impl Sends {
    /// `None`: this message is on its way already. `again`: it was before, so a cancel from then says
    /// nothing of this try.
    fn begin(self: &Arc<Self>, message_id: &str, again: bool) -> Option<Sending> {
        let mut going = self.going.lock();
        if going.stages.contains_key(message_id) {
            return None;
        }
        let early = going.early.iter().position(|id| id == message_id);
        let cancelled = early.and_then(|at| going.early.remove(at)).is_some() && !again;
        let stage = if cancelled {
            Stage::Cancelled
        } else {
            Stage::Before
        };
        going.stages.insert(message_id.into(), stage);
        Some(Sending {
            sends: Arc::clone(self),
            message_id: message_id.into(),
            place: None,
        })
    }

    /// True: the message will not be sent. False: it is out, or not on its way (one that only comes now
    /// is cancelled as it begins).
    fn cancel(&self, message_id: &str) -> bool {
        let mut going = self.going.lock();
        let Some(stage) = going.stages.get_mut(message_id) else {
            going.early.push_back(message_id.into());
            if going.early.len() > EARLY_CANCELS {
                going.early.pop_front();
            }
            return false;
        };
        if *stage == Stage::Before {
            *stage = Stage::Cancelled;
            self.changed.notify_all();
        }
        *stage == Stage::Cancelled
    }
}

impl Sending {
    fn is_cancelled(&self) -> bool {
        self.sends.going.lock().stages.get(&self.message_id) == Some(&Stage::Cancelled)
    }

    /// Waits until no other message brings files to this host. False: cancelled meanwhile.
    fn take_place(&mut self, host_id: &str) -> bool {
        let mut going = self.sends.going.lock();
        loop {
            if going.stages.get(&self.message_id) == Some(&Stage::Cancelled) {
                return false;
            }
            if going.busy.insert(host_id.to_string()) {
                self.place = Some(host_id.to_string());
                return true;
            }
            self.sends.changed.wait(&mut going);
        }
    }

    /// From here on a cancel comes too late. False: it came before.
    fn goes_out(&self) -> bool {
        let mut going = self.sends.going.lock();
        match going.stages.get_mut(&self.message_id) {
            Some(Stage::Cancelled) | None => false,
            Some(stage) => {
                *stage = Stage::Out;
                true
            }
        }
    }

    /// The server has no such message: a cancel keeps it from going again.
    fn is_not_out(&self) {
        let mut going = self.sends.going.lock();
        going.stages.insert(self.message_id.clone(), Stage::Before);
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        let mut going = self.sends.going.lock();
        going.stages.remove(&self.message_id);
        if let Some(place) = self.place.take() {
            going.busy.remove(&place);
        }
        self.sends.changed.notify_all();
    }
}

/// The server as a send needs it.
trait Server {
    fn put(&self, args: &ChatFilePutArgs) -> Result<ChatFilePutReply, ControlError>;
    fn send(&self, args: &ChatSendArgs) -> Result<ChatSendReply, ControlError>;
    /// The message will not go: what it brought is let go. Nobody waits for more than the call.
    fn let_go(&self, args: &ChatFileDropArgs);
}

impl Server for PersistentClient {
    fn put(&self, args: &ChatFilePutArgs) -> Result<ChatFilePutReply, ControlError> {
        self.call_typed("chat.file.put", Some(args), Some(PUT_WAIT))
    }

    fn send(&self, args: &ChatSendArgs) -> Result<ChatSendReply, ControlError> {
        self.call_typed("chat.send", Some(args), Some(SEND_WAIT))
    }

    fn let_go(&self, args: &ChatFileDropArgs) {
        // (a server from before the call lets them go by time)
        let done =
            self.call_typed::<serde_json::Value, _>("chat.file.drop", Some(args), Some(DROP_WAIT));
        if let Err(e) = done {
            log::debug!(target: "server", "server: the files of a message wait there ({})", e.code.as_str());
        }
    }
}

/// A file of the message, by its place in the vault. It is opened when the server needs it: one that
/// was sent before is asked about also when the file is gone by now.
struct Outgoing {
    id: String,
    root: PathBuf,
    path: String,
}

/// An [`Outgoing`] as it is now.
struct Opened<'a> {
    file: &'a Outgoing,
    name: String,
    from: std::fs::File,
    size: u64,
}

impl Outgoing {
    fn of(root: &Path, path: &str) -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            root: root.into(),
            path: path.into(),
        }
    }

    fn missing(&self) -> FileRefused {
        FileRefused::Missing {
            path: self.path.clone(),
        }
    }

    fn open(&self) -> Result<Opened<'_>, FileRefused> {
        let (from, at) = open_in(&self.root, &self.path).ok_or_else(|| self.missing())?;
        let name = at.file_name().and_then(|n| n.to_str());
        Ok(Opened {
            name: name.ok_or_else(|| self.missing())?.into(),
            size: from.metadata().map_err(|_| self.missing())?.len(),
            file: self,
            from,
        })
    }
}

/// A file of the vault, no link followed.
fn open_in(root: &Path, path: &str) -> Option<(std::fs::File, PathBuf)> {
    let at = crate::vault_ops::confine(root, path).ok()?.abs;
    Some((crate::open_folder::open(&at).ok()?, at))
}

/// Why the files did not get there.
enum NotBrought {
    Cancelled,
    Refused(String),
    Failed(ControlError),
}

/// Brings every file, one after the other. `there`: some of them may wait on the server.
fn bring(
    server: &dyn Server,
    sending: &Sending,
    message: &ChatSendArgs,
    files: &[Outgoing],
    there: &Cell<bool>,
    progress: &dyn Fn(u64, u64),
) -> Result<(), NotBrought> {
    let refused = |why: FileRefused| NotBrought::Refused(why.to_string());
    let opened = files.iter().map(Outgoing::open);
    let opened: Vec<_> = opened.collect::<Result<_, _>>().map_err(refused)?;
    let total = opened.iter().map(|f| f.size).sum();
    let mut brought = 0;
    for mut file in opened {
        let gone = || refused(file.file.missing());
        let mut offset = 0;
        loop {
            if sending.is_cancelled() {
                return Err(NotBrought::Cancelled);
            }
            let mut bytes = Vec::with_capacity(PIECE);
            (&mut file.from)
                .take(PIECE as u64)
                .read_to_end(&mut bytes)
                .map_err(|_| gone())?;
            let came = bytes.len() as u64;
            // it changed while it was read
            if offset + came > file.size || (came == 0 && offset < file.size) {
                return Err(gone());
            }
            there.set(true);
            let put = server.put(&ChatFilePutArgs {
                chat_id: message.chat_id.clone(),
                message_id: message.message_id.clone(),
                upload_id: file.file.id.clone(),
                name: file.name.clone(),
                size: file.size,
                offset,
                bytes,
            });
            offset += came;
            match put.map_err(NotBrought::Failed)? {
                ChatFilePutReply::Refused { message } => return Err(NotBrought::Refused(message)),
                ChatFilePutReply::Whole { .. } => break,
                ChatFilePutReply::More => {}
            }
            progress(brought + offset, total);
        }
        brought += file.size;
        progress(brought, total);
    }
    Ok(())
}

fn deliver(
    server: &dyn Server,
    sending: &Sending,
    message: &ChatSendArgs,
    files: &[Outgoing],
    again: bool,
    progress: &dyn Fn(u64, u64),
) -> ChatSent {
    let there = Cell::new(false);
    let let_go = |sent: ChatSent| {
        if there.get() {
            server.let_go(&ChatFileDropArgs {
                chat_id: message.chat_id.clone(),
                message_id: message.message_id.clone(),
            });
        }
        sent
    };
    // a `chat.send` whose answer never came: until the server says that it has no such message, "not
    // sent" cannot be said
    let mut out = again;
    let mut tries = 0;
    let mut to_bring = !files.is_empty() && !again;
    let ended = |out: bool, e: ControlError| match out {
        true => ChatSent::Unknown {
            message: worded(e).message,
        },
        false => ChatSent::Refused {
            message: worded(e).message,
        },
    };
    loop {
        // the server has not got the files (any more)
        let gone;
        let error = if to_bring {
            match bring(server, sending, message, files, &there, progress) {
                Ok(()) => {
                    to_bring = false;
                    continue;
                }
                Err(NotBrought::Cancelled) => return let_go(ChatSent::Cancelled),
                Err(NotBrought::Refused(message)) => return let_go(ChatSent::Refused { message }),
                Err(NotBrought::Failed(e)) => {
                    // a new connection starts with nothing: a file that was half there starts over
                    gone = e.code == ControlErrorCode::Conflict;
                    e
                }
            }
        } else {
            if !sending.goes_out() {
                return let_go(ChatSent::Cancelled);
            }
            match server.send(message) {
                Ok(ChatSendReply::Taken) => return ChatSent::Taken,
                Ok(ChatSendReply::Refused { message }) => return ChatSent::Refused { message },
                Err(e) => {
                    // the server does not know this message and has not its files (any more)
                    gone = e.code == ControlErrorCode::Conflict;
                    to_bring = gone;
                    out = !gone && (out || e.may_be_half_done());
                    if gone {
                        sending.is_not_out();
                    }
                    e
                }
            }
        };
        tries += 1;
        if tries >= TRIES || !(gone || error.unsent || error.may_be_half_done()) {
            return ended(out, error);
        }
        std::thread::sleep(BEFORE_RETRY);
    }
}

fn worded(mut e: ControlError) -> ControlError {
    if e.code == ControlErrorCode::UnknownCommand {
        e.message = TOO_OLD.into();
    }
    e
}

fn sends_of<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<Arc<Sends>, AppError> {
    crate::features::state_of::<R, Sends>(app, "server")
        .ok_or_else(|| AppError::Refused("the server feature is not running".into()))
}

fn vault_of<R: Runtime>(app: &tauri::AppHandle<R>, label: &str) -> Result<PathBuf, AppError> {
    app.try_state::<crate::state::AppState>()
        .and_then(|state| state.get(label)?.workspace_root.read().clone())
        .ok_or_else(|| AppError::Refused("the vault is not open".into()))
}

/// Sends the message to its chat on the server; the answer ends the wait, the progress events only
/// say how far its files are.
#[tauri::command]
pub async fn server_chat_send<R: Runtime>(
    host_id: String,
    message: ChatMessage,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChatSent, AppError> {
    let window = webview.label().to_string();
    let again = message.again;
    // before it waits for a thread: a cancel finds it
    let Some(mut sending) = sends_of(&app)?.begin(&message.message_id, again) else {
        return Err(AppError::Refused("The message is being sent.".into()));
    };
    blocking(move || {
        let files: Vec<_> = if message.files.is_empty() {
            Vec::new()
        } else {
            let root = vault_of(&app, &window)?;
            let files = message.files.iter().map(|path| Outgoing::of(&root, path));
            files.collect()
        };
        let client = ensure_connection(&app, &host_id)?;
        if !files.is_empty() && !sending.take_place(&host_id) {
            return Ok(ChatSent::Cancelled);
        }
        let args = ChatSendArgs {
            chat_id: message.chat_id,
            message_id: message.message_id,
            text: message.text,
            prompt: message.prompt,
            context: message.context,
            files: files.iter().map(|f| f.id.clone()).collect(),
        };
        let progress = |sent, total| {
            let progress = ChatSendProgress {
                message_id: args.message_id.clone(),
                sent,
                total,
            };
            let _ = app.emit_to(window.as_str(), SEND_PROGRESS, progress);
        };
        Ok(deliver(
            client.as_ref(),
            &sending,
            &args,
            &files,
            again,
            &progress,
        ))
    })
    .await
}

/// Takes a message back. True: it will not be sent. False: the server has been asked to send it.
#[tauri::command]
pub async fn server_chat_send_cancel<R: Runtime>(
    message_id: String,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    blocking(move || Ok(sends_of(&app)?.cancel(&message_id))).await
}

/// A picture that the chat's note names, as the server has it: a `data:` URL, never written here.
/// `None`: this vault has the same one at that path. Another picture can be there under the same name.
#[tauri::command]
pub async fn server_chat_picture<R: Runtime>(
    host_id: String,
    chat_id: String,
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<String>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let Some((FileKind::Image, media)) = files::native_type(&path) else {
            return Err(AppError::Refused("not a picture".into()));
        };
        let client = ensure_connection(&app, &host_id)?;
        let root = vault_of(&app, &window)?;
        let until = Instant::now() + PICTURE_WAIT;
        let max = files::limits().file_max_bytes(FileKind::Image);
        let bytes = fetch(
            max,
            until,
            |first| is_here(&root, &path, first),
            |offset| {
                let args = ChatFileGetArgs {
                    chat_id: chat_id.clone(),
                    path: path.clone(),
                    offset,
                };
                client.call_typed("chat.file.get", Some(&args), Some(PUT_WAIT))
            },
        )
        .map_err(control_err)?;
        let encode = |bytes| base64::engine::general_purpose::STANDARD.encode(bytes);
        Ok(bytes.map(|bytes| format!("data:{media};base64,{}", encode(bytes))))
    })
    .await
}

/// Each of these files of the vault as it is now, to tell whether one changed; `None`: it is not there.
#[tauri::command]
pub async fn server_chat_file_stamps<R: Runtime>(
    paths: Vec<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<Option<String>>, AppError> {
    let window = webview.label().to_string();
    blocking(move || {
        let root = vault_of(&app, &window)?;
        let stamp = |path: &String| {
            let meta = open_in(&root, path)?.0.metadata().ok()?;
            let changed = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
            Some(format!("{}-{}", meta.len(), changed.as_nanos()))
        };
        Ok(paths
            .iter()
            .take(files::limits().max_files)
            .map(stamp)
            .collect())
    })
    .await
}

/// The vault has this very file at `path`, as far as the server's first piece of it and its size say.
fn is_here(root: &Path, path: &str, first: &ChatFileGetReply) -> bool {
    let Some((file, _)) = open_in(root, path) else {
        return false;
    };
    let mut bytes = Vec::new();
    file.metadata().is_ok_and(|m| m.len() == first.size)
        && file
            .take(first.bytes.len() as u64)
            .read_to_end(&mut bytes)
            .is_ok()
        && bytes == first.bytes
}

/// The whole file, piece by piece, at most `max` bytes of it whatever the server says, and not after
/// `until`. `None`: `known`, which is asked with the first piece, has it.
fn fetch(
    max: u64,
    until: Instant,
    known: impl Fn(&ChatFileGetReply) -> bool,
    get: impl Fn(u64) -> Result<ChatFileGetReply, ControlError>,
) -> Result<Option<Vec<u8>>, ControlError> {
    let mut bytes = Vec::new();
    loop {
        if Instant::now() >= until {
            return Err(ControlError::new(
                ControlErrorCode::Timeout,
                "the picture takes too long",
            ));
        }
        let piece = get(bytes.len() as u64)?;
        if bytes.is_empty() && known(&piece) {
            return Ok(None);
        }
        if piece.size > max || bytes.len() as u64 + piece.bytes.len() as u64 > piece.size {
            return Err(ControlError::new(
                ControlErrorCode::TooLarge,
                "the picture is too large",
            ));
        }
        let over = piece.bytes.is_empty();
        bytes.extend_from_slice(&piece.bytes);
        if bytes.len() as u64 == piece.size {
            return Ok(Some(bytes));
        }
        if over {
            return Err(ControlError::unavailable("the picture is not whole"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::VecDeque;

    /// Answers each call with the next thing it was told; what it was asked is kept.
    #[derive(Default)]
    struct Script {
        puts: RefCell<VecDeque<Result<ChatFilePutReply, ControlError>>>,
        sends: RefCell<VecDeque<Result<ChatSendReply, ControlError>>>,
        pieces: RefCell<Vec<ChatFilePutArgs>>,
        sent: RefCell<Vec<ChatSendArgs>>,
        let_go: Cell<usize>,
        on_send: Option<Box<dyn Fn()>>,
    }

    impl Server for Script {
        fn put(&self, args: &ChatFilePutArgs) -> Result<ChatFilePutReply, ControlError> {
            self.pieces.borrow_mut().push(args.clone());
            let whole = args.offset + args.bytes.len() as u64 == args.size;
            self.puts
                .borrow_mut()
                .pop_front()
                .unwrap_or(Ok(match whole {
                    true => ChatFilePutReply::Whole {
                        file_id: args.upload_id.clone(),
                    },
                    false => ChatFilePutReply::More,
                }))
        }

        fn send(&self, args: &ChatSendArgs) -> Result<ChatSendReply, ControlError> {
            self.sent.borrow_mut().push(args.clone());
            if let Some(then) = &self.on_send {
                then();
            }
            let next = self.sends.borrow_mut().pop_front();
            next.unwrap_or(Ok(ChatSendReply::Taken))
        }

        fn let_go(&self, args: &ChatFileDropArgs) {
            assert_eq!(args.message_id, "message");
            self.let_go.set(self.let_go.get() + 1);
        }
    }

    fn lost() -> ControlError {
        ControlError::unavailable("the connection was lost")
    }

    fn answered(code: ControlErrorCode) -> ControlError {
        ControlError::new(code, "no").answered()
    }

    fn message(files: &[Outgoing]) -> ChatSendArgs {
        ChatSendArgs {
            chat_id: "chat".into(),
            message_id: "message".into(),
            text: "look".into(),
            prompt: None,
            context: Vec::new(),
            files: files.iter().map(|f| f.id.clone()).collect(),
        }
    }

    fn vault(bytes: &[u8]) -> (tempfile::TempDir, Vec<Outgoing>) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.png"), bytes).unwrap();
        let file = Outgoing::of(&root, "a.png");
        (dir, vec![file])
    }

    fn run(script: &Script, files: &[Outgoing]) -> ChatSent {
        let sends = Arc::new(Sends::default());
        let sending = sends.begin("message", false).unwrap();
        deliver(script, &sending, &message(files), files, false, &|_, _| {})
    }

    #[test]
    fn a_file_goes_in_pieces_and_the_message_after_it() {
        let bytes: Vec<u8> = (0..PIECE * 2 + 5).map(|n| n as u8).collect();
        let (_dir, files) = vault(&bytes);
        let script = Script::default();
        let seen = RefCell::new(Vec::new());
        let sends = Arc::new(Sends::default());
        let sending = sends.begin("message", false).unwrap();
        let sent = deliver(
            &script,
            &sending,
            &message(&files),
            &files,
            false,
            &|n, of| {
                assert_eq!(of, bytes.len() as u64);
                seen.borrow_mut().push(n);
            },
        );
        assert_eq!(sent, ChatSent::Taken);
        let pieces = script.pieces.borrow();
        assert_eq!(pieces.len(), 3);
        assert!(pieces.iter().all(|p| p.size == bytes.len() as u64));
        let all: Vec<u8> = pieces.iter().flat_map(|p| p.bytes.clone()).collect();
        assert!(all == bytes);
        assert_eq!(script.sent.borrow()[0].files, [files[0].id.clone()]);
        assert_eq!(seen.borrow().last(), Some(&(bytes.len() as u64)));
        assert!(seen.borrow().is_sorted());
    }

    /// A lost answer is asked for again under the same id, without the files unless the server says
    /// that it has not got them.
    #[test]
    fn a_lost_answer_is_asked_for_again_as_the_same_message() {
        let (_dir, files) = vault(b"png");
        let script = Script::default();
        *script.sends.borrow_mut() = [Err(lost())].into();
        assert_eq!(run(&script, &files), ChatSent::Taken);
        assert_eq!(script.pieces.borrow().len(), 1);
        let ids = |s: &Script| -> Vec<String> {
            s.sent
                .borrow()
                .iter()
                .map(|m| m.message_id.clone())
                .collect()
        };
        assert_eq!(ids(&script), ["message", "message"]);

        let script = Script::default();
        *script.sends.borrow_mut() =
            [Err(lost()), Err(answered(ControlErrorCode::Conflict))].into();
        assert_eq!(run(&script, &files), ChatSent::Taken);
        assert_eq!(script.pieces.borrow().len(), 2, "brought again");
        assert_eq!(ids(&script).len(), 3);

        // on the way there too
        let script = Script::default();
        *script.puts.borrow_mut() = [Err(lost())].into();
        assert_eq!(run(&script, &files), ChatSent::Taken);
        assert_eq!((script.pieces.borrow().len(), ids(&script).len()), (2, 1));
    }

    /// The user sends again what may have gone: the server is asked before a file is brought, and once
    /// it says that it has no such message, "not sent" is true and a cancel works.
    #[test]
    fn a_message_that_may_have_gone_is_asked_about_first() {
        let (_dir, files) = vault(b"png");
        let sends = Arc::new(Sends::default());
        let again = |script: &Script| {
            let sending = sends.begin("message", false).unwrap();
            deliver(script, &sending, &message(&files), &files, true, &|_, _| {})
        };
        let script = Script::default();
        assert_eq!(again(&script), ChatSent::Taken);
        assert!(script.pieces.borrow().is_empty());

        let unknown = || [Err(answered(ControlErrorCode::Conflict))].into();
        let script = Script::default();
        *script.sends.borrow_mut() = unknown();
        *script.puts.borrow_mut() = [Ok(ChatFilePutReply::Refused {
            message: "too large".into(),
        })]
        .into();
        let refused = ChatSent::Refused {
            message: "too large".into(),
        };
        assert_eq!(again(&script), refused);

        let sending = sends.begin("message", false).unwrap();
        assert!(sending.goes_out() && !sends.cancel("message"));
        sending.is_not_out();
        assert!(sends.cancel("message"));
        drop(sending);

        let script = Script::default();
        *script.sends.borrow_mut() = [Err(lost()), Err(lost()), Err(lost())].into();
        assert!(matches!(again(&script), ChatSent::Unknown { .. }));
    }

    #[test]
    fn what_was_not_sent_is_never_called_unknown_and_what_may_have_been_is() {
        let (_dir, files) = vault(b"png");
        let refused = |message: &str| ChatSent::Refused {
            message: message.into(),
        };
        let script = Script::default();
        *script.puts.borrow_mut() = [Err(lost()), Err(lost()), Err(lost())].into();
        let why = run(&script, &files);
        assert_eq!(why, refused("the connection was lost"));
        assert!(script.sent.borrow().is_empty());
        assert_eq!(
            script.let_go.get(),
            0,
            "there is no connection to say it on"
        );

        let script = Script::default();
        *script.sends.borrow_mut() = [Err(lost()), Err(lost()), Err(lost())].into();
        let why = run(&script, &[]);
        assert!(matches!(why, ChatSent::Unknown { .. }), "{why:?}");
        // the server says no to the second question; the first may have been taken
        let script = Script::default();
        *script.sends.borrow_mut() =
            [Err(lost()), Err(answered(ControlErrorCode::BadRequest))].into();
        let why = run(&script, &[]);
        assert!(matches!(why, ChatSent::Unknown { .. }), "{why:?}");
        // still at work there
        let script = Script::default();
        *script.sends.borrow_mut() = [
            Err(answered(ControlErrorCode::Timeout)),
            Ok(ChatSendReply::Refused {
                message: "words cannot read images".into(),
            }),
        ]
        .into();
        assert_eq!(run(&script, &[]), refused("words cannot read images"));

        for (error, says) in [
            (answered(ControlErrorCode::Unavailable), "no"),
            (ControlError::unknown_command().answered(), TOO_OLD),
        ] {
            let script = Script::default();
            *script.sends.borrow_mut() = [Err(error)].into();
            assert_eq!(run(&script, &[]), refused(says));
            assert_eq!(script.sent.borrow().len(), 1);
        }
        let script = Script::default();
        *script.puts.borrow_mut() = [Ok(ChatFilePutReply::Refused {
            message: "too large".into(),
        })]
        .into();
        assert_eq!(run(&script, &files), refused("too large"));
        assert!(script.sent.borrow().is_empty());
        assert_eq!(script.let_go.get(), 1);
    }

    /// The host may have done it: an answer that could not be read, and one that says that something
    /// went wrong in it.
    #[test]
    fn an_answer_that_says_nothing_of_the_message_is_not_a_no() {
        let unread = || ControlError::internal("the host's answer could not be read");
        for error in [unread(), unread().answered()] {
            let script = Script::default();
            *script.sends.borrow_mut() = [(); TRIES as usize].map(|()| Err(error.clone())).into();
            let why = run(&script, &[]);
            assert!(matches!(why, ChatSent::Unknown { .. }), "{why:?}");
            assert_eq!(script.sent.borrow().len(), TRIES as usize);
        }
    }

    /// A no to a piece ends it at once; a server that has lost the file's start gets it again.
    #[test]
    fn a_piece_is_brought_again_only_when_that_can_help() {
        let (_dir, files) = vault(b"png");
        let script = Script::default();
        *script.puts.borrow_mut() = [Err(answered(ControlErrorCode::BadRequest))].into();
        assert!(matches!(run(&script, &files), ChatSent::Refused { .. }));
        assert_eq!(script.pieces.borrow().len(), 1);

        let script = Script::default();
        *script.puts.borrow_mut() = [Err(answered(ControlErrorCode::Conflict))].into();
        assert_eq!(run(&script, &files), ChatSent::Taken);
        assert_eq!(script.pieces.borrow().len(), 2);
    }

    /// What may have gone is asked about also when its file is not here any more.
    #[test]
    fn a_file_that_is_gone_does_not_keep_the_server_from_being_asked() {
        let (dir, files) = vault(b"png");
        std::fs::remove_file(dir.path().join("a.png")).unwrap();
        let sends = Arc::new(Sends::default());
        let again = |script: &Script| {
            let sending = sends.begin("message", true).unwrap();
            deliver(script, &sending, &message(&files), &files, true, &|_, _| {})
        };
        assert_eq!(again(&Script::default()), ChatSent::Taken);
        let script = Script::default();
        *script.sends.borrow_mut() = [Err(answered(ControlErrorCode::Conflict))].into();
        let why = again(&script);
        assert!(matches!(&why, ChatSent::Refused { message } if message.contains("a.png")));
    }

    #[test]
    fn a_cancel_that_overtakes_its_send_still_counts() {
        let (_dir, files) = vault(b"png");
        let sends = Arc::new(Sends::default());
        assert!(!sends.cancel("message"));
        let sending = sends.begin("message", false).unwrap();
        let script = Script::default();
        let sent = deliver(
            &script,
            &sending,
            &message(&files),
            &files,
            false,
            &|_, _| {},
        );
        assert_eq!(sent, ChatSent::Cancelled);
        assert!(script.pieces.borrow().is_empty() && script.sent.borrow().is_empty());
        drop(sending);
        // it counts once, and not for a later try of a message that was out
        assert!(!sends.begin("message", false).unwrap().is_cancelled());
        assert!(!sends.cancel("message"));
        assert!(!sends.begin("message", true).unwrap().is_cancelled());
        for n in 0..EARLY_CANCELS + 1 {
            sends.cancel(&n.to_string());
        }
        assert_eq!(sends.going.lock().early.len(), EARLY_CANCELS);
    }

    /// A cancel in the middle of the files frees them on the server; one of a message that brought
    /// nothing asks nothing.
    #[test]
    fn a_cancel_lets_the_servers_memory_go() {
        let (_dir, files) = vault(&vec![1; PIECE * 2]);
        let sends = Arc::new(Sends::default());
        let sending = sends.begin("message", false).unwrap();
        let script = Script::default();
        let sent = deliver(
            &script,
            &sending,
            &message(&files),
            &files,
            false,
            &|_, _| {
                assert!(sends.cancel("message"));
            },
        );
        assert_eq!(sent, ChatSent::Cancelled);
        assert_eq!((script.pieces.borrow().len(), script.let_go.get()), (1, 1));
        drop(sending);
        let sending = sends.begin("message", false).unwrap();
        assert!(sends.cancel("message"));
        let script = Script::default();
        deliver(
            &script,
            &sending,
            &message(&files),
            &files,
            false,
            &|_, _| {},
        );
        assert_eq!(script.let_go.get(), 0);
    }

    #[test]
    fn a_cancel_before_the_send_keeps_it_from_going_and_one_after_says_so() {
        let (_dir, files) = vault(b"png");
        let sends = Arc::new(Sends::default());
        let sending = sends.begin("message", false).unwrap();
        assert!(sends.begin("message", false).is_none(), "one at a time");
        assert!(sends.cancel("message") && sends.cancel("message"));
        let script = Script::default();
        let sent = deliver(
            &script,
            &sending,
            &message(&files),
            &files,
            false,
            &|_, _| {},
        );
        assert_eq!(sent, ChatSent::Cancelled);
        assert!(script.pieces.borrow().is_empty() && script.sent.borrow().is_empty());
        drop(sending);

        let sending = sends.begin("message", false).unwrap();
        let too_late = Arc::clone(&sends);
        let script = Script {
            on_send: Some(Box::new(move || assert!(!too_late.cancel("message")))),
            ..Script::default()
        };
        let sent = deliver(&script, &sending, &message(&[]), &[], false, &|_, _| {});
        assert_eq!(sent, ChatSent::Taken);
    }

    /// A connection holds the files of one message: the next one waits, and a cancel ends its wait.
    #[test]
    fn one_message_at_a_time_brings_files_to_a_host() {
        let sends = Arc::new(Sends::default());
        let mut first = sends.begin("first", false).unwrap();
        assert!(first.take_place("host"));
        let mut elsewhere = sends.begin("elsewhere", false).unwrap();
        assert!(elsewhere.take_place("another host"));
        let waits = |id: &str| {
            let mut next = sends.begin(id, false).unwrap();
            std::thread::spawn(move || (next.take_place("host"), next))
        };
        let second = waits("second");
        assert!(sends.cancel("second"));
        assert!(!second.join().unwrap().0);
        let third = waits("third");
        drop(first);
        assert!(third.join().unwrap().0);
    }

    #[test]
    fn a_picture_is_fetched_whole_and_never_more_than_it_may_be() {
        let file: Vec<u8> = (0..10).collect();
        let serve = |size: u64| {
            let file = file.clone();
            move |offset: u64| {
                let from = offset as usize;
                let to = (from + 4).min(file.len());
                Ok(ChatFileGetReply {
                    size,
                    bytes: file[from..to].to_vec(),
                })
            }
        };
        let soon = Instant::now() + Duration::from_secs(60);
        let all = |max, size| fetch(max, soon, |_| false, serve(size));
        assert_eq!(all(10, 10).unwrap().unwrap(), file);
        assert!(all(9, 10).is_err());
        assert!(all(99, 5).is_err(), "more came than it said");
        assert!(all(99, 20).is_err(), "it ends before");
        let late = fetch(10, Instant::now(), |_| false, serve(10)).unwrap_err();
        assert_eq!(late.code, ControlErrorCode::Timeout);
        assert!(fetch(10, soon, |_| true, serve(10)).unwrap().is_none());
    }

    /// The same path can hold another picture here.
    #[test]
    fn a_picture_is_this_vaults_only_when_its_size_and_its_start_are_the_servers() {
        let (dir, _) = vault(b"0123456789");
        let root = dir.path().canonicalize().unwrap();
        let says = |size: u64, bytes: &[u8]| {
            let bytes = bytes.to_vec();
            is_here(&root, "a.png", &ChatFileGetReply { size, bytes })
        };
        assert!(says(10, b"0123"));
        assert!(!says(10, b"0124") && !says(11, b"0123"));
        let gone = ChatFileGetReply {
            size: 10,
            bytes: b"0123".to_vec(),
        };
        assert!(!is_here(&root, "b.png", &gone));
    }
}

/// The desktop's own connection and a real host with the fake agent at the two ends of the wire.
#[cfg(all(test, unix))]
mod host_tests {
    use super::*;
    use crate::control::server::ServerLimits;
    use crate::features::scope::Spawner;
    use crate::features::server::connection::{
        AskHandler, ConnectionObserver, FollowEventNotice, FollowResyncNotice, PersistentConfig,
    };
    use crate::serve::agent_files_tests::{assets, block, has_block, received};
    use crate::serve::agent_host_tests::agent_host;
    use crate::serve::agent_send_tests::{pdf, picture, Listening};

    struct Nobody;
    impl ConnectionObserver for Nobody {
        fn connected(&self, _: &str, _: &str) {}
        fn disconnected(&self, _: &str) {}
        fn refused(&self, _: &str) {}
        fn event(&self, _: FollowEventNotice) {}
        fn resync(&self, _: FollowResyncNotice) {}
    }
    impl AskHandler for Nobody {
        fn answer(&self, _: &str, _: serde_json::Value) -> Result<serde_json::Value, ControlError> {
            Err(ControlError::unknown_command())
        }
    }

    /// Loses the answer of the first send, as a connection that drops under it does.
    struct Loses<'a>(&'a PersistentClient, std::cell::Cell<u32>);
    impl Server for Loses<'_> {
        fn put(&self, args: &ChatFilePutArgs) -> Result<ChatFilePutReply, ControlError> {
            self.0.put(args)
        }
        fn send(&self, args: &ChatSendArgs) -> Result<ChatSendReply, ControlError> {
            let answer = self.0.send(args)?;
            self.1.set(self.1.get() + 1);
            match self.1.get() {
                1 => Err(ControlError::unavailable("the connection was lost")),
                _ => Ok(answer),
            }
        }
        fn let_go(&self, args: &ChatFileDropArgs) {
            self.0.let_go(args);
        }
    }

    #[test]
    fn a_picture_and_a_pdf_of_the_desktop_reach_the_hosts_chat_once() {
        let Some(h) = agent_host() else { return };
        let chat = h.chat();
        let host = Listening::of(&h, ServerLimits::default());
        let config = PersistentConfig::production(
            "host-1",
            "host-device",
            host.addr.to_string(),
            host.pin.clone(),
            "desk-1",
            "Desk",
            host.token.clone(),
        );
        let client = PersistentClient::start(
            config,
            Arc::new(Nobody),
            Arc::new(Nobody),
            Spawner::detached(),
        )
        .unwrap();
        let desk = tempfile::tempdir().unwrap();
        let root = desk.path().canonicalize().unwrap();
        // more than one piece
        let image = [picture(), vec![7; PIECE * 2]].concat();
        std::fs::write(root.join("a.png"), &image).unwrap();
        std::fs::write(root.join("b.pdf"), pdf()).unwrap();
        let files = ["a.png", "b.pdf"].map(|path| Outgoing::of(&root, path));
        let message = ChatSendArgs {
            chat_id: chat.chat_id.clone(),
            message_id: uuid::Uuid::new_v4().to_string(),
            text: "look at both".into(),
            prompt: None,
            context: Vec::new(),
            files: files.iter().map(|f| f.id.clone()).collect(),
        };
        let sends = Arc::new(Sends::default());
        let sending = sends.begin(&message.message_id, false).unwrap();
        let server = Loses(&client, Default::default());
        let sent = deliver(&server, &sending, &message, &files, false, &|_, _| {});
        assert_eq!(sent, ChatSent::Taken);
        assert_eq!(server.1.get(), 2);
        h.written(&chat, "FAKE-CLAUDE-REPLY: look at both");
        let got = received(&h);
        assert_eq!(got.len(), 1);
        assert!(has_block(&got[0], &block("image", "image/png", &image)));
        assert!(has_block(
            &got[0],
            &block("document", "application/pdf", &pdf())
        ));
        assert_eq!(assets(&h), ["a.png", "b.pdf"]);
        client.shutdown();
    }
}
