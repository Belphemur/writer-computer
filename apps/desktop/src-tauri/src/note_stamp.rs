//! `created_at` and `updated_at`, the two front matter properties Writer owns on every note
//! (spec `SPECs/note-timestamps-spec.md`, ADR 2026-12-18). Tauri-free.
//!
//! This module is the one owner of these facts:
//!
//! - which files carry the properties ([`eligible`], the one predicate);
//! - what a stored value means as an instant ([`parse_stored`]: a `Z` or offset value is exact, a
//!   zone-less datetime or a date is the device's local time, with the daylight-saving rules of
//!   [`crate::local_time`]);
//! - when two texts differ in more than the two keys ([`stamp_hash`]: a content hash of the text
//!   with the two keys' lines taken out, a front matter that holds nothing else counting as no
//!   front matter);
//! - what the text of a write becomes ([`stamp`], pure: the clock and the zone are arguments);
//! - whether a vault keeps the keys at all ([`keeps`], the vault's own setting).
//!
//! Nothing here touches the disk but [`keeps`], which reads the vault's config. The one write path
//! that calls [`stamp`] is `vault_ops::write_note`.

pub mod migrate;
pub mod stamper;

use crate::agent::memory::VAULT_MEMORY_REL;
use crate::bases::datetime::{self, DateParts};
use crate::code_files;
use crate::index::frontmatter::{self, fm_span};
use crate::index::note::content_hash;
use crate::index::patch::{self, NoteProperty, PatchError};
use crate::local_time::Zone;
use serde_json::Value as Json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The property holding the instant a note was created.
pub const CREATED_AT: &str = "created_at";
/// The property holding the instant a note was last changed.
pub const UPDATED_AT: &str = "updated_at";
/// Both keys, in the order Writer writes them.
pub const KEYS: [&str; 2] = [CREATED_AT, UPDATED_AT];

/// What settles the two stamp keys of a write or a merge: the zone a zone-less value is read in
/// and the clock. Injected, so what stamps stays pure; [`Stamping::system`] is the one place that
/// reads the system, once per write, sync or resolution.
#[derive(Debug, Clone, Copy)]
pub struct Stamping {
    /// The device's zone (`None` when the system's could not be read: a zone-less value then has
    /// no instant, never a UTC one).
    pub zone: Option<Zone>,
    /// This device's clock, UTC epoch milliseconds.
    pub now_ms: i64,
}

impl Stamping {
    /// The system's zone and clock. An unreadable zone is logged once per process (no path, no
    /// value) and leaves `zone` empty.
    pub fn system() -> Stamping {
        static WARNED: std::sync::Once = std::sync::Once::new();
        let zone = Zone::system()
            .inspect_err(|_| {
                WARNED.call_once(|| {
                    log::warn!("the system time zone is unreadable: zone-less stamps do not read")
                });
            })
            .ok();
        Stamping {
            zone,
            now_ms: crate::index::now_ms(),
        }
    }

    /// A fixed zone and clock for tests: UTC, 2026-12-18T12:00:00Z. Tests never read the system's.
    #[cfg(test)]
    pub(crate) const TEST: Stamping = Stamping {
        zone: Some(Zone::UTC),
        now_ms: 1_797_595_200_000,
    };

    /// `self` for a note of the vault the stamp keys apply to; `None` for any other file, whose
    /// keys are ordinary properties. `path` is vault-relative.
    pub fn for_path(&self, path: &str) -> Option<&Stamping> {
        eligible(path).then_some(self)
    }
}

/// The vault's switch (`.writer/config`, the workspace layer, `shared/settings.schema.json`): are
/// the two keys kept in this vault? On by default (the schema's one `default` line); a vault's own
/// file, so every device on it agrees.
pub const SETTING_KEY: &str = "workspace.note-timestamps";
/// The switch's value in a vault whose config does not name it: the schema's default, the one
/// place it is written, read once.
pub fn default_kept() -> bool {
    static DEFAULT: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *DEFAULT.get_or_init(|| {
        crate::config::default_settings()
            .get(SETTING_KEY)
            .and_then(crate::config::ConfigValue::as_bool)
            .unwrap_or(false)
    })
}

/// Does the vault at `root` keep `created_at` and `updated_at` (its switch, [`SETTING_KEY`])?
///
/// Asked at each eligible write, so it is cached: one stat of `.writer/config` (its modified time
/// and size) decides whether the cached answer still holds, and the settings write drops the entry
/// ([`forget_switch`]). The cache holds no second copy of the setting's truth: the file is read
/// again whenever it is not the one the answer came from.
///
/// A config that is there and cannot be read answers no: a stamp is written into the user's notes,
/// so it is never written on a guess.
pub fn keeps(root: &Path) -> bool {
    switch(root).unwrap_or(false)
}

/// The switch of [`keeps`], `None` while the vault's config is there and cannot be read (asked again
/// at every call, said once in the log).
fn switch(root: &Path) -> Option<bool> {
    let print = std::fs::metadata(crate::config::workspace_config_path(root))
        .ok()
        .map(|m| (m.modified().ok(), m.len()));
    let mut cache = SWITCH_CACHE.lock();
    if let Some(e) = cache.get(root).filter(|e| e.print == print) {
        return Some(e.kept);
    }
    match crate::config::read_workspace_bool(root, SETTING_KEY) {
        Ok(kept) => {
            let kept = kept.unwrap_or_else(default_kept);
            cache.insert(root.to_path_buf(), SwitchEntry { print, kept });
            Some(kept)
        }
        Err(_) => {
            cache.remove(root);
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                log::warn!("the vault's config cannot be read: its notes are not stamped")
            });
            None
        }
    }
}

/// Does the vault's index read `updated_at` from the note's property (`index_updated_at`)? Only
/// where Writer keeps it current for every kind of change: the switch is on AND outside edits are
/// being stamped now (a stamper exists and Writer's git is live in the vault, `stamper::Stamper::set_live`),
/// else a note edited by another program would sink in recents behind its old stamp. `None`: this
/// process has no stamper (the `writer` CLI, a vault whose git feature is off) and the switch is on, so
/// it cannot tell and leaves the stored answer to the app (only the `writer` CLI, [`set_headless`]) (`index::Shared::sync_kept`).
/// `None` too while the vault's config cannot be read: the stored answer stands.
pub fn index_kept(root: &Path) -> Option<bool> {
    if !switch(root)? {
        return Some(false);
    }
    match stamper::of(root) {
        Some(s) => Some(s.is_live()),
        // the app with its git feature off (or stopped): nothing stamps outside edits
        None if !HEADLESS.load(std::sync::atomic::Ordering::SeqCst) => Some(false),
        None => None,
    }
}

static HEADLESS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// This process is the `writer` CLI, not the app: it has no stamper and leaves the answer the app
/// stored for the index to the app ([`index_kept`]).
pub fn set_headless() {
    HEADLESS.store(true, std::sync::atomic::Ordering::SeqCst);
}

static SWITCH_CACHE: parking_lot::Mutex<BTreeMap<PathBuf, SwitchEntry>> =
    parking_lot::Mutex::new(BTreeMap::new());

struct SwitchEntry {
    print: Option<(Option<std::time::SystemTime>, u64)>,
    kept: bool,
}

/// Drops the cached answer of [`keeps`] for `root`: the settings write calls it, so a change takes
/// effect at the next write even within one tick of the file's modified time.
pub fn forget_switch(root: &Path) {
    SWITCH_CACHE.lock().remove(root);
}

/// Which notes of a vault a sync could not settle (`.writer/git/conflicts.json`): a provider the
/// Git feature answers, so the stamp keys' owner never reads its module. The feature installs it
/// from its `start` and the `writer` CLI from its own setup (`features::git::apply_for_cli`); while
/// none is installed no note is conflicted.
pub type ConflictSource = fn(&Path) -> Vec<String>;

static CONFLICTS: parking_lot::RwLock<Option<ConflictSource>> = parking_lot::RwLock::new(None);

/// Installs (`Some`) or retracts (`None`) the conflicts provider.
pub fn provide_conflicts(source: Option<ConflictSource>) {
    *CONFLICTS.write() = source;
}

/// Is the note at `rel` conflicted in the vault `root` (a conflicted note is not stamped until its
/// conflict is resolved)?
pub fn is_conflicted(root: &Path, rel: &str) -> bool {
    let source = *CONFLICTS.read();
    source.is_some_and(|paths| paths(root).iter().any(|p| p == rel))
}

/// Folders that hold no notes of the vault's own, at the vault root or at any depth.
const TOOL_FOLDERS: [&str; 5] = [".agents", ".claude", ".obsidian", ".git", ".writer"];

/// Is `rel_path` an agent memory file, under `.writer/memory/` (`agent::memory::VAULT_MEMORY_REL`)?
fn is_memory_file(rel_path: &str) -> bool {
    rel_path
        .strip_prefix(VAULT_MEMORY_REL)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Is `rel_path` a note of the vault's own chats folder (`.writer/chats/`, the chats that belong
/// to no project; the shape rule is `code_files::is_chat_note_shape`)? A `.chats` folder of a
/// tool folder is not one.
fn is_vault_chat_note(rel_path: &str) -> bool {
    code_files::is_chat_note_shape(rel_path)
        && rel_path.rsplit_once('/').map(|(dir, _)| dir) == Some(code_files::VAULT_CHATS_DIR)
}

/// Is `name` one of the two keys Writer owns?
pub fn is_stamp_key(name: &str) -> bool {
    KEYS.contains(&name)
}

pub(crate) fn has_suffix_ci(name: &str, suffix: &str) -> bool {
    name.len() >= suffix.len()
        && name.is_char_boundary(name.len() - suffix.len())
        && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Does the note at `rel_path` (vault-relative, forward slashes) carry the two properties?
///
/// Every `.md` file of the vault does, chat notes, `project.md` files and agent memory files
/// included. Not: a file whose name ends in `.excalidraw.md` (tested by suffix, never by file
/// kind, so it holds with the drawings feature off), any other extension (`.base` included), and
/// anything under `.agents/`, `.claude/`, `.obsidian/`, `.git/` or `.writer/` at any depth (a
/// project's own skills and agent files included), other than `.writer/memory/` and the notes of
/// `.writer/chats/` of the vault root.
pub fn eligible(rel_path: &str) -> bool {
    debug_assert!(
        !rel_path.starts_with('/'),
        "eligible takes a vault-relative path"
    );
    if !has_suffix_ci(rel_path, ".md") || has_suffix_ci(rel_path, ".excalidraw.md") {
        return false;
    }
    // a file such as `.md` has no name before its extension
    let name = rel_path.rsplit('/').next().unwrap_or("");
    if name.len() <= ".md".len() {
        return false;
    }
    // a tool folder at the root holds no notes of the vault's own but the two exceptions; one at
    // any depth (a project's `.agents/skills`, a nested `.obsidian`) holds none at all
    let folders = rel_path.split('/').count().saturating_sub(1);
    let in_tool_folder = rel_path
        .split('/')
        .take(folders)
        .any(|segment| TOOL_FOLDERS.contains(&segment));
    if in_tool_folder {
        return is_memory_file(rel_path) || is_vault_chat_note(rel_path);
    }
    true
}

/// Is `rel_path` a note Writer's background passes may stamp (the watcher's stamper and an agent
/// turn's end): [`eligible`] and not an agent memory file, which only Writer's own writes stamp
/// (ADR "decided by the maintainer on 2026-12-18").
pub fn stampable_in_background(rel_path: &str) -> bool {
    eligible(rel_path) && !is_memory_file(rel_path)
}

/// The UTC instant (epoch milliseconds) a stored value stands for.
///
/// A value with a `Z` or an offset is exact. A zone-less datetime is the device's local time and a
/// date-only value is the start of that local day, both read in `zone` with the rules of a time
/// that does not exist (the offset before the change) or exists twice (the earlier instant). With
/// no `zone` (the system's could not be read) a zone-less value has no instant, never a UTC one.
/// Anything else is not a stored time.
pub fn parse_stored(value: &str, zone: Option<Zone>) -> Option<i64> {
    let DateParts {
        wall_ms,
        offset_min,
        ..
    } = datetime::parse_date_parts(value)?;
    match offset_min {
        Some(off) => Some(wall_ms - off as i64 * datetime::MS_PER_MINUTE),
        None => zone.map(|z| z.utc_of_local_ms(wall_ms)),
    }
}

/// The instant of the stamp key `key` among a note's `props`: `None` when it is absent, not a
/// stored time or (a zone-less value, no `zone`) without an instant. The one reader of a stamp
/// key's value: the index ([`facts`]) and the Git merge both read through it.
pub fn instant_of(props: &[NoteProperty], key: &str, zone: Option<Zone>) -> Option<i64> {
    let p = props.iter().find(|p| p.name == key)?;
    parse_stored(p.value.as_str()?, zone)
}

/// How far ahead of the device's clock a stored instant may be before it is a broken clock's
/// (ADR section 2): such a value never wins against one that reads.
pub const MAX_AHEAD_MS: i64 = datetime::MS_PER_DAY;

/// Is the stored instant `at` plausible against this device's clock `now_ms` (not more than
/// [`MAX_AHEAD_MS`] ahead of it)?
pub fn plausible(at: i64, now_ms: i64) -> bool {
    at <= now_ms + MAX_AHEAD_MS
}

/// What the index keeps of a note's two keys (`files.created_at`, `files.updated_at`,
/// `files.stamp_hash`). The instants are `None` when the property is absent, unparsable or
/// zone-less with no zone to read it in: the caller falls back to the file's own times.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facts {
    /// `created_at` as UTC epoch milliseconds.
    pub created_at: Option<i64>,
    /// `updated_at` as UTC epoch milliseconds.
    pub updated_at: Option<i64>,
    /// [`stamp_hash`] of the text; `None` for a file that is not [`eligible`] or whose front
    /// matter cannot be parsed.
    pub stamp_hash: Option<i64>,
}

/// The `files.updated_at` of a note: what recents and search ranking order by. The property's
/// instant only where Writer keeps it current in this vault (`writer_keeps_it`, the vault's
/// switch [`keeps`]), else the file's own modified time: an old value that nothing refreshes must
/// never sink a note that was just edited. The raw instants stay in [`Facts`] for Bases.
pub fn index_updated_at(facts: &Facts, mtime: i64, writer_keeps_it: bool) -> i64 {
    match facts.updated_at {
        Some(at) if writer_keeps_it => at,
        _ => mtime,
    }
}

/// The [`Facts`] of the note at `rel_path` with text `text`.
pub fn facts(rel_path: &str, text: &str, zone: Option<Zone>) -> Facts {
    // a file that is not eligible carries no stamp: the index uses its own times
    if !eligible(rel_path) {
        return Facts::default();
    }
    let Ok(props) = patch::read_properties(text) else {
        return Facts::default();
    };
    let has_key = props.iter().any(|p| is_stamp_key(&p.name));
    Facts {
        created_at: instant_of(&props, CREATED_AT, zone),
        updated_at: instant_of(&props, UPDATED_AT, zone),
        stamp_hash: stamp_text(text, has_key).map(|t| content_hash(t.as_bytes())),
    }
}

/// The text with the two keys' lines taken out, `None` when that cannot be done safely: the front
/// matter does not parse, or a key appears twice or in a layout the patcher does not rewrite.
/// A front matter left holding nothing is dropped with its fences, so a note stamped for the first
/// time (a block created for it) reads the same as before.
pub fn stamp_text(text: &str, has_key: bool) -> Option<String> {
    let mut out = text.to_string();
    if has_key {
        for key in KEYS {
            match patch::remove_property(&out, key) {
                Ok(t) => out = t,
                Err(PatchError::NotFound(_)) => {}
                Err(_) => return None,
            }
        }
    }
    Some(without_empty_front_matter(out))
}

fn without_empty_front_matter(text: String) -> String {
    let Some(span) = fm_span(&text) else {
        return text;
    };
    if !text[span.fm_start..span.fm_end].trim().is_empty() {
        return text;
    }
    // the closing fence line, and the line break that ends it
    let close_end = text[span.fm_end..]
        .find('\n')
        .map_or(text.len(), |i| span.fm_end + i + 1);
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..span.open_start]);
    out.push_str(&text[close_end..]);
    out
}

/// The content hash of `text` with the two keys' lines taken out (see [`stamp_text`]): two texts
/// that differ only in `created_at` and `updated_at` have the same hash. A note whose front
/// matter cannot be parsed has none.
pub fn stamp_hash(text: &str) -> Option<i64> {
    let props = patch::read_properties(text).ok()?;
    let has_key = props.iter().any(|p| is_stamp_key(&p.name));
    stamp_text(text, has_key).map(|t| content_hash(t.as_bytes()))
}

/// A UTC instant in the stored form: to the second, bare, `2026-12-18T19:42:07Z`.
pub fn format_instant(ms: i64) -> String {
    let whole_seconds = ms.div_euclid(datetime::MS_PER_SECOND) * datetime::MS_PER_SECOND;
    format!("{}Z", datetime::iso_string(whole_seconds, true))
}

/// `name: value` in the stored form, in place when the note has the key.
fn put(text: &str, name: &str, value: &str) -> Option<String> {
    let hint = match datetime::parse_date_parts(value)?.has_time {
        true => patch::ValueType::DateTime,
        false => patch::ValueType::Date,
    };
    patch::set_property(text, name, &Json::String(value.to_string()), Some(hint)).ok()
}

/// What `new` becomes when Writer writes it over `old` (`None`: the file does not exist yet), at
/// the instant `now_ms` read in `zone`; the text itself when the note is not to be stamped. Pure.
///
/// - Nothing differs but the two keys' lines (the text with them taken out is the same): the note
///   is not changed, `old` is returned whole and the keys keep their values. A write that only sets
///   them changes nothing.
/// - Anything else differs: `updated_at` becomes `now_ms` to the second, never backwards (at least
///   one second past the stored one) unless the stored one is more than a day ahead of the clock
///   (a broken one, [`plausible`]); `created_at` is put back as `old` has it.
/// - No `old`: Writer is creating the file, both keys are `now_ms`.
/// - A note whose front matter cannot be patched safely (it does not parse, a key twice, a layout
///   the patcher does not rewrite) is returned as given. The conflicted and read-only notes are
///   the caller's check (`vault_ops::write_note`), it holds the disk.
///
/// A note with no front matter gets a block. A `created_at` is never given to a note that has
/// none: the file's birth time is the clone time on a second device, only the migration fills it.
pub fn stamp(old: Option<&str>, new: &str, now_ms: i64, zone: Option<Zone>) -> String {
    stamped(old, new, now_ms, zone).unwrap_or_else(|| new.to_string())
}

/// What the note `text` becomes when Writer stamps an edit some other program made to it, at the
/// instant `at_ms`: `updated_at` is `at_ms` (never backwards, never more than a day ahead: the
/// rule of [`stamp`]), everything else stays byte for byte, `created_at` included. `None` when the
/// note cannot be stamped safely (an unterminated or unparsable front matter, a key twice, a
/// layout the patcher does not rewrite). A note with no front matter gets a block. Pure.
pub fn stamp_in_place(text: &str, at_ms: i64, now_ms: i64, zone: Option<Zone>) -> Option<String> {
    if frontmatter::is_unterminated(text) {
        return None;
    }
    let props = patch::read_properties(text).ok()?;
    stamp_text(text, props.iter().any(|p| is_stamp_key(&p.name)))?;
    updated(text, Some(&props), text, at_ms, now_ms, zone)
}

fn stamped(old: Option<&str>, new: &str, now_ms: i64, zone: Option<Zone>) -> Option<String> {
    // a block that opens and never closes is no front matter the patcher can edit: it would put a
    // second block in front of it
    if frontmatter::is_unterminated(new) {
        return None;
    }
    let new_props = patch::read_properties(new).ok()?;
    let new_core = stamp_text(new, new_props.iter().any(|p| is_stamp_key(&p.name)))?;
    let now = format_instant(now_ms);
    let Some(old) = old else {
        return put(&put(new, CREATED_AT, &now)?, UPDATED_AT, &now);
    };
    let old_props = patch::read_properties(old).ok();
    let old_keyed = old_props
        .as_deref()
        .is_some_and(|p| p.iter().any(|p| is_stamp_key(&p.name)));
    let old_core = old_props
        .as_deref()
        .and_then(|_| stamp_text(old, old_keyed));
    if old_core.as_deref() == Some(new_core.as_str()) {
        // nothing but the two keys differs: the note is as it was (with no key on either side,
        // the texts are the same but for an empty block, which is the caller's own)
        let keyed = new_props.iter().any(|p| is_stamp_key(&p.name));
        return Some(if old_keyed || keyed { old } else { new }.to_string());
    }
    updated(old, old_props.as_deref(), new, now_ms, now_ms, zone)
}

/// `new` with `updated_at` moved to `at_ms` (never backwards from `old`'s) and `created_at` put
/// back as `old` has it: the part of a stamp that follows "something besides the two keys
/// differs". `now_ms` is the clock that judges a stored value implausible (the edit's own time
/// `at_ms` may be long past: a file copied with its times kept). `old_props` are `old`'s properties when they parse.
fn updated(
    old: &str,
    old_props: Option<&[NoteProperty]>,
    new: &str,
    at_ms: i64,
    now_ms: i64,
    zone: Option<Zone>,
) -> Option<String> {
    let before = old_props
        .and_then(|p| instant_of(p, UPDATED_AT, zone))
        .filter(|&at| plausible(at, now_ms));
    // the bump past a stored value just inside the limit stays inside it: the next edit must not
    // read Writer's own value as a broken clock and write a smaller one
    let at = before
        .map_or(at_ms, |b| at_ms.max(b + datetime::MS_PER_SECOND))
        .min(now_ms + MAX_AHEAD_MS);
    let mut text = put(new, UPDATED_AT, &format_instant(at))?;
    // `created_at` is set once: the entry the note had is the entry it keeps, whatever the new
    // text says of it (its own line, comment and spelling included, or none when it had none)
    if let Some(props) = old_props {
        let before = patch::read_properties(&text).ok()?;
        let others = |ps: &[NoteProperty]| -> Vec<NoteProperty> {
            ps.iter()
                .filter(|q| q.name != CREATED_AT)
                .cloned()
                .collect()
        };
        text = match props.iter().find(|p| p.name == CREATED_AT) {
            Some(p) => {
                let raw = patch::raw_entry(old, CREATED_AT).ok()??;
                let next = patch::put_raw_entry(&text, CREATED_AT, &raw).ok()?;
                // the restored entry must read back as the old property and leave the rest as
                // the stamp left it
                let after = patch::read_properties(&next).ok()?;
                let restored = after.iter().find(|q| q.name == CREATED_AT)?;
                if restored.value != p.value
                    || restored.vtype != p.vtype
                    || others(&after) != others(&before)
                {
                    return None;
                }
                next
            }
            None => {
                let next = match patch::remove_property(&text, CREATED_AT) {
                    Ok(t) => t,
                    Err(PatchError::NotFound(_)) => text.clone(),
                    Err(_) => return None,
                };
                let after = patch::read_properties(&next).ok()?;
                if after.iter().any(|q| q.name == CREATED_AT) || others(&after) != others(&before) {
                    return None;
                }
                next
            }
        };
    }
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_time::fixtures::{NEW_YORK, PARIS};

    const HOUR: i64 = 3_600_000;

    /// UTC epoch ms of a civil time.
    fn utc(y: i64, m: u32, d: u32, h: i64, min: i64, s: i64) -> i64 {
        datetime::days_from_civil(y, m, d) * datetime::MS_PER_DAY
            + h * HOUR
            + min * 60_000
            + s * 1000
    }

    #[test]
    fn every_markdown_note_is_eligible() {
        for p in [
            "a.md",
            "Folder/Sub/a.md",
            "README.md",
            "AGENTS.md",
            "Chats/2026/chat.md",
            "Projects/Plan/project.md",
            "A.MD",
            "notes/my.base.md",
            "archive/.hidden-folder/a.md",
        ] {
            assert!(eligible(p), "{p} should be eligible");
        }
    }

    #[test]
    fn other_extensions_are_not_eligible() {
        for p in [
            "a.base",
            "a.txt",
            "a.pdf",
            "a.png",
            "a.excalidraw",
            "script.py",
            "md",
            "folder/.md",
            ".md",
            "a.md.bak",
        ] {
            assert!(!eligible(p), "{p} should not be eligible");
        }
    }

    #[test]
    fn the_tool_folders_at_any_depth_are_not_eligible() {
        // a project's own skills and agent files never get the two keys, nor does a nested
        // `.obsidian` or `.writer` (only the vault root's `.writer/memory` and `.writer/chats` do)
        for p in [
            "Projects/Demo/.agents/skills/x/SKILL.md",
            "Projects/Demo/.claude/agents/a.md",
            "a/b/.claude/skills/s/SKILL.md",
            "Projects/Demo/.obsidian/notes.md",
            "Projects/Demo/.writer/notes.md",
            "Projects/Demo/.writer/memory/user.md",
            "Projects/Demo/.writer/chats/c.md",
            "x/.git/info/x.md",
        ] {
            assert!(!eligible(p), "{p} should not be eligible");
        }
        // the folder's own name as a note, or a lookalike, is an ordinary note
        assert!(eligible("Notes/claude.md"));
        assert!(eligible("Notes/.claude-notes/a.md"));
        assert!(eligible(
            "Projects/Demo/.chats/2026-12-18-1200-x-abcd1234.md"
        ));
    }

    #[test]
    fn an_agent_memory_file_is_stamped_by_writers_own_writes_only() {
        let memory = format!("{VAULT_MEMORY_REL}/user.md");
        assert!(eligible(&memory));
        assert!(!stampable_in_background(&memory));
        assert!(stampable_in_background("Notes/a.md"));
        assert!(!stampable_in_background("Notes/a.base"));
    }

    #[test]
    fn stamping_an_outside_edit_sets_only_updated_at() {
        let at = utc(2026, 12, 18, 9, 30, 0);
        let note = "---\ntitle: T\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-02T10:00:00Z\n---\nBody\n";
        let out = stamp_in_place(note, at, at, Some(Zone::UTC)).unwrap();
        assert_eq!(
            out,
            "---\ntitle: T\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-18T09:30:00Z\n---\nBody\n"
        );
        // never backwards: a stored value ahead of the file's time moves one second on
        let ahead = "---\nupdated_at: 2026-12-18T10:00:00Z\n---\nBody\n";
        assert_eq!(
            stamp_in_place(ahead, at, at, Some(Zone::UTC)).unwrap(),
            "---\nupdated_at: 2026-12-18T10:00:01Z\n---\nBody\n"
        );
        // a file whose times were kept by a copy: its old mtime is not the clock a stored value
        // is judged by, so a plausible newer `updated_at` is never replaced by the older time
        let copied = "---\nupdated_at: 2026-12-20T12:00:00Z\n---\nBody\n";
        let now = utc(2026, 12, 21, 9, 0, 0);
        assert_eq!(
            stamp_in_place(copied, at, now, Some(Zone::UTC)).unwrap(),
            "---\nupdated_at: 2026-12-20T12:00:01Z\n---\nBody\n"
        );
        // no front matter: a block, and no `created_at` (only the migration fills it)
        assert_eq!(
            stamp_in_place("Body\n", at, at, Some(Zone::UTC)).unwrap(),
            "---\nupdated_at: 2026-12-18T09:30:00Z\n---\nBody\n"
        );
        // a note the patcher cannot rewrite is left alone
        assert!(stamp_in_place("---\nupdated_at: 1\nupdated_at: 2\n---\n", at, at, None).is_none());
        assert!(stamp_in_place("---\ntitle: x\nBody\n", at, at, None).is_none());
    }

    #[test]
    fn a_drawing_note_is_excluded_by_its_suffix_alone() {
        assert!(!eligible("Drawing.excalidraw.md"));
        assert!(!eligible("Folder/Arch.EXCALIDRAW.md"));
        // a name that merely contains the word is a note
        assert!(eligible("excalidraw.md"));
        assert!(eligible("my.excalidraw.notes.md"));
    }

    #[test]
    fn the_tool_folders_at_the_root_are_not_eligible() {
        for p in [
            ".agents/skills/x/SKILL.md",
            ".claude/skills/x/SKILL.md",
            ".claude/agents/a.md",
            ".obsidian/plugins/p/README.md",
            ".git/info/x.md",
            ".writer/notes.md",
            ".writer/agent/chats/c.md",
            ".writer/memory.md",
            ".writer/memory",
            ".writer/memory/",
            ".writer/memory/.md",
            // the chats' pasted images, and a chats folder of another tool folder
            ".writer/chats/assets/x.md",
            ".writer/chats/x.txt",
            ".claude/.chats/2026-12-18-1200-x-abcd1234.md",
        ] {
            assert!(!eligible(p), "{p} should not be eligible");
        }
    }

    #[test]
    fn the_vaults_own_chat_notes_are_eligible() {
        // chats without a project live in `.writer/chats/` (code_files::VAULT_CHATS_DIR)
        assert!(eligible(".writer/chats/2026-12-18-1200-x-abcd1234.md"));
        // a project's chats are under a visible folder and eligible by the general rule
        assert!(eligible(
            "Projects/Acme/.chats/2026-12-18-1200-x-abcd1234.md"
        ));
        assert!(!eligible(".writer/chats/assets/x.md"));
    }

    #[test]
    fn the_memory_prefix_is_the_one_of_the_agent() {
        let note = format!("{VAULT_MEMORY_REL}/user.md");
        assert!(eligible(&note));
        assert!(!eligible(&format!("{VAULT_MEMORY_REL}x/user.md")));
    }

    #[test]
    fn updated_at_is_the_property_only_where_writer_keeps_it() {
        let f = Facts {
            updated_at: Some(1_000),
            ..Facts::default()
        };
        // the vault does not keep it: the file time, whatever the property says
        assert_eq!(index_updated_at(&f, 9_000, false), 9_000);
        // live: the property
        assert_eq!(index_updated_at(&f, 9_000, true), 1_000);
        // live but no property (or none that parses): still the file time
        assert_eq!(index_updated_at(&Facts::default(), 9_000, true), 9_000);
    }

    #[test]
    fn agent_memory_files_are_the_exception() {
        assert!(eligible(".writer/memory/user.md"));
        assert!(eligible(".writer/memory/topics/rust.md"));
        // only at the vault root: a nested `.writer` holds no notes of the vault's own either
        assert!(!eligible("Projects/.writer/notes.md"));
        assert!(!eligible("docs/.claude/notes.md"));
    }

    #[test]
    fn a_value_with_an_offset_is_an_exact_instant_in_any_zone() {
        let at = utc(2026, 12, 18, 19, 42, 7);
        for zone in [None, Some(PARIS), Some(NEW_YORK), Some(Zone::UTC)] {
            assert_eq!(parse_stored("2026-12-18T19:42:07Z", zone), Some(at));
            assert_eq!(parse_stored("2026-12-18T14:42:07-05:00", zone), Some(at));
            assert_eq!(parse_stored("2026-12-18T20:42:07+01:00", zone), Some(at));
            assert_eq!(
                parse_stored("2026-12-18T19:42:07.250Z", zone),
                Some(at + 250)
            );
        }
    }

    #[test]
    fn a_summer_instant_with_an_offset_stays_exact_where_the_zone_is_in_winter() {
        // 2026-07-01T12:00:00+02:00 is 10:00 UTC whatever the device's zone is today
        assert_eq!(
            parse_stored("2026-07-01T12:00:00+02:00", Some(NEW_YORK)),
            Some(utc(2026, 7, 1, 10, 0, 0))
        );
    }

    #[test]
    fn a_zone_less_value_is_the_devices_local_time_at_that_date() {
        // a winter value reads with the winter offset, a summer one with the summer offset
        assert_eq!(
            parse_stored("2026-01-15T09:30:00", Some(PARIS)),
            Some(utc(2026, 1, 15, 8, 30, 0))
        );
        assert_eq!(
            parse_stored("2026-07-15T09:30:00", Some(PARIS)),
            Some(utc(2026, 7, 15, 7, 30, 0))
        );
        assert_eq!(
            parse_stored("2026-07-15 09:30", Some(NEW_YORK)),
            Some(utc(2026, 7, 15, 13, 30, 0))
        );
    }

    #[test]
    fn a_date_only_value_is_the_start_of_that_local_day() {
        assert_eq!(
            parse_stored("2026-12-18", Some(NEW_YORK)),
            Some(utc(2026, 12, 18, 5, 0, 0))
        );
        assert_eq!(
            parse_stored("2026-12-18", Some(PARIS)),
            Some(utc(2026, 12, 17, 23, 0, 0))
        );
        assert_eq!(
            parse_stored("2026-07-18", Some(PARIS)),
            Some(utc(2026, 7, 17, 22, 0, 0))
        );
    }

    #[test]
    fn a_local_time_in_a_gap_takes_the_offset_before_the_change() {
        // Paris 2026-03-29 02:30 does not exist (02:00 -> 03:00): read at +01:00
        assert_eq!(
            parse_stored("2026-03-29T02:30:00", Some(PARIS)),
            Some(utc(2026, 3, 29, 1, 30, 0))
        );
    }

    #[test]
    fn a_local_time_that_exists_twice_is_the_earlier_instant() {
        // Paris 2026-10-25 02:30 happens at 00:30 UTC (+02:00) and at 01:30 UTC (+01:00)
        assert_eq!(
            parse_stored("2026-10-25T02:30:00", Some(PARIS)),
            Some(utc(2026, 10, 25, 0, 30, 0))
        );
        // the same wall clock with its explicit offset keeps the later instant exact
        assert_eq!(
            parse_stored("2026-10-25T02:30:00+01:00", Some(PARIS)),
            Some(utc(2026, 10, 25, 1, 30, 0))
        );
    }

    #[test]
    fn a_zone_less_value_with_no_zone_has_no_instant_and_is_never_read_as_utc() {
        assert_eq!(parse_stored("2026-12-18T09:00:00", None), None);
        assert_eq!(parse_stored("2026-12-18", None), None);
    }

    #[test]
    fn what_is_not_a_time_is_not_an_instant() {
        for v in [
            "",
            "yesterday",
            "2026-13-01",
            "2026-12-18T25:00:00Z",
            "12:30",
        ] {
            assert_eq!(parse_stored(v, Some(Zone::UTC)), None, "{v:?}");
        }
    }

    const BODY: &str = "# Title\n\nSome text.\n";

    fn note(created: &str, updated: &str) -> String {
        format!("---\ntitle: A\ncreated_at: {created}\nupdated_at: {updated}\n---\n{BODY}")
    }

    #[test]
    fn two_texts_that_differ_only_in_the_two_keys_have_the_same_hash() {
        let a = note("2026-12-01T10:00:00Z", "2026-12-18T19:42:07Z");
        let b = note("2026-01-01T00:00:00Z", "2026-12-19T08:00:00Z");
        assert!(stamp_hash(&a).is_some());
        assert_eq!(stamp_hash(&a), stamp_hash(&b));
        // key order and a legacy date-only value do not matter either
        let c =
            format!("---\nupdated_at: 2026-12-18\ntitle: A\ncreated_at: 2026-12-01\n---\n{BODY}");
        assert_eq!(stamp_hash(&a), stamp_hash(&c));
        // a note with neither key hashes the same as one that has them
        let d = format!("---\ntitle: A\n---\n{BODY}");
        assert_eq!(stamp_hash(&a), stamp_hash(&d));
    }

    #[test]
    fn a_body_or_property_change_changes_the_hash() {
        let a = note("2026-12-01T10:00:00Z", "2026-12-18T19:42:07Z");
        let body = a.replace("Some text.", "Other text.");
        assert_ne!(stamp_hash(&a), stamp_hash(&body));
        let prop = a.replace("title: A", "title: B");
        assert_ne!(stamp_hash(&a), stamp_hash(&prop));
    }

    #[test]
    fn a_block_created_for_a_note_without_front_matter_does_not_change_the_hash() {
        let plain = BODY.to_string();
        let stamped = format!("---\nupdated_at: 2026-12-18T19:42:07Z\n---\n{BODY}");
        let both = format!(
            "---\ncreated_at: 2026-12-18T19:42:07Z\nupdated_at: 2026-12-18T19:42:07Z\n---\n{BODY}"
        );
        assert!(stamp_hash(&plain).is_some());
        assert_eq!(stamp_hash(&plain), stamp_hash(&stamped));
        assert_eq!(stamp_hash(&plain), stamp_hash(&both));
        // a BOM and CRLF are kept in the hash input, so they stay a difference
        let crlf = "---\r\nupdated_at: 2026-12-18T19:42:07Z\r\n---\r\nBody\r\n";
        assert_eq!(stamp_hash(crlf), stamp_hash("Body\r\n"));
        let bom = "\u{feff}---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n";
        assert_eq!(stamp_hash(bom), stamp_hash("\u{feff}Body\n"));
    }

    #[test]
    fn unparsable_front_matter_has_no_hash() {
        let broken = "---\ntitle: [unclosed\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n";
        assert_eq!(stamp_hash(broken), None);
        // a key written twice cannot be taken out safely
        let twice = "---\nupdated_at: 2026-12-01\nupdated_at: 2026-12-02\n---\nBody\n";
        assert_eq!(stamp_hash(twice), None);
    }

    #[test]
    fn facts_read_the_instants_and_the_hash_of_an_eligible_note() {
        let text = note("2026-12-01T10:00:00Z", "2026-12-18T14:42:07-05:00");
        let f = facts("Notes/a.md", &text, Some(PARIS));
        assert_eq!(f.created_at, Some(utc(2026, 12, 1, 10, 0, 0)));
        assert_eq!(f.updated_at, Some(utc(2026, 12, 18, 19, 42, 7)));
        assert_eq!(f.stamp_hash, stamp_hash(&text));
    }

    #[test]
    fn facts_of_a_legacy_date_only_value_use_the_zone_given() {
        let text = "---\nupdated_at: 2026-12-18\n---\nBody\n";
        let paris = facts("a.md", text, Some(PARIS));
        let ny = facts("a.md", text, Some(NEW_YORK));
        assert_eq!(paris.updated_at, Some(utc(2026, 12, 17, 23, 0, 0)));
        assert_eq!(ny.updated_at, Some(utc(2026, 12, 18, 5, 0, 0)));
        assert_eq!(paris.created_at, None);
        assert_eq!(facts("a.md", text, None).updated_at, None);
    }

    #[test]
    fn facts_hash_only_an_eligible_note_and_read_no_instant_from_a_broken_one() {
        let text = note("2026-12-01T10:00:00Z", "2026-12-18T19:42:07Z");
        let drawing = facts("Arch.excalidraw.md", &text, Some(Zone::UTC));
        assert_eq!(drawing.stamp_hash, None);
        // no stamp, no instant: the index keeps the file's own times
        assert_eq!(drawing, Facts::default());
        assert_eq!(
            facts(".claude/agents/a.md", &text, Some(Zone::UTC)).stamp_hash,
            None
        );
        let broken = "---\ntitle: [unclosed\n---\nBody\n";
        assert_eq!(facts("a.md", broken, Some(Zone::UTC)), Facts::default());
        // a value that is not text is not an instant
        let number = "---\nupdated_at: 12\n---\nBody\n";
        assert_eq!(facts("a.md", number, Some(Zone::UTC)).updated_at, None);
    }

    #[test]
    fn the_keys_are_the_ones_the_web_side_names() {
        // `src/lib/note-timestamps.ts` reads the same file
        let shared: serde_json::Value =
            serde_json::from_str(include_str!("../../shared/note-stamp.json")).unwrap();
        let keys: Vec<&str> = shared["keys"]
            .as_array()
            .unwrap()
            .iter()
            .map(|k| k.as_str().unwrap())
            .collect();
        assert_eq!(keys, KEYS);
        assert!(is_stamp_key(CREATED_AT) && is_stamp_key(UPDATED_AT) && !is_stamp_key("updated"));
    }

    fn shared() -> serde_json::Value {
        serde_json::from_str(include_str!("../../shared/note-stamp.json")).unwrap()
    }

    #[test]
    fn the_eligibility_vectors_and_the_folders_are_the_ones_the_web_side_reads() {
        let shared = shared();
        let folders: Vec<&str> = shared["toolFolders"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f.as_str().unwrap())
            .collect();
        assert_eq!(folders, TOOL_FOLDERS);
        assert_eq!(shared["memoryDir"], VAULT_MEMORY_REL);
        assert_eq!(shared["chatsDir"], code_files::VAULT_CHATS_DIR);
        for v in shared["eligibility"].as_array().unwrap() {
            let path = v["path"].as_str().unwrap();
            assert_eq!(eligible(path), v["eligible"].as_bool().unwrap(), "{path}");
        }
    }

    #[test]
    fn a_stamp_only_change_is_one_where_only_the_hash_ignored_lines_differ() {
        for v in shared()["stampOnly"].as_array().unwrap() {
            let (before, after) = (v["before"].as_str().unwrap(), v["after"].as_str().unwrap());
            let same = stamp_hash(before).is_some() && stamp_hash(before) == stamp_hash(after);
            assert_eq!(
                before != after && same,
                v["stampOnly"].as_bool().unwrap(),
                "{before:?} -> {after:?}"
            );
        }
    }

    #[test]
    fn the_one_reader_gives_a_keys_instant_and_nothing_for_what_does_not_read() {
        let props = |text: &str| patch::read_properties(text).unwrap();
        let p = props("---\ncreated_at: 2026-12-18T09:00:00Z\nupdated_at: soon\n---\n");
        assert_eq!(
            instant_of(&p, CREATED_AT, None),
            Some(utc(2026, 12, 18, 9, 0, 0))
        );
        assert_eq!(instant_of(&p, UPDATED_AT, None), None);
        assert_eq!(instant_of(&p, "other", None), None);
        let p = props("---\ncreated_at: 2026-12-18T09:00:00\n---\n");
        assert_eq!(instant_of(&p, CREATED_AT, None), None);
        assert!(instant_of(&p, CREATED_AT, Some(PARIS)).is_some());
    }

    #[test]
    fn a_stored_instant_a_day_ahead_of_the_clock_is_a_broken_clocks() {
        let now = utc(2026, 12, 18, 12, 0, 0);
        assert!(plausible(now, now));
        assert!(plausible(now + MAX_AHEAD_MS, now));
        assert!(!plausible(now + MAX_AHEAD_MS + 1, now));
    }

    // ---- stamp ------------------------------------------------------------------------------

    /// 2026-12-18T12:00:00Z, the clock of the stamping tests.
    const NOW: i64 = 1_797_595_200_000;
    const NOW_TEXT: &str = "2026-12-18T12:00:00Z";

    fn stamp_at(old: Option<&str>, new: &str) -> String {
        stamp(old, new, NOW, Some(Zone::UTC))
    }

    fn keyed(created: &str, updated: &str, body: &str) -> String {
        format!("---\ntitle: A\ncreated_at: {created}\nupdated_at: {updated}\n---\n{body}")
    }

    fn value_of(text: &str, key: &str) -> Option<String> {
        patch::read_properties(text)
            .unwrap()
            .into_iter()
            .find(|p| p.name == key)
            .and_then(|p| p.value.as_str().map(str::to_string))
    }

    #[test]
    fn an_edit_sets_updated_at_to_now_and_leaves_the_rest() {
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-10T09:00:00Z", "Body\n");
        let new = old.replace("Body", "Body, changed");
        let out = stamp_at(Some(&old), &new);
        assert_eq!(
            out,
            keyed("2026-12-01T10:00:00Z", NOW_TEXT, "Body, changed\n")
        );
        // a change of another property counts as well
        let out = stamp_at(Some(&old), &old.replace("title: A", "title: B"));
        assert_eq!(value_of(&out, UPDATED_AT).as_deref(), Some(NOW_TEXT));
        assert!(out.contains("title: B"));
    }

    #[test]
    fn a_write_that_changes_nothing_stays_as_it_was() {
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-10T09:00:00Z", "Body\n");
        assert_eq!(stamp_at(Some(&old), &old), old);
        // a note without the keys is not given them by a save that changes nothing
        assert_eq!(stamp_at(Some("Body\n"), "Body\n"), "Body\n");
    }

    #[test]
    fn a_write_that_only_sets_the_two_keys_changes_nothing() {
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-10T09:00:00Z", "Body\n");
        // an agent following the old habit
        let habit = old.replace("2026-12-10T09:00:00Z", "2026-12-18");
        assert_eq!(stamp_at(Some(&old), &habit), old);
        // removing them, or writing them differently, is not an edit either
        let gone = "---\ntitle: A\n---\nBody\n";
        assert_eq!(stamp_at(Some(&old), gone), old);
        let moved = "---\ncreated_at: 2020-01-01\nupdated_at: 2021-01-01\ntitle: A\n---\nBody\n";
        assert_eq!(stamp_at(Some(&old), moved), old);
        // a note that has none is left without them
        let added = "---\nupdated_at: 2026-12-18\n---\nBody\n";
        assert_eq!(stamp_at(Some("Body\n"), added), "Body\n");
    }

    #[test]
    fn updated_at_never_moves_backwards() {
        // the clock is behind the stored value: one second past it
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-18T12:30:00Z", "Body\n");
        let out = stamp_at(Some(&old), &old.replace("Body", "More"));
        assert_eq!(
            value_of(&out, UPDATED_AT).as_deref(),
            Some("2026-12-18T12:30:01Z")
        );
        // the same second as the stored value moves it on as well
        let old = keyed("2026-12-01T10:00:00Z", NOW_TEXT, "Body\n");
        let out = stamp_at(Some(&old), &old.replace("Body", "More"));
        assert_eq!(
            value_of(&out, UPDATED_AT).as_deref(),
            Some("2026-12-18T12:00:01Z")
        );
    }

    #[test]
    fn a_stored_value_a_day_ahead_is_a_broken_clocks_and_replaced() {
        let old = keyed("2026-12-01T10:00:00Z", "2027-06-01T00:00:00Z", "Body\n");
        let out = stamp_at(Some(&old), &old.replace("Body", "More"));
        assert_eq!(value_of(&out, UPDATED_AT).as_deref(), Some(NOW_TEXT));
        // within the day it still counts: never backwards
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-19T11:00:00Z", "Body\n");
        let out = stamp_at(Some(&old), &old.replace("Body", "More"));
        assert_eq!(
            value_of(&out, UPDATED_AT).as_deref(),
            Some("2026-12-19T11:00:01Z")
        );
    }

    #[test]
    fn the_bump_stays_inside_the_limit_so_the_next_edit_reads_it_as_its_own() {
        // a stored value at the limit is plausible; one second past it would not be
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-19T12:00:00Z", "Body\n");
        let first = stamp_at(Some(&old), &old.replace("Body", "More"));
        assert_eq!(
            value_of(&first, UPDATED_AT).as_deref(),
            Some("2026-12-19T12:00:00Z")
        );
        let second = stamp_at(Some(&first), &first.replace("More", "Again"));
        assert_eq!(
            value_of(&second, UPDATED_AT).as_deref(),
            Some("2026-12-19T12:00:00Z")
        );
    }

    #[test]
    fn creating_a_file_sets_both_keys_whatever_the_text_carried() {
        let out = stamp_at(None, "---\ntitle: A\n---\nBody\n");
        assert_eq!(
            out,
            format!("---\ntitle: A\ncreated_at: {NOW_TEXT}\nupdated_at: {NOW_TEXT}\n---\nBody\n")
        );
        // a duplicate of another note keeps nothing of the copied stamps
        let copied = keyed("2020-01-01T00:00:00Z", "2020-02-02T00:00:00Z", "Body\n");
        let out = stamp_at(None, &copied);
        assert_eq!(value_of(&out, CREATED_AT).as_deref(), Some(NOW_TEXT));
        assert_eq!(value_of(&out, UPDATED_AT).as_deref(), Some(NOW_TEXT));
    }

    #[test]
    fn a_note_with_no_front_matter_gets_a_block() {
        let out = stamp_at(None, "# Title\n");
        assert_eq!(
            out,
            format!("---\ncreated_at: {NOW_TEXT}\nupdated_at: {NOW_TEXT}\n---\n# Title\n")
        );
        // an edit of an existing note without one adds `updated_at` and no `created_at`
        let out = stamp_at(Some("# Title\n"), "# Title\n\nMore\n");
        assert_eq!(
            out,
            format!("---\nupdated_at: {NOW_TEXT}\n---\n# Title\n\nMore\n")
        );
    }

    #[test]
    fn created_at_is_never_filled_at_an_edit_and_never_changed() {
        // an existing note that lacks it is not given one
        let old = "---\ntitle: A\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let out = stamp_at(Some(old), &old.replace("Body", "More"));
        assert_eq!(value_of(&out, CREATED_AT), None);
        // what the note has stays, whatever the new text says
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-10T09:00:00Z", "Body\n");
        let new = old
            .replace("2026-12-01T10:00:00Z", "2030-01-01T00:00:00Z")
            .replace("Body", "More");
        let out = stamp_at(Some(&old), &new);
        assert_eq!(
            value_of(&out, CREATED_AT).as_deref(),
            Some("2026-12-01T10:00:00Z")
        );
        let dropped = old
            .replace("created_at: 2026-12-01T10:00:00Z\n", "")
            .replace("Body", "More");
        let out = stamp_at(Some(&old), &dropped);
        assert_eq!(
            value_of(&out, CREATED_AT).as_deref(),
            Some("2026-12-01T10:00:00Z")
        );
        // a legacy date-only value is kept as it was written
        let old = "---\ncreated_at: 2026-12-01\n---\nBody\n";
        let out = stamp_at(Some(old), &old.replace("Body", "More"));
        assert_eq!(value_of(&out, CREATED_AT).as_deref(), Some("2026-12-01"));
        // one that is not a date is kept as it was, and a note with none stays without, whatever
        // the new text brings and whether or not the body changed
        let old = "---\ncreated_at: soon\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let new = old
            .replace("soon", "2030-01-01T00:00:00Z")
            .replace("Body", "More");
        assert_eq!(
            value_of(&stamp_at(Some(old), &new), CREATED_AT).as_deref(),
            Some("soon")
        );
        let old = "---\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let brought =
            "---\ncreated_at: 2030-01-01T00:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\n";
        for body in ["Body\n", "More\n"] {
            let out = stamp_at(Some(old), &format!("{brought}{body}"));
            assert_eq!(value_of(&out, CREATED_AT), None, "{body:?}");
        }
    }

    #[test]
    fn created_at_keeps_its_own_entry_comment_and_spelling() {
        let old = "---\ncreated_at: 2026-12-01T10:00:00Z   # imported\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        // a writer changes the line
        let changed = old
            .replace(
                "2026-12-01T10:00:00Z   # imported",
                "2030-01-01T00:00:00Z # edited",
            )
            .replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert!(
            out.contains("created_at: 2026-12-01T10:00:00Z   # imported\n"),
            "{out}"
        );
        assert!(!out.contains("2030-01-01"), "{out}");
        // a writer removes the line, and one with another spelling stays as it was written
        let dropped = old
            .replace("created_at: 2026-12-01T10:00:00Z   # imported\n", "")
            .replace("Body", "More");
        let out = stamp_at(Some(old), &dropped);
        assert!(
            out.contains("created_at: 2026-12-01T10:00:00Z   # imported\n"),
            "{out}"
        );
        let old = "---\ncreated_at: \"2026-12-01\" # kept\n---\nBody\n";
        let changed = old.replace("\"2026-12-01\" # kept", "2030-01-01");
        let out = stamp_at(Some(old), &changed);
        assert!(out.contains("created_at: \"2026-12-01\" # kept\n"), "{out}");
    }

    #[test]
    fn created_at_keeps_the_trailing_blank_lines_of_a_keep_chomped_scalar() {
        let old = "---\ncreated_at: |+\n  la\n\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let old_value = value_of(old, CREATED_AT).unwrap();
        assert!(old_value.ends_with("\n\n"), "{old_value:?}");
        // a writer removes the entry (and edits the body): the entry comes back with its value
        let dropped = "---\nupdated_at: 2026-12-10T09:00:00Z\n---\nMore\n";
        let out = stamp_at(Some(old), dropped);
        assert!(out.contains("created_at: |+\n  la\n\n"), "{out:?}");
        assert_eq!(
            value_of(&out, CREATED_AT).as_deref(),
            Some(old_value.as_str())
        );
        assert!(!out.contains("2030"));
        // a writer keeps the entry's own blank line: restoring it does not double the blank line
        let changed = old.replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert_eq!(
            value_of(&out, CREATED_AT).as_deref(),
            Some(old_value.as_str()),
            "{out:?}"
        );
        assert!(!out.contains("\n\n\n"), "{out:?}");
        assert_eq!(out.matches("\n\n").count(), 1, "{out:?}");
    }

    #[test]
    fn created_at_keeps_a_keep_chomped_scalar_with_no_trailing_blank_line() {
        let old = "---\ncreated_at: |+\n  la\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let old_value = value_of(old, CREATED_AT).unwrap();
        assert_eq!(old_value, "la\n");
        // the replacement adds a blank line after the entry: it must not extend the restored
        // scalar, or the read-back rejects and the edit survives without updated_at advancing
        let changed = "---\ncreated_at: |+\n  la\n\nupdated_at: 2026-12-10T09:00:00Z\n---\nMore\n";
        let out = stamp_at(Some(old), changed);
        assert_eq!(
            value_of(&out, CREATED_AT).as_deref(),
            Some(old_value.as_str()),
            "{out:?}"
        );
        assert_eq!(
            value_of(&out, UPDATED_AT).as_deref(),
            Some(NOW_TEXT),
            "{out:?}"
        );
        assert!(out.contains("More"), "{out:?}");
    }

    #[test]
    fn created_at_keeps_multiline_flow_crlf_and_refuses_broken_old_layouts() {
        // multiline list and map values are restored whole
        let old = "---\ncreated_at:\n  - 2026-12-01\n  - 2026-12-02\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let changed = old
            .replace("  - 2026-12-02", "  - 2030-01-01")
            .replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert!(
            out.contains("created_at:\n  - 2026-12-01\n  - 2026-12-02\nupdated_at:"),
            "{out}"
        );
        assert!(!out.contains("2030-01-01"), "{out}");
        let old =
            "---\ncreated_at:\n  source: imported\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let changed = old
            .replace("  source: imported", "  source: edited")
            .replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert!(out.contains("  source: imported\n"), "{out}");
        assert!(!out.contains("source: edited"), "{out}");
        // a flow-map value and its comment stay as written
        let old = "---\ncreated_at: {source: imported} # kept\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let changed = old
            .replace("{source: imported} # kept", "{source: edited}")
            .replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert!(
            out.contains("created_at: {source: imported} # kept\n"),
            "{out}"
        );
        // CRLF old and new keep CRLF and the old comment
        let old = "---\r\ncreated_at: 2026-12-01 # imported\r\nupdated_at: 2026-12-10T09:00:00Z\r\n---\r\nBody\r\n";
        let changed = old
            .replace("2026-12-01 # imported", "2030-01-01")
            .replace("Body", "More");
        let out = stamp_at(Some(old), &changed);
        assert!(
            out.contains("created_at: 2026-12-01 # imported\r\n"),
            "{out:?}"
        );
        assert!(!out.contains("2030-01-01"), "{out:?}");
        // a duplicate created_at fails closed: the new text is written as given
        let old = "---\ncreated_at: 2026-12-01\ncreated_at: 2026-12-02\nupdated_at: 2026-12-10T09:00:00Z\n---\nBody\n";
        let new = old.replace("Body", "More");
        assert_eq!(stamp_at(Some(old), &new), new);
        // an unsupported old layout (a flow root mapping) fails closed too
        let old = "---\n{created_at: 2026-12-01}\n---\nBody\n";
        let new = old.replace("Body", "More");
        assert_eq!(stamp_at(Some(old), &new), new);
    }

    #[test]
    fn front_matter_that_cannot_be_patched_is_written_as_given() {
        let old = keyed("2026-12-01T10:00:00Z", "2026-12-10T09:00:00Z", "Body\n");
        for broken in [
            "---\ntitle: [unclosed\n---\nMore\n",
            "---\nupdated_at: 2026-12-01\nupdated_at: 2026-12-02\n---\nMore\n",
            "---\n{updated_at: 2026-12-01}\n---\nMore\n",
        ] {
            assert_eq!(stamp_at(Some(&old), broken), broken, "{broken:?}");
            assert_eq!(stamp_at(None, broken), broken, "{broken:?}");
        }
        // a note the patcher could rewrite but the old text it replaces cannot be read: an edit
        let was_broken = "---\ntitle: [unclosed\n---\nBody\n";
        let fixed = "---\ntitle: A\n---\nBody\n";
        assert_eq!(
            stamp_at(Some(was_broken), fixed),
            format!("---\ntitle: A\nupdated_at: {NOW_TEXT}\n---\nBody\n")
        );
    }

    #[test]
    fn a_block_that_never_closes_is_written_as_given() {
        let open = "---\ntitle: A\nBody\n";
        assert_eq!(stamp_at(Some("Body\n"), open), open);
        assert_eq!(stamp_at(None, open), open);
    }

    #[test]
    fn a_crlf_note_is_stamped_with_crlf_lines() {
        let old = "---\r\ntitle: A\r\nupdated_at: 2026-12-10T09:00:00Z\r\n---\r\nBody\r\n";
        let out = stamp_at(Some(old), &old.replace("Body", "More"));
        assert_eq!(
            out,
            format!("---\r\ntitle: A\r\nupdated_at: {NOW_TEXT}\r\n---\r\nMore\r\n")
        );
        let created = stamp_at(None, "---\r\ntitle: A\r\n---\r\nBody\r\n");
        assert!(created.contains(&format!(
            "created_at: {NOW_TEXT}\r\nupdated_at: {NOW_TEXT}\r\n---"
        )));
        assert!(!created.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn a_note_holding_only_the_two_keys_is_stamped_when_it_gains_text() {
        let old = "---\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\n"
            .to_string();
        assert_eq!(stamp_at(Some(&old), &old), old);
        let out = stamp_at(Some(&old), &format!("{old}Body\n"));
        assert_eq!(
            out,
            format!("---\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: {NOW_TEXT}\n---\nBody\n")
        );
    }

    #[test]
    fn a_zone_less_stored_value_is_read_in_the_zone_given() {
        // 2026-12-18 in Paris is 2026-12-17T23:00:00Z: far behind now, so now wins
        let old = "---\nupdated_at: 2026-12-18\n---\nBody\n";
        let out = stamp(Some(old), &old.replace("Body", "More"), NOW, Some(PARIS));
        assert_eq!(value_of(&out, UPDATED_AT).as_deref(), Some(NOW_TEXT));
        // no zone: no instant, never UTC, and still a stamp
        let out = stamp(Some(old), &old.replace("Body", "More"), NOW, None);
        assert_eq!(value_of(&out, UPDATED_AT).as_deref(), Some(NOW_TEXT));
    }

    #[test]
    fn the_block_a_stamp_creates_hashes_as_the_note_without_it() {
        let plain = "# Title\n\nText\n";
        let created = stamp_at(None, plain);
        assert_ne!(created, plain);
        assert_eq!(stamp_hash(&created), stamp_hash(plain));
        // and an edit's hash is the edited text's, whatever the stamp says
        let edited = "# Title\n\nText, edited\n";
        assert_eq!(
            stamp_hash(&stamp_at(Some(&created), edited)),
            stamp_hash(edited)
        );
        assert_ne!(stamp_hash(&created), stamp_hash(edited));
    }

    #[test]
    fn a_stamped_note_stamps_to_itself() {
        // what the editor sends back after it took the values in changes nothing
        let created = stamp_at(None, "Body\n");
        assert_eq!(stamp_at(Some(&created), &created), created);
    }

    #[test]
    fn instants_are_stored_to_the_second_in_utc() {
        assert_eq!(format_instant(NOW), NOW_TEXT);
        assert_eq!(format_instant(NOW + 999), NOW_TEXT);
        assert_eq!(format_instant(NOW + 1000), "2026-12-18T12:00:01Z");
        assert_eq!(parse_stored(&format_instant(NOW), None), Some(NOW));
    }

    #[test]
    fn the_vault_switch_is_on_by_default_and_its_default_is_the_schemas() {
        let schema: serde_json::Value =
            serde_json::from_str(include_str!("../../shared/settings.schema.json")).unwrap();
        let def = schema["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["key"] == SETTING_KEY)
            .expect("the switch is in the schema");
        // the one place the default is written: the schema, on
        assert_eq!(def["default"].as_bool(), Some(default_kept()));
        assert!(default_kept());
        assert_eq!(def["scope"], "workspace");
        assert!(def.get("hidden").is_none());
        let dir = tempfile::TempDir::new().unwrap();
        // a vault with no `.writer` at all (a new one) keeps the keys
        assert!(keeps(dir.path()));
        std::fs::create_dir_all(dir.path().join(".writer")).unwrap();
        std::fs::write(
            dir.path().join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        assert!(keeps(dir.path()));
        std::fs::write(
            dir.path().join(".writer/config"),
            "workspace.note-timestamps = false\n",
        )
        .unwrap();
        assert!(!keeps(dir.path()));
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "vault-relative")]
    fn an_absolute_path_is_refused_not_guessed() {
        eligible("/vault/.agents/skills/x.md");
    }
}
