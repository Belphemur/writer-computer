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
