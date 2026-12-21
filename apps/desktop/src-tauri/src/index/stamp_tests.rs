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
        let s = stamper::register(&self.root());
        s.set_live(true);
        s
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
            .read(|c| {
                Ok(c.query_row(
                    "SELECT COUNT(*) FROM stamp_exempt WHERE taken_at IS NULL",
                    [],
                    |r| r.get(0),
                )?)
            })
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
    let early = stamper.poll(&v.root(), now_ms(), Some(Zone::UTC), Gate::Go, &|_| true);
    assert_eq!((early.stamped, early.waiting), (0, 1));
    let waiting = stamper.poll(
        &v.root(),
        after_quiet(),
        Some(Zone::UTC),
        Gate::Wait,
        &|_| true,
    );
    assert_eq!((waiting.stamped, waiting.waiting), (0, 1));
    let done = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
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
            .poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
                true
            })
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
    let polled = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
    assert_eq!((polled.stamped, polled.dropped), (0, 1));
    assert_eq!(v.text("a.md"), second, "no text was altered");
    // its own event brings the new candidate
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
    assert_eq!(
        stamper
            .poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
                true
            })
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
    w.write(".writer/config", "workspace.note-timestamps = false\n");
    crate::note_stamp::forget_switch(&w.root());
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
            mtime_ms: 0,
            size: 0,
        }],
        0,
    );
    let off = stamper.poll(
        &w.root(),
        after_quiet(),
        Some(Zone::UTC),
        Gate::Off,
        &|_| true,
    );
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
    let polled = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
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

// ---- on by default (the schema's one `default` line) -------------------------------------------

/// Every note shape the stamper must never rewrite on open: a legacy date-only value, no front
/// matter, CRLF, an unterminated block, an already stamped note.
fn shapes() -> [(&'static str, String); 5] {
    [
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
    ]
}

#[test]
fn an_existing_vault_with_no_setting_stored_keeps_the_keys_and_opening_it_writes_no_note() {
    let v = V::new();
    let notes = shapes();
    for (rel, text) in &notes {
        v.write(rel, text);
    }
    assert!(!v.vault.path().join(".writer/config").exists());
    crate::note_stamp::forget_switch(&v.root());
    assert!(
        crate::note_stamp::keeps(&v.root()),
        "no entry: the default, on"
    );
    let before: Vec<_> = notes
        .iter()
        .map(|(rel, _)| {
            (
                v.text(rel),
                fs::metadata(v.vault.path().join(rel))
                    .unwrap()
                    .modified()
                    .unwrap(),
            )
        })
        .collect();
    // with a stamper (Writer's git live) and without one: the first build, a warm scan, a second
    // window, the switch's recompute, the first watcher pass, a poll after the quiet period
    exempt::use_test_db(Some(index_db_path(v.data.path(), &v.root())));
    let stamper = stamper::register(&v.root());
    stamper.set_live(true);
    let index = v.index(Some(Zone::UTC));
    index.refresh_blocking().unwrap();
    index.refresh_stamp_switch().unwrap();
    index.refresh_blocking().unwrap();
    v.index(Some(Zone::UTC)).refresh_blocking().unwrap();
    for (rel, _) in &notes {
        v.feed(&index, rel);
    }
    assert!(stamper.is_empty());
    let polled = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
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

#[test]
fn a_vault_whose_config_says_false_stays_off() {
    let v = V::new();
    v.write(".writer/config", "workspace.note-timestamps = false\n");
    crate::note_stamp::forget_switch(&v.root());
    assert!(!crate::note_stamp::keeps(&v.root()));
    v.write("a.md", "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n");
    let index = v.index(Some(Zone::UTC));
    let (_, mtime, _, updated, _) = row(&index, "a.md");
    assert_eq!(updated, mtime, "off: the file's time");
    let text = "---\ntitle: X\n---\nsaved\n";
    crate::vault_ops::write_note(&v.root(), "a.md", text, crate::vault_ops::Origin::Edit).unwrap();
    assert_eq!(v.text("a.md"), text, "off: a save is written as given");
}

#[test]
fn with_no_git_set_up_only_writers_own_saves_stamp_and_the_index_reads_the_file_time() {
    let v = V::new();
    v.write("a.md", "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n");
    v.write("b.md", "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n");
    crate::note_stamp::forget_switch(&v.root());
    assert!(crate::note_stamp::keeps(&v.root()), "on by default");
    // no stamper registered: the git feature is not live in this vault
    assert!(stamper::of(&v.root()).is_none());
    let index = v.index(Some(Zone::UTC));
    // recents read the file's modified time: another program's edit is never behind a stale stamp
    let (_, mtime, _, updated, _) = row(&index, "a.md");
    assert_eq!(updated, mtime);
    // another program edits b.md: nothing stamps it in the background
    let outside = "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nEdited elsewhere\n";
    v.write("b.md", outside);
    v.feed(&index, "b.md");
    assert_eq!(v.text("b.md"), outside);
    // Writer's own save does stamp
    let text = "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nSaved\n";
    crate::vault_ops::write_note(&v.root(), "a.md", text, crate::vault_ops::Origin::Edit).unwrap();
    assert_ne!(v.text("a.md"), text);
    assert!(
        !v.text("a.md").contains("2026-12-18T19:42:07Z"),
        "{}",
        v.text("a.md")
    );
}

// ---- phase 4 review fixes ------------------------------------------------------------------------

/// Mechanically rewrites `a.md` (a link rewrite's way: the exemption is recorded first).
fn mechanical(v: &V, rel: &str, text: &str) {
    crate::vault_ops::write_note(&v.root(), rel, text, crate::vault_ops::Origin::Mechanical)
        .unwrap();
}

#[test]
fn two_windows_on_one_vault_stamp_a_mechanical_write_never() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let one = v.index(Some(Zone::UTC));
    let two = v.index(Some(Zone::UTC));
    mechanical(&v, "a.md", &LEGACY.replace("Body", "Relinked"));
    // the second window has read the old row when the first one writes and takes the exemption
    let first = Arc::new(one);
    let (hook_first, root) = (Arc::clone(&first), v.root());
    build::BEFORE_WRITE.lock().push((
        v.vault.path().to_path_buf(),
        Box::new(move || {
            hook_first
                .index_paths_blocking(vec![root.join("a.md")])
                .unwrap();
        }),
    ));
    v.feed(&two, "a.md");
    assert!(
        stamper.is_empty(),
        "the exemption was consumed by one window, the other saw it"
    );
    assert_eq!(v.text("a.md"), LEGACY.replace("Body", "Relinked"));
}

#[test]
fn an_exemption_older_than_a_day_is_not_consumed_and_the_next_batch_prunes_it() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let relinked = LEGACY.replace("Body", "Relinked");
    mechanical(&v, "a.md", &relinked);
    let hash = crate::note_stamp::stamp_hash(&relinked).unwrap();
    // the entry is two days old
    rusqlite::Connection::open(index_db_path(v.data.path(), &v.root()))
        .unwrap()
        .execute("UPDATE stamp_exempt SET at = ?1", [now_ms() - 2 * DAY])
        .unwrap();
    v.feed(&index, "a.md");
    assert_eq!(
        stamper.len(),
        1,
        "an old entry accounts for nothing: an outside edit"
    );
    assert_eq!(v.exemptions(&index), 0, "and the batch pruned it");
    let _ = hash;
}

#[test]
fn a_database_that_cannot_record_or_take_never_turns_a_write_into_a_stamp_or_stops_the_batch() {
    let v = V::new();
    v.write("a.md", LEGACY);
    v.write("b.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    rusqlite::Connection::open(index_db_path(v.data.path(), &v.root()))
        .unwrap()
        .execute_batch("DROP TABLE stamp_exempt")
        .unwrap();
    // recording fails: Writer's own write is remembered in memory and consumed by the feed
    mechanical(&v, "a.md", &LEGACY.replace("Body", "Synced"));
    // an outside edit while taking fails too: not exempt and not a candidate, and the batch goes on
    v.write("b.md", &LEGACY.replace("Body", "Elsewhere"));
    v.feed(&index, "a.md");
    v.feed(&index, "b.md");
    assert!(stamper.is_empty());
    assert!(
        index
            .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM files", [], |r| r.get::<_, i64>(0))?))
            .unwrap()
            >= 2
    );
}

#[test]
fn the_index_reads_the_property_only_while_outside_edits_are_stamped() {
    let v = V::new();
    v.write("a.md", "---\nupdated_at: 2026-12-18T19:42:07Z\n---\nBody\n");
    let stamper = v.kept();
    stamper.set_live(false);
    let index = v.index(Some(Zone::UTC));
    let (_, mtime, _, updated, _) = row(&index, "a.md");
    assert_eq!(
        updated, mtime,
        "switch on, git not live: a note edited elsewhere must not sink"
    );
    stamper.set_live(true);
    index.refresh_stamp_switch().unwrap();
    index.refresh_blocking().unwrap();
    assert_eq!(row(&index, "a.md").3, utc("2026-12-18T19:42:07Z"));
    stamper.set_live(false);
    index.refresh_stamp_switch().unwrap();
    index.refresh_blocking().unwrap();
    assert_eq!(row(&index, "a.md").3, mtime);
}

#[test]
fn a_note_edited_while_writer_was_closed_is_a_candidate_of_the_first_scan_after_the_stamper_exists()
{
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let first = v.index(Some(Zone::UTC));
    drop(first);
    v.write("a.md", &LEGACY.replace("Body", "Edited while closed"));
    // the stamper is registered when the window opens, before the scan (ADR section 5)
    let again = v.index(Some(Zone::UTC));
    again.refresh_blocking().unwrap();
    assert_eq!(stamper.len(), 1);
    // a vault with no stamper at the time of the scan hands nothing over
    let w = V::new();
    w.write("a.md", LEGACY);
    w.write(".writer/config", KEEP);
    crate::note_stamp::forget_switch(&w.root());
    drop(w.index(Some(Zone::UTC)));
    w.write("a.md", &LEGACY.replace("Body", "Edited while closed"));
    let late = w.index(Some(Zone::UTC));
    late.refresh_blocking().unwrap();
    assert!(stamper::of(&w.root()).is_none());
}

#[test]
fn the_git_feature_opens_before_the_index_scan_of_a_window() {
    let src = include_str!("../commands/workspace.rs");
    let open = src.find("on_workspace_open(").expect("the feature hook");
    let scan = src
        .find("ensure_index_with(&handle")
        .expect("the index open");
    assert!(open < scan, "register the stamper before the first scan");
}

#[test]
fn a_file_still_being_written_waits_a_new_quiet_period() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write("a.md", &LEGACY.replace("Body", "Part one"));
    v.feed(&index, "a.md");
    // the same bytes, a later mtime: a program still at work on the file, not stamped yet
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(30);
    fs::File::options()
        .write(true)
        .open(v.vault.path().join("a.md"))
        .unwrap()
        .set_modified(later)
        .unwrap();
    let t = after_quiet();
    let p = stamper.poll(&v.root(), t, Some(Zone::UTC), Gate::Go, &|_| true);
    assert_eq!((p.stamped, p.waiting), (0, 1), "moving: waits");
    // not stamped a second later either (a new quiet period), then stamped
    let p = stamper.poll(&v.root(), t + 1_000, Some(Zone::UTC), Gate::Go, &|_| true);
    assert_eq!(p.stamped, 0);
    let p = stamper.poll(&v.root(), t + QUIET_MS, Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
    assert_eq!(p.stamped, 1);
}

#[test]
fn a_note_is_not_stamped_again_within_the_backoff_but_stamped_after_it() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let mut now = 0;
    for round in 0..3 {
        v.write("a.md", &LEGACY.replace("Body", &format!("Edit {round}")));
        v.feed(&index, "a.md");
        if round == 0 {
            now = after_quiet();
            let p = stamper.poll(&v.root(), now, Some(Zone::UTC), Gate::Go, &|_| true);
            assert_eq!(p.stamped, 1);
            continue;
        }
        // a tool that rewrites the file after each stamp: deferred, not dropped
        now += QUIET_MS * 2;
        let p = stamper.poll(&v.root(), now, Some(Zone::UTC), Gate::Go, &|_| true);
        assert_eq!((p.stamped, p.waiting), (0, 1), "round {round}");
    }
    let p = stamper.poll(
        &v.root(),
        now + stamper::BACKOFF_MS,
        Some(Zone::UTC),
        Gate::Go,
        &|_| true,
    );
    assert_eq!(p.stamped, 1, "after the interval the edit is stamped");
}

#[test]
fn an_exemption_the_database_refused_is_remembered_so_the_write_is_still_not_stamped() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    // recording fails (a busy or unwritable database); taking would still work
    rusqlite::Connection::open(index_db_path(v.data.path(), &v.root()))
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER no_record BEFORE INSERT ON stamp_exempt \
             BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .unwrap();
    mechanical(&v, "a.md", &LEGACY.replace("Body", "Synced"));
    assert_eq!(v.exemptions(&index), 0, "nothing was stored");
    v.feed(&index, "a.md");
    assert!(
        stamper.is_empty(),
        "Writer's own write is not an outside edit"
    );
    // an edit of other content is still one
    v.write("a.md", &LEGACY.replace("Body", "Elsewhere"));
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
}

// ---- phase 4, first bot review ---------------------------------------------------------------------

#[test]
fn a_mechanical_write_that_also_moved_updated_at_still_consumes_its_exemption() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    // a restore: another body and another `updated_at` (no candidate either way)
    mechanical(
        &v,
        "a.md",
        &LEGACY
            .replace("Body", "Restored")
            .replace("2024-05-01", "2025-03-03T00:00:00Z"),
    );
    assert_eq!(v.exemptions(&index), 1);
    v.feed(&index, "a.md");
    assert!(stamper.is_empty());
    assert_eq!(
        v.exemptions(&index),
        0,
        "a stale entry would excuse a later edit"
    );
}

#[test]
fn a_stamper_of_a_closed_vault_writes_nothing_more() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write("a.md", &LEGACY.replace("Body", "Edited"));
    v.feed(&index, "a.md");
    assert_eq!(stamper.len(), 1);
    // the last window closes while a pass already holds the stamper
    stamper::unregister(&v.root());
    let p = stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
    assert_eq!(p.stamped, 0);
    assert_eq!(v.text("a.md"), LEGACY.replace("Body", "Edited"));
}

#[test]
fn an_edit_deferred_by_the_backoff_is_not_asked_about_the_repository_again() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    v.write("a.md", &LEGACY.replace("Body", "One"));
    v.feed(&index, "a.md");
    let t = after_quiet();
    assert_eq!(
        stamper
            .poll(&v.root(), t, Some(Zone::UTC), Gate::Go, &|_| true)
            .stamped,
        1
    );
    // an outside edit inside the backoff; Writer's own commit then saves it, so at the end of the
    // backoff it equals HEAD: it was an edit when first seen, and is stamped
    v.write("a.md", &LEGACY.replace("Body", "Two"));
    v.feed(&index, "a.md");
    let t2 = t + 2 * QUIET_MS;
    assert_eq!(
        stamper
            .poll(&v.root(), t2, Some(Zone::UTC), Gate::Go, &|_| true)
            .stamped,
        0
    );
    let p = stamper.poll(
        &v.root(),
        t2 + stamper::BACKOFF_MS,
        Some(Zone::UTC),
        Gate::Go,
        &|_| false,
    );
    assert_eq!(p.stamped, 1);
}

#[test]
fn an_app_with_no_stamper_reads_updated_at_from_the_files_never_leaves_it_to_the_cli() {
    let v = V::new();
    v.write(".writer/config", KEEP);
    crate::note_stamp::forget_switch(&v.root());
    assert!(stamper::of(&v.root()).is_none());
    assert_eq!(crate::note_stamp::index_kept(&v.root()), Some(false));
    let _ = v.kept();
    assert_eq!(crate::note_stamp::index_kept(&v.root()), Some(true));
    stamper::unregister(&v.root());
    assert_eq!(crate::note_stamp::index_kept(&v.root()), Some(false));
}

// ---- a shell command's `writer move` during a turn: its rewrites are never an edit of the turn ------

fn rows(v: &V) -> i64 {
    rusqlite::Connection::open(index_db_path(v.data.path(), &v.root()))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM stamp_exempt", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn a_rewrite_the_index_already_consumed_is_still_no_edit_of_the_turn_until_the_referrer_is_edited()
{
    use crate::vault_ops::{stamp_turn_note, TurnPre};
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let relinked = LEGACY.replace("Body", "[[Renamed]]");
    mechanical(&v, "a.md", &relinked);
    v.feed(&index, "a.md");
    assert_eq!(v.exemptions(&index), 0, "taken by the index");
    assert_eq!(rows(&v), 1, "and still recorded");
    // the turn ends: the referrer is not stamped
    assert!(!stamp_turn_note(&v.root(), "a.md", &TurnPre::Changed, None));
    assert!(!stamp_turn_note(
        &v.root(),
        "a.md",
        &TurnPre::Text(Some(LEGACY.into())),
        None
    ));
    assert_eq!(v.text("a.md"), relinked);
    // the agent edited the same referrer afterwards in the turn: its hash is its own, it is stamped
    v.write(
        "a.md",
        &relinked.replace("[[Renamed]]", "[[Renamed]] and more"),
    );
    assert!(stamp_turn_note(&v.root(), "a.md", &TurnPre::Changed, None));
    assert!(v.text("a.md").contains("and more"));
    assert!(stamper.is_empty());
}

#[test]
fn a_taken_row_exempts_the_candidate_rule_once_only() {
    let v = V::new();
    v.write("a.md", LEGACY);
    let stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    let relinked = LEGACY.replace("Body", "Relinked");
    mechanical(&v, "a.md", &relinked);
    v.feed(&index, "a.md");
    assert!(stamper.is_empty());
    // another program writes something else, then the very same content again: not Writer's now
    v.write("a.md", &LEGACY.replace("Body", "Elsewhere"));
    v.feed(&index, "a.md");
    stamper.poll(&v.root(), after_quiet(), Some(Zone::UTC), Gate::Go, &|_| {
        true
    });
    v.write("a.md", &relinked);
    v.feed(&index, "a.md");
    assert_eq!(
        stamper.len(),
        1,
        "the consumed row does not excuse a second time"
    );
}

#[test]
fn a_recorded_product_is_forgotten_at_the_day_bound() {
    use crate::vault_ops::{stamp_turn_note, TurnPre};
    let v = V::new();
    v.write("a.md", LEGACY);
    let _stamper = v.kept();
    let index = v.index(Some(Zone::UTC));
    mechanical(&v, "a.md", &LEGACY.replace("Body", "Relinked"));
    v.feed(&index, "a.md");
    let db = rusqlite::Connection::open(index_db_path(v.data.path(), &v.root())).unwrap();
    db.execute("UPDATE stamp_exempt SET at = ?1", [now_ms() - 2 * DAY])
        .unwrap();
    // too old to vouch for the text; and the next batch removes it
    assert!(stamp_turn_note(&v.root(), "a.md", &TurnPre::Changed, None));
    v.write("b.md", "x\n");
    v.feed(&index, "b.md");
    assert_eq!(rows(&v), 0);
}
