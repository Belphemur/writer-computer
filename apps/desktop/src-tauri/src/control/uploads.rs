//! The files of a message on their way from a paired desktop (`chat.file.put`, then the `chat.send`
//! that names them; ADR 2026-12-31, images in a server's chats). Tauri-free.
//!
//! One store per connection, in memory only: it holds the files of one message, and lets them go when
//! the connection ends or nothing came for [`IDLE`]. Nothing of a file is written before the message
//! that brings it is accepted, and that is `agent::host_chats`'s. No name and no byte is ever logged
//! or put in an error.

use crate::agent::files::{self, FileKind, FileRefused, NewFile};
use parking_lot::Mutex;
use std::time::Duration;
use tokio::time::Instant;

/// The most bytes of a file one `chat.file.put` or one `chat.file.get` carries.
pub const PIECE_BYTES: usize = 1024 * 1024;

/// How long files wait for the next piece or for their message.
pub const IDLE: Duration = Duration::from_secs(60);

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
    closed: bool,
}

impl Kept {
    fn clear(&mut self) {
        self.files.clear();
        self.touched = None;
    }

    fn drop_open(&mut self) {
        self.files.retain(Upload::is_whole);
    }
}

pub struct Uploads {
    kept: Mutex<Kept>,
    idle: Duration,
}

impl Default for Uploads {
    fn default() -> Self {
        Self::new(IDLE)
    }
}

impl Uploads {
    pub fn new(idle: Duration) -> Self {
        Self {
            kept: Mutex::default(),
            idle,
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
        // what the chat takes is asked outside the lock: the session looks at the store meanwhile
        let first = piece.offset == 0;
        let kind = match files::native_type(&piece.name) {
            Some((kind, _)) => kind,
            None => return Err(FileRefused::Unsupported.into()),
        };
        if first {
            self.declare(&piece, kind)?;
            takes(kind)?;
        }
        let mut kept = self.kept.lock();
        if kept.closed {
            return Err(PutRefused::Call("the connection is closing"));
        }
        let put = kept.add(piece, kind);
        if put.is_err() {
            kept.drop_open();
        }
        kept.touched = (!kept.files.is_empty()).then(Instant::now);
        put
    }

    /// Whether a file of this kind and size fits the message, with what it has already.
    fn declare(&self, piece: &Piece, kind: FileKind) -> Result<(), FileRefused> {
        let kept = self.kept.lock();
        let waiting = kept
            .files
            .iter()
            .filter(|f| kept.is_for(piece) && f.is_whole() && f.id != piece.upload_id)
            .map(|f| (f.kind, f.size));
        let all: Vec<_> = waiting.chain([(kind, piece.size)]).collect();
        files::limits().refuse_declared(&all)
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
        self.kept.lock().touched.map(|at| at + self.idle)
    }

    /// Drops what waited too long.
    pub fn drop_idle(&self) {
        let mut kept = self.kept.lock();
        if kept.touched.is_some_and(|at| at.elapsed() >= self.idle) {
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

    fn add(&mut self, piece: Piece, kind: FileKind) -> Result<Put, PutRefused> {
        let out_of_order = PutRefused::Call("the parts of the file do not follow each other");
        if piece.offset == 0 {
            if !self.is_for(&piece) {
                self.clear();
                self.of = (piece.chat_id, piece.message_id);
            }
            self.drop_open();
            self.files.retain(|f| f.id != piece.upload_id);
            self.files.push(Upload {
                id: piece.upload_id,
                kind,
                size: piece.size,
                file: NewFile {
                    name: piece.name,
                    bytes: Vec::new(),
                },
            });
        } else if !self.is_for(&piece) {
            return Err(out_of_order);
        } else {
            let open = self.files.last().filter(|f| !f.is_whole());
            let follows = open.is_some_and(|f| {
                f.id == piece.upload_id
                    && f.size == piece.size
                    && f.file.name == piece.name
                    && f.file.bytes.len() as u64 == piece.offset
            });
            if !follows {
                return Err(out_of_order);
            }
        }
        let Some(open) = self.files.last_mut() else {
            return Err(out_of_order);
        };
        let left = open.size - open.file.bytes.len() as u64;
        let came = piece.bytes.len();
        if came > PIECE_BYTES || came as u64 > left || (came == 0 && left > 0) {
            // whatever it said, the file is not this
            self.files.pop();
            return Err(PutRefused::Call("a part of the file has a wrong size"));
        }
        // grown as it comes: a size that is only claimed reserves nothing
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

    fn piece(id: &str, size: u64, offset: u64, bytes: &[u8]) -> Piece {
        Piece {
            chat_id: "chat".into(),
            message_id: "message".into(),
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
        store.take("chat", "message", &ids)
    }

    fn out_of_order(result: Result<Put, PutRefused>) {
        assert!(
            matches!(result, Err(PutRefused::Call(why)) if why.contains("do not follow")),
            "{result:?}"
        );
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
        let other = store.take("chat", "another", &["a".into()]);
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
                message_id: "another".into(),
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
            message_id: "next".into(),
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
            kept.of = ("chat".into(), "message".into());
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
        let store = Uploads::new(Duration::from_secs(3600));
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

        let store = Uploads::new(Duration::ZERO);
        whole(&store, "a");
        store.drop_idle();
        assert_eq!((store.held_bytes(), store.idle_at()), (0, None));
        assert!(take(&store, &["a"]).is_none());
    }
}
