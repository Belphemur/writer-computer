//! The writes Writer made that are not an edit of the note (`stamp_exempt`, ADR 2026-12-18
//! section 5, spec `SPECs/note-timestamps-spec.md` "What phase 4 changes").
//!
//! A `Mechanical` write (a sync, a merge result, a restore from history, a link rewrite, the
//! agent's Undo) records `(path, stamp_hash of the text it writes)` BEFORE it writes. When the
//! index feed later sees that very content in that file it drops the change instead of handing it
//! to the stamper as an outside edit, and deletes the entry. The entry is content-addressed, not
//! timed, so it works across processes: the app and the `writer` CLI share the index database, and
//! the CLI's write is seen by the app's watcher. An entry nothing consumed (the file changed again
//! before the index looked) is dropped after a day.

use super::paths;
use rusqlite::{params, Connection, OpenFlags};
use std::path::Path;

/// How long an entry nothing consumed is kept (ADR section 5).
pub const MAX_AGE_MS: i64 = crate::bases::datetime::MS_PER_DAY;

#[cfg(test)]
thread_local! {
    /// The database a test's writes record into (a temp one), so no test ever reaches the real app
    /// data directory.
    static TEST_DB: std::cell::RefCell<Option<std::path::PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Routes this thread's recordings to `db` (tests).
#[cfg(test)]
pub(crate) fn use_test_db(db: Option<std::path::PathBuf>) {
    TEST_DB.with(|d| *d.borrow_mut() = db);
}

/// Where the index database of the vault at `root` is, when it exists: a write never creates one.
fn db_of(root: &Path) -> Option<std::path::PathBuf> {
    #[cfg(test)]
    if let Some(db) = TEST_DB.with(|d| d.borrow().clone()) {
        return db.exists().then_some(db);
    }
    let canonical = root.canonicalize().ok()?;
    let db = paths::index_db_path(&paths::app_data_dir()?, &canonical);
    db.exists().then_some(db)
}

/// Records that `rel` of the vault at `root` is about to hold `text`, for the stamper not to take
/// it for an outside edit. Nothing when `text` has no stamp hash (a front matter that cannot be
/// parsed is never a candidate either) or the vault has no index database yet (nothing watches
/// what no index has seen). Never fails the write it precedes: a failure is logged without the
/// path.
pub fn record(root: &Path, rel: &str, text: &str) {
    let Some(hash) = crate::note_stamp::stamp_hash(text) else {
        return;
    };
    let Some(db) = db_of(root) else { return };
    let result =
        Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_WRITE).and_then(|conn| {
            conn.busy_timeout(std::time::Duration::from_secs(2))?;
            insert(&conn, rel, hash, super::now_ms())
        });
    if let Err(e) = result {
        log::warn!("note timestamps: could not record an exemption: {e}");
    }
}

pub(crate) fn insert(conn: &Connection, rel: &str, hash: i64, at: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO stamp_exempt(path, hash, at) VALUES(?1, ?2, ?3)",
        params![rel, hash, at],
    )?;
    Ok(())
}

/// Consumes the entry `(rel, hash)`: `true` when there was one (the change is Writer's own).
pub(crate) fn take(conn: &Connection, rel: &str, hash: i64) -> rusqlite::Result<bool> {
    let n = conn
        .prepare_cached("DELETE FROM stamp_exempt WHERE path = ?1 AND hash = ?2")?
        .execute(params![rel, hash])?;
    Ok(n > 0)
}

/// Drops the entries older than [`MAX_AGE_MS`] at `now`.
pub(crate) fn prune(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM stamp_exempt WHERE at < ?1",
        params![now - MAX_AGE_MS],
    )
}
