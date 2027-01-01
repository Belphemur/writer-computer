//! The pictures and PDFs people send in a chat's room, until they are one message for the agent (ADR
//! 2026-12-31 "take images in a server's chats", section 5): which belong together, what waits behind
//! them, when one is fetched, and how one is fetched. [`Incoming`] is pure: [`Incoming::due`] says what
//! is to be done next and the engine does it. Types, limits and the sentences of a refusal are
//! `agent::files`'s. No name is known here, and nothing of a file but its kind and size may be logged.

use super::agent::AgentPort;
use super::transport::{
    FetchFailed, GatewayTransport, MessageEvent, RoomFile, TransportErrorKind, FILES_KEPT,
};
use crate::agent::files::{self, FileKind, FileRefused, NewFile};
use crate::features::scope::CancelToken;
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Several pictures come as an event each: how long the next one is waited for.
pub(crate) const QUIET_MS: u64 = 2_000;
/// What one file may take to come, every attempt included.
pub(crate) const FETCH_TIME: Duration = Duration::from_secs(60);
/// The part of its time a file waits for the next attempt after a failed one: 2 seconds.
const PAUSE_PART: u32 = 30;
/// How many files the server fetches at a time. A chat fetches one.
const FETCHES: usize = 2;

/// Files that go to the agent as one message, with what was said about them.
pub(crate) struct Batch {
    id: u64,
    /// The event that began it: who sent it, where and when, and what the message is known by.
    pub first: MessageEvent,
    words: Vec<String>,
    files: Vec<RoomFile>,
    got: Vec<NewFile>,
    step: Step,
}

enum Step {
    /// More may come until then.
    Open {
        until: u64,
    },
    Checking,
    /// It may go: the next file is fetched when there is a place for it.
    Passed,
    /// The guard is only held: its end is what stops the fetch.
    Fetching(#[allow(dead_code)] Cancel),
}

/// Stops the fetch it belongs to when it goes: a batch that is dropped fetches nothing any more.
struct Cancel(CancelToken);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

impl Batch {
    fn new(id: u64, first: MessageEvent, until: u64) -> Self {
        Self {
            id,
            first,
            words: Vec::new(),
            files: Vec::new(),
            got: Vec::new(),
            step: Step::Open { until },
        }
    }

    fn say(&mut self, words: &str) {
        if !words.trim().is_empty() {
            self.words.push(words.to_string());
        }
    }

    /// One file more than a message may have is kept: that one says it is too many.
    fn add(&mut self, file: RoomFile) {
        if self.files.len() <= files::limits().max_files {
            self.files.push(file);
        }
    }

    /// What the agent gets.
    pub fn into_message(self) -> (MessageEvent, String, Vec<NewFile>) {
        (self.first, self.words.join("\n\n"), self.got)
    }
}

enum Entry {
    Files(Batch),
    /// A text for the agent that came while files were on their way.
    Text(MessageEvent),
}

/// What is to be done next for a chat.
pub(crate) enum Due {
    /// Send a text that waited.
    Text(MessageEvent),
    /// No more files come: may these be fetched? [`Incoming::pass`] or [`Incoming::refuse`].
    Check {
        batch: u64,
        first: MessageEvent,
        files: Vec<RoomFile>,
    },
    Fetch(Fetch),
    /// Everything is here.
    Send(Batch),
}

/// One file to fetch. The answer goes to [`Incoming::fetched`] or [`Incoming::refuse`].
pub(crate) struct Fetch {
    pub batch: u64,
    pub file: RoomFile,
    /// The most bytes it may have.
    pub limit: u64,
    /// Its place in the message, from 1.
    pub number: usize,
    /// What the whole message holds: a model that does not read one of them gets none.
    pub kinds: Vec<FileKind>,
    pub cancel: CancelToken,
}

/// A batch that does not go: whom to tell, and which of its files it was.
pub(crate) struct Refused {
    pub room_id: String,
    /// The file that was being fetched, and its place, from 1.
    pub kind: FileKind,
    pub number: usize,
    pub files: usize,
}

/// The files on their way to the chats, by chat.
pub(crate) struct Incoming {
    queues: BTreeMap<String, VecDeque<Entry>>,
    /// The last files of each chat: a reply to one of them brings it along.
    seen: BTreeMap<String, VecDeque<RoomFile>>,
    next: u64,
    pub fetch_time: Duration,
}

impl Default for Incoming {
    fn default() -> Self {
        Self {
            queues: BTreeMap::new(),
            seen: BTreeMap::new(),
            next: 0,
            fetch_time: FETCH_TIME,
        }
    }
}

impl Incoming {
    /// `file` came, with the caption `m.body`.
    pub fn add_file(&mut self, chat_id: &str, m: MessageEvent, file: RoomFile, now: u64) {
        let seen = self.seen.entry(chat_id.to_string()).or_default();
        if seen.len() == FILES_KEPT {
            seen.pop_front();
        }
        seen.push_back(file.clone());
        let until = now.saturating_add(QUIET_MS);
        if let Some(batch) = self.open_batch(chat_id, &m) {
            batch.say(&m.body);
            batch.add(file);
            batch.step = Step::Open { until };
            return;
        }
        self.begin(chat_id, m, file, until);
    }

    /// A text for the agent: it joins the files its sender has just sent, and they go; or it takes the
    /// file along that it is a reply to; or it waits for its turn. Given back when nothing is before
    /// it: it goes as it is.
    pub fn add_text(&mut self, chat_id: &str, m: MessageEvent, now: u64) -> Option<MessageEvent> {
        let named = m.reply_to.as_ref().and_then(|at| {
            let seen = self.seen.get(chat_id)?;
            seen.iter().find(|f| f.event_id == *at).cloned()
        });
        if let Some(batch) = self.open_batch(chat_id, &m) {
            batch.say(&m.body);
            if let Some(file) = named.filter(|f| !batch.files.contains(f)) {
                batch.add(file);
            }
            batch.step = Step::Open { until: now };
            return None;
        }
        if let Some(file) = named {
            self.begin(chat_id, m, file, now);
            return None;
        }
        match self.queues.get_mut(chat_id) {
            Some(queue) => {
                queue.push_back(Entry::Text(m));
                None
            }
            None => Some(m),
        }
    }

    fn begin(&mut self, chat_id: &str, first: MessageEvent, file: RoomFile, until: u64) {
        self.next += 1;
        let words = first.body.clone();
        let mut batch = Batch::new(self.next, first, until);
        batch.say(&words);
        batch.add(file);
        let queue = self.queues.entry(chat_id.to_string()).or_default();
        queue.push_back(Entry::Files(batch));
    }

    /// The files that `m` still belongs to: the last ones of this sender, with nothing after them.
    fn open_batch(&mut self, chat_id: &str, m: &MessageEvent) -> Option<&mut Batch> {
        match self.queues.get_mut(chat_id)?.back_mut()? {
            Entry::Files(batch)
                if matches!(batch.step, Step::Open { .. })
                    && batch.first.sender == m.sender
                    && batch.first.room_id == m.room_id =>
            {
                Some(batch)
            }
            _ => None,
        }
    }

    /// The next thing to do, oldest first where files wait for a free place.
    pub fn due(&mut self, now: u64) -> Option<(String, Due)> {
        let mut fetching = 0;
        let mut next: Option<(u64, String)> = None;
        let mut ready: Option<String> = None;
        for (chat_id, queue) in &mut self.queues {
            match queue.front_mut() {
                Some(Entry::Files(batch)) => match &batch.step {
                    Step::Open { until } if now >= *until => {
                        batch.step = Step::Checking;
                        let due = Due::Check {
                            batch: batch.id,
                            first: batch.first.clone(),
                            files: batch.files.clone(),
                        };
                        return Some((chat_id.clone(), due));
                    }
                    Step::Open { .. } | Step::Checking => {}
                    Step::Fetching(_) => fetching += 1,
                    Step::Passed if batch.got.len() == batch.files.len() => {
                        ready = Some(chat_id.clone());
                        break;
                    }
                    Step::Passed => {
                        if next.as_ref().is_none_or(|(id, _)| batch.id < *id) {
                            next = Some((batch.id, chat_id.clone()));
                        }
                    }
                },
                _ => {
                    ready = Some(chat_id.clone());
                    break;
                }
            }
        }
        if let Some(chat_id) = ready {
            let due = match self.take_front(&chat_id)? {
                Entry::Files(batch) => Due::Send(batch),
                Entry::Text(m) => Due::Text(m),
            };
            return Some((chat_id, due));
        }
        let (_, chat_id) = next.filter(|_| fetching < FETCHES)?;
        let Some(Entry::Files(batch)) = self.queues.get_mut(&chat_id)?.front_mut() else {
            return None;
        };
        let cancel = CancelToken::default();
        batch.step = Step::Fetching(Cancel(cancel.clone()));
        let file = batch.files[batch.got.len()].clone();
        let fetch = Fetch {
            batch: batch.id,
            limit: files::limits().file_max_bytes(file.kind),
            file,
            number: batch.got.len() + 1,
            kinds: batch.files.iter().map(|f| f.kind).collect(),
            cancel,
        };
        Some((chat_id, Due::Fetch(fetch)))
    }

    fn take_front(&mut self, chat_id: &str) -> Option<Entry> {
        let queue = self.queues.get_mut(chat_id)?;
        let entry = queue.pop_front();
        if queue.is_empty() {
            self.queues.remove(chat_id);
        }
        entry
    }

    /// The batch that is next for `chat_id`, when it is this one: a chat that was stopped meanwhile
    /// has it no more.
    fn front(&mut self, chat_id: &str, batch: u64) -> Option<&mut Batch> {
        match self.queues.get_mut(chat_id)?.front_mut()? {
            Entry::Files(b) if b.id == batch => Some(b),
            _ => None,
        }
    }

    /// The files of `batch` may be fetched.
    pub fn pass(&mut self, chat_id: &str, batch: u64) {
        if let Some(b) = self.front(chat_id, batch) {
            b.step = Step::Passed;
        }
    }

    /// A file of `batch` is here. The sizes were a claim until now: a refusal when what has come is
    /// more than a message may hold.
    pub fn fetched(&mut self, chat_id: &str, batch: u64, file: NewFile) -> Result<(), FileRefused> {
        let Some(b) = self.front(chat_id, batch) else {
            return Ok(());
        };
        b.got.push(file);
        let sizes: Vec<(FileKind, u64)> = b
            .files
            .iter()
            .zip(&b.got)
            .map(|(f, got)| (f.kind, got.bytes.len() as u64))
            .collect();
        files::limits().refuse_declared(&sizes)?;
        b.step = Step::Passed;
        Ok(())
    }

    /// `batch` does not go, nor what was said with it. `None`: it is gone already, and nobody is told.
    pub fn refuse(&mut self, chat_id: &str, batch: u64) -> Option<Refused> {
        let b = self.front(chat_id, batch)?;
        let at = b.got.len().min(b.files.len() - 1);
        let refused = Refused {
            room_id: b.first.room_id.clone(),
            kind: b.files[at].kind,
            number: at + 1,
            files: b.files.len(),
        };
        self.take_front(chat_id);
        Some(refused)
    }

    /// Nothing that waits for this chat goes any more; whether there was something.
    pub fn drop_chat(&mut self, chat_id: &str) -> bool {
        self.queues.remove(chat_id).is_some()
    }

    /// [`Self::drop_chat`] for a chat that has no room any more.
    pub fn forget(&mut self, chat_id: &str) {
        self.drop_chat(chat_id);
        self.seen.remove(chat_id);
    }

    pub fn is_empty(&self) -> bool {
        self.queues.is_empty()
    }
}

/// The id of the message that the event `event_id` of `room_id` begins: a UUID, the same each time, so
/// an event that is delivered twice is one message (`HostChats::send`).
pub(crate) fn message_id(room_id: &str, event_id: &str) -> String {
    if event_id.is_empty() {
        return uuid::Uuid::new_v4().to_string();
    }
    let hash = crate::hash::sha256_hex(format!("{room_id}\n{event_id}").as_bytes());
    let half = u128::from_str_radix(&hash[..32], 16).expect("a hash is hexadecimal");
    uuid::Builder::from_random_bytes(half.to_be_bytes())
        .into_uuid()
        .to_string()
}

// ------------------------------------------------------------------------------- fetching one

/// Why a file is not here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotFetched {
    Refused(FileRefused),
    /// It did not come.
    Failed(TransportErrorKind),
}

/// Fetch one file. Blocking, for as long as `within`: never under the engine's lock.
pub(crate) fn fetch(
    transport: &dyn GatewayTransport,
    agent: &Arc<dyn AgentPort>,
    chat_id: &str,
    fetch: &Fetch,
    name: String,
    within: Duration,
    cancel: &CancelToken,
) -> Result<NewFile, NotFetched> {
    agent
        .takes_files(chat_id, &fetch.kinds)
        .map_err(NotFetched::Refused)?;
    let (kind, limit) = (fetch.file.kind, fetch.limit);
    let too_large = || NotFetched::Refused(FileRefused::TooLarge { kind, limit });
    let end = Instant::now() + within;
    let pause = within / PAUSE_PART;
    let left = || end.saturating_duration_since(Instant::now());
    let bytes = loop {
        match transport.fetch_file(&fetch.file, limit, left(), cancel) {
            Ok(bytes) => break bytes,
            Err(FetchFailed::TooLarge) => return Err(too_large()),
            Err(FetchFailed::Failed(e)) => {
                let may_pass = matches!(
                    e.kind,
                    TransportErrorKind::Network | TransportErrorKind::RateLimited
                );
                if !may_pass || left() <= pause || !cancel.sleep(pause) {
                    return Err(NotFetched::Failed(e.kind));
                }
            }
        }
    };
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    let file = NewFile { name, bytes };
    files::kinds_of_new(std::slice::from_ref(&file)).map_err(NotFetched::Refused)?;
    Ok(file)
}

// ------------------------------------------------------------------------------- what the room reads

/// A refusal as the room reads it: the sentence of every chat, with what helps in a room. A failure of
/// the disk has a path in its own words, so it has a line of its own.
pub(crate) fn refusal(why: &FileRefused) -> String {
    match why {
        FileRefused::CannotRead { .. } => {
            format!("{why}. Choose another with !model, then send it again.")
        }
        FileRefused::Missing { .. } | FileRefused::Io(_) => {
            "The file could not be saved on the server. Send it again.".to_string()
        }
        _ => format!("{why}."),
    }
}

/// The line for a file that did not come.
pub(crate) fn not_fetched(why: &NotFetched, kind: FileKind) -> String {
    match (why, kind) {
        (NotFetched::Refused(why), _) => refusal(why),
        (NotFetched::Failed(_), FileKind::Image) => {
            "Could not get that picture. Send it again.".to_string()
        }
        (NotFetched::Failed(_), FileKind::Document) => {
            "Could not get that PDF. Send it again.".to_string()
        }
    }
}

/// `line` about the file `number` of `files`: of several none is sent, and the line says so.
pub(crate) fn about_one_of(line: &str, number: usize, files: usize) -> String {
    if files < 2 {
        line.to_string()
    } else {
        format!("File {number} of {files}: {line} None of them was sent.")
    }
}

#[cfg(test)]
#[path = "incoming_tests.rs"]
mod tests;
