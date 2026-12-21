//! The note timestamps in the index (`files.created_at`, `files.updated_at`, `files.stamp_hash`,
//! ADR 2026-12-18): `created_at` is the property when it parses, else the file's birth time;
//! `updated_at` is the file's modified time until Writer keeps the property current
//! (`note_stamp::STAMPING_LIVE`, `index_updated_at`); a zone-less legacy value is read in the zone
//! in force when the file was indexed. Synthetic vaults in temp dirs.

use super::*;
use crate::local_time::fixtures::{NEW_YORK, PARIS};
use crate::local_time::Zone;
use std::fs;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tempfile::TempDir;

const DAY: i64 = 86_400_000;

struct V {
    vault: TempDir,
    data: TempDir,
}

impl V {
    fn new() -> V {
        V {
            vault: TempDir::new().unwrap(),
            data: TempDir::new().unwrap(),
        }
    }

    fn write(&self, rel: &str, content: &str) {
        let p = self.vault.path().join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, content).unwrap();
    }

    /// An index whose scans read a zone-less value in `zone`, scanned.
    fn index(&self, zone: Option<Zone>) -> Index {
        let index = Index::open(OpenParams {
            root: self.vault.path().to_path_buf(),
            app_data_dir: self.data.path().to_path_buf(),
            cancel: Arc::new(AtomicBool::new(false)),
            on_change: None,
        })
        .unwrap();
        // before the first scan: `open_for_cli` would scan with the machine's own zone
        *index.shared.zone_override.lock() = Some(zone);
        index.refresh_blocking().unwrap();
        index
    }
}

/// `(ctime, mtime, created_at, updated_at, stamp_hash)` of a file's row.
type Row = (i64, i64, i64, i64, Option<i64>);

fn row(index: &Index, rel: &str) -> Row {
    index
        .read(|c| {
            Ok(c.query_row(
                "SELECT ctime, mtime, created_at, updated_at, stamp_hash FROM files WHERE path = ?1",
                [rel],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?)
        })
        .unwrap()
}

/// UTC epoch ms of `YYYY-MM-DDTHH:mm:ssZ`.
fn utc(s: &str) -> i64 {
    crate::note_stamp::parse_stored(s, None).unwrap()
}

#[test]
fn created_at_is_the_property_and_updated_at_the_file_time_while_stamping_is_not_live() {
    let v = V::new();
    v.write(
        "a.md",
        "---\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-18T14:42:07-05:00\n---\nBody\n",
    );
    let index = v.index(Some(Zone::UTC));
    let (ctime, mtime, created, updated, hash) = row(&index, "a.md");
    assert_eq!(created, utc("2026-12-01T10:00:00Z"));
    // the property says December 18th; the file was written a moment ago, and nothing keeps the
    // property current yet: recents and ranking see the file
    assert_eq!(updated, mtime);
    assert_ne!(updated, utc("2026-12-18T19:42:07Z"));
    assert!(ctime > 0 && mtime > 0);
    assert!(hash.is_some());
}

#[test]
fn a_file_that_is_not_eligible_keeps_its_own_times_whatever_it_says() {
    let v = V::new();
    let text =
        "---\ncreated_at: 2020-01-01T00:00:00Z\nupdated_at: 2020-01-02T00:00:00Z\n---\nBody\n";
    v.write("Arch.excalidraw.md", text);
    v.write("a.md", text);
    let index = v.index(Some(Zone::UTC));
    let (ctime, mtime, created, updated, hash) = row(&index, "Arch.excalidraw.md");
    assert_eq!((created, updated, hash), (ctime, mtime, None));
    assert_eq!(row(&index, "a.md").2, utc("2020-01-01T00:00:00Z"));
}

#[test]
fn without_a_property_the_file_times_stand() {
    let v = V::new();
    v.write("plain.md", "# No front matter\n");
    v.write("other.md", "---\ntitle: x\n---\nBody\n");
    // a value that is not a time does not count either
    v.write(
        "bad.md",
        "---\nupdated_at: yesterday\ncreated_at: 12\n---\nBody\n",
    );
    let index = v.index(Some(Zone::UTC));
    for rel in ["plain.md", "other.md", "bad.md"] {
        let (ctime, mtime, created, updated, _) = row(&index, rel);
        assert_eq!((created, updated), (ctime, mtime), "{rel}");
    }
}

#[test]
fn a_legacy_date_only_value_is_the_start_of_that_day_in_the_zone_of_the_scan() {
    let v = V::new();
    v.write(
        "old.md",
        "---\ncreated_at: 2026-12-01\nupdated_at: 2026-12-18\n---\nBody\n",
    );
    let paris = v.index(Some(PARIS));
    let (_, mtime, created, updated, _) = row(&paris, "old.md");
    assert_eq!(created, utc("2026-11-30T23:00:00Z"));
    assert_eq!(updated, mtime);
    drop(paris);
    // another zone: the value is read in the zone in force when the file is next indexed (a changed
    // file, a new parser version), never re-read by itself
    v.write(
        "old.md",
        "---\ncreated_at: 2026-12-01\nupdated_at: 2026-12-18\n---\nBody!\n",
    );
    let index = v.index(Some(NEW_YORK));
    let (_, mtime, created, updated, _) = row(&index, "old.md");
    assert_eq!(created, utc("2026-12-01T05:00:00Z"));
    assert_eq!(updated, mtime);
}

#[test]
fn a_zone_less_value_with_no_readable_zone_uses_the_file_times_never_utc() {
    let v = V::new();
    v.write("old.md", "---\ncreated_at: 2026-12-18\n---\nBody\n");
    v.write(
        "exact.md",
        "---\ncreated_at: 2026-12-18T00:00:00Z\n---\nBody\n",
    );
    let index = v.index(None);
    let (ctime, _, created, _, _) = row(&index, "old.md");
    assert_eq!(created, ctime);
    // an exact value needs no zone
    let (_, _, created, _, _) = row(&index, "exact.md");
    assert_eq!(created, utc("2026-12-18T00:00:00Z"));
}

#[test]
fn a_file_time_change_alone_follows_the_file_for_a_note_without_the_property() {
    let v = V::new();
    v.write("plain.md", "# Plain\n");
    v.write(
        "stamped.md",
        "---\nupdated_at: 2026-12-18T10:00:00Z\n---\nBody\n",
    );
    let index = v.index(Some(Zone::UTC));
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(3600);
    for rel in ["plain.md", "stamped.md"] {
        fs::OpenOptions::new()
            .write(true)
            .open(v.vault.path().join(rel))
            .unwrap()
            .set_modified(later)
            .unwrap();
    }
    index.refresh_blocking().unwrap();
    let (_, mtime, _, updated, _) = row(&index, "plain.md");
    assert_eq!(updated, mtime, "a fallback follows the new file time");
    // a stale property is not what recents order by while nothing keeps it current
    let (_, mtime, _, updated, _) = row(&index, "stamped.md");
    assert_eq!(updated, mtime);
}

#[test]
fn the_stamp_hash_ignores_the_two_keys_and_exists_only_for_an_eligible_note() {
    let v = V::new();
    let body = "---\ntitle: A\n{}---\nSame body\n";
    v.write(
        "one.md",
        &body.replace(
            "{}",
            "created_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-02T10:00:00Z\n",
        ),
    );
    v.write(
        "two.md",
        &body.replace("{}", "updated_at: 2026-01-01\ncreated_at: 2025-01-01\n"),
    );
    v.write("none.md", &body.replace("{}", ""));
    v.write(
        "changed.md",
        &body.replace("Same", "Other").replace("{}", ""),
    );
    v.write(
        "broken.md",
        "---\ntitle: [oops\nupdated_at: 2026-12-02\n---\nSame body\n",
    );
    v.write(
        "Arch.excalidraw.md",
        &body.replace("{}", "updated_at: 2026-12-02\n"),
    );
    v.write(".claude/agents/x.md", &body.replace("{}", ""));
    v.write("data.base", "views: []\n");
    let index = v.index(Some(Zone::UTC));
    let hash = |rel: &str| row(&index, rel).4;
    assert!(hash("one.md").is_some());
    assert_eq!(hash("one.md"), hash("two.md"));
    assert_eq!(hash("one.md"), hash("none.md"));
    assert_ne!(hash("one.md"), hash("changed.md"));
    for none in ["broken.md", "Arch.excalidraw.md", "data.base"] {
        assert_eq!(hash(none), None, "{none}");
    }
    // the dot folders are not indexed as notes here at all
    let listed: Vec<String> = index
        .read(|c| {
            let mut st = c.prepare("SELECT path FROM files WHERE path LIKE '.claude/%'")?;
            let rows = st.query_map([], |r| r.get(0))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
        .unwrap();
    for p in listed {
        assert_eq!(hash(&p), None, "{p}");
    }
}

#[test]
fn query_files_reports_both_instants() {
    let v = V::new();
    v.write(
        "a.md",
        "---\nupdated_at: 2026-12-01T10:00:00Z\ncreated_at: 2026-11-01T10:00:00Z\n---\na\n",
    );
    v.write("b.md", "---\nupdated_at: 2026-12-10T10:00:00Z\n---\nb\n");
    let index = v.index(Some(Zone::UTC));
    let page = index
        .query_files(&FileFilter {
            ..Default::default()
        })
        .unwrap();
    let a = page.rows.iter().find(|r| r.path == "a.md").unwrap();
    assert_eq!(a.created_at, utc("2026-11-01T10:00:00Z"));
    assert_eq!(a.updated_at, a.mtime);
    assert!(a.updated_at < a.mtime + 10 * 365 * DAY);
}

// ---- phase 4: candidates, exemptions, the stamper and the switch ---------------------------------

use crate::note_stamp::stamper::{self, Gate, Stamper, QUIET_MS};
use std::path::PathBuf;

const KEEP: &str = "workspace.note-timestamps = true\n";
const LEGACY: &str = "---\ntitle: A\nupdated_at: 2024-05-01\n---\nBody\n";

impl V {
    fn root(&self) -> PathBuf {
        self.vault.path().canonicalize().unwrap()
    }

    /// The vault keeps the two keys and has a stamper (Writer's git is live in it), with the
    /// exemption writes of this thread recorded in this vault's index database.
    fn kept(&self) -> Arc<Stamper> {
        self.write(".writer/config", KEEP);
        crate::note_stamp::forget_switch(&self.root());
        exempt::use_test_db(Some(index_db_path(self.data.path(), &self.root())));
        stamper::register(&self.root())
    }

    fn feed(&self, index: &Index, rel: &str) {
        index
            .index_paths_blocking(vec![self.root().join(rel)])
            .unwrap();
    }

    fn text(&self, rel: &str) -> String {
        fs::read_to_string(self.vault.path().join(rel)).unwrap()
    }

    fn exemptions(&self, index: &Index) -> i64 {
        index
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM stamp_exempt", [], |r| r.get(0))?))
            .unwrap()
    }
}

/// The stamper's clock a poll uses: the quiet period is over.
fn after_quiet() -> i64 {
    now_ms() + QUIET_MS
}

#[test]
fn a_first_build_and_a_warm_scan_produce_no_candidate() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    assert!(stamper.is_empty(), "a first build is not an outside edit");
    index.refresh_blocking().unwrap();
    assert!(stamper.is_empty());
    // a second window's index over the same database: still nothing
    let again = v.index(Some(Zone::UTC));
    again.refresh_blocking().unwrap();
    assert!(stamper.is_empty());
}

#[test]
fn an_outside_edit_is_stamped_once_after_the_quiet_period_with_the_files_mtime() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write(
        "a.md",
        "---\ntitle: A\nupdated_at: 2024-05-01\n---\nBody, edited elsewhere\n",
    );
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
    let mtime = ms(fs::metadata(v.vault.path().join("a.md"))
        .unwrap()
        .modified())
    .unwrap();
    // not before the quiet period, and not at all while the gate says wait
    let early = stamper.poll(&v.root(), now_ms(), Some(Zone::UTC), Gate::Go);
    assert_eq!((early.stamped, early.waiting), (0, 1));
    let waiting = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Wait);
    assert_eq!((waiting.stamped, waiting.waiting), (0, 1));
    let done = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go);
    assert_eq!(done.stamped, 1);
    assert_eq!(
        v.text("a.md"),
        format!(
            "---\ntitle: A\nupdated_at: {}\n---\nBody, edited elsewhere\n",
            crate::note_stamp::format_instant(mtime)
        )
    );
    // once: nothing is left, and the stamp's own write is no new candidate (no loop)
    assert_eq!(
        stamper
            .poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go)
            .stamped,
        0
    );
    v.feed(&index, "a.md");
    assert!(stamper.is_empty());
}

#[test]
fn a_new_event_restarts_the_quiet_period_and_a_note_changed_since_is_left_alone() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write("a.md", &LEGACY.replace("Body", "One"));
    v.feed(&index, "a.md");
    // a second edit the feed has not seen yet: the observed note is no longer the note
    let second = LEGACY.replace("Body", "Two");
    v.write("a.md", &second);
    let polled = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go);
    assert_eq!((polled.stamped, polled.dropped), (0, 1));
    assert_eq!(v.text("a.md"), second, "no text was altered");
    // its own event brings the new candidate
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
    assert_eq!(
        stamper
            .poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go)
            .stamped,
        1
    );
}

#[test]
fn a_change_of_only_the_two_keys_and_a_program_that_sets_updated_at_are_no_candidate() {
    let v = V::new();
    v.write("a.md", LEGACY);
    v.write("b.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write(
        "a.md",
        &LEGACY.replace("2024-05-01", "2025-01-01T00:00:00Z"),
    );
    // the other program edits the body and sets `updated_at` itself
    v.write(
        "b.md",
        &LEGACY
            .replace("Body", "More")
            .replace("2024-05-01", "2025-02-02"),
    );
    v.feed(&index, "a.md");
    v.feed(&index, "b.md");
    assert!(stamper.is_empty());
}

#[test]
fn a_vault_that_does_not_keep_the_keys_or_has_no_stamper_follows_no_candidate() {
    // no stamper: Writer's git is not live
    let v = V::new();
    v.write("a.md", LEGACY);
    v.write(".writer/config", KEEP);
    crate::note_stamp::forget_switch(&v.root());
    let index = v.index(Some(Zone::UTC));
    v.write("a.md", &LEGACY.replace("Body", "More"));
    v.feed(&index, "a.md");
    assert!(stamper::of(&v.root()).is_none());
    // a stamper, the switch off
    let w = V::new();
    w.write("a.md", LEGACY);
    let stamper = stamper::register(&w.root());
    let index = w.index(Some(Zone::UTC));
    w.write("a.md", &LEGACY.replace("Body", "More"));
    w.feed(&index, "a.md");
    assert!(stamper.is_empty());
    // and what was waiting is forgotten when the vault stops qualifying
    stamper.observe(
        vec![stamper::Candidate {
            rel: "a.md".into(),
            stamp_hash: 1,
            updated_at: None,
        }],
        0,
    );
    let off = stamper.poll(&w.root(), after_quiet(), Some(Zone::UTC), Gate::Off);
    assert_eq!((off.stamped, off.dropped), (0, 1));
    assert!(stamper.is_empty());
}

#[test]
fn a_mechanical_write_is_exempt_once_and_an_edit_to_other_content_is_not() {
    let v = V::new();
    v.write("a.md", LEGACY);
    v.write("b.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let root = v.root();
    // a restore, a sync, an Undo: written as given, the exemption recorded first
    let restored = LEGACY.replace("Body", "Restored");
    crate::vault_ops::write_note(
        &root,
        "a.md",
        &restored,
        crate::vault_ops::Origin::Mechanical,
    )
    .unwrap();
    assert_eq!(v.exemptions(&index), 1);
    v.feed(&index, "a.md");
    assert!(stamper.is_empty(), "an exempt write is not an outside edit");
    assert_eq!(v.exemptions(&index), 0, "the entry is consumed");
    // the same note edited by another program afterwards is a candidate
    v.write("a.md", &restored.replace("Restored", "Elsewhere"));
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
    // bytes written by a sync or a restore (any file kind) go through the same record
    let theirs = LEGACY.replace("Body", "Theirs");
    crate::vault_ops::write_bytes_mechanical(
        &root,
        "b.md",
        &root.join("b.md"),
        theirs.as_bytes(),
        false,
    )
    .unwrap();
    assert_eq!(v.exemptions(&index), 1);
    v.feed(&index, "b.md");
    assert_eq!(stamper.len(), 1, "the sync's write is no candidate");
}

#[test]
fn an_exemption_nothing_consumed_is_dropped_after_a_day() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let _stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let conn = rusqlite::Connection::open(index_db_path(v.data.path(), &v.root())).unwrap();
    exempt::insert(&conn, "gone.md", 7, now_ms() - exempt::MAX_AGE_MS - 1).unwrap();
    exempt::insert(&conn, "recent.md", 8, now_ms() - 1000).unwrap();
    assert_eq!(v.exemptions(&index), 2);
    index.refresh_blocking().unwrap();
    assert_eq!(v.exemptions(&index), 1, "only the day-old entry goes");
}

#[test]
fn a_link_rewrite_of_a_move_is_exempt_and_a_mechanical_write_with_the_switch_off_records_nothing() {
    let v = V::new();
    v.write("A.md", "---\ntitle: A\n---\nSee [[B]]\n");
    v.write("B.md", "B\n");
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let root = v.root();
    crate::relocate::move_path(
        &root,
        Some(&index),
        crate::relocate::MoveScope::Strict,
        "B.md",
        "Moved/B2.md",
    )
    .unwrap();
    assert!(v.text("A.md").contains("B2"), "{}", v.text("A.md"));
    assert_eq!(v.exemptions(&index), 1, "the rewritten referrer is exempt");
    v.feed(&index, "A.md");
    assert!(stamper.is_empty());
    assert_eq!(v.exemptions(&index), 0);
    // the switch off: a mechanical write costs no table write
    v.write(".writer/config", "workspace.note-timestamps = false\n");
    crate::note_stamp::forget_switch(&root);
    crate::vault_ops::write_note(&root, "A.md", "x\n", crate::vault_ops::Origin::Mechanical)
        .unwrap();
    assert_eq!(v.exemptions(&index), 0);
}

#[test]
fn turning_the_switch_on_or_off_recomputes_the_index_and_writes_no_note() {
    let v = V::new();
    let notes = [
        ("legacy.md", LEGACY.to_string()),
        ("plain.md", "Just text\n".to_string()),
        (
            "crlf.md",
            "---\r\ntitle: C\r\nupdated_at: 2024-05-01\r\n---\r\nBody\r\n".to_string(),
        ),
        ("open.md", "---\ntitle: never closed\nBody\n".to_string()),
        (
            "stamped.md",
            "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n".to_string(),
        ),
    ];
    for (rel, text) in &notes {
        v.write(rel, text);
    }
    let before: Vec<_> = notes
        .iter()
        .map(|(rel, _)| {
            let m = fs::metadata(v.vault.path().join(rel)).unwrap();
            (v.text(rel), m.modified().unwrap())
        })
        .collect();
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let (_, mtime, _, updated, _) = row(&index, "stamped.md");
    assert_eq!(updated, utc("2026-12-18T19:42:07Z"), "kept: the property");
    assert_ne!(updated, mtime);
    // off: the file's time again, with no read of any file
    v.write(".writer/config", "workspace.note-timestamps = false\n");
    crate::note_stamp::forget_switch(&v.root());
    index.refresh_stamp_switch().unwrap();
    index.refresh_blocking().unwrap();
    let (_, mtime, _, updated, _) = row(&index, "stamped.md");
    assert_eq!(updated, mtime);
    v.write(".writer/config", KEEP);
    crate::note_stamp::forget_switch(&v.root());
    index.refresh_blocking().unwrap();
    assert_eq!(row(&index, "stamped.md").3, utc("2026-12-18T19:42:07Z"));
    // the first watcher pass, a reindex and a poll with everything on: no note was rewritten
    for (rel, _) in &notes {
        v.feed(&index, rel);
    }
    let again = v.index(Some(Zone::UTC));
    again.refresh_blocking().unwrap();
    assert!(stamper.is_empty());
    let polled = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go);
    assert_eq!(polled, stamper::Polled::default());
    for ((rel, text), (was, mtime)) in notes.iter().zip(&before) {
        assert_eq!(&v.text(rel), text);
        assert_eq!(&v.text(rel), was);
        let now = fs::metadata(v.vault.path().join(rel))
            .unwrap()
            .modified()
            .unwrap();
        assert_eq!(&now, mtime, "{rel} was rewritten");
    }
}
