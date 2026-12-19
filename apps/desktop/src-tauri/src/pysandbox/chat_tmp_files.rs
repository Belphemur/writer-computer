//! The chat's temp storage as the agent's three tools see it (ADR 2026-12-18 "Give the agent its
//! chat's temp storage through Writer's own tools, never as a path"): `list`, `read` and `write`
//! over a [`TempRoot`] and a path relative to it. Tauri-free, nothing here logs a path, a name or
//! content. This is the whole of the agent's way in: no path is handed out, so a chat can name
//! only its own storage (the root is the chat's, given by the app, never by a call's arguments).
//!
//! A path is resolved one component at a time, each opened relative to its parent's descriptor
//! with `O_NOFOLLOW` (the way `tree_walk` walks), so a link a script planted anywhere on the way
//! is refused, never followed, and a folder swapped for a link between two steps is refused too.
//! Refused, each with one line: an absolute path, a `..`, an empty name, a link, a file with more
//! than one hard link (a run cannot see one either, `chat_tmp::Room`), a special file. A leading
//! `$TMPDIR/` is dropped (a run's result shows the folder as `$TMPDIR`).

use super::chat_tmp::{self, TempRoot, Used, TMPDIR_NAME};
use super::{nofollow, tree_walk};
use std::ffi::CStr;
use std::os::fd::{AsRawFd, OwnedFd, RawFd};
use std::os::unix::fs::FileExt;

/// The most of a text file one call gives back, in bytes (cut at a character boundary), when
/// `limit` asks for it. Under the 200 KiB a tool's result is cut at (`cli::mcp::MAX_RESULT_BYTES`,
/// with room for the lines that say where the page is), so a page is never cut a second time by
/// the route.
pub const MAX_TEXT_BYTES: usize = 192 * 1024;
/// A page when `limit` is not given: a full page is about 50k tokens, which can pass a tool
/// result's default cap in the backend (Claude Code's), so the default is a third of it.
pub const DEFAULT_TEXT_BYTES: usize = 64 * 1024;
/// The most of any other binary file one call gives back, and the most a write takes.
pub const MAX_BINARY_BYTES: u64 = 5 << 20;
/// The most of an image one call gives back: the model API refuses an image over 5 MiB as base64
/// (which is 4 bytes for 3), and one it refuses would fail every later turn of the chat.
pub const MAX_IMAGE_BYTES: u64 = MAX_BINARY_BYTES / 4 * 3;
/// The most entries of one folder a listing shows; the rest is counted.
pub const MAX_LISTED: usize = 1000;
/// The most names of one folder a listing reads to count the rest.
const MAX_SCANNED: usize = chat_tmp::MAX_ENTRIES;
/// The least a page takes: room for any one character.
const MIN_PAGE_BYTES: usize = 4;
/// What a file takes on disk is a whole number of these (the room check counts disk blocks).
const BLOCK_BYTES: u64 = 4096;
/// How much of a file is looked at to tell text from binary and to sniff its type.
const SNIFF_BYTES: usize = 8192;

/// The line a call that runs as no chat is refused with (the `writer` command in a terminal, an
/// outside client): the storage is a chat's.
pub const NO_CHAT: &str = "there is no chat temp storage here: it belongs to a Writer chat";

/// The line `list` and `read` are refused with while a run that holds a secret is in flight: until
/// the scan of the folder for the secret has run (`TempRoot::remove_files_with_secrets`) a file
/// may hold its value, and a name may be it. `write` is not refused: it returns nothing of the
/// storage, only its own size.
pub const SECRET_RUN: &str = "the temp storage cannot be read while a run that was given a secret is in flight: try again when the run ends";

/// The line `list` and `read` are refused with for the rest of the chat, once a process of a run
/// outlived it ([`TempRoot::taint`]): it may still be writing, and no scan can say the folder is clean.
pub const TAINTED: &str = "the temp storage cannot be read for the rest of this chat: a process of an earlier run is still alive and may still be writing";

/// What kind of entry a listing line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    File,
    Folder,
    Link,
    Other,
}

impl Kind {
    pub fn word(self) -> &'static str {
        match self {
            Kind::File => "file",
            Kind::Folder => "folder",
            Kind::Link => "link",
            Kind::Other => "other",
        }
    }
}

/// One entry of a listed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub name: String,
    pub kind: Kind,
    pub size: u64,
    /// Seconds since the epoch.
    pub modified: i64,
}

/// One level of the storage ([`list`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// At most [`MAX_LISTED`], by name.
    pub items: Vec<Item>,
    /// How many more entries the folder holds (at least, when `unread`).
    pub more: usize,
    /// The folder held more names than a listing reads, or one could not be read in full.
    pub unread: bool,
    /// What the whole storage takes, and the cap.
    pub used: Option<Used>,
    pub cap: u64,
}

/// A page of a text file ([`read`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub text: String,
    /// Where the page starts (at a character boundary, at or after the offset asked for).
    pub offset: u64,
    /// Where the page ends: the byte after its last (at a character boundary), so `text` is the
    /// file's bytes from `offset` to here, as they are.
    pub end: u64,
    /// The file's size.
    pub total: u64,
    /// Where the next page starts; `None` when this one reaches the end.
    pub next: Option<u64>,
}

/// A file given back as it is ([`read`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Read {
    Text(Page),
    /// An image a model sees; the type is sniffed from the bytes.
    Image {
        mime: String,
        bytes: Vec<u8>,
    },
    /// Any other binary file, as the protocol's embedded resource.
    Binary {
        mime: String,
        bytes: Vec<u8>,
    },
}

/// What a write did ([`write`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    pub size: u64,
    /// A file was there and is replaced.
    pub replaced: bool,
}

/// `path` as components: the leading `$TMPDIR/` dropped, `.` and doubled slashes skipped, and an
/// absolute path, a `..`, a NUL or (unless `folder`, where the storage's own root is meant) an
/// empty name refused.
fn parts(path: &str, folder: bool) -> Result<Vec<&str>, String> {
    // after the `$TMPDIR/` the doubled slashes are skipped, as in the middle of a path
    let rest = match path.strip_prefix(&format!("{TMPDIR_NAME}/")) {
        Some(rest) => rest.trim_start_matches('/'),
        None if path == TMPDIR_NAME => "",
        None => path,
    };
    if rest.contains('\0') {
        return Err("the path holds a NUL character".into());
    }
    if rest.starts_with('/') {
        return Err(
            "an absolute path is refused: give the path relative to the temp storage".into(),
        );
    }
    let mut out = Vec::new();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => return Err("a `..` is refused: the path stays inside the temp storage".into()),
            name => out.push(name),
        }
    }
    if out.is_empty() && !folder {
        return Err("a file name is needed".into());
    }
    Ok(out)
}

/// `path` as the tools name it back to the agent: relative to the storage, the leading
/// `$TMPDIR/` dropped, joined by `/`. `None` for a path that is refused.
pub fn relative(path: &str) -> Option<String> {
    parts(path, true).ok().map(|p| p.join("/"))
}

/// What a failed open said, in one line (never the path).
fn why(code: i32, what: &str) -> String {
    match code {
        libc::ENOENT => format!("no such {what}"),
        // a link where a name was, or a file where a folder is needed
        libc::ELOOP | libc::ENOTDIR | libc::EMLINK => {
            format!("a link, or a file where a folder is needed, is in the path: refused ({what})")
        }
        libc::EACCES | libc::EPERM => format!("the {what} cannot be read"),
        libc::ENAMETOOLONG => "a name in the path is too long".into(),
        _ => format!("the {what} could not be opened"),
    }
}

/// The storage's root as a descriptor, or why not.
fn open_root(root: &TempRoot) -> Result<OwnedFd, String> {
    root.open_dir()
        .ok_or_else(|| chat_tmp::REPLACED.to_string())
}

fn stat_at(dir: RawFd, name: &CStr) -> Option<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: a name we own, a stat buffer we own, a descriptor that is open
    (unsafe { libc::fstatat(dir, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } == 0)
        .then_some(st)
}

fn kind_of(st: &libc::stat) -> Kind {
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => Kind::File,
        libc::S_IFDIR => Kind::Folder,
        libc::S_IFLNK => Kind::Link,
        _ => Kind::Other,
    }
}

/// A regular file with one name only: what a tool reads or replaces. The line says which rule an
/// entry broke.
fn plain_file(st: &libc::stat) -> Result<(), String> {
    match kind_of(st) {
        Kind::File if st.st_nlink > 1 => {
            Err("a file with more than one hard link is refused".into())
        }
        Kind::File => Ok(()),
        Kind::Folder => Err("that is a folder: list it with temp_list".into()),
        Kind::Link => Err("a link is refused".into()),
        Kind::Other => Err("a special file is refused".into()),
    }
}

/// A folder under `from`, each step opened without following a link (`with` made, as a write needs).
fn open_folder(from: &OwnedFd, parts: &[&str], make: bool) -> Result<OwnedFd, String> {
    nofollow::open_dir_at(from.as_raw_fd(), parts, make).map_err(|e| why(e, "folder"))
}

/// Why a read or a listing is refused now: the folder may hold a secret's value, or a name made of
/// it. A run in flight ends ([`SECRET_RUN`]); a taint does not ([`TAINTED`]), so it is told first.
fn closed_to_reads(root: &TempRoot) -> Result<(), String> {
    if root.tainted() {
        return Err(TAINTED.into());
    }
    if root.secret_run_in_flight() {
        return Err(SECRET_RUN.into());
    }
    Ok(())
}

/// What a read or listing saw of the secret runs before it touched the folder: the count of those
/// that began. The result is handed back only if no run is in flight and none began meanwhile, so
/// a run that began after the first look and was scanned before the last cannot pass both.
struct ReadWindow(u64);

impl ReadWindow {
    fn open(root: &TempRoot) -> Result<Self, String> {
        let starts = root.secret_starts();
        closed_to_reads(root)?;
        Ok(ReadWindow(starts))
    }

    /// Call after the bytes are collected: nothing of them is returned unless this is `Ok`.
    fn close(self, root: &TempRoot) -> Result<(), String> {
        closed_to_reads(root)?;
        if root.secret_starts() != self.0 {
            return Err(SECRET_RUN.into());
        }
        Ok(())
    }
}

/// One level of the storage: `path` is a folder relative to it (empty or `$TMPDIR`: the storage
/// itself). At most [`MAX_LISTED`] entries by name, the rest counted, and what the whole storage
/// takes against its cap.
pub fn list(root: &TempRoot, path: &str) -> Result<Listing, String> {
    list_with(root, path, &|| {})
}

/// [`list`] with a seam between the look and the last check (tests begin a run there).
fn list_with(root: &TempRoot, path: &str, between: &dyn Fn()) -> Result<Listing, String> {
    let parts = parts(path, true)?;
    let window = ReadWindow::open(root)?;
    let base = open_root(root)?;
    let dir = open_folder(&base, &parts, false)?;
    let read = tree_walk::read_names(dir.as_raw_fd(), MAX_SCANNED)
        .ok_or_else(|| "the folder could not be listed".to_string())?;
    let mut names = read.names;
    names.sort();
    let more = names.len().saturating_sub(MAX_LISTED);
    let items = names
        .iter()
        .take(MAX_LISTED)
        .filter_map(|name| {
            let st = stat_at(dir.as_raw_fd(), name)?;
            Some(Item {
                name: name.to_string_lossy().into_owned(),
                kind: kind_of(&st),
                size: u64::try_from(st.st_size).unwrap_or(0),
                modified: st.st_mtime,
            })
        })
        .collect();
    between();
    // again, after the look: a run given a secret may have begun (and ended) meanwhile
    window.close(root)?;
    Ok(Listing {
        items,
        more,
        unread: read.cut || read.failed,
        used: root.used(),
        cap: chat_tmp::CAP_BYTES,
    })
}

/// How a file's first bytes read.
enum Sniffed {
    Text,
    Image(&'static str),
    Binary(&'static str),
}

/// Text, an image or other binary, from the bytes, never the name. `cut` says the bytes are the
/// start of a longer file (a character may be split at their end).
fn sniff(head: &[u8], cut: bool) -> Sniffed {
    if let Some(ext) = crate::attachments::sniff_extension(head) {
        // an SVG is text a model reads as such
        if ext != "svg" {
            let native = crate::agent::files::native_type(&format!("x.{ext}"));
            let mime = crate::attachments::mime_for_extension(ext)
                .or(native.map(|(_, mime)| mime))
                .unwrap_or("application/octet-stream");
            let model_sees =
                native.is_some_and(|(kind, _)| kind == crate::agent::files::FileKind::Image);
            return if model_sees {
                Sniffed::Image(mime)
            } else {
                Sniffed::Binary(mime)
            };
        }
    }
    let text = !head.contains(&0)
        && match std::str::from_utf8(head) {
            Ok(_) => true,
            // a character split by the end of what was looked at is not a sign of binary
            Err(e) => cut && e.error_len().is_none() && e.valid_up_to() + 4 > head.len(),
        };
    if text {
        Sniffed::Text
    } else {
        Sniffed::Binary("application/octet-stream")
    }
}

/// A UTF-8 continuation byte.
fn is_continuation(b: u8) -> bool {
    b & 0b1100_0000 == 0b1000_0000
}

/// The file at `path` as it is. Text comes in pages of at most `limit` bytes (default and most
/// [`MAX_TEXT_BYTES`]) from byte `offset`, cut at a character boundary, with the file's size and
/// where the next page starts. An image or other binary comes whole up to [`MAX_BINARY_BYTES`],
/// its type sniffed from its bytes; a larger one is refused with its size and type.
pub fn read(
    root: &TempRoot,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<Read, String> {
    read_with(root, path, offset, limit, &|| {})
}

/// [`read`] with a seam between the read and the last check (tests begin a run there).
fn read_with(
    root: &TempRoot,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
    between: &dyn Fn(),
) -> Result<Read, String> {
    let window = ReadWindow::open(root)?;
    let got = read_once(root, path, offset, limit)?;
    between();
    // again, after the read: a run given a secret may have begun (and ended) meanwhile
    window.close(root)?;
    Ok(got)
}

fn read_once(
    root: &TempRoot,
    path: &str,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<Read, String> {
    let parts = parts(path, false)?;
    let (name, folders) = parts.split_last().expect("a file name was required");
    let base = open_root(root)?;
    let dir = open_folder(&base, folders, false)?;
    // a pipe is refused by its type below, never waited on
    let (file, st) = nofollow::open_file_at(dir.as_raw_fd(), name).map_err(|e| why(e, "file"))?;
    plain_file(&st)?;
    let total = u64::try_from(st.st_size).unwrap_or(0);
    let mut head = vec![0u8; SNIFF_BYTES.min(usize::try_from(total).unwrap_or(SNIFF_BYTES))];
    let n =
        read_fully(&file, &mut head, 0).map_err(|_| "the file could not be read".to_string())?;
    head.truncate(n);
    let mut sniffed = sniff(&head, total > head.len() as u64);
    if matches!(sniffed, Sniffed::Text) {
        // the start of a file says little of the rest: a page that is not valid UTF-8 is a binary
        // file, given back as it is, never with its bytes replaced
        match read_page(&file, total, offset, limit)? {
            Paged::Text(page) => return Ok(Read::Text(page)),
            Paged::NotText => sniffed = Sniffed::Binary("application/octet-stream"),
        }
    }
    match sniffed {
        Sniffed::Image(mime) if total > MAX_IMAGE_BYTES => Err(format!(
            "the image is {total} bytes ({mime}), over the {} bytes that make 5 MiB as base64, the most a model takes: cut or convert it in a run_python script",
            MAX_IMAGE_BYTES
        )),
        Sniffed::Binary(mime) if total > MAX_BINARY_BYTES => Err(format!(
            "the file is {total} bytes ({mime}), over the {} MiB one call gives back: cut or convert it in a run_python script",
            MAX_BINARY_BYTES >> 20
        )),
        sniffed => {
            let mut bytes = vec![0u8; usize::try_from(total).unwrap_or(0)];
            let n = read_fully(&file, &mut bytes, 0)
                .map_err(|_| "the file could not be read".to_string())?;
            bytes.truncate(n);
            Ok(match sniffed {
                Sniffed::Image(mime) => Read::Image {
                    mime: mime.into(),
                    bytes,
                },
                Sniffed::Binary(mime) => Read::Binary {
                    mime: mime.into(),
                    bytes,
                },
                Sniffed::Text => unreachable!("text is paged above"),
            })
        }
    }
}

/// Reads up to `buf.len()` bytes at `at`, as many as the file has.
fn read_fully(file: &std::fs::File, buf: &mut [u8], at: u64) -> std::io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match file.read_at(&mut buf[done..], at + done as u64)? {
            0 => break,
            n => done += n,
        }
    }
    Ok(done)
}

/// What a page of a text file came to.
enum Paged {
    Text(Page),
    /// The bytes of the page are not valid UTF-8: the file is not text.
    NotText,
}

/// A page of at most `limit` bytes from `offset`: the start moves on to the next character when
/// `offset` is inside one (looked at first, so what follows is sized from the real start), the end
/// moves back to a character boundary, and the page is the file's bytes exactly or `NotText`.
fn read_page(
    file: &std::fs::File,
    total: u64,
    offset: Option<u64>,
    limit: Option<u64>,
) -> Result<Paged, String> {
    let unreadable = |_| "the file could not be read".to_string();
    let offset = offset.unwrap_or(0);
    if offset > total {
        return Err(format!(
            "offset {offset} is past the end of the file ({total} bytes)"
        ));
    }
    let limit = usize::try_from(limit.unwrap_or(DEFAULT_TEXT_BYTES as u64))
        .unwrap_or(MAX_TEXT_BYTES)
        .clamp(MIN_PAGE_BYTES, MAX_TEXT_BYTES);
    // an offset inside a character starts at the next one: at most three continuation bytes
    let mut lead = [0u8; 3];
    let looked = if offset > 0 {
        read_fully(file, &mut lead, offset).map_err(unreadable)?
    } else {
        0
    };
    let skip = lead[..looked]
        .iter()
        .take_while(|b| is_continuation(**b))
        .count();
    let start = offset + skip as u64;
    // three bytes more than the page, to know whether the cut splits a character
    let mut body = vec![0u8; limit + 3];
    let got = read_fully(file, &mut body, start).map_err(unreadable)?;
    body.truncate(got);
    let mut end = body.len().min(limit);
    // a page that stops inside a character stops before it
    while end > 0 && end < body.len() && is_continuation(body[end]) {
        end -= 1;
    }
    // no whole character at the start (a stray continuation byte): not text
    if end == 0 && !body.is_empty() {
        return Ok(Paged::NotText);
    }
    let Ok(text) = std::str::from_utf8(&body[..end]) else {
        return Ok(Paged::NotText);
    };
    let next = start + end as u64;
    Ok(Paged::Text(Page {
        text: text.to_owned(),
        offset: start,
        end: next,
        total,
        next: (next < total).then_some(next),
    }))
}

/// Writes `bytes` to the file at `path` (made, or replaced), up to [`MAX_BINARY_BYTES`]: the
/// storage's room is looked at first (`TempRoot::check_room`, the line a run gets), the parent
/// folders are made, and the file is written to a temp file in the same folder and renamed over
/// the name, so a reader never sees half of it and a link or hard link a script put at the name is
/// replaced, never written through. A name that is a folder, a link, a special file or a
/// hard-linked file is refused.
pub fn write(root: &TempRoot, path: &str, bytes: &[u8]) -> Result<Written, String> {
    write_within(
        root,
        path,
        bytes,
        chat_tmp::CAP_BYTES,
        chat_tmp::MAX_ENTRIES,
    )
}

/// [`write`] with the storage's bounds given (tests use small ones).
pub(super) fn write_within(
    root: &TempRoot,
    path: &str,
    bytes: &[u8],
    cap: u64,
    max_entries: usize,
) -> Result<Written, String> {
    let parts = parts(path, false)?;
    let (name, folders) = parts.split_last().expect("a file name was required");
    if bytes.len() as u64 > MAX_BINARY_BYTES {
        return Err(format!(
            "{} bytes is over the {} MiB one write takes",
            bytes.len(),
            MAX_BINARY_BYTES >> 20
        ));
    }
    // one write at a time: the look at the room and the commit are one step
    let _one_write = root.write_lock();
    // the storage's room with what this write adds: the file on disk (whole blocks) and its entry,
    // and every folder of its path as if new (an entry each). A file that is replaced counts as
    // added too: its temp file is written beside it before the rename, so that is the peak.
    root.check_room_for(
        cap,
        max_entries,
        chat_tmp::Adds {
            bytes: (bytes.len() as u64).div_ceil(BLOCK_BYTES) * BLOCK_BYTES,
            entries: 1 + folders.len(),
        },
    )?;
    let base = open_root(root)?;
    let dir = open_folder(&base, folders, true)?;
    let name = nofollow::cstring(name).map_err(|e| why(e, "file"))?;
    let replaced = match stat_at(dir.as_raw_fd(), &name) {
        Some(st) => {
            plain_file(&st)?;
            true
        }
        None => false,
    };
    let temp = nofollow::cstring(&format!(".writing-{}", uuid::Uuid::new_v4().simple()))
        .map_err(|e| why(e, "file"))?;
    let made = nofollow::open_at(
        dir.as_raw_fd(),
        &temp,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        0o600,
    )
    .map_err(|e| why(e, "file"))?;
    let file = std::fs::File::from(made);
    let outcome = write_all_at(&file, bytes).and_then(|()| {
        // SAFETY: names we own, relative to an open descriptor
        let renamed = unsafe {
            libc::renameat(
                dir.as_raw_fd(),
                temp.as_ptr(),
                dir.as_raw_fd(),
                name.as_ptr(),
            )
        };
        if renamed == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    });
    if outcome.is_err() {
        // SAFETY: a name we own, relative to an open descriptor
        unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0) };
    }
    outcome.map_err(|e| why(e.raw_os_error().unwrap_or(0), "file"))?;
    Ok(Written {
        size: bytes.len() as u64,
        replaced,
    })
}

fn write_all_at(file: &std::fs::File, bytes: &[u8]) -> std::io::Result<()> {
    file.write_all_at(bytes, 0)
}

#[cfg(test)]
#[path = "chat_tmp_files_tests.rs"]
mod tests;
