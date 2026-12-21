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

/// One open connection per database, reused by the writes of a pass (a sync records one exemption
/// per file: not one connection each) and dropped after [`IDLE`] or when the database file is
/// another one (a cache rebuilt by a schema change).
struct Cached {
    db: std::path::PathBuf,
    id: Option<u64>,
    conn: Connection,
    used: std::time::Instant,
}

static CACHED: parking_lot::Mutex<Option<Cached>> = parking_lot::Mutex::new(None);

const IDLE: std::time::Duration = std::time::Duration::from_secs(5);

fn file_id(db: &Path) -> Option<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(db).ok().map(|m| m.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = db;
        None
    }
}

fn with_connection<T>(
    db: &Path,
    f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
) -> rusqlite::Result<T> {
    let mut slot = CACHED.lock();
    let id = file_id(db);
    let fresh = slot
        .as_ref()
        .is_some_and(|c| c.db == db && c.id == id && c.used.elapsed() < IDLE);
    if !fresh {
        let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))?;
        *slot = Some(Cached {
            db: db.to_path_buf(),
            id,
            conn,
            used: std::time::Instant::now(),
        });
    }
    let cached = slot.as_mut().expect("just set");
    cached.used = std::time::Instant::now();
    let out = f(&cached.conn);
    if out.is_err() {
        *slot = None;
    }
    out
}

/// Exemptions the database could not take (it was busy or unwritable): the write goes ahead, so
/// the content is remembered here, per process, and the feed consumes it like a stored entry. A
/// failure to record is never a licence to stamp Writer's own write. Bounded; lost at exit, when
/// the file's content is no longer "just written" anyway.
static MEMORY: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashMap<MemoryKey, i64>>> =
    std::sync::LazyLock::new(Default::default);

/// Which vault's database, which note, which content: another vault's identical note never
/// consumes this one's entry.
type MemoryKey = (String, String, i64);

fn memory_key(db: &str, rel: &str, hash: i64) -> MemoryKey {
    // the same file under whatever spelling the caller and SQLite each have of its path
    let db = Path::new(db)
        .canonicalize()
        .map_or_else(|_| db.to_string(), |p| p.to_string_lossy().into_owned());
    (db, rel.to_string(), hash)
}

const MEMORY_CAP: usize = 4096;

/// Records that `rel` of the vault at `root` is about to hold `text`, for the stamper not to take
/// it for an outside edit. Nothing when `text` has no stamp hash (a front matter that cannot be
/// parsed is never a candidate either) or the vault has no index database yet (nothing watches
/// what no index has seen). Never fails the write it precedes: a failure is logged without the
/// path and the entry is kept in memory instead (`MEMORY`).
pub fn record(root: &Path, rel: &str, text: &str) {
    let Some(hash) = crate::note_stamp::stamp_hash(text) else {
        return;
    };
    let Some(db) = db_of(root) else { return };
    let result = with_connection(&db, |conn| insert(conn, rel, hash, super::now_ms()));
    if let Err(e) = result {
        log::warn!("note timestamps: could not record an exemption: {e}");
        let mut memory = MEMORY.lock();
        if memory.len() < MEMORY_CAP {
            let key = memory_key(&db.to_string_lossy(), rel, hash);
            memory.insert(key, super::now_ms());
        }
    }
}

/// Takes back the exemption of a write that failed: nothing was written, so the content must not
/// excuse a later edit that happens to produce it.
pub fn forget(root: &Path, rel: &str, text: &str) {
    let Some(hash) = crate::note_stamp::stamp_hash(text) else {
        return;
    };
    let Some(db) = db_of(root) else { return };
    MEMORY
        .lock()
        .remove(&memory_key(&db.to_string_lossy(), rel, hash));
    let _ = with_connection(&db, |conn| {
        conn.execute(
            "DELETE FROM stamp_exempt WHERE path = ?1 AND hash = ?2",
            params![rel, hash],
        )
    });
}

pub(crate) fn insert(conn: &Connection, rel: &str, hash: i64, at: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT OR REPLACE INTO stamp_exempt(path, hash, at) VALUES(?1, ?2, ?3)",
        params![rel, hash, at],
    )?;
    Ok(())
}

/// Consumes the entry `(rel, hash)` made no more than [`MAX_AGE_MS`] before `now`: `true` when
/// there was one (the change is Writer's own). An older entry is not consumed, it is pruned.
pub(crate) fn take(conn: &Connection, rel: &str, hash: i64, now: i64) -> rusqlite::Result<bool> {
    let key = memory_key(conn.path().unwrap_or(""), rel, hash);
    if let Some(at) = MEMORY.lock().remove(&key) {
        if at >= now - MAX_AGE_MS {
            return Ok(true);
        }
    }
    let n = conn
        .prepare_cached("DELETE FROM stamp_exempt WHERE path = ?1 AND hash = ?2 AND at >= ?3")?
        .execute(params![rel, hash, now - MAX_AGE_MS])?;
    Ok(n > 0)
}

/// Drops the entries older than [`MAX_AGE_MS`] at `now`.
pub(crate) fn prune(conn: &Connection, now: i64) -> rusqlite::Result<usize> {
    conn.execute(
        "DELETE FROM stamp_exempt WHERE at < ?1",
        params![now - MAX_AGE_MS],
    )
}

/// Test helpers for the writers of Writer's own changes (sync, merge, history): a recording
/// database of a temp dir, and what it holds.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// A database with only the exemption table, this thread's recordings routed to it.
    pub(crate) fn recording_db(dir: &Path) -> std::path::PathBuf {
        let db = dir.join("exempt.sqlite");
        Connection::open(&db)
            .unwrap()
            .execute_batch(
                "CREATE TABLE stamp_exempt(path TEXT NOT NULL, hash INTEGER NOT NULL, at INTEGER NOT NULL, \
                 PRIMARY KEY(path, hash)) WITHOUT ROWID",
            )
            .unwrap();
        use_test_db(Some(db.clone()));
        db
    }

    /// The paths recorded in `db`.
    pub(crate) fn recorded(db: &Path) -> Vec<String> {
        let conn = Connection::open(db).unwrap();
        let mut q = conn
            .prepare("SELECT path FROM stamp_exempt ORDER BY path")
            .unwrap();
        q.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    fn db(dir: &Path, name: &str) -> Connection {
        let c = Connection::open(dir.join(name)).unwrap();
        c.execute_batch(
            "CREATE TABLE stamp_exempt(path TEXT NOT NULL, hash INTEGER NOT NULL, at INTEGER NOT NULL, \
             PRIMARY KEY(path, hash)) WITHOUT ROWID",
        )
        .unwrap();
        c
    }

    #[test]
    fn a_remembered_exemption_belongs_to_its_vault_and_expires_with_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (db(dir.path(), "a.sqlite"), db(dir.path(), "b.sqlite"));
        let key = memory_key(a.path().unwrap(), "n.md", 7);
        MEMORY.lock().insert(key.clone(), 1_000);
        // another vault's identical note and content never consumes it
        assert!(!take(&b, "n.md", 7, 2_000).unwrap());
        assert!(MEMORY.lock().contains_key(&key));
        assert!(take(&a, "n.md", 7, 2_000).unwrap());
        // older than a day: not consumed
        MEMORY.lock().insert(key, 1_000);
        assert!(!take(&a, "n.md", 7, 1_000 + MAX_AGE_MS + 1).unwrap());
    }
}
