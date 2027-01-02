//! Files in an agent chat, images and PDFs (spec `SPECs/native-agent-spec.md` "Files in the
//! composer", `SPECs/pdf-spec.md` "Agent attachments"). Tauri-free. The one path a file takes to the
//! model, for every chat, backend and door (ADR 2026-12-31, images in a server's chats).
//!
//! - Where a pasted, dropped or received file lives: next to the chat notes, in the hidden `assets/`
//!   folder of the chat's folder (`<project>/.chats/assets/`, or `.writer/chats/assets/` at the vault
//!   root), never in the visible attachments folder; saving goes through the one image write path
//!   (`attachments::save_chat_file`: size, confinement, no clobber).
//! - What the model gets: each image as a native `image` block and each PDF as a native `document`
//!   block (base64) next to the text ([`load_message`]), checked first: may the model read it
//!   ([`refuse_unreadable`]), how many, how large. A picture over what a provider takes is sent as a
//!   smaller copy; the file in the vault stays as it came. This is the only file that names the
//!   `image` crate.
//! - The lines about the files in the prompt of a caller that has no pane ([`with_file_lines`], twin of
//!   `buildPrompt` in `features/agent/web/lib/context-text.ts`).
//!
//! Types, limits and words are `shared/agent-chat-files.json`. What a file is, is said by its first
//! bytes, never by who sent it.

use super::backend::{self, AgentModel};
use super::chat_store;
use super::events::ContextRef;
use super::title::mention_token;
use crate::attachments::{self, Saved, Source};
use crate::dropped;
use crate::features::HostKind;
use base64::Engine as _;
use image::{DynamicImage, ImageDecoder as _, ImageFormat, ImageReader};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, LazyLock};

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Shared {
    media_types: BTreeMap<String, String>,
    document_media_types: BTreeMap<String, String>,
    references: References,
    replayed: String,
    cannot_read: ByKind,
    refused: RefusedWords,
    #[serde(flatten)]
    limits: Limits,
}

#[derive(serde::Deserialize)]
struct References {
    header: String,
    #[serde(flatten)]
    line: ByKind,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct RefusedWords {
    no_name: String,
    unsupported: String,
    too_large: ByKind,
    too_many: String,
    total_too_large: String,
}

impl RefusedWords {
    /// No name is known here: a sentence of this file can reach a log or another device.
    fn fill(&self, words: &str, limit: u64) -> String {
        words
            .replace("{file}", &self.no_name)
            .replace("{limit}", &limit.to_string())
    }
}

#[derive(serde::Deserialize)]
struct ByKind {
    image: String,
    document: String,
}

impl ByKind {
    fn of(&self, kind: FileKind) -> &str {
        match kind {
            FileKind::Image => &self.image,
            FileKind::Document => &self.document,
        }
    }
}

/// What one message may carry (`shared/agent-chat-files.json`), in bytes of file and pixels. A door
/// that is told a size before it has the bytes asks [`Limits::refuse_declared`] first.
#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    document_max_bytes: u64,
    pub max_files: usize,
    /// All files of one message, as they came.
    pub max_received_bytes: u64,
    /// All files of one message, as they are sent (a large picture is sent smaller).
    pub max_sent_bytes: u64,
    image_sent_max_bytes: usize,
    image_sent_max_side: u32,
    image_shrunk_side: u32,
    image_decode_max_side: u32,
    image_decode_max_memory: u64,
}

impl Limits {
    /// The largest file of this kind a chat takes here: a server also has its read limit
    /// (`code_files::max_read_bytes`), as each file enters the vault's history for good.
    pub fn file_max_bytes(&self, kind: FileKind) -> u64 {
        let cap = match kind {
            FileKind::Image => attachments::max_bytes(),
            FileKind::Document => self.document_max_bytes,
        };
        match HostKind::running() {
            HostKind::Desktop => cap,
            HostKind::Host => cap.min(crate::code_files::max_read_bytes()),
        }
    }

    /// What a message of files of these sizes is refused for, before any byte is here.
    pub fn refuse_declared(&self, files: &[(FileKind, u64)]) -> Result<(), FileRefused> {
        self.refuse_count(files.len())?;
        for (kind, size) in files {
            if *size > self.file_max_bytes(*kind) {
                return Err(self.too_large(*kind));
            }
        }
        // sizes a sender claims: they may not add up
        let total = files.iter().fold(0u64, |n, (_, s)| n.saturating_add(*s));
        if total > self.max_received_bytes {
            return Err(FileRefused::TotalTooLarge {
                limit: self.max_received_bytes,
            });
        }
        Ok(())
    }

    fn refuse_count(&self, files: usize) -> Result<(), FileRefused> {
        if files > self.max_files {
            return Err(FileRefused::TooMany {
                limit: self.max_files,
            });
        }
        Ok(())
    }

    fn too_large(&self, kind: FileKind) -> FileRefused {
        FileRefused::TooLarge {
            kind,
            limit: self.file_max_bytes(kind),
        }
    }
}

static SHARED: LazyLock<Shared> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../shared/agent-chat-files.json"))
        .expect("shared/agent-chat-files.json is valid")
});

/// What one message may carry.
pub fn limits() -> &'static Limits {
    &SHARED.limits
}

/// Which native block a file becomes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Image,
    Document,
}

impl FileKind {
    /// The reference to a file of this kind at `path` (vault-relative).
    pub fn context_ref(self, path: String) -> ContextRef {
        match self {
            Self::Image => ContextRef::Image { path },
            Self::Document => ContextRef::Document { path },
        }
    }
}

/// Why a message with files does not go. The whole message is refused, its text too. `Display` is the
/// sentence the user reads; a door with words of its own matches the variant. Only [`Self::class`] is
/// ever logged: the sentence can hold a path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRefused {
    /// The model says it reads no such file (`model` as the lists show it).
    CannotRead {
        model: String,
        kind: FileKind,
    },
    /// Its bytes are none of the types a chat takes, or say they are more than there is.
    Unsupported,
    /// The iPhone's own picture format, which no model reads and Writer cannot convert.
    Heic,
    /// One file is over `limit` bytes.
    TooLarge {
        kind: FileKind,
        limit: u64,
    },
    /// A picture that is too large to send and cannot be made smaller (an animation, one that cannot
    /// be read, or more pixels than the decoder may take).
    CannotShrink,
    TooMany {
        limit: usize,
    },
    /// The files of the message are over `limit` bytes together.
    TotalTooLarge {
        limit: u64,
    },
    /// A file the message names is not in the vault (any more).
    Missing {
        path: String,
    },
    /// A file could not be saved or read.
    Io(String),
}

const MIB: u64 = 1024 * 1024;

impl std::fmt::Display for FileRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let words = &SHARED.refused;
        match self {
            Self::CannotRead { model, kind } => {
                f.write_str(&SHARED.cannot_read.of(*kind).replace("{model}", model))
            }
            Self::Unsupported => f.write_str(&words.fill(&words.unsupported, 0)),
            Self::Heic => f.write_str("HEIC pictures cannot be read. Send it as JPEG or PNG"),
            Self::TooLarge { kind, limit } => {
                f.write_str(&words.fill(words.too_large.of(*kind), limit / MIB))
            }
            Self::CannotShrink => {
                f.write_str("The picture is too large and could not be made smaller")
            }
            Self::TooMany { limit } => f.write_str(&words.fill(&words.too_many, *limit as u64)),
            Self::TotalTooLarge { limit } => {
                f.write_str(&words.fill(&words.total_too_large, limit / MIB))
            }
            Self::Missing { path } => write!(f, "The file {path} is no longer there"),
            Self::Io(why) => f.write_str(why),
        }
    }
}

impl From<FileRefused> for String {
    fn from(e: FileRefused) -> String {
        e.to_string()
    }
}

impl FileRefused {
    /// The reason in a word, for the log: no name, path or model.
    pub fn class(&self) -> &'static str {
        match self {
            Self::CannotRead { .. } => "the model cannot read it",
            Self::Unsupported => "type",
            Self::Heic => "heic",
            Self::TooLarge { .. } => "size",
            Self::CannotShrink => "not shrunk",
            Self::TooMany { .. } => "count",
            Self::TotalTooLarge { .. } => "total size",
            Self::Missing { .. } => "missing",
            Self::Io(_) => "io",
        }
    }
}

/// A saved chat file (image or PDF) as the composer needs it: the vault-relative path (what the
/// draft keeps and the chat note embeds) and the file name (the chip label).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatFile {
    pub path: String,
    pub name: String,
    /// Copied into the chat's assets (false: it was already in the vault and is referenced).
    pub copied: bool,
    pub is_dir: bool,
}

impl From<Saved> for ChatFile {
    fn from(s: Saved) -> Self {
        Self {
            path: s.rel_path,
            name: s.file_name,
            copied: true,
            is_dir: false,
        }
    }
}

/// Folder of the pasted images inside a chats folder.
pub const ASSETS_DIR: &str = "assets";

/// The block kind and `media_type` of a lowercase extension when the model can read it.
fn native_extension(ext: &str) -> Option<(FileKind, &'static str)> {
    let image = SHARED.media_types.get(ext).map(|m| (FileKind::Image, m));
    let document = || {
        let media = SHARED.document_media_types.get(ext)?;
        Some((FileKind::Document, media))
    };
    image.or_else(document).map(|(kind, m)| (kind, m.as_str()))
}

/// The block kind and `media_type` of a file name when the model can read it.
pub fn native_type(name: &str) -> Option<(FileKind, &'static str)> {
    native_extension(&Path::new(name).extension()?.to_str()?.to_ascii_lowercase())
}

/// What a file is said to be by who sent it, for a door that asks before its bytes are here: its media
/// type when that is one a chat takes, else its name. Only a claim: what it is, [`kinds_of_new`] says. A
/// picture no model reads is a picture too, so that it is refused in the words for it.
pub fn claimed_kind(media: Option<&str>, name: &str) -> Option<FileKind> {
    let media = media.unwrap_or_default();
    let media = media.split(';').next().unwrap_or_default().trim();
    let image = |m: &str| m.get(..6).is_some_and(|m| m.eq_ignore_ascii_case("image/"));
    let mut documents = SHARED.document_media_types.values();
    let ext = Path::new(name).extension().and_then(|e| e.to_str());
    let heic = |ext: &str| ["heic", "heif"].iter().any(|h| ext.eq_ignore_ascii_case(h));
    if image(media) {
        Some(FileKind::Image)
    } else if documents.any(|m| m.eq_ignore_ascii_case(media)) {
        Some(FileKind::Document)
    } else if ext.is_some_and(heic) {
        Some(FileKind::Image)
    } else {
        native_type(name).map(|(kind, _)| kind)
    }
}

/// What `bytes` are, by their first ones: the extension, the block kind and the `media_type`.
fn sniff(bytes: &[u8]) -> Result<(&'static str, FileKind, &'static str), FileRefused> {
    let ext = attachments::sniff_extension(bytes).ok_or(FileRefused::Unsupported)?;
    if ext == "heic" {
        return Err(FileRefused::Heic);
    }
    let (kind, media) = native_extension(ext).ok_or(FileRefused::Unsupported)?;
    Ok((ext, kind, media))
}

/// One file ready for the backend: an `image` or a `document` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePart {
    pub kind: FileKind,
    pub media_type: &'static str,
    /// Standard base64 of the file (shared: a message can be handed over twice).
    pub data: Arc<str>,
}

/// One user message on its way to claude: the prompt text and its file blocks. Queued, replayed
/// after a respawn and encoded as one unit, so a file never travels without its text.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Outgoing {
    pub text: String,
    pub files: Vec<FilePart>,
    /// The id the pane knows the message by, named when it is dropped unwritten (`HandOff`);
    /// `None` for a message of Writer's own (the answer to a card).
    pub message_id: Option<String>,
    /// Written as a plain line carrying this `uuid`, so the CLI's echo of it is the receipt (a
    /// message sent while a turn ran, `Session::queue_line`; it keeps the id through a replay).
    pub receipt: Option<String>,
    /// The id a turn-starting message is delivered under, given when it is first written and kept
    /// through a replay, so a backend that tracks items by id (OpenCode) sees a re-send as the
    /// same item and a new message as a new one.
    pub start: Option<String>,
    /// The secret notes this message carries (claimed from the chat when it was made): given back
    /// to the chat when the message is dropped without being written.
    pub notes: Vec<String>,
}

impl Outgoing {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            files: Vec::new(),
            message_id: None,
            receipt: None,
            start: None,
            notes: Vec::new(),
        }
    }
}

/// The vault-relative folder (existing or not) that holds the pasted images of a chat folder.
pub fn assets_folder(root: &Path, project_path: Option<&str>) -> Result<String, String> {
    let dir = chat_store::chats_dir(root, project_path).map_err(|e| e.to_string())?;
    let rel = dir
        .strip_prefix(root)
        .map_err(|_| "the chats folder is outside the vault".to_string())?;
    let rel = rel.to_string_lossy().replace('\\', "/");
    Ok(format!("{rel}/{ASSETS_DIR}"))
}

/// The longest stem of a saved file, in bytes: a file system takes 255 for a whole name, and the
/// extension, a number for a taken name and a temporary suffix come on top.
const STEM_MAX_BYTES: usize = 180;

/// The name a file of `kind` with the extension `ext` is saved under when its sender called it
/// `given`: one safe file name, which keeps the extension it was given when that says the same type.
fn saved_name(given: &str, ext: &str, kind: FileKind, media: &str) -> String {
    let clean = attachments::sanitize_name(given.trim_end_matches(['/', '\\']));
    let path = Path::new(&clean);
    let part = |p: Option<&std::ffi::OsStr>| p.and_then(|p| p.to_str()).map(str::to_string);
    let said = native_type(&clean).map(|(_, said)| said);
    // an extension of no type a chat takes is a part of the name
    let stem = said.and_then(|_| part(path.file_stem()));
    let stem = stem.unwrap_or_else(|| clean.clone());
    let own = part(path.extension()).filter(|_| said == Some(media));
    let ext = own.as_deref().unwrap_or(ext);
    let stem = stem[..stem.floor_char_boundary(STEM_MAX_BYTES)].trim_end_matches(['.', ' ']);
    let stem = match (stem, kind) {
        ("", FileKind::Image) => "image",
        ("", FileKind::Document) => "document",
        (stem, _) => stem,
    };
    format!("{stem}.{ext}")
}

/// Saves the bytes of a pasted, browser-dropped or received file into the chat's assets folder. It
/// gets the extension of what it is when `name` says otherwise.
pub fn save_bytes(
    root: &Path,
    project_path: Option<&str>,
    name: &str,
    bytes: &[u8],
) -> Result<Saved, FileRefused> {
    if let Some((kind, _)) = native_type(name) {
        limits().refuse_declared(&[(kind, bytes.len() as u64)])?;
    }
    let (ext, kind, media) = sniff(bytes)?;
    limits().refuse_declared(&[(kind, bytes.len() as u64)])?;
    let name = saved_name(name, ext, kind, media);
    let folder = assets_folder(root, project_path).map_err(FileRefused::Io)?;
    attachments::save_chat_file(root, &folder, &name, Source::Bytes(bytes))
        .map_err(|e| FileRefused::Io(e.to_string()))
}

/// A file or folder dropped from the OS onto the composer, any type. Already inside the vault: not
/// copied, the path comes back to be mentioned (`copied` false). From outside: copied into the
/// chat's assets folder (`dropped::copy_file`: secret names and the shared cap refused, no clobber);
/// a folder from outside is refused. Images and PDFs keep their size rules.
pub fn import_path(
    root: &Path,
    project_path: Option<&str>,
    source: &Path,
) -> Result<ChatFile, String> {
    match dropped::classify(root, source)? {
        dropped::Dropped::InVault { rel, is_dir } => {
            let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
            if !is_dir && crate::code_files::is_secret_name(&name) {
                return Err(format!("{name} looks like a secret"));
            }
            Ok(ChatFile {
                path: rel,
                name,
                copied: false,
                is_dir,
            })
        }
        dropped::Dropped::Outside { is_dir: true } => {
            Err("folders from outside the vault can't be added; drag one from the sidebar".into())
        }
        dropped::Dropped::Outside { is_dir: false } => {
            let name = source
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .ok_or_else(|| "the dropped item has no name".to_string())?;
            if let Some((kind, _)) = native_type(&name) {
                let size = std::fs::metadata(source).map_or(0, |m| m.len());
                limits().refuse_declared(&[(kind, size)])?;
            }
            let folder = assets_folder(root, project_path)?;
            dropped::copy_file(root, &folder, source).map(ChatFile::from)
        }
    }
}

/// The rule of a model that cannot read a file: only a "no" of its backend's list refuses. A model
/// the list does not have, or one it says nothing of, gets the file, and the provider's own error
/// shows if it does not take it.
pub fn refuse_unreadable(
    models: &[AgentModel],
    running: Option<&str>,
    kinds: impl IntoIterator<Item = FileKind>,
) -> Result<(), FileRefused> {
    let Some(model) = running.and_then(|name| backend::model_running(models, name)) else {
        return Ok(());
    };
    let refused = kinds.into_iter().find(|kind| {
        let reads = match kind {
            FileKind::Image => model.images,
            FileKind::Document => model.pdfs,
        };
        reads == Some(false)
    });
    refused.map_or(Ok(()), |kind| {
        Err(FileRefused::CannotRead {
            model: model.label.clone(),
            kind,
        })
    })
}

/// The kinds of the files `refs` name.
pub fn kinds_of(refs: &[ContextRef]) -> impl Iterator<Item = FileKind> + '_ {
    refs.iter()
        .filter_map(|r| named_file(r).map(|(kind, _)| kind))
}

/// The vault-relative paths of the files `refs` name.
pub fn paths_of(refs: &[ContextRef]) -> impl Iterator<Item = &str> {
    refs.iter()
        .filter_map(|r| named_file(r).map(|(_, path)| path))
}

fn named_file(r: &ContextRef) -> Option<(FileKind, &str)> {
    match r {
        ContextRef::Image { path } => Some((FileKind::Image, path)),
        ContextRef::Document { path } => Some((FileKind::Document, path)),
        _ => None,
    }
}

/// A file a door brings with a message: its bytes, and the name it should get (never a path: what a
/// sender wrote is made one safe file name). Its type is what the bytes are.
#[derive(Clone, PartialEq, Eq)]
pub struct NewFile {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// No name and no byte of it: this can end up in a log.
impl std::fmt::Debug for NewFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewFile")
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// The kinds of files not saved yet, or why one of them is not taken.
pub fn kinds_of_new(files: &[NewFile]) -> Result<Vec<FileKind>, FileRefused> {
    let kinds = files
        .iter()
        .map(|f| sniff(&f.bytes).map(|(_, kind, _)| kind));
    kinds.collect()
}

/// [`load_message`] of a message that brings no new file.
pub fn load_parts(root: &Path, refs: &[ContextRef]) -> Result<Vec<FilePart>, FileRefused> {
    load_message(root, refs, &[])
}

/// The file parts of a message: the files its refs name, read from the vault (confined), then the
/// `new` ones, which are not saved yet. Count, type and size are checked, and a picture that is too
/// large for a provider is made smaller. One that is gone, too large or of no type the model reads is
/// an error: a message is never sent silently without a file of it. Blocking.
pub fn load_message(
    root: &Path,
    refs: &[ContextRef],
    new: &[NewFile],
) -> Result<Vec<FilePart>, FileRefused> {
    let mut named: Vec<(FileKind, &str)> = Vec::new();
    for file in refs.iter().filter_map(named_file) {
        if !named.iter().any(|(_, path)| *path == file.1) {
            named.push(file);
        }
    }
    // before any of them is opened: refs can name any number
    limits().refuse_count(named.len() + new.len())?;
    let mut sizes = Vec::new();
    let mut opened = Vec::new();
    for (kind, path) in named {
        let missing = || FileRefused::Missing { path: path.into() };
        let at = crate::vault_ops::confine(root, path)
            .map_err(|e| FileRefused::Io(e.to_string()))?
            .abs;
        // one open file is measured and read, and no link is followed to it (`open_folder`)
        let file = crate::open_folder::open(&at).map_err(|_| missing())?;
        sizes.push((kind, file.metadata().map_err(|_| missing())?.len()));
        opened.push((kind, file));
    }
    let new_kinds = kinds_of_new(new)?;
    sizes.extend(
        new_kinds
            .iter()
            .copied()
            .zip(new.iter().map(|f| f.bytes.len() as u64)),
    );
    limits().refuse_declared(&sizes)?;

    let mut out = Parts::default();
    for (kind, file) in opened {
        // it may have grown since it was measured
        let cap = limits().file_max_bytes(kind);
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(file, cap + 1), &mut bytes)
            .map_err(|e| FileRefused::Io(e.to_string()))?;
        if bytes.len() as u64 > cap {
            return Err(limits().too_large(kind));
        }
        if sniff(&bytes)?.1 != kind {
            return Err(FileRefused::Unsupported);
        }
        out.add(&bytes)?;
    }
    for file in new {
        out.add(&file.bytes)?;
    }
    Ok(out.parts)
}

#[derive(Default)]
struct Parts {
    parts: Vec<FilePart>,
    sent: u64,
}

impl Parts {
    fn add(&mut self, bytes: &[u8]) -> Result<(), FileRefused> {
        let (ext, kind, media) = sniff(bytes)?;
        let smaller = match kind {
            FileKind::Image => smaller(bytes, ext)?,
            FileKind::Document => None,
        };
        let (bytes, media_type) = match &smaller {
            Some((bytes, media)) => (bytes.as_slice(), *media),
            None => (bytes, media),
        };
        self.sent += bytes.len() as u64;
        if self.sent > limits().max_sent_bytes {
            return Err(FileRefused::TotalTooLarge {
                limit: limits().max_sent_bytes,
            });
        }
        self.parts.push(FilePart {
            kind,
            media_type,
            data: base64::engine::general_purpose::STANDARD
                .encode(bytes)
                .into(),
        });
        Ok(())
    }
}

// -------------------------------------------------------------------------------- smaller copies

/// Held while a picture is decoded and encoded: one at a time, so a message of ten photos, or ten
/// chats, take the memory of one.
static SHRINKING: Mutex<()> = Mutex::new(());

/// JPEG qualities tried in turn until the copy fits.
const QUALITIES: [u8; 3] = [85, 70, 50];

/// The copy of a picture that is sent when the picture itself is over what a provider takes (its
/// bytes or its sides); `None`: it is sent as it is. A picture that cannot be read but is small is
/// the provider's to judge.
fn smaller(bytes: &[u8], ext: &str) -> Result<Option<(Vec<u8>, &'static str)>, FileRefused> {
    let limits = limits();
    let heavy = bytes.len() > limits.image_sent_max_bytes;
    let format = match ext {
        "png" => ImageFormat::Png,
        "jpg" => ImageFormat::Jpeg,
        // its decoder takes the memory a chunk claims before it reads it
        "webp" if !webp_holds_its_chunks(bytes) => return Err(FileRefused::Unsupported),
        "webp" => ImageFormat::WebP,
        // a GIF: no decoder for it is built in, and the copy would lose its movement
        _ => {
            let wide = gif_side(bytes).is_some_and(|side| side > limits.image_sent_max_side);
            return if heavy || wide {
                Err(FileRefused::CannotShrink)
            } else {
                Ok(None)
            };
        }
    };
    let mut allowed = image::Limits::no_limits();
    allowed.max_alloc = Some(limits.image_decode_max_memory);
    let reader = || {
        let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
        reader.limits(allowed.clone());
        reader
    };
    let side = match reader().into_dimensions() {
        Ok((w, h)) => w.max(h),
        Err(image::ImageError::Limits(_)) => return Err(FileRefused::CannotShrink),
        Err(_) if heavy => return Err(FileRefused::CannotShrink),
        Err(_) => return Ok(None),
    };
    if !heavy && side <= limits.image_sent_max_side {
        return Ok(None);
    }
    if side > limits.image_decode_max_side {
        return Err(FileRefused::CannotShrink);
    }
    let _one = SHRINKING.lock();
    let shrunk = shrink(reader(), limits).map_err(|e| {
        // the class of the error only: its text can quote the file
        log::warn!(target: "agent", "agent: a picture was not made smaller ({})", class_of(&e));
        FileRefused::CannotShrink
    })?;
    let (copy, ext) = shrunk.ok_or(FileRefused::CannotShrink)?;
    let (_, media) = native_extension(ext).ok_or(FileRefused::Unsupported)?;
    log::debug!(target: "agent", "agent: a picture of {} bytes is sent as {}", bytes.len(), copy.len());
    Ok(Some((copy, media)))
}

fn class_of(e: &image::ImageError) -> &'static str {
    match e {
        image::ImageError::Decoding(_) => "decoding",
        image::ImageError::Encoding(_) => "encoding",
        image::ImageError::Limits(_) => "limits",
        image::ImageError::Unsupported(_) => "unsupported",
        image::ImageError::Parameter(_) => "parameter",
        image::ImageError::IoError(_) => "io",
    }
}

/// The copy: upright (the photo's own rotation applied) and at most `image_shrunk_side` a side. A
/// JPEG, or a PNG when parts of it are transparent; one that is too heavy as a PNG is a JPEG on white.
/// `None`: no encoding of it is small enough.
fn shrink(
    reader: ImageReader<Cursor<&[u8]>>,
    limits: &Limits,
) -> image::ImageResult<Option<(Vec<u8>, &'static str)>> {
    let mut decoder = reader.into_decoder()?;
    let orientation = decoder.orientation()?;
    // `into_decoder` bounds what the decoder takes for itself, not the pixels it gives back
    if decoder.total_bytes() > limits.image_decode_max_memory {
        return Err(image::ImageError::Limits(
            image::error::LimitError::from_kind(image::error::LimitErrorKind::InsufficientMemory),
        ));
    }
    let mut picture = DynamicImage::from_decoder(decoder)?;
    let side = limits.image_shrunk_side;
    if picture.width().max(picture.height()) > side {
        picture = picture.thumbnail(side, side);
    }
    picture.apply_orientation(orientation);
    let fits = |bytes: &Vec<u8>| bytes.len() <= limits.image_sent_max_bytes;
    if picture.color().has_alpha() {
        let mut rgba = picture.to_rgba8();
        if rgba.pixels().any(|p| p.0[3] != u8::MAX) {
            let mut png = Vec::new();
            picture.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)?;
            if fits(&png) {
                return Ok(Some((png, "png")));
            }
            for pixel in rgba.pixels_mut() {
                let [r, g, b, a] = pixel.0.map(u32::from);
                let on_white = |c: u32| ((c * a + 255 * (255 - a)) / 255) as u8;
                pixel.0 = [on_white(r), on_white(g), on_white(b), u8::MAX];
            }
        }
        picture = DynamicImage::ImageRgba8(rgba);
    }
    let picture = picture.into_rgb8();
    for quality in QUALITIES {
        let mut jpeg = Vec::new();
        let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality);
        picture.write_with_encoder(encoder)?;
        if fits(&jpeg) {
            return Ok(Some((jpeg, "jpg")));
        }
    }
    Ok(None)
}

/// Is every chunk of this WebP as long as it says it is? (`RIFF`, size, `WEBP`, then chunks of a
/// four-letter name, a size and that many bytes, padded to an even number.)
fn webp_holds_its_chunks(bytes: &[u8]) -> bool {
    let size_at = |at: usize| -> Option<usize> {
        let size = bytes.get(at..at + 4)?.first_chunk()?;
        usize::try_from(u32::from_le_bytes(*size)).ok()
    };
    let end = size_at(4).map_or(0, |riff| riff.saturating_add(8).min(bytes.len()));
    let mut at = 12;
    while at + 8 <= end {
        let Some(size) = size_at(at + 4).filter(|size| *size <= bytes.len() - at - 8) else {
            return false;
        };
        at += 8 + size + size % 2;
    }
    true
}

/// The longer side a GIF gives in its header.
fn gif_side(bytes: &[u8]) -> Option<u32> {
    let [w0, w1, h0, h1] = *bytes.get(6..10)?.first_chunk()?;
    Some(u32::from(
        u16::from_le_bytes([w0, w1]).max(u16::from_le_bytes([h0, h1])),
    ))
}

// --------------------------------------------------------------------------- the lines of the files

/// `path` (vault-relative) as the agent's process sees it, twin of `relativeToCwd` in
/// `features/agent/web/lib/context-text.ts`.
fn relative_to_cwd(path: &str, project: Option<&str>) -> String {
    if path.starts_with('/') {
        return path.to_string();
    }
    let split = |p: &str| -> Vec<String> {
        let parts = p.split('/').filter(|s| !s.is_empty());
        parts.map(str::to_string).collect()
    };
    let (base, parts) = (split(project.unwrap_or_default()), split(path));
    let common = base.iter().zip(&parts).take_while(|(a, b)| a == b).count();
    let mut out = vec!["..".to_string(); base.len() - common];
    out.extend_from_slice(&parts[common..]);
    if out.is_empty() {
        return ".".to_string();
    }
    out.join("/")
}

/// Does the text start with a `/command`? The backend expands it only at the very start, and a block
/// after it would become its arguments (the rule of `buildPrompt`).
fn starts_with_command(text: &str) -> bool {
    static COMMAND: LazyLock<regex_lite::Regex> = LazyLock::new(|| {
        regex_lite::Regex::new(r"^/[A-Za-z0-9][A-Za-z0-9_:.-]*$").expect("command regex")
    });
    let text = super::chat_fold::trim_note_ws(text);
    let token = text
        .split(super::chat_fold::note_ws)
        .next()
        .unwrap_or_default();
    COMMAND.is_match(token.trim_end_matches(|c| ".,;:!?)]}'\"`>*~".contains(c)))
}

/// How a file of an earlier message is named to a session that gets that message as text only: it can
/// open the file with its read tool, from the folder of its `project`.
pub fn replayed_line(path: &str, project: Option<&str>) -> String {
    let path = relative_to_cwd(path, project);
    SHARED.replayed.replace("{path}", &path)
}

/// `prompt` with the line of each file `refs` name in its `<references>` block, or in one it starts:
/// how the model, and a later turn that no longer carries the file, can name and read it again. A
/// line the prompt has already (a pane writes those of its own files) does not come twice.
pub fn with_file_lines(prompt: &str, refs: &[ContextRef], project: Option<&str>) -> String {
    if starts_with_command(prompt) {
        return prompt.to_string();
    }
    let words = &SHARED.references;
    let line = |(kind, path): (FileKind, &str)| {
        let token = mention_token(&relative_to_cwd(path, project));
        words.line.of(kind).replace("{token}", &token)
    };
    let mut lines: Vec<String> = Vec::new();
    for line in refs.iter().filter_map(named_file).map(line) {
        if !lines.contains(&line) {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return prompt.to_string();
    }
    let open = format!("<references>\n{}\n", words.header);
    let close = "\n</references>";
    // the last one: what the user typed comes before the block
    let block = prompt.rfind(&open).and_then(|at| {
        let from = at + open.len();
        Some((from, from + prompt[from..].find(close)?))
    });
    let Some((from, end)) = block else {
        return format!("{prompt}\n\n{open}{}{close}", lines.join("\n"));
    };
    lines.retain(|line| !prompt[from..end].lines().any(|there| there == line));
    let (before, after) = prompt.split_at(end);
    let added: String = lines.iter().map(|l| format!("\n{l}")).collect();
    format!("{before}{added}{after}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0x0d, b'I', b'H', b'D', b'R',
    ];

    fn media(name: &str) -> Option<&'static str> {
        native_type(name).map(|(_, m)| m)
    }

    fn vault() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        (dir, root)
    }

    #[test]
    fn the_model_reads_png_jpg_gif_and_webp_only() {
        assert_eq!(media("a.PNG"), Some("image/png"));
        assert_eq!(media("a.jpeg"), Some("image/jpeg"));
        assert_eq!(media("a.jpg"), Some("image/jpeg"));
        assert_eq!(media("a.gif"), Some("image/gif"));
        assert_eq!(media("a.webp"), Some("image/webp"));
        for no in ["a.svg", "a.heic", "a.bmp", "a.avif", "a.md", "a"] {
            assert_eq!(media(no), None, "{no}");
        }
    }

    #[test]
    fn every_native_type_is_an_importable_image_type() {
        for ext in SHARED.media_types.keys() {
            assert!(
                attachments::image_extension(&format!("x.{ext}")).is_some(),
                "{ext} is not in shared/attachments.json"
            );
        }
    }

    #[test]
    fn the_model_reads_pdfs_as_documents() {
        assert_eq!(
            native_type("a.PDF"),
            Some((FileKind::Document, "application/pdf"))
        );
        assert_eq!(native_type("a.png").map(|t| t.0), Some(FileKind::Image));
        assert_eq!(media("a.pdf"), Some("application/pdf"));
        assert_eq!(native_type("a.docx"), None);
        // what is said of a file that is not here yet: its type goes before its name
        for (media, name, kind) in [
            (
                Some("application/pdf"),
                "scan.png",
                Some(FileKind::Document),
            ),
            (
                Some("Application/PDF; x=1"),
                "scan",
                Some(FileKind::Document),
            ),
            (Some("image/heic"), "a", Some(FileKind::Image)),
            (
                Some("application/octet-stream"),
                "a.pdf",
                Some(FileKind::Document),
            ),
            (None, "a.JPG", Some(FileKind::Image)),
            (None, "IMG.HEIC", Some(FileKind::Image)),
            (Some("application/zip"), "a.zip", None),
            (Some(""), "", None),
        ] {
            assert_eq!(claimed_kind(media, name), kind, "{media:?} {name}");
        }
    }

    #[test]
    fn every_document_type_is_a_listed_document_extension() {
        for ext in SHARED.document_media_types.keys() {
            assert!(
                attachments::is_document_name(&format!("x.{ext}")),
                "{ext} is not in shared/attachments.json documentExtensions"
            );
        }
        // one PDF at its cap is a message at its cap
        assert!(limits().file_max_bytes(FileKind::Document) <= limits().max_sent_bytes);
    }

    #[test]
    fn pasted_images_go_to_the_hidden_chat_assets_folder() {
        let (_d, root) = vault();
        let saved = save_bytes(&root, None, "Pasted image 1.png", PNG).unwrap();
        assert_eq!(saved.rel_path, ".writer/chats/assets/Pasted image 1.png");
        assert_eq!(std::fs::read(&saved.abs_path).unwrap(), PNG);
        // a second one with the same name does not overwrite
        let again = save_bytes(&root, None, "Pasted image 1.png", PNG).unwrap();
        assert_eq!(again.rel_path, ".writer/chats/assets/Pasted image 1 1.png");
        // a project's chats live in its own `.chats`
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let p = save_bytes(&root, Some("Projects/Demo"), "a.png", PNG).unwrap();
        assert_eq!(p.rel_path, "Projects/Demo/.chats/assets/a.png");
        assert!(
            !root.join("attachments").exists(),
            "never the visible folder"
        );
    }

    #[test]
    fn unsupported_and_oversize_images_are_refused_with_a_sentence() {
        let (_d, root) = vault();
        let refused = |name: &str, bytes: &[u8]| {
            save_bytes(&root, None, name, bytes)
                .unwrap_err()
                .to_string()
        };
        for e in [
            refused("a.svg", b"<svg/>"),
            refused("a.txt", b"x"),
            refused("a.png", b"<html></html>"),
        ] {
            assert!(e.contains("not an image or PDF a chat can read"), "{e}");
        }
        let heic = refused("a.png", b"\0\0\0\x1cftypheic....");
        assert!(heic.contains("Send it as JPEG or PNG"), "{heic}");
        let big = vec![0u8; attachments::max_bytes() as usize + 1];
        let e = refused("big.png", &big);
        assert!(e.contains("over the"), "{e}");
        assert!(!root.join(".writer/chats/assets/big.png").exists());
    }

    #[test]
    fn a_pdf_is_saved_beside_images_and_refused_over_the_cap() {
        let (_d, root) = vault();
        let saved = save_bytes(&root, None, "paper.pdf", b"%PDF-1.7 x").unwrap();
        assert_eq!(saved.rel_path, ".writer/chats/assets/paper.pdf");
        let big = vec![0u8; limits().file_max_bytes(FileKind::Document) as usize + 1];
        let e = save_bytes(&root, None, "big.pdf", &big)
            .unwrap_err()
            .to_string();
        assert!(e.contains("PDF limit"), "{e}");
        assert!(!root.join(".writer/chats/assets/big.pdf").exists());
    }

    #[test]
    fn a_dropped_file_is_copied_by_path() {
        let (_d, root) = vault();
        let outside = tempfile::tempdir().unwrap();
        let src = outside.path().join("shot.png");
        std::fs::write(&src, PNG).unwrap();
        let saved = import_path(&root, None, &src).unwrap();
        assert_eq!(saved.path, ".writer/chats/assets/shot.png");
        assert!(saved.copied && !saved.is_dir);
    }

    #[test]
    fn any_file_type_is_copied_from_outside_and_referenced_in_place_inside() {
        let (_d, root) = vault();
        let outside = tempfile::tempdir().unwrap();
        let zip = outside.path().join("data.zip");
        std::fs::write(&zip, b"PK").unwrap();
        let copied = import_path(&root, None, &zip).unwrap();
        assert_eq!(copied.path, ".writer/chats/assets/data.zip");
        assert!(copied.copied);
        // a clash gets a suffix
        assert_eq!(
            import_path(&root, None, &zip).unwrap().path,
            ".writer/chats/assets/data 1.zip"
        );
        // inside the vault: no copy, the same path back; a folder too
        std::fs::create_dir_all(root.join("docs")).unwrap();
        std::fs::write(root.join("docs/n.md"), "x").unwrap();
        let note = import_path(&root, None, &root.join("docs/n.md")).unwrap();
        assert_eq!(
            (note.path.as_str(), note.copied, note.is_dir),
            ("docs/n.md", false, false)
        );
        let dir = import_path(&root, None, &root.join("docs")).unwrap();
        assert_eq!(
            (dir.path.as_str(), dir.copied, dir.is_dir),
            ("docs", false, true)
        );
        assert!(!root.join(".writer/chats/assets/n.md").exists());
    }

    /// What a file is matters where a model gets it as a block; a dropped file of any other type, or
    /// one whose bytes are not what its name says, is still copied as it is.
    #[test]
    fn a_dropped_file_that_is_no_image_keeps_its_name_and_its_bytes() {
        let (_d, root) = vault();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let outside = tempfile::tempdir().unwrap();
        for (name, bytes) in [
            ("data.zip", &b"PK\x03\x04"[..]),
            ("notes.txt", b"plain words"),
            ("page.svg", b"<svg/>"),
            ("Makefile", b"all:"),
            ("odd.png", b"\x01\x02"),
            ("odd.pdf", b"no pdf"),
        ] {
            let from = outside.path().join(name);
            std::fs::write(&from, bytes).unwrap();
            for (project, folder) in [
                (None, ".writer/chats/assets"),
                (Some("Projects/Demo"), "Projects/Demo/.chats/assets"),
            ] {
                let copied = import_path(&root, project, &from).unwrap();
                assert_eq!(copied.path, format!("{folder}/{name}"));
                assert_eq!(std::fs::read(root.join(&copied.path)).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn secret_names_folders_from_outside_and_over_cap_files_are_refused() {
        let (_d, root) = vault();
        let outside = tempfile::tempdir().unwrap();
        let env = outside.path().join(".env.local");
        std::fs::write(&env, "K=1").unwrap();
        assert!(import_path(&root, None, &env)
            .unwrap_err()
            .contains("secret"));
        std::fs::write(root.join("passwords.txt"), "k").unwrap();
        assert!(import_path(&root, None, &root.join("passwords.txt")).is_err());
        assert!(import_path(&root, None, outside.path())
            .unwrap_err()
            .contains("folders from outside"));
        let big = outside.path().join("big.bin");
        std::fs::File::create(&big)
            .unwrap()
            .set_len(attachments::max_file_bytes() + 1)
            .unwrap();
        assert!(import_path(&root, None, &big)
            .unwrap_err()
            .contains("25 MB"));
        assert!(!root.join(".writer/chats/assets").exists());
    }

    #[test]
    fn parts_are_read_from_the_vault_and_deduplicated() {
        let (_d, root) = vault();
        std::fs::create_dir_all(root.join("pics")).unwrap();
        std::fs::write(root.join("pics/a.png"), PNG).unwrap();
        let r = |p: &str| ContextRef::Image { path: p.into() };
        let parts = load_parts(
            &root,
            &[
                r("pics/a.png"),
                r("pics/a.png"),
                ContextRef::Note {
                    path: "n.md".into(),
                },
            ],
        )
        .unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, FileKind::Image);
        assert_eq!(parts[0].media_type, "image/png");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&*parts[0].data)
                .unwrap(),
            PNG
        );
    }

    #[test]
    fn a_pdf_ref_becomes_a_document_part_and_a_mismatched_ref_fails() {
        let (_d, root) = vault();
        std::fs::write(root.join("a.pdf"), b"%PDF-1.7 hello").unwrap();
        std::fs::write(root.join("a.png"), PNG).unwrap();
        let doc = |p: &str| ContextRef::Document { path: p.into() };
        let parts = load_parts(&root, &[doc("a.pdf"), doc("a.pdf")]).unwrap();
        assert_eq!(parts.len(), 1);
        assert_eq!(parts[0].kind, FileKind::Document);
        assert_eq!(parts[0].media_type, "application/pdf");
        assert_eq!(
            base64::engine::general_purpose::STANDARD
                .decode(&*parts[0].data)
                .unwrap(),
            b"%PDF-1.7 hello"
        );
        // a ref of the wrong kind never sends a block of another kind
        assert!(load_parts(&root, &[doc("a.png")]).is_err());
        let img = [ContextRef::Image {
            path: "a.pdf".into(),
        }];
        assert!(load_parts(&root, &img).is_err());
        // an escaping or missing PDF fails the send
        assert!(load_parts(&root, &[doc("../x.pdf")]).is_err());
        assert!(load_parts(&root, &[doc("gone.pdf")]).is_err());
        // order is the order attached
        let both = load_parts(
            &root,
            &[
                ContextRef::Image {
                    path: "a.png".into(),
                },
                doc("a.pdf"),
            ],
        )
        .unwrap();
        assert_eq!(both[0].kind, FileKind::Image);
        assert_eq!(both[1].kind, FileKind::Document);
    }

    #[test]
    fn a_missing_escaping_or_unreadable_image_fails_the_send() {
        let (_d, root) = vault();
        let r = |p: &str| [ContextRef::Image { path: p.into() }];
        assert!(load_parts(&root, &r("gone.png")).is_err());
        assert!(load_parts(&root, &r("../x.png")).is_err());
        std::fs::write(root.join("a.svg"), "<svg/>").unwrap();
        assert!(load_parts(&root, &r("a.svg")).is_err());
        // no image refs: nothing to read, nothing to fail
        assert_eq!(load_parts(&root, &[]).unwrap(), vec![]);
    }

    // ---- limits, the model's word, smaller copies, lines (ADR 2026-12-31) ----

    fn new_file(name: &str, bytes: &[u8]) -> NewFile {
        NewFile {
            name: name.into(),
            bytes: bytes.to_vec(),
        }
    }

    fn decoded(part: &FilePart) -> Vec<u8> {
        let engine = base64::engine::general_purpose::STANDARD;
        engine.decode(&*part.data).unwrap()
    }

    fn one(root: &Path, bytes: &[u8]) -> Result<FilePart, FileRefused> {
        Ok(load_message(root, &[], &[new_file("a", bytes)])?.remove(0))
    }

    fn encoded(picture: &DynamicImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Vec::new();
        picture
            .write_to(&mut Cursor::new(&mut out), format)
            .unwrap();
        out
    }

    /// Pixels no encoder makes small.
    fn noise(w: u32, h: u32) -> image::RgbaImage {
        let mut seed = 0x2545_F491u32;
        image::RgbaImage::from_fn(w, h, |_, _| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            image::Rgba(seed.to_le_bytes())
        })
    }

    /// A phone held upright: the sensor's picture lies on its side and says so (orientation 6: turn
    /// it clockwise). Its left third is red, which is the top once it is upright.
    fn phone_photo(w: u32, h: u32) -> Vec<u8> {
        use image::ImageEncoder as _;
        let picture = image::RgbImage::from_fn(w, h, |x, _| {
            if x < w / 3 {
                image::Rgb([220, 20, 20])
            } else {
                image::Rgb([20, 20, 220])
            }
        });
        let mut exif = b"II*\0\x08\0\0\0\x01\0".to_vec();
        exif.extend_from_slice(&[0x12, 0x01, 3, 0, 1, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0, 0]);
        let mut out = Vec::new();
        let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90);
        encoder.set_exif_metadata(exif).unwrap();
        picture.write_with_encoder(encoder).unwrap();
        out
    }

    #[test]
    fn a_phone_photo_is_sent_smaller_and_upright_and_its_file_is_not_touched() {
        let (_d, root) = vault();
        let photo = phone_photo(4032, 3024);
        let saved = save_bytes(&root, None, "photo.jpg", &photo).unwrap();
        let refs = [FileKind::Image.context_ref(saved.rel_path)];
        let part = load_parts(&root, &refs).unwrap().remove(0);
        assert_eq!(part.media_type, "image/jpeg");
        let sent = image::load_from_memory(&decoded(&part)).unwrap().to_rgb8();
        assert_eq!(sent.dimensions(), (1932, 2576));
        let (top, bottom) = (sent.get_pixel(900, 200), sent.get_pixel(900, 2300));
        assert!(top.0[0] > 180 && bottom.0[2] > 180, "{top:?} {bottom:?}");
        assert_eq!(std::fs::read(&saved.abs_path).unwrap(), photo);
    }

    #[test]
    fn a_picture_within_the_limits_goes_as_it_is() {
        let (_d, root) = vault();
        let photo = phone_photo(3000, 40);
        assert_eq!(decoded(&one(&root, &photo).unwrap()), photo);
        // one that cannot be read is the provider's to judge
        assert_eq!(decoded(&one(&root, PNG).unwrap()), PNG);
        assert_eq!(
            one(&root, b"GIF89a\x10\0\x10\0").unwrap().media_type,
            "image/gif"
        );
    }

    #[test]
    fn a_transparent_picture_stays_a_png_until_that_is_too_heavy() {
        let (_d, root) = vault();
        let clear = image::RgbaImage::from_pixel(3200, 20, image::Rgba([0, 0, 0, 0]));
        let sent = one(&root, &encoded(&clear.into(), ImageFormat::Png)).unwrap();
        assert_eq!(sent.media_type, "image/png");
        assert_eq!(
            image::load_from_memory(&decoded(&sent)).unwrap().width(),
            2576
        );
        // an alpha channel with nothing transparent in it is no transparency
        let opaque = image::RgbaImage::from_pixel(3200, 20, image::Rgba([9, 9, 9, 255]));
        let sent = one(&root, &encoded(&opaque.into(), ImageFormat::Png)).unwrap();
        assert_eq!(sent.media_type, "image/jpeg");
        let heavy = encoded(&noise(1500, 1500).into(), ImageFormat::Png);
        assert!(heavy.len() > limits().image_sent_max_bytes);
        let sent = one(&root, &heavy).unwrap();
        assert_eq!(sent.media_type, "image/jpeg");
        assert!(decoded(&sent).len() <= limits().image_sent_max_bytes);
    }

    #[test]
    fn a_webp_is_made_smaller_too() {
        let (_d, root) = vault();
        let wide = image::RgbImage::from_pixel(3100, 16, image::Rgb([1, 2, 3]));
        let sent = one(&root, &encoded(&wide.into(), ImageFormat::WebP)).unwrap();
        assert_eq!(sent.media_type, "image/jpeg");
    }

    /// What a header claims is checked before anything of that size is allocated.
    #[test]
    fn a_picture_that_claims_too_many_pixels_and_a_large_gif_are_refused() {
        let (_d, root) = vault();
        let mut bomb = phone_photo(16, 16);
        let frame = bomb.windows(2).position(|w| w == [0xff, 0xc0]).unwrap();
        let side = 60_000u16.to_be_bytes();
        bomb[frame + 5..frame + 7].copy_from_slice(&side);
        bomb[frame + 7..frame + 9].copy_from_slice(&side);
        assert_eq!(one(&root, &bomb), Err(FileRefused::CannotShrink));
        assert_eq!(
            one(&root, b"GIF89a\xff\xff\x10\0"),
            Err(FileRefused::CannotShrink)
        );
        let mut heavy = b"GIF89a\x10\0\x10\0".to_vec();
        heavy.resize(limits().image_sent_max_bytes + 1, 0);
        assert_eq!(one(&root, &heavy), Err(FileRefused::CannotShrink));
    }

    #[test]
    fn count_and_totals_are_checked_over_named_and_new_files() {
        let (_d, root) = vault();
        let named: Vec<ContextRef> = (0..6)
            .map(|i| {
                let path = format!("{i}.png");
                std::fs::write(root.join(&path), PNG).unwrap();
                ContextRef::Image { path }
            })
            .collect();
        let new = |n: usize| vec![new_file("a.png", PNG); n];
        assert_eq!(load_message(&root, &named, &new(4)).unwrap().len(), 10);
        assert_eq!(
            load_message(&root, &named, &new(5)),
            Err(FileRefused::TooMany { limit: 10 })
        );
        let pdf = |mib: usize| {
            let mut bytes = b"%PDF-1.7".to_vec();
            bytes.resize(mib << 20, 0);
            new_file("a.pdf", &bytes)
        };
        assert_eq!(
            load_message(&root, &[], &[pdf(12), pdf(12)]),
            Err(FileRefused::TotalTooLarge { limit: 22 << 20 })
        );
        let mib = 1024 * 1024;
        let declared = [(FileKind::Image, 40 * mib), (FileKind::Image, 21 * mib)];
        assert_eq!(
            limits().refuse_declared(&declared),
            Err(FileRefused::TotalTooLarge { limit: 60 * mib })
        );
        let huge = [(FileKind::Image, u64::MAX), (FileKind::Image, u64::MAX)];
        assert!(limits().refuse_declared(&huge).is_err());
    }

    /// Refs can name any number of files: they are counted before one is opened.
    #[test]
    fn too_many_files_are_refused_before_any_is_opened() {
        let (_d, root) = vault();
        let gone = (0..11).map(|i| ContextRef::Image {
            path: format!("{i}.png"),
        });
        assert_eq!(
            load_parts(&root, &gone.collect::<Vec<_>>()),
            Err(FileRefused::TooMany { limit: 10 })
        );
    }

    /// The sentences the pane says too, over the vectors its own test asserts.
    #[test]
    fn a_refusal_reads_as_in_the_pane() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../shared/agent-file-refused-vectors.json"
        ))
        .unwrap();
        let cases = vectors["cases"].as_array().unwrap().iter();
        let mut seen = 0;
        for case in cases.filter(|case| case["file"].is_null()) {
            let limit = case["limit"].as_u64().unwrap_or_default();
            let kind = match case["kind"].as_str() {
                Some("document") => FileKind::Document,
                _ => FileKind::Image,
            };
            let said = match case["why"].as_str().unwrap() {
                "unsupported" => FileRefused::Unsupported,
                "tooLarge" => FileRefused::TooLarge {
                    kind,
                    limit: limit * MIB,
                },
                "tooMany" => FileRefused::TooMany {
                    limit: limit as usize,
                },
                "totalTooLarge" => FileRefused::TotalTooLarge { limit: limit * MIB },
                other => panic!("{other}"),
            };
            assert_eq!(said.to_string(), case["said"].as_str().unwrap());
            seen += 1;
        }
        assert!(seen >= 5);
    }

    #[test]
    fn a_webp_that_claims_a_chunk_it_does_not_hold_is_refused() {
        let (_d, root) = vault();
        let picture = image::RgbImage::from_pixel(16, 16, image::Rgb([1, 2, 3]));
        let plain = encoded(&picture.into(), ImageFormat::WebP);
        assert_eq!(decoded(&one(&root, &plain).unwrap()), plain);
        // the extended form: a header chunk that says there is EXIF, the picture, the EXIF chunk
        let with_exif = |claimed: u32| {
            let mut body = b"WEBPVP8X\x0a\0\0\0\x08\0\0\0\x0f\0\0\x0f\0\0".to_vec();
            body.extend_from_slice(&plain[12..]);
            body.extend_from_slice(b"EXIF");
            body.extend_from_slice(&claimed.to_le_bytes());
            body.extend_from_slice(b"II*\0");
            let mut out = b"RIFF".to_vec();
            out.extend_from_slice(&(body.len() as u32).to_le_bytes());
            out.extend_from_slice(&body);
            out
        };
        assert!(one(&root, &with_exif(4)).is_ok());
        for claimed in [5, u32::MAX] {
            assert_eq!(
                one(&root, &with_exif(claimed)),
                Err(FileRefused::Unsupported)
            );
        }
    }

    #[test]
    fn a_server_takes_files_up_to_its_read_limit() {
        let mib = 1024 * 1024;
        let declared = [(FileKind::Image, 21 * mib)];
        assert_eq!(limits().refuse_declared(&declared), Ok(()));
        let _host = crate::features::HostGuard::host();
        let too_large = |kind| {
            Err(FileRefused::TooLarge {
                kind,
                limit: 20 * mib,
            })
        };
        assert_eq!(
            limits().refuse_declared(&declared),
            too_large(FileKind::Image)
        );
        assert_eq!(
            limits().refuse_declared(&[(FileKind::Document, 21 * mib)]),
            too_large(FileKind::Document)
        );
    }

    /// The bytes say what a file is: it is saved and sent as that, whatever its name says.
    #[test]
    fn a_files_type_is_what_its_bytes_are() {
        let (_d, root) = vault();
        let jpeg = phone_photo(16, 16);
        let named = |name: &str| save_bytes(&root, None, name, &jpeg).unwrap().file_name;
        assert_eq!(named("shot.png"), "shot.jpg");
        assert_eq!(named("other.JPEG"), "other.JPEG");
        assert_eq!(named("IMG 1"), "IMG 1.jpg");
        assert_eq!(named("v1.2 plan"), "v1.2 plan.jpg");
        assert_eq!(named("../../x.jpg"), "-..-x.jpg");
        // a name that has nothing to keep, or too much
        assert_eq!(named(""), "image.jpg");
        assert_eq!(named("..."), "image 1.jpg");
        assert_eq!(named(" "), "image 2.jpg");
        assert_eq!(named(".png"), "png.jpg");
        assert_eq!(named("a.png/"), "a.jpg");
        assert_eq!(named("b.jpg/"), "b.jpg");
        let long = named(&format!("{}.jpg", "\u{e9}".repeat(400)));
        assert_eq!(long, format!("{}.jpg", "\u{e9}".repeat(STEM_MAX_BYTES / 2)));
        let again = named(&format!("{}.png", "\u{e9}".repeat(400)));
        assert!(again.ends_with(" 1.jpg"), "{again}");
        let pdf = save_bytes(&root, None, "", b"%PDF-1.7 x").unwrap();
        assert_eq!(pdf.file_name, "document.pdf");
        std::fs::write(root.join("old.png"), &jpeg).unwrap();
        let part = load_parts(&root, &[FileKind::Image.context_ref("old.png".into())]);
        assert_eq!(part.unwrap()[0].media_type, "image/jpeg");
    }

    /// Twin of `modelRefusal`, over the vectors its own test asserts.
    #[test]
    fn only_a_models_no_refuses_and_an_effort_level_is_no_other_model() {
        let vectors: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/agent-model-vectors.json")).unwrap();
        let text = |v: &serde_json::Value| v.as_str().map(str::to_string);
        let rows = vectors["reads"]["models"].as_array().unwrap().iter();
        let models: Vec<AgentModel> = rows
            .map(|m| AgentModel {
                id: text(&m["id"]).unwrap(),
                resolves_to: None,
                label: text(&m["label"]).unwrap(),
                description: None,
                supports_effort: false,
                effort_levels: Vec::new(),
                images: m["images"].as_bool(),
                pdfs: m["pdfs"].as_bool(),
            })
            .collect();
        for case in vectors["reads"]["cases"].as_array().unwrap() {
            let kinds = case["kinds"].as_array().unwrap().iter();
            let kinds = kinds.map(|k| match k.as_str().unwrap() {
                "image" => FileKind::Image,
                _ => FileKind::Document,
            });
            let said = refuse_unreadable(&models, case["running"].as_str(), kinds);
            let said = said.err().map(|e| e.to_string());
            assert_eq!(said, text(&case["refused"]), "{case}");
        }
    }

    /// Twin of `buildPrompt`, over the vectors its own test asserts.
    #[test]
    fn the_lines_of_the_files_are_the_panes() {
        let vectors: serde_json::Value = serde_json::from_str(include_str!(
            "../../../shared/agent-file-lines-vectors.json"
        ))
        .unwrap();
        let cases = vectors["cases"].as_array().unwrap();
        assert!(cases.len() > 5);
        for case in cases {
            let files: Vec<ContextRef> = serde_json::from_value(case["files"].clone()).unwrap();
            let (prompt, sent) = (
                case["prompt"].as_str().unwrap(),
                case["sent"].as_str().unwrap(),
            );
            let lined = with_file_lines(prompt, &files, case["cwd"].as_str());
            assert_eq!(lined, sent, "{}", case["name"]);
            // a prompt that has them already gets none twice
            assert_eq!(with_file_lines(&lined, &files, case["cwd"].as_str()), sent);
        }
    }

    #[test]
    fn a_file_a_door_brings_shows_no_name_and_no_byte_in_a_log() {
        let shown = format!("{:?}", new_file("MARKER.png", b"MARKER"));
        assert!(
            !shown.contains("MARKER") && !shown.contains("77"),
            "{shown}"
        );
    }

    /// The `image` crate decodes bytes from outside: it is used here, under these limits, and
    /// nowhere else.
    #[test]
    fn only_this_file_names_the_image_crate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut stack = vec![root.join("src"), root.join("../features")];
        let mut named = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    let text = std::fs::read_to_string(&path).unwrap();
                    let uses = |line: &str| {
                        let line = line.trim_start();
                        !line.starts_with("//")
                            && line.match_indices("image::").any(|(at, _)| {
                                let before = line[..at].chars().next_back();
                                before.is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != ':')
                            })
                    };
                    if text.lines().any(uses) {
                        named.push(path.file_name().unwrap().display().to_string());
                    }
                }
            }
        }
        assert_eq!(named, ["files.rs"]);
    }
}
