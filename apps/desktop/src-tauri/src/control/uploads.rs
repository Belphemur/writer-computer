//! The files of a message on their way from a paired desktop (`chat.file.put`, then the `chat.send`
//! that names them; ADR 2026-12-31, images in a server's chats). Tauri-free.
//!
//! One store per connection, in memory only: it holds the files of one message, and lets them go when
//! the connection ends, the desktop says so, nothing came for [`IDLE`], or they wait since [`AGE`]. What
//! all connections hold together is one [`Budget`]. Nothing of a file is written before the message
//! that brings it is accepted, and that is `agent::host_chats`'s. No name and no byte is ever logged
//! or put in an error.

use crate::agent::files::{self, FileKind, FileRefused, NewFile};
use parking_lot::Mutex;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

/// The most bytes of a file one `chat.file.put` or one `chat.file.get` carries.
pub const PIECE_BYTES: usize = 1024 * 1024;

/// How long files wait for the next piece or for their message.
pub const IDLE: Duration = Duration::from_secs(60);

/// How long the files of one message may take in all, however often a piece comes.
pub const AGE: Duration = Duration::from_secs(30 * 60);

/// How many whole messages' files the connections of a host hold together.
const MESSAGES_HELD: u64 = 4;
const ID_BYTES: usize = 128;
const NAME_BYTES: usize = 1024;
const BUSY: &str = "The server is taking other files. Try again in a minute.";

/// The bytes that wait on all connections of a host.
pub struct Budget {
    held: Mutex<u64>,
    most: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Self::of(MESSAGES_HELD * files::limits().max_received_bytes)
    }
}

impl Budget {
    fn of(most: u64) -> Self {
        Self {
            held: Mutex::default(),
            most,
        }
    }

    #[cfg(test)]
    pub fn held(&self) -> u64 {
        *self.held.lock()
    }
}

/// What one file has of the [`Budget`], until it is dropped.
struct Share {
    budget: Arc<Budget>,
    bytes: u64,
}

impl Share {
    fn grow(&mut self, by: u64) -> bool {
        let mut held = self.budget.held.lock();
        let fits = by <= self.budget.most.saturating_sub(*held);
        if fits {
            *held += by;
            self.bytes += by;
        }
        fits
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        *self.budget.held.lock() -= self.bytes;
    }
}

/// One piece of a file, as it came.
pub struct Piece {
    pub chat_id: String,
    pub message_id: String,
    pub upload_id: String,
    pub name: String,
    /// What the sender says the whole file has.
    pub size: u64,
    pub offset: u64,
    pub bytes: Vec<u8>,
}

/// What became of a piece.
#[derive(Debug, PartialEq, Eq)]
pub enum Put {
    More,
    /// The file is whole; `chat.send` names it by its upload id.
    Whole,
}

#[derive(Debug, PartialEq, Eq)]
pub enum PutRefused {
    /// The message cannot have this file: the user is told.
    File(FileRefused),
    /// There is no room for it now: the user is told.
    Busy(&'static str),
    /// What this piece follows is not here (any more): the sender starts the file over.
    Gone,
    /// The sender does not follow the protocol, or the connection is over. What was open is dropped.
    Call(&'static str),
}

impl From<FileRefused> for PutRefused {
    fn from(why: FileRefused) -> Self {
        Self::File(why)
    }
}

struct Upload {
    id: String,
    kind: FileKind,
    size: u64,
    file: NewFile,
    share: Share,
}

impl Upload {
    fn is_whole(&self) -> bool {
        self.file.bytes.len() as u64 == self.size
    }
}

#[derive(Default)]
struct Kept {
    /// The chat and the message the files are for.
    of: (String, String),
    /// The whole ones, and as the last one the file that is still coming.
    files: Vec<Upload>,
    touched: Option<Instant>,
    /// When the first of them came.
    since: Option<Instant>,
    closed: bool,
}

impl Kept {
    fn clear(&mut self) {
        self.files.clear();
        self.touched = None;
        self.since = None;
    }

    fn drop_open(&mut self) {
        self.files.retain(Upload::is_whole);
    }
}

pub struct Uploads {
    kept: Mutex<Kept>,
    idle: Duration,
    age: Duration,
    budget: Arc<Budget>,
}

impl Default for Uploads {
    fn default() -> Self {
        Self::new(IDLE, Arc::default())
    }
}

impl Uploads {
    pub fn new(idle: Duration, budget: Arc<Budget>) -> Self {
        Self {
            kept: Mutex::default(),
            idle,
            age: AGE,
            budget,
        }
    }

    /// Takes the next piece. At a file's first piece its name and size are checked with the files that
    /// wait already, and `takes` says whether the chat takes such a file, all before a byte is kept.
    /// A first piece starts its file over, and one of another message drops what the last one left.
    pub fn put(
        &self,
        piece: Piece,
        takes: impl FnOnce(FileKind) -> Result<(), FileRefused>,
    ) -> Result<Put, PutRefused> {
        let ids = [&piece.chat_id, &piece.upload_id];
        if ids.iter().any(|id| id.len() > ID_BYTES) || piece.name.len() > NAME_BYTES {
            return Err(PutRefused::Call(
                "an id or the name of the file is too long",
            ));
        }
        if uuid::Uuid::try_parse(&piece.message_id).is_err() {
            return Err(PutRefused::Call("a message id must be a UUID"));
        }
        let kind = match files::native_type(&piece.name) {
            Some((kind, _)) => kind,
            None => return Err(FileRefused::Unsupported.into()),
        };
        if piece.offset == 0 {
            // what the chat takes is asked outside the lock: the session looks at the store meanwhile.
            // What fits is asked again when the file gets its place
            self.kept.lock().refuse_declared(&piece, kind)?;
            takes(kind)?;
        }
        let mut kept = self.kept.lock();
        if kept.closed {
            return Err(PutRefused::Call("the connection is closing"));
        }
        let put = kept.add(piece, kind, &self.budget);
        if put.is_err() {
            kept.drop_open();
        }
        if kept.files.is_empty() {
            kept.clear();
        } else if put.is_ok() {
            // (a piece that was refused keeps nothing waiting)
            let now = Instant::now();
            kept.touched = Some(now);
            kept.since.get_or_insert(now);
        }
        put
    }

    /// The desktop took the message back: its files go now.
    pub fn forget(&self, chat_id: &str, message_id: &str) {
        let mut kept = self.kept.lock();
        if (kept.of.0.as_str(), kept.of.1.as_str()) == (chat_id, message_id) {
            kept.clear();
        }
    }

    /// The files of this message, in the order it names them, out of the store. `None`: one is not
    /// (or no longer) here, and the sender brings them again.
    pub fn take(&self, chat_id: &str, message_id: &str, ids: &[String]) -> Option<Vec<NewFile>> {
        let mut kept = self.kept.lock();
        if ids.is_empty() {
            return Some(Vec::new());
        }
        if (kept.of.0.as_str(), kept.of.1.as_str()) != (chat_id, message_id) {
            return None;
        }
        let here = |id: &String| kept.files.iter().any(|f| f.id == *id && f.is_whole());
        let named: std::collections::HashSet<&String> = ids.iter().collect();
        if named.len() != ids.len() || !ids.iter().all(here) {
            return None;
        }
        let mut files = Vec::with_capacity(ids.len());
        for id in ids {
            let at = kept.files.iter().position(|f| f.id == *id)?;
            files.push(kept.files.swap_remove(at).file);
        }
        kept.clear();
        Some(files)
    }

    /// When what waits here is dropped; `None` while nothing does.
    pub fn idle_at(&self) -> Option<Instant> {
        self.due(&self.kept.lock())
    }

    fn due(&self, kept: &Kept) -> Option<Instant> {
        Some((kept.touched? + self.idle).min(kept.since? + self.age))
    }

    /// Drops what waited too long.
    pub fn drop_idle(&self) {
        let mut kept = self.kept.lock();
        if self.due(&kept).is_some_and(|at| at <= Instant::now()) {
            log::info!(target: "control", "control: {} waiting file(s) of a desktop dropped", kept.files.len());
            kept.clear();
        }
    }

    /// The connection is over: what waits is dropped, and what still comes is refused.
    pub fn close(&self) {
        let mut kept = self.kept.lock();
        kept.clear();
        kept.closed = true;
    }

    #[cfg(test)]
    pub fn held_bytes(&self) -> usize {
        self.kept
            .lock()
            .files
            .iter()
            .map(|f| f.file.bytes.len())
            .sum()
    }
}

impl Kept {
    fn is_for(&self, piece: &Piece) -> bool {
        self.of.0 == piece.chat_id && self.of.1 == piece.message_id
    }

    /// Whether a file of this kind and size fits the message, with what it has already.
    fn refuse_declared(&self, piece: &Piece, kind: FileKind) -> Result<(), FileRefused> {
        let waiting = self
            .files
            .iter()
            .filter(|f| self.is_for(piece) && f.is_whole() && f.id != piece.upload_id)
            .map(|f| (f.kind, f.size));
        let all: Vec<_> = waiting.chain([(kind, piece.size)]).collect();
        files::limits().refuse_declared(&all)
    }

    fn add(
        &mut self,
        piece: Piece,
        kind: FileKind,
        budget: &Arc<Budget>,
    ) -> Result<Put, PutRefused> {
        if piece.offset == 0 {
            if !self.is_for(&piece) {
                self.clear();
                self.of = (piece.chat_id.clone(), piece.message_id.clone());
            }
            self.drop_open();
            self.files.retain(|f| f.id != piece.upload_id);
            self.refuse_declared(&piece, kind)?;
            self.files.push(Upload {
                id: piece.upload_id,
                kind,
                size: piece.size,
                file: NewFile {
                    name: piece.name,
                    bytes: Vec::new(),
                },
                share: Share {
                    budget: Arc::clone(budget),
                    bytes: 0,
                },
            });
        } else if !self.is_for(&piece) {
            return Err(PutRefused::Gone);
        } else {
            let open = self.files.last().filter(|f| !f.is_whole());
            let follows = open.is_some_and(|f| {
                f.id == piece.upload_id
                    && f.size == piece.size
                    && f.file.name == piece.name
                    && f.file.bytes.len() as u64 == piece.offset
            });
            if !follows {
                return Err(PutRefused::Gone);
            }
        }
        let Some(open) = self.files.last_mut() else {
            return Err(PutRefused::Gone);
        };
        let left = open.size - open.file.bytes.len() as u64;
        let came = piece.bytes.len();
        if came > PIECE_BYTES || came as u64 > left || (came == 0 && left > 0) {
            // whatever it said, the file is not this
            self.files.pop();
            return Err(PutRefused::Call("a part of the file has a wrong size"));
        }
        // grown as it comes: a size that is only claimed reserves nothing
        if !open.share.grow(came as u64) {
            self.files.pop();
            return Err(PutRefused::Busy(BUSY));
        }
        open.file.bytes.extend_from_slice(&piece.bytes);
        if !open.is_whole() {
            return Ok(Put::More);
        }
        match files::kinds_of_new(std::slice::from_ref(&open.file)) {
            // the bytes say what it is, not its name
            Ok(kinds) => open.kind = kinds.first().copied().unwrap_or(kind),
            Err(why) => {
                self.files.pop();
                return Err(why.into());
            }
        }
        Ok(Put::Whole)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\nzqMARKERqz";
    const MIB: u64 = 1024 * 1024;
    const MESSAGE: &str = "5f0c6f0e-0a5b-4c39-9f5e-1f2d3c4b5a69";
    const ANOTHER: &str = "5f0c6f0e-0a5b-4c39-9f5e-1f2d3c4b5a70";

    fn piece(id: &str, size: u64, offset: u64, bytes: &[u8]) -> Piece {
        Piece {
            chat_id: "chat".into(),
            message_id: MESSAGE.into(),
            upload_id: id.into(),
            name: format!("{id}.png"),
            size,
            offset,
            bytes: bytes.to_vec(),
        }
    }

    fn put(store: &Uploads, piece: Piece) -> Result<Put, PutRefused> {
        store.put(piece, |_| Ok(()))
    }

    fn whole(store: &Uploads, id: &str) {
        let size = PNG.len() as u64;
        assert_eq!(put(store, piece(id, size, 0, PNG)), Ok(Put::Whole));
    }

    fn take(store: &Uploads, ids: &[&str]) -> Option<Vec<NewFile>> {
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        store.take("chat", MESSAGE, &ids)
    }

    fn out_of_order(result: Result<Put, PutRefused>) {
        assert_eq!(result, Err(PutRefused::Gone));
    }

    #[test]
    fn files_come_in_parts_and_leave_once_in_the_order_the_message_names_them() {
        let store = Uploads::default();
        let size = PNG.len() as u64;
        assert_eq!(put(&store, piece("a", size, 0, &PNG[..10])), Ok(Put::More));
        assert!(take(&store, &["a"]).is_none(), "it is not whole");
        assert_eq!(
            put(&store, piece("a", size, 10, &PNG[10..])),
            Ok(Put::Whole)
        );
        whole(&store, "b");
        assert!(take(&store, &["a", "gone"]).is_none());
        assert!(take(&store, &["a", "a"]).is_none());
        let other = store.take("chat", ANOTHER, &["a".into()]);
        assert!(other.is_none(), "files are one message's");
        let files = take(&store, &["b", "a"]).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["b.png", "a.png"]);
        assert!(files.iter().all(|f| f.bytes == PNG));
        assert!(take(&store, &["a"]).is_none(), "they left");
        assert_eq!((store.held_bytes(), store.idle_at()), (0, None));
        assert_eq!(take(&store, &[]).unwrap().len(), 0);
    }

    #[test]
    fn a_part_that_does_not_follow_drops_the_file_and_keeps_the_others() {
        let store = Uploads::default();
        let size = PNG.len() as u64;
        whole(&store, "kept");
        let start = || assert_eq!(put(&store, piece("a", size, 0, &PNG[..10])), Ok(Put::More));
        let wrong: [fn(u64) -> Piece; 5] = [
            |size| piece("a", size, 12, &PNG[12..]),
            // the same one again
            |size| piece("a", size, 5, &PNG[5..10]),
            |size| piece("b", size, 10, &PNG[10..]),
            |size| piece("a", size + 1, 10, &PNG[10..]),
            |size| Piece {
                message_id: ANOTHER.into(),
                ..piece("a", size, 10, &PNG[10..])
            },
        ];
        for wrong in wrong {
            start();
            out_of_order(put(&store, wrong(size)));
            out_of_order(put(&store, piece("a", size, 10, &PNG[10..])));
            assert_eq!(store.held_bytes(), PNG.len());
        }
        // a first part starts the file over, so a try whose answer was lost can be made again
        start();
        start();
        assert_eq!(
            put(&store, piece("a", size, 10, &PNG[10..])),
            Ok(Put::Whole)
        );
        whole(&store, "a");
        assert_eq!(take(&store, &["kept", "a"]).unwrap().len(), 2);
    }

    #[test]
    fn a_part_larger_than_it_may_be_is_refused() {
        let store = Uploads::default();
        let wrong = |piece: Piece| {
            let result = put(&store, piece);
            let why = matches!(result, Err(PutRefused::Call(why)) if why.contains("wrong size"));
            assert!(why, "{result:?}");
            assert_eq!(store.held_bytes(), 0);
        };
        // over what it said it is
        wrong(piece("a", 10, 0, PNG));
        wrong(piece("a", 10, 0, b""));
        let much = vec![0; PIECE_BYTES + 1];
        wrong(piece("a", 2 * MIB, 0, &much));
    }

    #[test]
    fn what_a_message_may_not_have_is_refused_before_its_first_byte() {
        let store = Uploads::default();
        let limits = files::limits();
        let refused = |piece: Piece| match put(&store, piece) {
            Err(PutRefused::File(why)) => why,
            other => panic!("{other:?}"),
        };
        let over = limits.file_max_bytes(FileKind::Image) + 1;
        let why = refused(piece("a", over, 0, PNG));
        assert!(matches!(why, FileRefused::TooLarge { .. }), "{why:?}");
        let named = Piece {
            name: "words.txt".into(),
            ..piece("a", 10, 0, PNG)
        };
        assert_eq!(refused(named), FileRefused::Unsupported);
        // a name that lies is found out by the bytes
        assert_eq!(
            refused(piece("a", 5, 0, b"words")),
            FileRefused::Unsupported
        );
        let cannot = FileRefused::CannotRead {
            model: "words".into(),
            kind: FileKind::Image,
        };
        let asked = store.put(piece("a", 99, 0, PNG), |_| Err(cannot.clone()));
        assert_eq!(asked, Err(PutRefused::File(cannot)));
        assert_eq!((store.held_bytes(), store.idle_at()), (0, None));

        for n in 0..limits.max_files {
            whole(&store, &n.to_string());
        }
        let why = refused(piece("more", PNG.len() as u64, 0, PNG));
        assert!(matches!(why, FileRefused::TooMany { .. }), "{why:?}");
        // another message starts with nothing
        let next = Piece {
            message_id: ANOTHER.into(),
            ..piece("a", PNG.len() as u64, 0, PNG)
        };
        assert_eq!(put(&store, next), Ok(Put::Whole));
        assert_eq!(store.held_bytes(), PNG.len());
        assert!(take(&store, &["0"]).is_none());
    }

    /// The total counts what is here and what the next file says it is.
    #[test]
    fn the_declared_total_counts_the_files_that_wait() {
        let store = Uploads::default();
        let limits = files::limits();
        let each = limits.file_max_bytes(FileKind::Image);
        let fit = limits.max_received_bytes / each;
        {
            let mut kept = store.kept.lock();
            kept.of = ("chat".into(), MESSAGE.into());
            for n in 0..fit {
                let bytes = vec![0; each as usize];
                kept.files.push(Upload {
                    id: n.to_string(),
                    kind: FileKind::Image,
                    size: each,
                    file: NewFile {
                        name: "a.png".into(),
                        bytes,
                    },
                    share: Share {
                        budget: Arc::default(),
                        bytes: 0,
                    },
                });
            }
        }
        let left = limits.max_received_bytes - fit * each;
        let why = put(&store, piece("more", left + 1, 0, PNG));
        assert!(
            matches!(
                why,
                Err(PutRefused::File(FileRefused::TotalTooLarge { .. }))
            ),
            "{why:?}"
        );
    }

    #[test]
    fn files_nobody_sends_are_dropped_and_a_closed_store_takes_none() {
        let store = Uploads::new(Duration::from_secs(3600), Arc::default());
        whole(&store, "a");
        let first = store.idle_at().unwrap();
        assert_eq!(put(&store, piece("b", 99, 0, PNG)), Ok(Put::More));
        assert!(store.idle_at().unwrap() >= first, "a piece came meanwhile");
        store.drop_idle();
        assert_eq!(store.held_bytes(), 2 * PNG.len(), "it is not time yet");
        store.close();
        assert_eq!((store.held_bytes(), store.idle_at()), (0, None));
        let late = put(&store, piece("a", PNG.len() as u64, 0, PNG));
        assert!(matches!(late, Err(PutRefused::Call(_))), "{late:?}");
        assert_eq!(store.held_bytes(), 0);

        let store = Uploads::new(Duration::ZERO, Arc::default());
        whole(&store, "a");
        store.drop_idle();
        assert_eq!((store.held_bytes(), store.idle_at()), (0, None));
        assert!(take(&store, &["a"]).is_none());
    }

    /// Two first pieces that both fit before either has its place: one gets it.
    #[test]
    fn first_pieces_at_the_same_moment_count_each_other() {
        let store = Uploads::default();
        for n in 1..files::limits().max_files {
            whole(&store, &n.to_string());
        }
        let both_asked = std::sync::Barrier::new(2);
        let first = |id: &'static str| {
            store.put(piece(id, PNG.len() as u64, 0, PNG), |_| {
                both_asked.wait();
                Ok(())
            })
        };
        let puts = std::thread::scope(|s| {
            let other = s.spawn(|| first("x"));
            [first("y"), other.join().unwrap()]
        });
        let taken = puts.iter().filter(|p| **p == Ok(Put::Whole)).count();
        assert_eq!(taken, 1, "{puts:?}");
        assert_eq!(
            store.held_bytes(),
            files::limits().max_files * PNG.len(),
            "the limit is kept"
        );
    }

    /// All connections share the room; what leaves one is there for another.
    #[test]
    fn the_connections_of_a_host_share_one_budget() {
        let size = PNG.len() as u64;
        let budget = Arc::new(Budget::of(2 * size));
        let [one, two] = [(); 2].map(|()| Uploads::new(IDLE, Arc::clone(&budget)));
        whole(&one, "a");
        whole(&two, "a");
        let full = put(&two, piece("b", size, 0, PNG));
        assert!(matches!(full, Err(PutRefused::Busy(_))), "{full:?}");
        assert_eq!(two.held_bytes(), PNG.len(), "what it had stays");
        one.forget("chat", ANOTHER);
        assert_eq!(budget.held(), 2 * size, "another message's");
        one.forget("chat", MESSAGE);
        assert_eq!((one.held_bytes(), budget.held()), (0, size));
        whole(&two, "b");
        assert_eq!(take(&two, &["a", "b"]).unwrap().len(), 2);
        assert_eq!(budget.held(), 0);
        whole(&two, "c");
        drop(two);
        assert_eq!(budget.held(), 0);
    }

    #[test]
    fn a_piece_that_is_refused_keeps_nothing_waiting_and_no_message_waits_for_ever() {
        let store = Uploads::new(Duration::from_secs(3600), Arc::default());
        whole(&store, "a");
        let due = store.idle_at().unwrap();
        out_of_order(put(&store, piece("b", 99, 5, PNG)));
        assert_eq!(store.idle_at(), Some(due));

        let store = Uploads {
            age: Duration::ZERO,
            ..Uploads::new(Duration::from_secs(3600), Arc::default())
        };
        whole(&store, "a");
        whole(&store, "b");
        store.drop_idle();
        assert_eq!(store.held_bytes(), 0);
    }

    #[test]
    fn ids_and_names_have_a_length_and_a_message_id_is_a_uuid() {
        let store = Uploads::default();
        let size = PNG.len() as u64;
        let long = "x".repeat(NAME_BYTES + 1);
        for wrong in [
            Piece {
                message_id: "message".into(),
                ..piece("a", size, 0, PNG)
            },
            Piece {
                chat_id: long.clone(),
                ..piece("a", size, 0, PNG)
            },
            Piece {
                upload_id: long.clone(),
                ..piece("a", size, 0, PNG)
            },
            Piece {
                name: format!("{long}.png"),
                ..piece("a", size, 0, PNG)
            },
        ] {
            assert!(matches!(put(&store, wrong), Err(PutRefused::Call(_))));
        }
        assert_eq!(store.held_bytes(), 0);
    }
}
