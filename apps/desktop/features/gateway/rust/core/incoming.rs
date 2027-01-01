//! The pictures and PDFs people send in a chat's room, until they are one message for the agent (ADR
//! 2026-12-31 "take images in a server's chats", section 5): which belong together, what waits behind
//! them, when one is fetched, and how one is fetched. [`Incoming`] is pure: [`Incoming::due`] says what
//! is to be done next and the engine does it. Types, limits and the sentences of a refusal are
//! `agent::files`'s. No name is known here, and nothing of a file but its kind and size may be logged.

use super::agent::AgentPort;
use super::transport::{
    EventId, FetchFailed, FileHandle, GatewayTransport, MessageEvent, RoomFile, TransportErrorKind,
};
use crate::agent::events::ContextRef;
use crate::agent::files::{self, FileKind, FileRefused, NewFile};
use crate::features::scope::CancelToken;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Several pictures come as an event each: how long the next one is waited for.
pub(crate) const QUIET_MS: u64 = 2_000;
/// However they come, pictures sent later than this after the first one are another message.
const OPEN_MAX_MS: u64 = 20_000;
/// What one file may take to come, every attempt included.
pub(crate) const FETCH_TIME: Duration = Duration::from_secs(60);
/// All files of one message may take this many times the time of one: it holds one of the
/// [`AT_ONCE`] places meanwhile.
const MESSAGE_PART: u32 = 2;
/// The part of its time a file waits for the next attempt after a failed one: 2 seconds.
const PAUSE_PART: u32 = 30;
/// How many files the server fetches at a time, and how many messages with files it gives to their
/// agents (each picture is decoded for that). A chat does one of the two.
const AT_ONCE: usize = 2;
/// How many messages may wait in a chat. The limit of a user's minute comes first; this is for who
/// keeps to it while nothing moves.
pub(crate) const QUEUE_MAX: usize = 20;
/// How many files of a chat a reply can name, the newest ones.
pub(crate) const FILES_KEPT: usize = 100;

/// Files that go to the agent as one message, with what was said about them.
struct Batch {
    /// Its place among all, oldest first.
    id: u64,
    /// What is under way for it. An answer for another job is late: what it was for is over.
    job: u64,
    /// The event that began it: who sent it, where and when, and what the message is known by.
    first: MessageEvent,
    /// The devices its events came from.
    devices: BTreeSet<String>,
    words: Vec<(EventId, String)>,
    files: Vec<Item>,
    /// When the newest event of it was sent.
    last_at: u64,
    /// When its first event came.
    came: u64,
    /// How long its files have taken until now.
    spent: Duration,
    step: Step,
}

struct Item {
    file: RoomFile,
    got: Option<Got>,
}

enum Got {
    New(NewFile),
    /// It was sent to the agent before: it is in the vault.
    Saved(ContextRef),
}

enum Step {
    /// More may come. At this time none came for a while.
    Open {
        until: u64,
    },
    /// Nothing is added any more.
    Closed,
    Checking,
    /// It may go: the next file is fetched when there is a place for it.
    Passed,
    /// The guard is only held: its end is what stops the fetch.
    Fetching {
        since: u64,
        #[allow(dead_code)]
        guard: Cancel,
    },
    /// Everything is here, and its turn to be sent is queued ([`Incoming::take_message`]).
    Queued,
    /// The agent is given it. It keeps its place until that is over, as what came after it waits.
    Sending {
        /// The events of the files the agent did not have, in order.
        new: Vec<EventId>,
        #[allow(dead_code)]
        guard: Cancel,
        /// The chat was stopped meanwhile: what the agent makes of it is stopped too.
        stopped: bool,
    },
}

/// Stops the work it belongs to when it goes: a batch that is dropped fetches nothing any more.
struct Cancel(CancelToken);

impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// When `m` was sent. A time ahead of `now` is `now`: a wrong clock keeps nothing open.
fn sent_at(m: &MessageEvent, now: u64) -> u64 {
    m.sent_at.unwrap_or(now).min(now)
}

impl Batch {
    /// Does `m` still belong to it? By when both were sent: after an outage they all come at once.
    fn takes(&self, m: &MessageEvent, now: u64) -> bool {
        let at = sent_at(m, now);
        matches!(self.step, Step::Open { .. })
            && self.first.sender == m.sender
            && self.first.room_id == m.room_id
            && at.abs_diff(self.last_at) <= QUIET_MS
            && at.abs_diff(sent_at(&self.first, self.came)) <= OPEN_MAX_MS
    }

    /// What `m` says is said with the files. Past the most files a message may have it is refused
    /// whole: no more is kept of it.
    fn join(&mut self, m: &MessageEvent, now: u64) {
        self.last_at = self.last_at.max(sent_at(m, now));
        self.devices.extend(m.sender_device.clone());
        if !m.body.trim().is_empty() && self.files.len() <= files::limits().max_files {
            self.words.push((m.event_id.clone(), m.body.clone()));
        }
    }

    /// One file more than a message may have is kept: that one says it is too many.
    fn add(&mut self, file: RoomFile) {
        let named = self.files.iter().any(|f| f.file.event_id == file.event_id);
        if !named && self.files.len() <= files::limits().max_files {
            self.files.push(Item { file, got: None });
        }
    }

    /// The file that is fetched next, by its place from 0.
    fn next_file(&self) -> Option<usize> {
        self.files.iter().position(|f| f.got.is_none())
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
        job: u64,
        first: MessageEvent,
        files: Vec<RoomFile>,
    },
    Fetch(Fetch),
    /// Everything is here: [`Incoming::take_message`] when its turn comes.
    Send {
        job: u64,
    },
}

/// One file to fetch. The answer goes to [`Incoming::fetched`] or [`Incoming::refuse`].
pub(crate) struct Fetch {
    pub job: u64,
    pub file: RoomFile,
    /// The most bytes it may have.
    pub limit: u64,
    /// How long it may take.
    pub within: Duration,
    /// Its place in the message, from 1.
    pub number: usize,
    /// What the whole message holds: a model that does not read one of them gets none.
    pub kinds: Vec<FileKind>,
    pub cancel: CancelToken,
}

/// What the agent gets, and who said it. The answer goes to [`Incoming::sent`].
pub(crate) struct Message {
    pub first: MessageEvent,
    pub devices: BTreeSet<String>,
    pub text: String,
    /// The files it has already, in the vault.
    pub context: Vec<ContextRef>,
    pub files: Vec<NewFile>,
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

/// A file a reply can name.
struct Seen {
    file: RoomFile,
    /// Where it is in the vault, once it was sent to the agent.
    saved: Option<ContextRef>,
}

/// The files on their way to the chats, by chat.
pub(crate) struct Incoming {
    queues: BTreeMap<String, VecDeque<Entry>>,
    /// The last files of each chat: a reply to one of them brings it along. The one place that keeps
    /// the way to a file ([`FileHandle`]), apart from what is on its way.
    seen: BTreeMap<String, VecDeque<Seen>>,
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
    /// Does `m` belong to files that are not complete yet? It is then no message of its own.
    pub fn joins(&self, chat_id: &str, m: &MessageEvent, now: u64) -> bool {
        let last = self.queues.get(chat_id).and_then(VecDeque::back);
        matches!(last, Some(Entry::Files(batch)) if batch.takes(m, now))
    }

    /// May no other message wait in this chat?
    pub fn is_full(&self, chat_id: &str) -> bool {
        self.queues
            .get(chat_id)
            .is_some_and(|queue| queue.len() >= QUEUE_MAX)
    }

    /// `file` came, with the caption `m.body`.
    pub fn add_file(&mut self, chat_id: &str, m: MessageEvent, file: RoomFile, now: u64) {
        let seen = self.seen.entry(chat_id.to_string()).or_default();
        if seen.len() == FILES_KEPT {
            seen.pop_front();
        }
        seen.push_back(Seen {
            file: file.clone(),
            saved: None,
        });
        let batch = self.batch_for(chat_id, &m, now);
        batch.join(&m, now);
        batch.add(file);
        let until = now.saturating_add(QUIET_MS);
        batch.step = Step::Open {
            until: until.min(batch.came.saturating_add(OPEN_MAX_MS)),
        };
    }

    /// A text for the agent: it joins the files its sender has just sent, and they go; or it takes the
    /// file along that it is a reply to; or it waits for its turn. Given back when nothing is before
    /// it: it goes as it is.
    pub fn add_text(&mut self, chat_id: &str, m: MessageEvent, now: u64) -> Option<MessageEvent> {
        let named = m.reply_to.as_ref().and_then(|at| {
            let seen = self.seen.get(chat_id)?;
            let found = seen.iter().find(|s| s.file.event_id == *at)?;
            Some(found.file.clone())
        });
        if named.is_some() || self.joins(chat_id, &m, now) {
            let batch = self.batch_for(chat_id, &m, now);
            batch.join(&m, now);
            if let Some(file) = named {
                batch.add(file);
            }
            batch.step = Step::Closed;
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

    /// The files `m` belongs to, or new ones that it begins.
    fn batch_for(&mut self, chat_id: &str, m: &MessageEvent, now: u64) -> &mut Batch {
        if !self.joins(chat_id, m, now) {
            self.next += 1;
            let batch = Batch {
                id: self.next,
                job: self.next,
                first: m.clone(),
                devices: BTreeSet::new(),
                words: Vec::new(),
                files: Vec::new(),
                last_at: sent_at(m, now),
                came: now,
                spent: Duration::ZERO,
                step: Step::Closed,
            };
            let queue = self.queues.entry(chat_id.to_string()).or_default();
            queue.push_back(Entry::Files(batch));
        }
        match self.queues.get_mut(chat_id).and_then(VecDeque::back_mut) {
            Some(Entry::Files(batch)) => batch,
            _ => unreachable!("files are the last entry here"),
        }
    }

    /// The next thing to do, oldest first where files wait for a free place.
    pub fn due(&mut self, now: u64) -> Option<(String, Due)> {
        let (mut fetching, mut sending) = (0, 0);
        let (mut to_fetch, mut to_send) = (None, None);
        let mut text = None;
        let older = |best: &Option<(u64, String)>, id: u64| {
            best.as_ref().is_none_or(|(oldest, _)| id < *oldest)
        };
        for (chat_id, queue) in &mut self.queues {
            let Some(Entry::Files(batch)) = queue.front_mut() else {
                text = Some(chat_id.clone());
                break;
            };
            match &batch.step {
                Step::Open { until } if now < *until => {}
                Step::Open { .. } | Step::Closed => {
                    batch.step = Step::Checking;
                    self.next += 1;
                    batch.job = self.next;
                    let due = Due::Check {
                        job: batch.job,
                        first: batch.first.clone(),
                        files: batch.files.iter().map(|f| f.file.clone()).collect(),
                    };
                    return Some((chat_id.clone(), due));
                }
                Step::Checking => {}
                Step::Fetching { .. } => fetching += 1,
                Step::Queued | Step::Sending { .. } => sending += 1,
                Step::Passed => {
                    // what the agent had before is not fetched, nor saved, again
                    for item in batch.files.iter_mut().filter(|f| f.got.is_none()) {
                        let mut seen = self.seen.get(chat_id).into_iter().flatten();
                        let known = seen.find(|s| s.file.event_id == item.file.event_id);
                        item.got = known.and_then(|s| s.saved.clone()).map(Got::Saved);
                    }
                    let next = match batch.next_file() {
                        Some(_) => &mut to_fetch,
                        None => &mut to_send,
                    };
                    if older(next, batch.id) {
                        *next = Some((batch.id, chat_id.clone()));
                    }
                }
            }
        }
        if let Some(chat_id) = text {
            return match self.take_front(&chat_id)? {
                Entry::Text(m) => Some((chat_id, Due::Text(m))),
                Entry::Files(_) => None,
            };
        }
        let send = to_send.filter(|_| sending < AT_ONCE);
        let (_, chat_id) = send.or(to_fetch.filter(|_| fetching < AT_ONCE))?;
        let Some(Entry::Files(batch)) = self.queues.get_mut(&chat_id)?.front_mut() else {
            return None;
        };
        self.next += 1;
        batch.job = self.next;
        let Some(at) = batch.next_file() else {
            batch.step = Step::Queued;
            return Some((chat_id, Due::Send { job: batch.job }));
        };
        let cancel = CancelToken::default();
        batch.step = Step::Fetching {
            since: now,
            guard: Cancel(cancel.clone()),
        };
        let file = batch.files[at].file.clone();
        let left = (self.fetch_time * MESSAGE_PART).saturating_sub(batch.spent);
        let fetch = Fetch {
            job: batch.job,
            limit: files::limits().file_max_bytes(file.kind),
            within: self.fetch_time.min(left),
            file,
            number: at + 1,
            kinds: batch.files.iter().map(|f| f.file.kind).collect(),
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

    /// The batch that is next for `chat_id`, when `job` is what is under way for it: a chat that was
    /// stopped meanwhile has it no more.
    fn front(&mut self, chat_id: &str, job: u64) -> Option<&mut Batch> {
        match self.queues.get_mut(chat_id)?.front_mut()? {
            Entry::Files(b) if b.job == job => Some(b),
            _ => None,
        }
    }

    /// The files may be fetched.
    pub fn pass(&mut self, chat_id: &str, job: u64) {
        if let Some(b) = self.front(chat_id, job) {
            b.step = Step::Passed;
        }
    }

    /// A file is here. The sizes were a claim until now: a refusal when what has come is more than a
    /// message may hold.
    pub fn fetched(
        &mut self,
        chat_id: &str,
        job: u64,
        file: NewFile,
        now: u64,
    ) -> Result<(), FileRefused> {
        let Some(b) = self.front(chat_id, job) else {
            return Ok(());
        };
        if let Step::Fetching { since, .. } = &b.step {
            b.spent += Duration::from_millis(now.saturating_sub(*since));
        }
        if let Some(at) = b.next_file() {
            b.files[at].got = Some(Got::New(file));
        }
        let sizes: Vec<(FileKind, u64)> = b
            .files
            .iter()
            .filter_map(|f| match &f.got {
                Some(Got::New(new)) => Some((f.file.kind, new.bytes.len() as u64)),
                _ => None,
            })
            .collect();
        files::limits().refuse_declared(&sizes)?;
        b.step = Step::Passed;
        Ok(())
    }

    /// It does not go, nor what was said with it. `None`: it is gone already, and nobody is told.
    pub fn refuse(&mut self, chat_id: &str, job: u64) -> Option<Refused> {
        let b = self.front(chat_id, job)?;
        let files = b.files.len();
        let at = b.next_file().unwrap_or(files.saturating_sub(1));
        let refused = Refused {
            room_id: b.first.room_id.clone(),
            kind: b.files.get(at).map_or(FileKind::Image, |f| f.file.kind),
            number: at + 1,
            files,
        };
        self.take_front(chat_id);
        Some(refused)
    }

    /// Its turn came: the agent is given it now. What waits behind it goes on waiting until
    /// [`Self::sent`]. `None`: it was dropped meanwhile.
    pub fn take_message(&mut self, chat_id: &str, job: u64) -> Option<Message> {
        let b = self.front(chat_id, job)?;
        let cancel = CancelToken::default();
        let (mut new, mut context, mut files) = (Vec::new(), Vec::new(), Vec::new());
        for item in &mut b.files {
            match item.got.take() {
                Some(Got::New(file)) => {
                    new.push(item.file.event_id.clone());
                    files.push(file);
                }
                Some(Got::Saved(at)) => context.push(at),
                None => {}
            }
        }
        b.step = Step::Sending {
            new,
            guard: Cancel(cancel.clone()),
            stopped: false,
        };
        let words: Vec<&str> = b.words.iter().map(|(_, words)| words.as_str()).collect();
        Some(Message {
            first: b.first.clone(),
            devices: b.devices.clone(),
            text: words.join("\n\n"),
            context,
            files,
            cancel,
        })
    }

    /// The agent was given it, or did not take it (`saved` is empty): the next one may go. `saved`:
    /// where its new files are in the vault, in order. Whether the chat still wants what the agent
    /// makes of it: not when it was stopped, or ended, meanwhile.
    pub fn sent(&mut self, chat_id: &str, job: u64, saved: Vec<ContextRef>) -> bool {
        if self.front(chat_id, job).is_none() {
            return false;
        }
        let Some(Entry::Files(Batch {
            step: Step::Sending { new, stopped, .. },
            ..
        })) = self.take_front(chat_id)
        else {
            return false;
        };
        for (event_id, at) in new.iter().zip(saved) {
            let mut seen = self.seen.get_mut(chat_id).into_iter().flatten();
            if let Some(seen) = seen.find(|s| s.file.event_id == *event_id) {
                seen.saved = Some(at);
                // nothing is fetched from there any more
                seen.file.handle = FileHandle::default();
            }
        }
        !stopped
    }

    /// Its sender deleted the event `event_id`: it does not go, unless the agent has it already.
    /// Whether it was known here.
    pub fn removed(&mut self, room_id: &str, event_id: &str) -> bool {
        let mut known = false;
        let mut is_it = |room: &str, event: &str| {
            let hit = room == room_id && event == event_id;
            known |= hit;
            hit
        };
        for seen in self.seen.values_mut() {
            seen.retain(|s| !is_it(&s.file.room_id, &s.file.event_id));
        }
        for queue in self.queues.values_mut() {
            queue.retain_mut(|entry| match entry {
                Entry::Text(m) => !is_it(&m.room_id, &m.event_id),
                Entry::Files(b) if matches!(b.step, Step::Sending { .. }) => true,
                Entry::Files(b) => {
                    let room = b.first.room_id.clone();
                    b.words.retain(|(event, _)| !is_it(&room, event));
                    let fetched = b.next_file().map(|at| b.files[at].file.event_id.clone());
                    b.files
                        .retain(|f| !is_it(&f.file.room_id, &f.file.event_id));
                    if matches!(b.step, Step::Fetching { .. })
                        && fetched.as_deref() == Some(event_id)
                    {
                        // the next one, if there is one; what was fetched is stopped
                        b.step = Step::Passed;
                        b.job = 0;
                    }
                    !b.files.is_empty() || !b.words.is_empty()
                }
            });
        }
        self.queues.retain(|_, queue| !queue.is_empty());
        known
    }

    /// Nothing that waits for this chat goes any more; whether there was something. What the agent is
    /// being given cannot be taken back: it is stopped once the agent has it ([`Self::sent`]).
    pub fn drop_chat(&mut self, chat_id: &str) -> bool {
        let Some(queue) = self.queues.get_mut(chat_id) else {
            return false;
        };
        if let Some(Entry::Files(Batch {
            step: Step::Sending { guard, stopped, .. },
            ..
        })) = queue.front_mut()
        {
            guard.0.cancel();
            *stopped = true;
            queue.truncate(1);
        } else {
            self.queues.remove(chat_id);
        }
        true
    }

    /// [`Self::drop_chat`] for a chat that has no room any more.
    pub fn forget(&mut self, chat_id: &str) {
        self.queues.remove(chat_id);
        self.seen.remove(chat_id);
    }

    /// The chat is in this room now: what was sent in another one is replied to no more.
    pub fn moved(&mut self, chat_id: &str, room_id: &str) {
        if let Some(seen) = self.seen.get_mut(chat_id) {
            seen.retain(|s| s.file.room_id == room_id);
        }
    }

    /// The bot is another device, or another user: the ways to the files it was sent go with the login
    /// they came to. What is in the vault stays known.
    pub fn forget_ways(&mut self) {
        for seen in self.seen.values_mut() {
            seen.retain(|s| s.saved.is_some());
        }
    }

    pub fn is_empty(&self) -> bool {
        self.queues.is_empty()
    }

    /// The events a reply can name, and whether the way to their file is kept.
    #[cfg(test)]
    pub fn kept(&self, chat_id: &str) -> Vec<(EventId, bool)> {
        let seen = self.seen.get(chat_id).into_iter().flatten();
        seen.map(|s| (s.file.event_id.clone(), s.saved.is_none()))
            .collect()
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

/// Fetch one file. Blocking, for as long as it may take: never under the engine's lock.
pub(crate) fn fetch(
    transport: &dyn GatewayTransport,
    agent: &Arc<dyn AgentPort>,
    chat_id: &str,
    fetch: &Fetch,
    name: String,
    cancel: &CancelToken,
) -> Result<NewFile, NotFetched> {
    agent
        .takes_files(chat_id, &fetch.kinds)
        .map_err(NotFetched::Refused)?;
    let (kind, limit) = (fetch.file.kind, fetch.limit);
    let too_large = || NotFetched::Refused(FileRefused::TooLarge { kind, limit });
    let end = Instant::now() + fetch.within;
    let pause = fetch.within / PAUSE_PART;
    let left = || end.saturating_duration_since(Instant::now());
    let bytes = loop {
        if left().is_zero() {
            return Err(NotFetched::Failed(TransportErrorKind::Network));
        }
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

/// A refusal as the room reads it: the sentence of every chat, with what helps in a room. The ones with
/// a path in their own words have a line of their own.
pub(crate) fn refusal(why: &FileRefused) -> String {
    match why {
        FileRefused::CannotRead { .. } => {
            format!("{why}. Choose another with !model, then send it again.")
        }
        FileRefused::Missing { .. } => {
            "That file is no longer in the vault. Send it again.".to_string()
        }
        FileRefused::Io(_) => {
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
