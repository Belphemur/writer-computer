//! `created_at` and `updated_at`, the two front matter properties Writer owns on every note
//! (spec `SPECs/note-timestamps-spec.md`, ADR 2026-12-18). Tauri-free.
//!
//! This module is the one owner of three facts, all of them reads:
//!
//! - which files carry the properties ([`eligible`], the one predicate);
//! - what a stored value means as an instant ([`parse_stored`]: a `Z` or offset value is exact, a
//!   zone-less datetime or a date is the device's local time, with the daylight-saving rules of
//!   [`crate::local_time`]);
//! - when two texts differ in more than the two keys ([`stamp_hash`]: a content hash of the text
//!   with the two keys' lines taken out, a front matter that holds nothing else counting as no
//!   front matter).
//!
//! Nothing here writes a note. The stamping itself (`stamp`, `write_note`) is a later phase of the
//! ADR.

use crate::agent::memory::VAULT_MEMORY_REL;
use crate::bases::datetime::{self, DateParts};
use crate::code_files;
use crate::index::frontmatter::fm_span;
use crate::index::note::content_hash;
use crate::index::patch::{self, NoteProperty, PatchError};
use crate::local_time::Zone;

/// The property holding the instant a note was created.
pub const CREATED_AT: &str = "created_at";
/// The property holding the instant a note was last changed.
pub const UPDATED_AT: &str = "updated_at";
/// Both keys, in the order Writer writes them.
pub const KEYS: [&str; 2] = [CREATED_AT, UPDATED_AT];

/// Folders at the vault root that hold no notes of the vault's own.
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

/// Does Writer keep `updated_at` current in the vaults it indexes? `false` until the phase that
/// stamps edits is live (spec phases 3 and 4, the vault setting): before it the property says
/// nothing of when a note was last saved in the app, so no reader may order by it
/// ([`index_updated_at`]). Flipping it is the one change that makes recents and search ranking
/// read the property.
pub const STAMPING_LIVE: bool = false;

/// Is `name` one of the two keys Writer owns?
pub fn is_stamp_key(name: &str) -> bool {
    KEYS.contains(&name)
}

fn has_suffix_ci(name: &str, suffix: &str) -> bool {
    name.len() >= suffix.len()
        && name.is_char_boundary(name.len() - suffix.len())
        && name[name.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
}

/// Does the note at `rel_path` (vault-relative, forward slashes) carry the two properties?
///
/// Every `.md` file of the vault does, chat notes, `project.md` files and agent memory files
/// included. Not: a file whose name ends in `.excalidraw.md` (tested by suffix, never by file
/// kind, so it holds with the drawings feature off), any other extension (`.base` included), and
/// anything under `.agents/`, `.claude/`, `.obsidian/`, `.git/` or `.writer/` at the vault root,
/// other than `.writer/memory/` and the notes of `.writer/chats/`.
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
    let first = rel_path.split('/').next().unwrap_or("");
    if rel_path.contains('/') && TOOL_FOLDERS.contains(&first) {
        return is_memory_file(rel_path) || is_vault_chat_note(rel_path);
    }
    true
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
/// instant only where Writer keeps it current in this vault (`writer_keeps_it`,
/// [`STAMPING_LIVE`]), else the file's own modified time: an old value that nothing refreshes must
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
        // stamping is not live: the file time, whatever the property says
        assert_eq!(index_updated_at(&f, 9_000, STAMPING_LIVE), 9_000);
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
        // only at the vault root: a nested folder of the same name is the vault's own
        assert!(eligible("Projects/.writer/notes.md"));
        assert!(eligible("docs/.claude/notes.md"));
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

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "vault-relative")]
    fn an_absolute_path_is_refused_not_guessed() {
        eligible("/vault/.agents/skills/x.md");
    }
}
