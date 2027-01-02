//! What the agent changed during a turn: the data behind the "Changes" card. Tauri-free.
//! Spec: `SPECs/native-agent-spec.md` "Turn changes".
//!
//! Source of truth. The CLI edits the vault itself, so Writer snapshots, never reproduces: when a
//! mutating tool call's input is complete (`tool-call-input`, or its permission request when that
//! comes first), and therefore before the tool ran, [`ChangeStore::capture`] stores the file's
//! text as it is on disk (the pre-image). At `turn-finished`, [`ChangeStore::finish`] reads the
//! files again (the end image) and diffs the two, so several edits of one file, a denied edit
//! and an edit that Bash later touched are all accounted for correctly for the files that were
//! snapshotted. The end image also is what Undo checks the file against, so Undo never overwrites
//! a newer edit.
//!
//! Tracked with a diff: the paths of `Edit`, `MultiEdit`, `Write` and `NotebookEdit` calls (a file
//! created by `Write` has an absent pre-image).
//!
//! Tracked without a diff. (1) Shell commands: while a `Bash` call of the chat is in flight
//! ([`command_windows`](super::command_windows): its window and the trade-offs), the vault files
//! the file watcher reports as changed are recorded as "changed by a command"
//! ([`ChangeStore::record_command_changes`]): listed, attributed to the role whose command ran.
//! A command has no pre-image of its own, so such a file has no diff or Undo unless the caller's
//! asker (the `agent.turn-baseline` provider point, `api.rs`) vouches for the text it had when the
//! turn started: that answer becomes an ordinary pre-image (a diff, counts and Undo, still marked
//! "by command", ADR 2026-11-23 "Diff shell-command changes against the turn-start commit"). The
//! asker is asked outside the store's lock and never about a file the turn already tracks; the
//! core never learns who answers. Only what Writer shows is listed
//! (`code_files::rel_is_listed`: no hidden folders, no ignored folders, no
//! unlisted file types; never the memory folders) and a file that an edit call already
//! snapshotted in the turn keeps that record. (2) The timing gap: when the pre-image read lost the
//! race against the tool ([`edit_inverse`](super::edit_inverse)), an `Edit`/`MultiEdit` whose
//! inverse is exact gets the reconstructed pre-image (a normal record), any other raced call is
//! "before unknown": listed, no diff, no Undo. Detection needs the file to have been modified
//! within [`RACE_WINDOW`] of the capture, so an old file never looks raced.
//! Undo exists only for a trusted pre-image: read from disk before the tool ran, or reconstructed.
//!
//! Writer's own tools say what they change (`vault_writes`, `call_changes.rs`): what each change finds
//! is read before it ([`ChangeStore::look`]) and kept once it was made ([`ChangeStore::keep`]), in the
//! turn the call was made in. A change made after that turn closed is never the next turn's: the call's
//! late changes become a record of their own ([`ChangeStore::finish_late`]), listed with no Undo.
//!
//! A move. The record follows its file ([`follow`]): one row, "Renamed", whatever the file holds, and
//! Undo gives the file its old path back, which needs no kept text. Two records are made one when they
//! are two spellings of one file. Where only the files are seen (a shell's `mv`), a deleted and a made
//! file with equal text are read as a rename.
//!
//! What Undo may not take. One rule, in doubt no Undo ([`restorable`]), on facts each record carries
//! wherever its file goes and keeps when records are merged ([`FileRec::absorb`]):
//! - the user's own edits: a save of Writer's editor on any path the file had in the turn
//!   ([`FileRec::had`]), since the end image holds both;
//! - another file: what is at the path once the turn's file left it ([`FileRec::gone`]), unless a tool
//!   made it there;
//! - the only copy: a made file, while the turn holds a deleted one that Undo would not bring back
//!   ([`may_be_moved_here`]);
//! - a part of a folder: a folder's move takes more along than is listed.
//!
//! Limits. Memory only: snapshots are never written to disk, never into the vault and never
//! logged. A file over [`MAX_FILE_BYTES`], a binary one or one that no longer fits in
//! [`MAX_TOTAL_BYTES`] keeps only a fingerprint: it is listed but has no diff and no Undo. When
//! the total is exceeded the oldest turn is dropped first. Paths are confined to the vault root
//! (`vault_ops::confine`: no `..`, no symlink out, no `.git`/`.obsidian`). The agent's memory
//! folders (`memory::is_memory_rel`) are never tracked: not in the card, not undoable.
//!
//! The session. The same capture also keeps, per chat, the first pre-image of every path as that
//! chat's session baseline (ADR 2026-11-18 "Show a chat's changed notes in a compact row ..."):
//! [`ChangeStore::session_summary`] and [`ChangeStore::session_detail`] diff the baselines against
//! the files as they are now, so the row above the composer and the "Session changes" tab read
//! the one store the turn card reads. Same rules and the same exclusions; the baselines are
//! memory only and have their own budget of [`MAX_TOTAL_BYTES`] (a baseline that does not fit
//! keeps a fingerprint: listed, no diff). They live until Writer exits.

use super::api::Baseline;
use super::command_windows::CommandWindows;
use super::edit_inverse::{settle, Settled};
use super::events::*;
use super::memory;
use super::sub_tracker::Author;
use super::tool_table::ToolTable;
use crate::relocate;
use crate::text_diff::{self, TextDiff};
use crate::vault_ops;
use crate::vault_writes::Change;
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// A file modified this recently when its pre-image was read may already hold the tool's edit.
pub const RACE_WINDOW: Duration = Duration::from_secs(5);

/// Why a file has no usable "before" although it was changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unknown {
    /// Seen by the watcher during a shell command.
    Command,
    /// An edit call that the pre-image read raced.
    Race,
}

/// One side of a file: its text, or only a fingerprint when the text cannot be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Snap {
    /// `None`: the file does not exist.
    Text(Option<String>),
    /// Size and modification time; `None`: the file does not exist.
    Opaque(Option<(u64, Option<SystemTime>)>),
    /// A pre-image that does not exist for sure: the file is listed, never diffed or undone.
    /// Only ever a `pre` side.
    Unknown(Unknown),
}

impl Snap {
    fn origin(&self) -> ChangeOrigin {
        match self {
            Snap::Unknown(Unknown::Command) => ChangeOrigin::Command,
            Snap::Unknown(Unknown::Race) => ChangeOrigin::BeforeUnknown,
            _ => ChangeOrigin::Edit,
        }
    }
    fn bytes(&self) -> usize {
        match self {
            Snap::Text(Some(s)) => s.len(),
            _ => 0,
        }
    }
    fn exists(&self) -> bool {
        !matches!(self, Snap::Text(None) | Snap::Opaque(None))
    }
    fn is_opaque(&self) -> bool {
        matches!(self, Snap::Opaque(_))
    }
}

/// Where a file of the vault is: its vault-relative path, and the same one on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    rel: String,
    abs: PathBuf,
}

/// What was read of a file before a change: its text, and the fingerprint that is kept instead when
/// the text does not fit.
#[derive(Clone)]
struct Found {
    at: Place,
    snap: Snap,
    print: Snap,
    /// Is a file there once the change was made ([`Looked::made`])?
    left: bool,
}

impl Found {
    fn read(at: Place) -> Found {
        Found {
            snap: read_snap(&at.abs, true),
            print: read_snap(&at.abs, false),
            left: false,
            at,
        }
    }

    /// What is kept with `room` bytes left.
    fn within(&self, room: usize) -> Snap {
        if self.snap.bytes() <= room {
            self.snap.clone()
        } else {
            self.print.clone()
        }
    }
}

/// What a change of a tool's found ([`ChangeStore::look`]), to be kept once it was made.
pub struct Looked {
    files: Vec<Found>,
    /// What moves, where to, and what was at that place.
    moves: Vec<(Found, Found)>,
    folder_moved: bool,
    folders: Vec<PathBuf>,
}

impl Looked {
    /// The change was made: what it left at each path.
    fn made(mut self) -> Looked {
        for found in &mut self.files {
            found.left = vault_ops::taken(&found.at.abs);
        }
        self
    }
}

/// Modified within [`RACE_WINDOW`] before now: the only files a tool can have just written.
fn modified_recently(abs: &Path) -> bool {
    std::fs::metadata(abs)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| SystemTime::now().duration_since(t).ok())
        .is_some_and(|age| age <= RACE_WINDOW)
}

/// The pre-image of `tool`'s call on `abs`, from the text read just now.
fn settled_pre(tools: &ToolTable, tool: &str, input: &Value, abs: &Path, snap: Snap) -> Snap {
    let Snap::Text(Some(text)) = &snap else {
        return snap;
    };
    if !modified_recently(abs) {
        return snap;
    }
    match settle(tools, tool, input, text) {
        Settled::AsCaptured => snap,
        Settled::Reconstructed(before) => Snap::Text(Some(before)),
        Settled::Unknown => Snap::Unknown(Unknown::Race),
    }
}

/// Reads `abs` as it is now. `keep_text` false (the budget is spent) keeps only the fingerprint.
fn read_snap(abs: &Path, keep_text: bool) -> Snap {
    // `abs` is a confined path: a link there now was put there since, and is not followed
    let meta = match std::fs::symlink_metadata(abs) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Snap::Text(None),
        Err(_) => return Snap::Opaque(Some((0, None))),
    };
    let print = (meta.len(), meta.modified().ok());
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES || !keep_text {
        return Snap::Opaque(Some(print));
    }
    match crate::open_folder::read(abs) {
        Ok(bytes) => match text_diff::as_text(&bytes) {
            Some(text) => Snap::Text(Some(text.to_owned())),
            None => Snap::Opaque(Some(print)),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Snap::Text(None),
        Err(_) => Snap::Opaque(Some(print)),
    }
}

struct FileRec {
    /// Seen changed while a shell command ran (whatever its pre-image): the "by command" mark.
    command: bool,
    /// The sub-agent role that made the first edit of this file in the turn (`None`: the main agent).
    by: Option<Author>,
    at: Place,
    /// Where the file was when the turn began, when a move brought it to `at`.
    from: Option<Place>,
    /// What the turn found: the file at `from`, or at `at`.
    pre: Snap,
    end: Snap,
    /// The other paths the file had in the turn, folded ([`folded`]).
    was: Vec<String>,
    /// The file the turn knows is not at `at` any more, and no tool made one there since.
    gone: bool,
    /// Another file took this one's path: what is there now is not an edit of `pre`.
    mixed: bool,
    /// It moved with its whole folder.
    with_folder: bool,
    /// Undo would take something that is not the agent's.
    no_undo: AtomicBool,
    reverted: AtomicBool,
}

impl FileRec {
    fn new(by: Option<Author>, at: &Place, pre: Snap) -> Self {
        Self {
            command: false,
            by,
            at: at.clone(),
            from: None,
            pre,
            end: Snap::Opaque(None),
            was: Vec::new(),
            gone: false,
            mixed: false,
            with_folder: false,
            no_undo: AtomicBool::new(false),
            reverted: AtomicBool::new(false),
        }
    }

    /// The same record, its end not read yet.
    fn copy(&self) -> Self {
        Self {
            command: self.command,
            from: self.from.clone(),
            was: self.was.clone(),
            gone: self.gone,
            mixed: self.mixed,
            with_folder: self.with_folder,
            ..Self::new(self.by.clone(), &self.at, self.pre.clone())
        }
    }

    /// A file a shell command changed, with the pre-image it is known to have had, if any.
    fn by_command(by: Option<Author>, at: &Place, pre: Option<Snap>) -> Self {
        let pre = pre.unwrap_or(Snap::Unknown(Unknown::Command));
        Self {
            command: true,
            ..Self::new(by, at, pre)
        }
    }

    /// Gives the record another path, and remembers the one it had.
    fn put_at(&mut self, at: Place) -> Place {
        let left = std::mem::replace(&mut self.at, at);
        self.was.push(folded(&left.rel));
        left
    }

    /// Did the file have one of `paths` ([`folded`]) in the turn? A report comes late, and may name a
    /// path the file has left since.
    fn had(&self, paths: &HashSet<String>) -> bool {
        paths.contains(&folded(&self.at.rel)) || self.was.iter().any(|p| paths.contains(p))
    }

    /// `other`, a record of what is at this one's path, is this record from now on: what keeps it from
    /// being undone holds.
    fn absorb(&mut self, other: FileRec) {
        self.command |= other.command;
        self.mixed |= other.mixed;
        self.gone |= other.gone;
        self.with_folder |= other.with_folder;
        if other.no_undo.into_inner() {
            self.no_undo.store(true, Ordering::SeqCst);
        }
        self.was.push(folded(&other.at.rel));
        self.was.extend(other.was);
    }

    /// The file as it is now. One whose text from before was not kept is compared by its
    /// fingerprint, which a move leaves as it is.
    fn read_end(&self, keep_text: bool) -> Snap {
        read_snap(&self.at.abs, keep_text && !self.pre.is_opaque())
    }

    fn origin(&self) -> ChangeOrigin {
        if self.command {
            ChangeOrigin::Command
        } else {
            self.pre.origin()
        }
    }

    /// Compare the disk to the end image the way it was taken.
    fn keeps_text(&self) -> bool {
        !self.end.is_opaque()
    }
}

/// Is the file at `abs` one of `files`, where it is now or, while nothing took its old path, where it
/// was?
fn tracks(files: &[FileRec], abs: &Path) -> bool {
    files.iter().any(|f| {
        f.at.abs == abs || (f.from.as_ref().is_some_and(|p| p.abs == abs) && !vault_ops::taken(abs))
    })
}

/// A path whatever the case of its letters: two spellings can be one file, and where they are not,
/// taking them for one only costs an Undo.
fn folded(rel: &str) -> String {
    crate::index::resolve::lower(rel)
}

/// The file of record `i` is no longer where the turn left it (deleted, or replaced by another): the
/// record is again that of its first path, where its file is not either. A file that is there by a tool
/// moved there in turn: it is missed at its own first path. The places whose records came home.
/// (Records are removed: no index from before holds after it.)
fn send_home(files: &mut Vec<FileRec>, i: usize) -> Vec<Place> {
    let Some(home) = files[i].from.take() else {
        files[i].gone = true;
        return vec![files[i].at.clone()];
    };
    let other = files.iter().position(|f| f.at == home);
    files[i].put_at(home.clone());
    files[i].gone = other.is_none();
    files[i].mixed |= other.is_some();
    let mut sent = vec![home];
    match other {
        Some(j) if files[j].from.is_some() => sent.extend(send_home(files, j)),
        Some(j) => {
            let other = files.remove(j);
            files[i - usize::from(j < i)].absorb(other);
        }
        None => {}
    }
    sent
}

/// A file moved: its record goes with it, so the turn knows where it came from. The one place that
/// says so. A record stands for one path at a time, whatever moved over what.
fn follow(files: &mut Vec<FileRec>, from: &Place, to: &Place) {
    let at = |files: &[FileRec], p: &Place| files.iter().position(|f| f.at == *p);
    // what the turn knows of the new path first: that file is gone, or is replaced now
    let mut replaced = None;
    if let Some(j) = at(files, to) {
        if files[j].from.is_some() {
            send_home(files, j);
        } else if !files[j].pre.exists() {
            replaced = Some(files.remove(j));
        }
    }
    let Some(i) = at(files, from) else { return };
    if let Some(made) = replaced {
        // (gone or not, it is not what is there now)
        files[i].absorb(FileRec {
            gone: false,
            ..made
        });
    }
    if let Some(j) = at(files, to) {
        // the turn found another file there, whose text is the one to go back to
        files[j].mixed = true;
        files[j].gone = false;
        send_home(files, i);
        return;
    }
    let rec = &mut files[i];
    let came_from = rec.put_at(to.clone());
    rec.gone = false;
    if rec.pre.exists() {
        rec.from = rec.from.take().or(Some(came_from)).filter(|p| p != to);
    }
}

/// What a change found joins `files`: the first thing known of a path wins, a move takes its record
/// along. `kept` is what the caller's budget keeps of a file.
fn join(files: &mut Vec<FileRec>, looked: &Looked, kept: &mut dyn FnMut(&Found) -> Snap) {
    let mut met = |files: &mut Vec<FileRec>, found: &Found| {
        let known = files.iter().position(|f| f.at == found.at);
        let i = known.unwrap_or_else(|| {
            files.push(FileRec::new(None, &found.at, kept(found)));
            files.len() - 1
        });
        // the turn's file had left, and this one is no tool's
        files[i].mixed |= files[i].gone && found.snap.exists();
        i
    };
    for found in &looked.files {
        let i = met(files, found);
        files[i].gone = !found.left || (files[i].gone && found.snap.exists());
    }
    for (from, to) in &looked.moves {
        met(files, from);
        if to.snap.exists() {
            met(files, to);
        }
        follow(files, &from.at, &to.at);
        if looked.folder_moved {
            for f in files.iter_mut().filter(|f| f.at == to.at) {
                f.with_folder = true;
            }
        }
    }
}

/// The records as they are once their ends are read: a moved file that is gone is missed at its first
/// path, what is where the turn's file is gone from is another one, and two spellings of one file are
/// one record. `read` reads the end of a record that got another place.
fn settle_places(files: &mut Vec<FileRec>, read: &mut dyn FnMut(&FileRec) -> Snap) {
    while let Some(i) = files
        .iter()
        .position(|f| f.from.is_some() && !f.end.exists())
    {
        for home in send_home(files, i) {
            for f in files.iter_mut().filter(|f| f.at == home) {
                f.end = read(f);
            }
        }
    }
    for f in files.iter_mut() {
        f.mixed |= f.gone && f.end.exists();
    }
    let twins = |files: &[FileRec]| {
        let mut seen: HashMap<String, usize> = HashMap::new();
        let there = |f: &FileRec| f.from.is_none() && f.end.exists();
        for (j, f) in files.iter().enumerate().filter(|(_, f)| there(f)) {
            let spelled = folded(&f.at.rel);
            let i = *seen.entry(spelled).or_insert(j);
            if i != j && relocate::same_entry(&files[i].at.abs, &f.at.abs) {
                return Some((i, j));
            }
        }
        None
    };
    while let Some((i, j)) = twins(files) {
        // the one with a text from before is the file the turn found
        let (old, new) = if files[i].pre.exists() {
            (i, j)
        } else {
            (j, i)
        };
        let other = files.remove(new);
        let rec = &mut files[old - usize::from(new < old)];
        rec.mixed |= other.pre.exists();
        if rec.pre.exists() && is_spelled(&other.at) {
            rec.from = Some(rec.put_at(other.at.clone()));
        }
        rec.absorb(other);
    }
}

/// Is this the spelling the folder lists?
fn is_spelled(at: &Place) -> bool {
    crate::open_folder::Folder::of(&at.abs)
        .and_then(|(folder, name)| Ok(folder.names()?.iter().any(|n| n == name)))
        .unwrap_or(false)
}

struct OpenTurn {
    id: String,
    root: PathBuf,
    files: Vec<FileRec>,
    /// Folders the turn's tools made, in the order they were.
    folders: Vec<PathBuf>,
    bash: bool,
    bytes: usize,
}

/// A finished turn, immutable except for the `reverted` flags.
pub struct TurnRec {
    chat_id: String,
    id: String,
    root: PathBuf,
    files: Vec<FileRec>,
    folders: Vec<PathBuf>,
    bash: bool,
    bytes: usize,
    finished_at: Instant,
}

/// What a closed turn needs to be finished (moved out of the store under its lock, so the file
/// reads happen outside it and before a queued message can start the next turn).
pub struct ClosedTurn {
    chat_id: String,
    turn: OpenTurn,
}

impl ClosedTurn {
    /// The turn's change-record id, matching the `TurnChanges` summary made from it.
    pub fn turn_id(&self) -> &str {
        &self.turn.id
    }
}

struct Session {
    root: PathBuf,
    /// The chat's first-touch version of each file, in that order; an end is read when it is asked
    /// for.
    files: Vec<FileRec>,
}

/// The chat's turns as the runner numbers them.
struct Turns {
    /// The first and the last turn whose changes the open record takes (a card kept open for a
    /// background sub-agent outlives its turn), or the last ones that did.
    first: u64,
    last: u64,
    running: bool,
    /// The vault files Writer itself wrote since the last one began.
    own: OwnWrites,
}

struct Inner {
    finished: VecDeque<Arc<TurnRec>>,
    open: HashMap<String, OpenTurn>,
    sessions: HashMap<String, Session>,
    /// Bytes of the session baselines (a budget apart from `used`: a long chat must not starve
    /// the turn card's pre-images).
    session_used: usize,
    /// Bytes of every kept snapshot, open and finished.
    used: usize,
    counter: u64,
    windows: CommandWindows,
    turns: HashMap<String, Turns>,
}

/// The files Writer wrote itself (the editor's saves) since a chat's turn began: a shell command
/// that changes one of them did not start from the text the turn began with.
#[derive(Default)]
struct OwnWrites {
    paths: HashSet<PathBuf>,
    /// More than [`OWN_WRITES_MAX`] paths: nothing is vouched for in this turn any more.
    overflow: bool,
}

/// How long after a turn's end a save is still reported that was made before it (the watcher gathers
/// its events, and macOS hands them over late under load).
const LATE_REPORT: Duration = Duration::from_secs(10);

/// How many own writes a turn remembers before it stops vouching for anything.
const OWN_WRITES_MAX: usize = 10_000;
/// Paths asked about at once, and the most paths asked about per batch of changes: a mass change
/// (a checkout, a formatter over the vault) does not turn into unbounded reads.
const ASK_CHUNK: usize = 8;
const ASK_MAX: usize = 256;

impl Inner {
    /// The chat's session in the vault at `root`.
    fn session(&mut self, chat_id: &str, root: &Path) -> &mut Session {
        self.sessions
            .entry(chat_id.to_string())
            .or_insert_with(|| Session {
                root: root.to_path_buf(),
                files: Vec::new(),
            })
    }

    /// Adds `rec` to its chat's session baselines unless the chat has the path already (the
    /// first-touch version wins). `print` is kept instead of a text that does not fit.
    fn track_in_session(
        &mut self,
        chat_id: &str,
        root: &Path,
        rec: FileRec,
        print: &Snap,
        max_total: usize,
    ) {
        let room = max_total.saturating_sub(self.session_used);
        let session = self.session(chat_id, root);
        if tracks(&session.files, &rec.at.abs) {
            return;
        }
        let pre = match &rec.pre {
            p if p.bytes() > room => print.clone(),
            p => p.clone(),
        };
        let bytes = pre.bytes();
        session.files.push(FileRec { pre, ..rec });
        self.session_used += bytes;
    }

    /// A change joins the chat's session, as it joins a turn.
    fn join_session(&mut self, chat_id: &str, root: &Path, looked: &Looked, max_total: usize) {
        let mut used = self.session_used;
        let session = self.session(chat_id, root);
        join(&mut session.files, looked, &mut |found| {
            let snap = found.within(max_total.saturating_sub(used));
            used += snap.bytes();
            snap
        });
        self.session_used = used;
    }

    /// What of `found` the turns' budget keeps, the oldest turns dropped for it.
    fn make_room(&mut self, found: &Found, max_total: usize) -> Snap {
        while self.used + found.snap.bytes() > max_total {
            let Some(old) = self.finished.pop_front() else {
                break;
            };
            self.used = self.used.saturating_sub(old.bytes);
        }
        let snap = found.within(max_total.saturating_sub(self.used));
        self.used += snap.bytes();
        snap
    }

    /// The chat's open turn, which begins with its first change or the first call that may make one.
    fn opened(&mut self, chat_id: &str, root: &Path) -> &mut OpenTurn {
        let id = self.next_turn_id();
        self.open
            .entry(chat_id.to_string())
            .or_insert_with(|| OpenTurn {
                id,
                root: root.to_path_buf(),
                files: Vec::new(),
                folders: Vec::new(),
                bash: false,
                bytes: 0,
            })
    }

    fn next_turn_id(&mut self) -> String {
        self.counter += 1;
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        format!("t{:x}{:x}", ms, self.counter)
    }
}

pub struct ChangeStore {
    inner: Mutex<Inner>,
    max_total: usize,
    /// Serialises reverts so two clicks never interleave.
    revert_lock: Mutex<()>,
}

impl Default for ChangeStore {
    fn default() -> Self {
        Self::with_cap(MAX_TOTAL_BYTES)
    }
}

/// One row of the card: a file, or a rename the store only guesses (two records).
struct Entry {
    main: usize,
    /// The old side of a guessed rename.
    from: Option<usize>,
    status: ChangeStatus,
}

/// Classifies the records of a turn: unchanged ones drop out, an identical deleted + added text
/// pair becomes one rename.
fn plan(files: &[FileRec]) -> Vec<Entry> {
    let mut entries: Vec<Entry> = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let status = match (f.pre.exists(), f.end.exists()) {
            // the turn moved it, whatever it holds now
            _ if f.from.is_some() => ChangeStatus::Renamed,
            // no usable "before": listed whenever the file is there or gone now
            _ if matches!(f.pre, Snap::Unknown(_)) => {
                if f.end.exists() {
                    ChangeStatus::Modified
                } else {
                    ChangeStatus::Deleted
                }
            }
            (false, false) => continue,
            (false, true) => ChangeStatus::Added,
            (true, false) => ChangeStatus::Deleted,
            (true, true) if f.pre == f.end => continue,
            (true, true) => ChangeStatus::Modified,
        };
        // what left the trash again is not missed there
        if status == ChangeStatus::Deleted && crate::vault_writes::in_trash(&f.at.rel) {
            continue;
        }
        entries.push(Entry {
            main: i,
            from: None,
            status,
        });
    }
    let deleted: Vec<usize> = entries
        .iter()
        .filter(|e| e.status == ChangeStatus::Deleted)
        .map(|e| e.main)
        .collect();
    let mut taken: Vec<usize> = Vec::new();
    for e in entries
        .iter_mut()
        .filter(|e| e.status == ChangeStatus::Added)
    {
        let Snap::Text(Some(new)) = &files[e.main].end else {
            continue;
        };
        let twin = deleted.iter().copied().find(|d| {
            !taken.contains(d)
                && matches!(&files[*d].pre, Snap::Text(Some(old)) if old == new && !new.is_empty())
        });
        if let Some(d) = twin {
            taken.push(d);
            e.from = Some(d);
            e.status = ChangeStatus::Renamed;
        }
    }
    entries.retain(|e| !taken.contains(&e.main));
    entries
}

/// The diff of two snapshots (the shared `text_diff`), `None` when either has no text or the
/// pair is too large: the file is then listed without a diff. `rendered` also builds the note view
/// of a Markdown file, which only a diff that is about to be shown needs.
fn diff_of(rel: &str, pre: &Snap, end: &Snap, rendered: bool) -> Option<TextDiff> {
    fn text(s: &Snap) -> Option<&str> {
        match s {
            Snap::Text(t) => Some(t.as_deref().unwrap_or("")),
            Snap::Opaque(_) | Snap::Unknown(_) => None,
        }
    }
    let note = rendered && rel.to_ascii_lowercase().ends_with(".md");
    text_diff::compare(text(pre)?, text(end)?, note)
}

fn summary_of(files: &[FileRec], e: &Entry) -> FileChangeSummary {
    let f = &files[e.main];
    let (added, removed, no_diff) = match content_changed(f, e) {
        false => (0, 0, false),
        true => match diff_of(&f.at.rel, &f.pre, &f.end, false) {
            Some(d) => (d.added, d.removed, false),
            None => (0, 0, true),
        },
    };
    let old = e.from.map(|i| &files[i].at).or(f.from.as_ref());
    FileChangeSummary {
        path: f.at.rel.clone(),
        status: e.status,
        added,
        removed,
        old_path: old.map(|p| p.rel.clone()),
        no_diff,
        before_known: f.command && matches!(f.pre, Snap::Text(_)),
        origin: f.origin(),
        by: f.by.as_ref().map(|a| a.label.clone()),
        by_call: f.by.as_ref().map(|a| a.call_id.clone()),
    }
}

/// Does the file of an entry hold something else than the turn found? A rename may be only that.
fn content_changed(f: &FileRec, e: &Entry) -> bool {
    e.status != ChangeStatus::Renamed || (e.from.is_none() && f.pre != f.end)
}

/// The shown diff of an entry (none for a rename whose content is equal).
fn diff_for(files: &[FileRec], e: &Entry) -> Option<TextDiff> {
    let f = &files[e.main];
    content_changed(f, e)
        .then(|| diff_of(&f.at.rel, &f.pre, &f.end, true))
        .flatten()
}

/// The parts of a diff the wire types carry; nothing for a file listed without one.
fn shown(d: Option<TextDiff>) -> (Vec<DiffRow>, bool, Option<text_diff::note::NoteDiff>) {
    match d {
        Some(d) => (d.rows, d.truncated, d.rendered),
        None => (Vec::new(), false, None),
    }
}

/// Whether `f` could be reverted if the disk still matched the end image: what the turn found was
/// kept, or the file was only moved and is still what it was; and nothing says that Undo would take what
/// is not the agent's.
fn restorable(f: &FileRec) -> bool {
    let kept = match &f.pre {
        Snap::Text(_) => !matches!(f.end, Snap::Opaque(None)),
        Snap::Opaque(_) => f.from.is_some() && f.pre == f.end,
        Snap::Unknown(_) => false,
    };
    kept && !f.mixed && !f.with_folder && !f.no_undo.load(Ordering::SeqCst)
}

/// Undo of a file the turn made deletes it. It may be the only copy of one the turn took from
/// elsewhere: so not while the turn holds a deleted file that Undo would not bring back. What a command
/// made is only seen, so nor while any file it may come from has no Undo, nor when it has no text that
/// could tell.
fn may_be_moved_here(files: &[FileRec], e: &Entry) -> bool {
    let made = &files[e.main];
    let lost = |f: &FileRec| {
        let deleted = f.pre.exists() && !f.end.exists();
        let changed = f.pre != f.end || f.no_undo.load(Ordering::SeqCst);
        !restorable(f) && (deleted || (made.command && changed))
    };
    e.status == ChangeStatus::Added
        && (files.iter().any(lost) || (made.command && made.end.is_opaque()))
}

/// Why an entry has no Undo, where the user can do something with the answer.
fn refusal(files: &[FileRec], e: &Entry) -> Option<&'static str> {
    let f = &files[e.main];
    if f.with_folder {
        Some("Moved with its folder: project_archive or project_unarchive moves it back")
    } else if changed_places(files, f) {
        Some("Changed places with another file")
    } else {
        None
    }
}

/// Is the old path of `f` taken by a file whose own old path is taken, and so on back to `f`? None of them
/// can go first.
fn changed_places(files: &[FileRec], f: &FileRec) -> bool {
    let mut at = f;
    for _ in files {
        let holder = at
            .from
            .as_ref()
            .and_then(|old| files.iter().find(|g| g.at == *old && g.end.exists()));
        match holder {
            Some(g) if std::ptr::eq(g, f) => return true,
            Some(g) => at = g,
            None => return false,
        }
    }
    false
}

fn undo_state(files: &[FileRec], e: &Entry) -> UndoState {
    let recs: Vec<&FileRec> = std::iter::once(e.main)
        .chain(e.from)
        .map(|i| &files[i])
        .collect();
    if recs.iter().all(|f| f.reverted.load(Ordering::SeqCst)) {
        return UndoState::Reverted;
    }
    if !recs.iter().all(|f| restorable(f))
        || may_be_moved_here(files, e)
        || refusal(files, e).is_some()
    {
        return UndoState::Unavailable;
    }
    // each record is checked against the end image, a deleted one against "still absent"; the old path
    // of a moved one must be free
    let free = |f: &FileRec| {
        f.from.as_ref().is_none_or(|old| {
            !vault_ops::taken(&old.abs) || relocate::same_entry(&old.abs, &f.at.abs)
        })
    };
    let as_left = |f: &FileRec| read_snap(&f.at.abs, f.keeps_text()) == f.end && free(f);
    if recs
        .iter()
        .all(|f| f.reverted.load(Ordering::SeqCst) || as_left(f))
    {
        UndoState::Available
    } else {
        UndoState::ChangedSince
    }
}

/// A watcher path that may be listed as "changed by a command": inside the vault, a file Writer
/// shows (see the module doc), not the agent's memory.
fn trackable_change(root: &Path, path: &Path) -> Option<Place> {
    let c = vault_ops::confine(root, &path.to_string_lossy()).ok()?;
    let rel = Path::new(&c.rel);
    let shown = !memory::is_memory_rel(&c.rel) && crate::code_files::rel_is_listed(rel);
    (shown && !c.abs.is_dir()).then(|| place(c))
}

fn place(c: vault_ops::Confined) -> Place {
    Place {
        rel: c.rel,
        abs: c.abs,
    }
}

impl ChangeStore {
    pub fn with_cap(max_total: usize) -> Self {
        Self {
            inner: Mutex::new(Inner {
                finished: VecDeque::new(),
                open: HashMap::new(),
                sessions: HashMap::new(),
                session_used: 0,
                used: 0,
                counter: 0,
                windows: CommandWindows::default(),
                turns: HashMap::new(),
            }),
            max_total,
            revert_lock: Mutex::new(()),
        }
    }

    /// [`ChangeStore::capture_by`] for the main agent, on Claude's table (tests).
    #[cfg(test)]
    pub fn capture(&self, chat_id: &str, root: &Path, cwd: &Path, tool: &str, input: &Value) {
        let tools = crate::agent::backend::claude().tools();
        self.capture_by(chat_id, root, cwd, tools, tool, input, None);
    }

    /// Records the pre-image of the files a tool call is about to change (or notes that a shell
    /// command ran). Call it as soon as the call's input is complete. Idempotent per file and
    /// turn: the first snapshot wins, so a permission request after the input changes nothing.
    /// `tools` is the table of the backend the chat runs on: it says which tools edit a file, which
    /// one is the shell and the input keys that hold a path. `by` is the role label and run of a
    /// sub-agent's call, kept on the file's record (the first snapshot wins, so the first author
    /// does too).
    #[allow(clippy::too_many_arguments)]
    pub fn capture_by(
        &self,
        chat_id: &str,
        root: &Path,
        cwd: &Path,
        tools: &ToolTable,
        tool: &str,
        input: &Value,
        by: Option<&Author>,
    ) {
        let shell = tools.is_shell(tool);
        if !shell && !tools.is_edit(tool) {
            return;
        }
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let mut targets: Vec<Place> = Vec::new();
        if !shell {
            let Some(rec) = input.as_object() else { return };
            for key in tools.path_keys(tool) {
                let Some(p) = rec.get(key.as_str()).and_then(Value::as_str) else {
                    continue;
                };
                let joined = if Path::new(p).is_absolute() {
                    p.to_string()
                } else {
                    cwd.join(p).to_string_lossy().into_owned()
                };
                // outside the vault, through a link out, `..`, a protected folder: not tracked;
                // nor is the agent's own memory (`memory.rs`): saving a fact is not a note edit
                if let Ok(c) = vault_ops::confine(&root, &joined) {
                    if !memory::is_memory_rel(&c.rel) {
                        targets.push(place(c));
                    }
                }
                break;
            }
        }
        let fresh: Vec<Place> = {
            let g = self.inner.lock();
            let known = g.open.get(chat_id);
            targets
                .into_iter()
                .filter(|p| !known.is_some_and(|t| t.files.iter().any(|f| f.at == *p)))
                .collect()
        };
        if !shell && fresh.is_empty() {
            return;
        }
        // reading happens outside the lock; a read that lost the race against the tool is
        // settled here (reconstructed, or "before unknown")
        let found: Vec<Found> = fresh
            .into_iter()
            .map(|at| {
                let mut found = Found::read(at);
                found.snap = settled_pre(tools, tool, input, &found.at.abs, found.snap);
                found
            })
            .collect();
        let mut g = self.inner.lock();
        for found in &found {
            // a pre-image that no longer fits (after dropping the oldest turns) keeps a fingerprint
            let pre = g.make_room(found, self.max_total);
            let rec = FileRec::new(by.cloned(), &found.at, pre);
            g.track_in_session(chat_id, &root, rec.copy(), &found.print, self.max_total);
            let bytes = rec.pre.bytes();
            let open = g.opened(chat_id, &root);
            open.bytes += bytes;
            open.files.push(rec);
        }
        g.opened(chat_id, &root).bash |= shell;
    }

    /// Of the vault-relative paths `rels`, those whose text could not be kept now: it does not fit the
    /// store's budget, the file is not text, or the path is none a turn lists. A caller that changes
    /// only what Undo could bring back (a script's copy-back, ADR 2026-12-10) leaves those alone. A
    /// file that does not exist yet has "no text before", which needs no room.
    pub fn without_undo(&self, chat_id: &str, root: &Path, rels: &[String]) -> Vec<String> {
        let Ok(root) = root.canonicalize() else {
            return rels.to_vec();
        };
        let mut room = {
            let g = self.inner.lock();
            let evictable: usize = g.finished.iter().map(|t| t.bytes).sum();
            (self.max_total + evictable).saturating_sub(g.used)
        };
        let mut kept = |rel: &String| {
            let Some(at) = tool_place(&root, rel).filter(|p| !memory::is_memory_rel(&p.rel)) else {
                return false;
            };
            let known = {
                let g = self.inner.lock();
                let rec = |t: &OpenTurn| {
                    let f = t.files.iter().find(|f| f.at == at)?;
                    Some(matches!(f.pre, Snap::Text(_)))
                };
                g.open.get(chat_id).and_then(rec)
            };
            known.unwrap_or_else(|| {
                let snap = read_snap(&at.abs, true);
                let fits = matches!(snap, Snap::Text(_)) && snap.bytes() <= room;
                room -= if fits { snap.bytes() } else { 0 };
                fits
            })
        };
        rels.iter().filter(|rel| !kept(rel)).cloned().collect()
    }

    /// Reads what a change of one of Writer's tools is about to change. A path that is outside the
    /// vault, protected or the agent's memory is not tracked.
    pub fn look(&self, root: &Path, change: &Change) -> Looked {
        let Ok(root) = root.canonicalize() else {
            return Looked {
                files: Vec::new(),
                moves: Vec::new(),
                folder_moved: false,
                folders: Vec::new(),
            };
        };
        let at = |rel: &String| tool_place(&root, rel);
        let listed = |p: &Place| !memory::is_memory_rel(&p.rel);
        let pair = |(from, to): &(String, String)| {
            let (from, to) = (at(from)?, at(to)?);
            if !listed(&from) && !listed(&to) {
                return None;
            }
            let from = Found::read(from);
            let mut there = Found::read(to);
            if relocate::same_entry(&from.at.abs, &there.at.abs) {
                there.snap = Snap::Text(None);
            }
            Some((from, there))
        };
        Looked {
            files: change
                .files
                .iter()
                .filter_map(at)
                .filter(listed)
                .map(Found::read)
                .collect(),
            moves: change.moves.iter().filter_map(pair).collect(),
            folder_moved: change.folder_moved,
            folders: change.folders.iter().map(|rel| root.join(rel)).collect(),
        }
    }

    /// The turn a call that starts now is made in: the running one, or the last one of the chat, which
    /// is over (0 when it had none).
    pub fn turn_of(&self, chat_id: &str) -> u64 {
        self.inner
            .lock()
            .turns
            .get(chat_id)
            .map_or(0, |turns| turns.last)
    }

    /// A change a call of turn `turn` made joins that turn's record. Given back when the turn is over:
    /// it is the call's own then ([`Self::finish_late`]), never the next turn's. Asked under the lock
    /// that closes a turn.
    pub fn keep(&self, chat_id: &str, turn: u64, root: &Path, looked: Looked) -> Option<Looked> {
        let looked = looked.made();
        let Ok(root) = root.canonicalize() else {
            return Some(looked);
        };
        let mut g = self.inner.lock();
        let g = &mut *g;
        let runs = |t: &Turns| t.running && (t.first..=t.last).contains(&turn);
        if !g.turns.get(chat_id).is_some_and(runs) {
            return Some(looked);
        }
        g.join_session(chat_id, &root, &looked, self.max_total);
        g.opened(chat_id, &root);
        let mut open = g.open.remove(chat_id).expect("opened just now");
        let before = g.used;
        join(&mut open.files, &looked, &mut |found| {
            g.make_room(found, self.max_total)
        });
        // (a turn dropped for room took its own bytes along: only what was added counts here)
        open.bytes = open.files.iter().map(|f| f.pre.bytes()).sum();
        debug_assert!(g.used <= self.max_total.max(before));
        open.folders.extend(looked.folders);
        g.open.insert(chat_id.to_string(), open);
        None
    }

    /// The changes a call made after its turn was over, as a record of their own: listed, versioned as
    /// the chat's, and with no Undo, since the user may have worked on those files since.
    pub fn finish_late(
        &self,
        chat_id: &str,
        root: &Path,
        late: Vec<Looked>,
    ) -> Option<TurnChangesSummary> {
        let root = root.canonicalize().ok()?;
        let mut files = Vec::new();
        let (id, bytes) = {
            let mut g = self.inner.lock();
            let g = &mut *g;
            for looked in &late {
                g.join_session(chat_id, &root, looked, self.max_total);
                join(&mut files, looked, &mut |found| {
                    g.make_room(found, self.max_total)
                });
            }
            (g.next_turn_id(), files.iter().map(|f| f.pre.bytes()).sum())
        };
        for f in &files {
            f.no_undo.store(true, Ordering::SeqCst);
        }
        self.finish(ClosedTurn {
            chat_id: chat_id.to_string(),
            turn: OpenTurn {
                id,
                root,
                files,
                folders: Vec::new(),
                bash: false,
                bytes,
            },
        })
    }

    /// A `Bash` call of the chat started (its `tool-call-started`): from now its window explains
    /// the changes the watcher reports, which the chat's turn in the vault at `root` is open to take.
    /// `by` is the sub-agent that made the call.
    pub fn command_started(
        &self,
        chat_id: &str,
        root: &Path,
        call_id: &str,
        by: Option<&Author>,
        at: Instant,
    ) {
        let root = root.canonicalize();
        let mut g = self.inner.lock();
        g.windows.start(chat_id, call_id, by.cloned(), at);
        if let Ok(root) = root {
            g.opened(chat_id, &root);
        }
    }

    /// The call got its `tool_result` (any tool id may be passed; only `Bash` calls have a window).
    pub fn command_finished(&self, chat_id: &str, call_id: &str, at: Instant) {
        self.inner.lock().windows.finish(chat_id, call_id, at);
    }

    /// The chat's process or turn ended: no command of it runs any more.
    pub fn commands_ended(&self, chat_id: &str, at: Instant) {
        self.inner.lock().windows.end_chat(chat_id, at);
    }

    /// The chat's turn `turn` begins: forget the files Writer wrote since the last one.
    pub fn begin_turn(&self, chat_id: &str, turn: u64) {
        let mut g = self.inner.lock();
        let first = match g.turns.get(chat_id) {
            Some(before) if before.running => before.first,
            _ => turn,
        };
        let begun = Turns {
            first,
            last: turn,
            running: true,
            own: OwnWrites::default(),
        };
        g.turns.insert(chat_id.to_string(), begun);
    }

    /// Writer's own writes (the editor's saves) in the chat's vault, as the watcher reported them.
    /// The user's edit must not be undone with the agent's: a file the running turn holds already, or
    /// that a turn which ended a moment ago left as it is now, has no Undo any more, also when it had
    /// another path when it was saved; and no baseline is vouched for a file the running turn meets
    /// later, whatever its source says.
    pub fn note_own_writes(&self, chat_id: &str, root: &Path, paths: &[PathBuf]) {
        let Ok(root) = root.canonicalize() else {
            return;
        };
        let wrote: Vec<vault_ops::Confined> = paths
            .iter()
            .filter_map(|p| vault_ops::confine(&root, &p.to_string_lossy()).ok())
            .collect();
        if wrote.is_empty() {
            return;
        }
        let saved: HashSet<String> = wrote.iter().map(|c| folded(&c.rel)).collect();
        let ended: Vec<Arc<TurnRec>> = {
            let mut g = self.inner.lock();
            let open = g.open.get(chat_id).into_iter().flat_map(|t| &t.files);
            for f in open.filter(|f| f.had(&saved)) {
                f.no_undo.store(true, Ordering::SeqCst);
            }
            if let Some(turns) = g.turns.get_mut(chat_id).filter(|t| t.running) {
                let own = &mut turns.own;
                own.overflow |= own.paths.len() + wrote.len() > OWN_WRITES_MAX;
                if !own.overflow {
                    own.paths.extend(wrote.iter().map(|c| c.abs.clone()));
                }
            }
            let recent =
                |t: &&Arc<TurnRec>| t.chat_id == chat_id && t.finished_at.elapsed() < LATE_REPORT;
            g.finished.iter().filter(recent).cloned().collect()
        };
        for f in ended.iter().flat_map(|t| &t.files) {
            // (one that differs was written after the turn's end: "changed since" says it)
            if f.had(&saved) && read_snap(&f.at.abs, f.keeps_text()) == f.end {
                f.no_undo.store(true, Ordering::SeqCst);
            }
        }
    }

    /// Vault files the watcher reported as changed at `at` (Writer's own writes already removed
    /// by the caller). While a command window of the chat explains `at` they are recorded as
    /// "changed by a command" in the open turn and the session, except the ones the turn already
    /// tracks. For the paths new to the turn (or the session) `baseline` is asked, outside the
    /// lock and in small batches, for the bytes each had when the turn started: an answer that is
    /// text is its pre-image, none leaves the file "listed without a diff". Never asked: a file
    /// Writer wrote itself since the turn began or that another chat's open turn tracks (the text
    /// from before the turn is then not the text before the command), and nothing more once the
    /// answers fill what the store has room for. Returns whether the chat's session may have
    /// changed (publish it). Reads metadata only (never file text, `baseline` aside), so call it
    /// off the watcher thread.
    pub fn record_command_changes(
        &self,
        chat_id: &str,
        root: &Path,
        paths: &[PathBuf],
        at: Instant,
        baseline: &dyn Fn(&[String]) -> Vec<Option<Baseline>>,
    ) -> bool {
        let Ok(root) = root.canonicalize() else {
            return false;
        };
        let found: Vec<Place> = paths
            .iter()
            .filter_map(|p| trackable_change(&root, p))
            .collect();
        // whoever took it: the turn's file is not there, and what comes there next is another one
        let absent: Vec<&Place> = found.iter().filter(|c| !vault_ops::taken(&c.abs)).collect();
        let by = {
            let mut g = self.inner.lock();
            let open = g
                .open
                .get_mut(chat_id)
                .into_iter()
                .flat_map(|t| &mut t.files);
            for f in open.filter(|f| absent.contains(&&f.at)) {
                f.gone = true;
            }
            g.windows.explaining(chat_id, at)
        };
        let Some(by) = by else {
            return false;
        };
        if found.is_empty() {
            return false;
        }
        // the paths new to the turn or to the session that a baseline may be asked about, and the
        // room the store has for the answers
        let (fresh, budget): (Vec<&Place>, usize) = {
            let g = self.inner.lock();
            let turn = g.open.get(chat_id);
            let session = g.sessions.get(chat_id);
            let own = g.turns.get(chat_id).filter(|t| t.running).map(|t| &t.own);
            let elsewhere = |abs: &Path| {
                g.open
                    .iter()
                    .any(|(chat, t)| chat != chat_id && t.files.iter().any(|f| f.at.abs == abs))
            };
            let fresh = found
                .iter()
                .filter(|c| {
                    !turn.is_some_and(|t| tracks(&t.files, &c.abs))
                        || !session.is_some_and(|s| tracks(&s.files, &c.abs))
                })
                .filter(|c| !own.is_some_and(|o| o.overflow || o.paths.contains(&c.abs)))
                .filter(|c| !elsewhere(&c.abs))
                .collect();
            (fresh, self.max_total.saturating_sub(g.used))
        };
        let mut answers: Vec<(&Path, Snap)> = Vec::new();
        let (mut returned, mut kept) = (0usize, 0usize);
        for chunk in fresh
            .iter()
            .take(ASK_MAX)
            .copied()
            .collect::<Vec<_>>()
            .chunks(ASK_CHUNK)
        {
            if returned >= budget {
                break;
            }
            let rels: Vec<String> = chunk.iter().map(|c| c.rel.clone()).collect();
            for (c, answer) in chunk.iter().zip(baseline(&rels)) {
                let snap = match answer {
                    Some(Baseline::Absent) => Snap::Text(None),
                    Some(Baseline::Bytes(bytes)) => {
                        returned += bytes.len();
                        match text_diff::as_text(&bytes) {
                            Some(text)
                                if bytes.len() as u64 <= MAX_FILE_BYTES
                                    && kept + bytes.len() <= budget =>
                            {
                                kept += bytes.len();
                                Snap::Text(Some(text.to_owned()))
                            }
                            _ => continue,
                        }
                    }
                    None => continue,
                };
                answers.push((c.abs.as_path(), snap));
            }
        }
        let mut g = self.inner.lock();
        for c in &found {
            let mut pre = answers
                .iter()
                .find(|(abs, _)| *abs == c.abs)
                .map(|(_, snap)| snap.clone());
            // an answer that does not fit the turns' budget is no answer
            if pre
                .as_ref()
                .is_some_and(|p| g.used + p.bytes() > self.max_total)
            {
                pre = None;
            }
            let rec = FileRec {
                gone: absent.contains(&c),
                ..FileRec::by_command(by.clone(), c, pre)
            };
            let unknown = Snap::Unknown(Unknown::Command);
            g.track_in_session(chat_id, &root, rec.copy(), &unknown, self.max_total);
            let Some(turn) = g.open.get_mut(chat_id) else {
                continue;
            };
            if tracks(&turn.files, &c.abs) {
                continue;
            }
            let bytes = rec.pre.bytes();
            turn.files.push(rec);
            turn.bytes += bytes;
            g.used += bytes;
        }
        true
    }

    /// Takes the chat's open turn out of the store, if any file was snapshotted or a shell ran.
    /// Cheap (no file IO): call it under the runner's lock, then [`ChangeStore::finish`] outside.
    /// The open turn's change-record id for `chat_id` (the id the next `TurnChanges` carries).
    pub fn open_turn_id(&self, chat_id: &str) -> Option<String> {
        self.inner
            .lock()
            .open
            .get(chat_id)
            .map(|turn| turn.id.clone())
    }

    pub fn close_turn(&self, chat_id: &str) -> Option<ClosedTurn> {
        let mut g = self.inner.lock();
        if let Some(turns) = g.turns.get_mut(chat_id) {
            turns.running = false;
            turns.own = OwnWrites::default();
        }
        let turn = g.open.remove(chat_id)?;
        drop(g);
        Some(ClosedTurn {
            chat_id: chat_id.to_string(),
            turn,
        })
    }

    /// Reads the end images, keeps the turn for `detail`/`revert` and returns the compact
    /// summary, or `None` when no vault file changed (a turn with only a shell command, or a
    /// denied edit, shows no card).
    pub fn finish(&self, closed: ClosedTurn) -> Option<TurnChangesSummary> {
        let ClosedTurn { chat_id, mut turn } = closed;
        let mut end_bytes;
        {
            let g = self.inner.lock();
            // what is still free after this turn's own pre-images
            let free = self.max_total.saturating_sub(g.used);
            drop(g);
            let mut budget = free;
            let mut read = |f: &FileRec| {
                let end = f.read_end(true);
                if end.bytes() > budget {
                    return f.read_end(false);
                }
                budget -= end.bytes();
                end
            };
            for f in &mut turn.files {
                f.end = read(f);
            }
            settle_places(&mut turn.files, &mut read);
            // what is kept, once records got other ends or went
            end_bytes = turn.files.iter().map(|f| f.end.bytes()).sum();
            let mut budget = free.saturating_sub(end_bytes);
            // Writer stamps the notes the turn changed (a rename alone is not a change of the note),
            // and the end image of each is read again: the card, Undo and the Git history see the
            // stamped text (`vault_ops::stamp_turn_note`, spec `SPECs/note-timestamps-spec.md`)
            let changed: Vec<usize> = plan(&turn.files)
                .iter()
                .filter(|e| {
                    e.status != ChangeStatus::Deleted && content_changed(&turn.files[e.main], e)
                })
                .map(|e| e.main)
                .collect();
            for i in changed {
                let f = &mut turn.files[i];
                if f.gone {
                    // no file of the turn's
                    continue;
                }
                // the text the turn found; or, when the history of the file is lost (a shell command
                // with no baseline, a pre-image that raced its tool), only that the turn changed it
                let pre = match &f.pre {
                    // another note has the path now: its own times are in its text
                    _ if f.mixed => vault_ops::TurnPre::Changed,
                    Snap::Text(t) => vault_ops::TurnPre::Text(t.clone()),
                    Snap::Unknown(_) => vault_ops::TurnPre::Changed,
                    Snap::Opaque(_) => continue,
                };
                let end = match &f.end {
                    Snap::Text(Some(t)) => Some(t.as_str()),
                    _ => None,
                };
                if !vault_ops::stamp_turn_note(&turn.root, &f.at.rel, &pre, end) {
                    continue;
                }
                let was = f.end.bytes();
                budget += was;
                end_bytes -= was;
                f.end = f.read_end(true);
                let size = f.end.bytes();
                if size > budget {
                    f.end = f.read_end(false);
                } else {
                    budget -= size;
                    end_bytes += size;
                }
            }
        }
        let entries = plan(&turn.files);
        let summaries: Vec<FileChangeSummary> =
            entries.iter().map(|e| summary_of(&turn.files, e)).collect();
        let total = turn.bytes + end_bytes;
        let rec = Arc::new(TurnRec {
            chat_id,
            id: turn.id.clone(),
            root: turn.root,
            files: turn.files,
            folders: turn.folders,
            bash: turn.bash,
            bytes: total,
            finished_at: Instant::now(),
        });
        let mut g = self.inner.lock();
        // the pre-images were counted while open; the end images are new
        g.used += end_bytes;
        if summaries.is_empty() {
            g.used = g.used.saturating_sub(total);
            return None;
        }
        g.finished.push_back(Arc::clone(&rec));
        while g.used > self.max_total && g.finished.len() > 1 {
            let old = g.finished.pop_front().expect("len > 1");
            g.used = g.used.saturating_sub(old.bytes);
        }
        Some(TurnChangesSummary {
            turn_id: rec.id.clone(),
            files: summaries,
            bash: rec.bash,
        })
    }

    fn find(&self, chat_id: &str, turn_id: &str, root: &Path) -> Option<Arc<TurnRec>> {
        let root = root.canonicalize().ok()?;
        self.inner
            .lock()
            .finished
            .iter()
            .find(|t| t.chat_id == chat_id && t.id == turn_id && t.root == root)
            .cloned()
    }

    /// The diffs of a finished turn, or `None` when the snapshot is gone (app restart, evicted).
    pub fn detail(&self, chat_id: &str, turn_id: &str, root: &Path) -> Option<TurnChanges> {
        let t = self.find(chat_id, turn_id, root)?;
        let files = plan(&t.files)
            .iter()
            .map(|e| {
                let (rows, truncated, rendered) = shown(diff_for(&t.files, e));
                FileChange {
                    summary: summary_of(&t.files, e),
                    rows,
                    truncated,
                    rendered,
                    undo: undo_state(&t.files, e),
                    undo_why: refusal(&t.files, e).map(String::from),
                }
            })
            .collect();
        Some(TurnChanges {
            turn_id: t.id.clone(),
            files,
            bash: t.bash,
        })
    }

    /// The chat's first-touch versions against the files now, as records the turn code reads
    /// (`pre` = baseline, `end` = disk). Files are read outside the lock. `None`: this chat has
    /// no session in this vault.
    fn session_recs(&self, chat_id: &str, root: &Path) -> Option<Vec<FileRec>> {
        let root = root.canonicalize().ok()?;
        let mut recs: Vec<FileRec> = {
            let g = self.inner.lock();
            let s = g.sessions.get(chat_id).filter(|s| s.root == root)?;
            s.files.iter().map(FileRec::copy).collect()
        };
        for f in &mut recs {
            f.end = f.read_end(true);
        }
        settle_places(&mut recs, &mut |f| f.read_end(true));
        Some(recs)
    }

    /// Every note this chat changed, compact (the row above the composer). `None` when the chat
    /// has touched no file. A note edited back to its first version drops out.
    pub fn session_summary(&self, chat_id: &str, root: &Path) -> Option<SessionChangesSummary> {
        let recs = self.session_recs(chat_id, root)?;
        let files = plan(&recs).iter().map(|e| summary_of(&recs, e)).collect();
        Some(SessionChangesSummary { files })
    }

    /// The session's diffs (the "Session changes" tab), each note against its first-touch version.
    pub fn session_detail(&self, chat_id: &str, root: &Path) -> Option<SessionChanges> {
        let recs = self.session_recs(chat_id, root)?;
        let files = plan(&recs)
            .iter()
            .map(|e| {
                let (rows, truncated, rendered) = shown(diff_for(&recs, e));
                SessionFileChange {
                    summary: summary_of(&recs, e),
                    rows,
                    truncated,
                    rendered,
                }
            })
            .collect();
        Some(SessionChanges { files })
    }

    /// Restores the pre-turn content of `paths`; a moved file gets its old path back. Per path: refused
    /// when the file changed since the turn ended, when there is no pre-image, or when it is not a
    /// path of this turn. `None` when the snapshot is gone. The links a move rewrote are in files of
    /// their own, each with its own row: undoing the move alone leaves them as they are.
    pub fn revert(
        &self,
        chat_id: &str,
        turn_id: &str,
        root: &Path,
        paths: &[String],
    ) -> Option<Vec<RevertOutcome>> {
        let t = self.find(chat_id, turn_id, root)?;
        let _one_at_a_time = self.revert_lock.lock();
        let entries = plan(&t.files);
        let entry = |p: &String| entries.iter().position(|e| &t.files[e.main].at.rel == p);
        // moves go back last, the latest first: by then their old paths are free again
        let mut order: Vec<usize> = (0..paths.len()).collect();
        order.sort_by_key(|i| match entry(&paths[*i]) {
            Some(at) if t.files[entries[at].main].from.is_some() => (1, usize::MAX - at),
            _ => (0, *i),
        });
        let mut done: Vec<Option<RevertOutcome>> = vec![None; paths.len()];
        for i in order {
            let (result, message) = match entry(&paths[i]) {
                Some(at) => self.revert_one(&t, &entries[at]),
                None => (
                    RevertResult::Unavailable,
                    Some("not changed in this turn".to_string()),
                ),
            };
            done[i] = Some(RevertOutcome {
                path: paths[i].clone(),
                result,
                message,
            });
        }
        let done: Vec<RevertOutcome> = done.into_iter().flatten().collect();
        if done.iter().any(|o| o.result == RevertResult::Reverted) {
            remove_made_folders(&t);
        }
        Some(done)
    }

    fn revert_one(&self, t: &TurnRec, e: &Entry) -> (RevertResult, Option<String>) {
        let said = |text: &str| Some(text.to_string());
        match undo_state(&t.files, e) {
            UndoState::Reverted => return (RevertResult::Reverted, None),
            UndoState::Unavailable => {
                let why = refusal(&t.files, e)
                    .unwrap_or("no copy from before the turn, or not only the agent's changes");
                return (RevertResult::Unavailable, said(why));
            }
            UndoState::ChangedSince => {
                return (RevertResult::ChangedSince, said("file changed since"))
            }
            UndoState::Available => {}
        }
        // the old side of a guessed rename is written before its new side is removed
        for i in e.from.into_iter().chain([e.main]) {
            let f = &t.files[i];
            let undone = match &f.from {
                Some(old) => move_back(&t.root, f, old),
                None => restore(&t.root, f),
            };
            if let Err(why) = undone {
                return (RevertResult::Failed, Some(why));
            }
            f.reverted.store(true, Ordering::SeqCst);
            if let Some(old) = &f.from {
                let mut g = self.inner.lock();
                if let Some(s) = g.sessions.get_mut(&t.chat_id).filter(|s| s.root == t.root) {
                    follow(&mut s.files, &f.at, old);
                }
            }
        }
        (RevertResult::Reverted, None)
    }
}

/// Gives a moved file its old path back, with the text the turn found when that was changed too. Never
/// over another file: the content is at one of the two paths at every moment.
fn move_back(root: &Path, f: &FileRec, old: &Place) -> Result<(), String> {
    let same = confined(root, &f.at)?;
    let was = tool_place(root, &old.rel).ok_or("the old path cannot be written")?;
    vault_ops::create_parent(&was.abs).map_err(|e| e.to_string())?;
    if !relocate::put_back(&same, &was.abs).map_err(|e| e.to_string())? {
        return Err("another file has the old path".into());
    }
    crate::vault_events::moved(root, &f.at.rel, &old.rel);
    match &f.pre {
        Snap::Text(Some(text)) if f.pre != f.end => {
            vault_ops::write_note_at(root, &was.abs, text, vault_ops::Origin::Mechanical)
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        _ => Ok(()),
    }
}

/// The folders the turn made for files that are gone again go with them, those that are empty: a folder
/// can hold a name (a skill's) that would stay taken.
fn remove_made_folders(t: &TurnRec) {
    for dir in t.folders.iter().rev() {
        let _ = crate::open_folder::remove_dir(dir);
    }
}

/// The path of a file as a tool said it, with its links resolved already: only checked to be one of the
/// vault a turn may change, never looked up again (a disk that ignores case would answer the spelling
/// it has now, not the one a move gives).
fn tool_place(root: &Path, rel: &str) -> Option<Place> {
    vault_ops::confine(root, rel).ok()?;
    Some(Place {
        rel: rel.to_string(),
        abs: root.join(rel),
    })
}

/// The path of a record, confined again at the moment of writing.
fn confined(root: &Path, at: &Place) -> Result<PathBuf, String> {
    let c = vault_ops::confine(root, &at.abs.to_string_lossy()).map_err(|e| e.to_string())?;
    if c.abs != at.abs && !relocate::same_entry(&c.abs, &at.abs) {
        return Err("the path now resolves elsewhere".into());
    }
    Ok(at.abs.clone())
}

/// Writes the pre-image back (atomic write, parent folders recreated) or removes the file the
/// turn created. The path is confined again at the moment of writing.
fn restore(root: &Path, f: &FileRec) -> Result<(), String> {
    let abs = confined(root, &f.at)?;
    match &f.pre {
        Snap::Text(Some(text)) => {
            vault_ops::create_parent(&abs).map_err(|e| e.to_string())?;
            // not recorded as a self-write: the watcher reports it like any external edit, so an
            // open tab reloads
            // the Undo is not an update of the note (`Origin::Mechanical`): written as the turn found it
            vault_ops::write_note_at(root, &abs, text, vault_ops::Origin::Mechanical)
                .map_err(|e| e.to_string())?;
        }
        Snap::Text(None) => vault_ops::remove_file(&abs).map_err(|e| e.to_string())?,
        Snap::Opaque(_) | Snap::Unknown(_) => return Err("no copy from before the turn".into()),
    }
    Ok(())
}

#[cfg(test)]
#[path = "changes_tests.rs"]
mod tests;
