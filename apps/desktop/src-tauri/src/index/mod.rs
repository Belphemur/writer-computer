//! Vault index: a SQLite cache of file metadata, frontmatter properties, tags,
//! links, headings, tasks and the tables block ids name (Obsidian Bases spec, section 4.1).
//!
//! This module is deliberately free of `tauri::` types so the Tauri app
//! (`commands/index.rs`) and the standalone `writer` CLI share one
//! implementation. The database lives in the app data directory, never in the
//! vault; nothing is ever written to the vault or to `.obsidian`.
//!
//! Concurrency: one writer thread owns the only write connection and executes
//! jobs from a queue (scan, re-index paths). Queries use a small pool of
//! read-only WAL connections and never wait for the writer. The index is a
//! cache: deleting the database file is always safe.

pub mod bases_source;
mod build;
pub(crate) mod edges;
pub(crate) mod exempt;
mod extract;
pub(crate) mod frontmatter;
pub mod fts;
pub mod graph;
pub mod inline_fields;
pub mod kinds;
pub mod link_rewrite;
pub(crate) mod markdown;
pub mod names;
pub(crate) mod note;
pub mod patch;
pub mod paths;
mod query;
pub mod rank;
pub(crate) mod resolve;
mod schema;
mod search;
mod search_filters;
mod search_plan;
mod search_query;
mod search_where;
pub mod snapshot;
pub(crate) mod yaml;

#[cfg(test)]
mod block_tests;
#[cfg(test)]
mod chat_tests;
#[cfg(test)]
mod graph_tests;
#[cfg(test)]
mod kinds_tests;
#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod stamp_tests;
#[cfg(test)]
mod task_rows_tests;
#[cfg(test)]
mod tests;

/// Notes shared by the nested-tag tests of the index, search, CLI and Bases
/// (one fixture, so the rule is checked the same way everywhere): `research`
/// must match the first three notes, `research/hlo` the first two,
/// `research/hlo/docs` the first, and nothing but `researcher` matches the
/// last (a whole-segment prefix, never a substring). Every note
/// contains the word `nested` (Search needs a term next to a `tag:` filter).
#[cfg(test)]
pub(crate) const NESTED_TAG_NOTES: &[(&str, &str)] = &[
    ("Tags/Deep.md", "# Deep\nnested #research/hlo/docs\n"),
    ("Tags/Mid.md", "---\ntags: [Research/HLO]\n---\nnested\n"),
    ("Tags/Top.md", "nested #Research\n"),
    ("Tags/Other.md", "nested #researcher\n"),
];

pub use build::ScanStats;
pub(crate) use build::{ms, now_ms, walk_builder_with};
pub use fts::{fts_size_bytes, FtsMaintenance, FTS_MAX_BODY_BYTES};
#[cfg(test)]
pub(crate) use paths::cli_app_data_dir_from;
pub use paths::{cli_app_data_dir, index_db_path, vault_key, INDEX_DIR_ENV, RELEASE_IDENTIFIER};
pub use query::*;
pub use schema::{schema_version, PARSER_VERSION};
pub use search::{
    filter_labels, has_text_terms, relevance, MatchKind, Relevance, SearchHit, SearchOptions,
    SearchPage, Snippet, CASE_SCAN_CAP,
};
pub use search_filters::{filter_rows, query_help};
pub use search_query::{MAX_DEPTH, MAX_QUERY_CHARS, MAX_TERMS};

/// Every filter key of the query language (`tag`, `path`, `folder`...).
pub fn filter_keys() -> Vec<&'static str> {
    search_filters::all_keys()
}
pub use search_where::{resolve_filter, search_filtered};
pub use snapshot::GraphSnapshot;

use parking_lot::Mutex;
use resolve::PathIndex;
use rusqlite::Connection;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
use std::sync::Arc;
use std::thread::JoinHandle;

#[derive(Debug, thiserror::Error)]
pub enum IndexError {
    #[error("index database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("index I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("index scan cancelled")]
    Cancelled,
    #[error("index is closed")]
    Closed,
    #[error("invalid index request: {0}")]
    Invalid(String),
    #[error("index internal error: {0}")]
    Internal(String),
}

/// What changed, for `index://changed`. `full` means "everything may have
/// changed" (cold build or a very large batch); `paths` is then empty.
#[derive(Debug, Clone, Serialize)]
pub struct ChangeBatch {
    pub paths: Vec<String>,
    pub full: bool,
}

pub type ChangeCallback = Arc<dyn Fn(ChangeBatch) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum IndexState {
    Building,
    Ready,
    Error,
}

#[derive(Default)]
struct StatusInner {
    ready: bool,
    scanning: bool,
    built_at: Option<i64>,
    last_error: Option<String>,
    rebuilt_reason: Option<String>,
    last_scan: Option<ScanStats>,
}

pub(crate) struct Shared {
    pub root: PathBuf,
    pub db_path: PathBuf,
    external_cancel: Arc<AtomicBool>,
    stop: AtomicBool,
    pub scanned: AtomicU64,
    /// Bumped after every writer job; keys the derived caches.
    epoch: AtomicU64,
    status: Mutex<StatusInner>,
    on_change: Option<ChangeCallback>,
    /// Perf A/B in tests: build without the full-text rows.
    #[cfg(test)]
    pub(crate) fts_disabled: AtomicBool,
    /// A listing policy for this index only (tests): the process-wide one is shared by every test.
    #[cfg(test)]
    pub(crate) policy_override: Mutex<Option<crate::code_files::Policy>>,
    /// The time zone a scan reads zone-less `created_at` / `updated_at` values in (tests): `None`
    /// is the operating system's. The outer option is "set".
    #[cfg(test)]
    pub(crate) zone_override: Mutex<Option<Option<crate::local_time::Zone>>>,
}

impl Shared {
    /// The policy a scan or an update indexes under: the process-wide one (`code_files`), which
    /// decides each file's kind and whether it is read.
    pub fn policy(&self) -> crate::code_files::Policy {
        #[cfg(test)]
        if let Some(p) = self.policy_override.lock().clone() {
            return p;
        }
        crate::code_files::policy()
    }

    /// The zone a scan or an update reads a zone-less `created_at` / `updated_at` in: the
    /// operating system's, read once per scan (`None` when it cannot be read: such a value is then
    /// not a time, the file's own time stands, never UTC).
    pub fn zone(&self) -> Option<crate::local_time::Zone> {
        #[cfg(test)]
        if let Some(z) = *self.zone_override.lock() {
            return z;
        }
        match crate::local_time::Zone::system() {
            Ok(z) => Some(z),
            Err(e) => {
                log::warn!(
                    "vault index: {e}; created_at and updated_at without a zone use the file times"
                );
                None
            }
        }
    }

    pub fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.external_cancel.load(Ordering::Relaxed)
    }

    /// Recomputes `files.updated_at` when the vault's switch (`note_stamp::keeps`) is not the one
    /// the rows were last computed under (spec rule 9: the column is the property's instant only
    /// where Writer keeps it current, else the file's mtime). Unchanged files are skipped by
    /// mtime, so a scan alone would never refresh them: the raw instant is in `files.stamp_at`,
    /// so this reads no file and writes none. Runs on the writer thread before each job.
    fn sync_kept(&self, conn: &Connection) {
        // no stamper in this process and the switch on: the app's answer stands (`index_kept`)
        let Some(kept) = crate::note_stamp::index_kept(&self.root) else {
            return;
        };
        let want = if kept { "1" } else { "0" };
        let first = match schema::meta(conn, "stamps_kept") {
            Ok(Some(v)) if v == want => return,
            Ok(None) => true,
            _ => false,
        };
        let done = conn
            .execute(
                "UPDATE files SET updated_at = CASE WHEN ?1 AND stamp_at IS NOT NULL \
                 THEN stamp_at ELSE mtime END",
                [kept],
            )
            .and_then(|_| schema::set_meta(conn, "stamps_kept", want));
        match done {
            // a database just built: nobody has seen its rows yet
            Ok(()) if first => {}
            Ok(()) => {
                self.epoch.fetch_add(1, Ordering::SeqCst);
                notify(self, Vec::new(), true);
            }
            Err(e) => log::warn!("vault index: could not refresh the note times: {e}"),
        }
    }
}

type Reply<T> = Option<SyncSender<Result<T, IndexError>>>;

enum Job {
    Scan(Reply<ScanStats>),
    Paths(Vec<PathBuf>, Reply<Vec<String>>),
    Fts(FtsMaintenance, Reply<()>),
    /// The vault's note-timestamps switch may have changed (`Shared::sync_kept`).
    Switch,
    Shutdown,
}

pub struct OpenParams {
    pub root: PathBuf,
    pub app_data_dir: PathBuf,
    /// Flipped by the owner on workspace switch (the `cancel_index` token).
    pub cancel: Arc<AtomicBool>,
    pub on_change: Option<ChangeCallback>,
}

struct ReadPool {
    db_path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl ReadPool {
    const MAX_IDLE: usize = 4;

    fn with<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        let conn = match self.idle.lock().pop() {
            Some(c) => c,
            None => schema::open_reader(&self.db_path)?,
        };
        let result = f(&conn);
        let mut idle = self.idle.lock();
        if idle.len() < Self::MAX_IDLE {
            idle.push(conn);
        }
        result
    }
}

/// Derived data rebuilt lazily when the index epoch moves.
#[derive(Default)]
struct EpochCache {
    epoch: u64,
    paths: Option<Arc<PathIndex>>,
    snapshot: Option<Arc<GraphSnapshot>>,
}

pub struct Index {
    shared: Arc<Shared>,
    jobs: Sender<Job>,
    worker: Mutex<Option<JoinHandle<()>>>,
    readers: ReadPool,
    cache: Mutex<EpochCache>,
}

impl Index {
    /// Open (creating or rebuilding as needed) the index for `params.root`.
    /// Returns immediately after the database is ready; call [`Self::start_scan`]
    /// or [`Self::refresh_blocking`] to populate it.
    pub fn open(params: OpenParams) -> Result<Index, IndexError> {
        let root = params.root.canonicalize()?;
        if !root.is_dir() {
            return Err(IndexError::Invalid(format!(
                "{} is not a directory",
                root.display()
            )));
        }
        let root_str = root
            .to_str()
            .ok_or_else(|| IndexError::Invalid("workspace path is not valid UTF-8".into()))?
            .to_string();
        paths::remember_app_data_dir(&params.app_data_dir);
        let db_path = index_db_path(&params.app_data_dir, &root);
        let opened = schema::open_or_rebuild(&db_path, &root_str)?;
        let shared = Arc::new(Shared {
            root,
            db_path: db_path.clone(),
            external_cancel: params.cancel,
            stop: AtomicBool::new(false),
            scanned: AtomicU64::new(0),
            epoch: AtomicU64::new(0),
            status: Mutex::new(StatusInner {
                rebuilt_reason: opened.rebuilt_reason,
                ..Default::default()
            }),
            on_change: params.on_change,
            #[cfg(test)]
            fts_disabled: AtomicBool::new(false),
            #[cfg(test)]
            policy_override: Mutex::new(None),
            #[cfg(test)]
            zone_override: Mutex::new(None),
        });
        let conn = opened.conn;
        let paths = build::load_path_index(&conn)?;
        {
            // A database that already holds a completed build is queryable
            // right away; a warm refresh only brings it up to date.
            let has_build = conn
                .query_row("SELECT value FROM meta WHERE key = 'built_at'", [], |r| {
                    r.get::<_, String>(0)
                })
                .ok();
            let mut st = shared.status.lock();
            st.built_at = has_build.and_then(|v| v.parse().ok());
            st.ready = st.built_at.is_some();
        }
        let (tx, rx) = channel::<Job>();
        let worker_shared = Arc::clone(&shared);
        let handle = std::thread::Builder::new()
            .name("vault-index-writer".into())
            .spawn(move || worker_main(conn, paths, worker_shared, rx))?;
        Ok(Index {
            shared,
            jobs: tx,
            worker: Mutex::new(Some(handle)),
            readers: ReadPool {
                db_path,
                idle: Mutex::new(Vec::new()),
            },
            cache: Mutex::new(EpochCache::default()),
        })
    }

    /// Headless entry point for the `writer` CLI: open the same database as the
    /// app and bring it up to date before returning. Pass `None` to use
    /// [`cli_app_data_dir`] (`WRITER_INDEX_DIR` or the release identifier's
    /// app data directory).
    pub fn open_for_cli(root: &Path, app_data_dir: Option<&Path>) -> Result<Index, IndexError> {
        let app_data_dir = match app_data_dir {
            Some(p) => p.to_path_buf(),
            None => cli_app_data_dir().map_err(IndexError::Invalid)?,
        };
        let index = Index::open(OpenParams {
            root: root.to_path_buf(),
            app_data_dir,
            cancel: Arc::new(AtomicBool::new(false)),
            on_change: None,
        })?;
        index.refresh_blocking()?;
        Ok(index)
    }

    /// Counter that changes whenever the indexed data may have changed.
    pub fn epoch(&self) -> u64 {
        self.shared.epoch.load(Ordering::SeqCst)
    }

    /// One derived value, built on first use after the epoch moved and shared until it moves
    /// again. `slot` picks its cell in the cache; `build` gets the epoch it is built for.
    fn cached<T>(
        &self,
        slot: fn(&mut EpochCache) -> &mut Option<Arc<T>>,
        build: impl FnOnce(u64) -> Result<T, IndexError>,
    ) -> Result<Arc<T>, IndexError> {
        let epoch = self.epoch();
        {
            let mut c = self.cache.lock();
            if c.epoch == epoch {
                if let Some(v) = slot(&mut c) {
                    return Ok(Arc::clone(v));
                }
            }
        }
        let built = Arc::new(build(epoch)?);
        let mut c = self.cache.lock();
        if c.epoch != epoch {
            *c = EpochCache {
                epoch,
                ..EpochCache::default()
            };
        }
        *slot(&mut c) = Some(Arc::clone(&built));
        Ok(built)
    }

    /// Path index (link resolution), cached per epoch.
    pub(crate) fn cached_paths(&self) -> Result<Arc<PathIndex>, IndexError> {
        self.cached(|c| &mut c.paths, |_| self.read(build::load_path_index))
    }

    /// The note graph in memory (backlinks for Bases, paths, hubs, components), cached per
    /// epoch and built off the writer thread on first use.
    pub fn graph_snapshot(&self) -> Result<Arc<GraphSnapshot>, IndexError> {
        self.cached(
            |c| &mut c.snapshot,
            |epoch| self.read(|conn| graph::load_snapshot(conn, epoch)),
        )
    }

    pub fn root(&self) -> &Path {
        &self.shared.root
    }

    /// [`Self::close`] ran: the index no longer follows its vault.
    pub fn is_closed(&self) -> bool {
        self.shared.stop.load(Ordering::SeqCst)
    }

    pub fn db_path(&self) -> &Path {
        &self.shared.db_path
    }

    fn send(&self, job: Job) -> Result<(), IndexError> {
        self.jobs.send(job).map_err(|_| IndexError::Closed)
    }

    /// Queue a scan (cold build or warm diff) and return immediately.
    pub fn start_scan(&self) -> Result<(), IndexError> {
        self.send(Job::Scan(None))
    }

    /// Tests outside `index/`: index under `policy` (a feature switched off) instead of the
    /// process-wide one, from the next scan on (`Shared::policy`).
    #[cfg(test)]
    pub(crate) fn set_policy_for_test(&self, policy: Option<crate::code_files::Policy>) {
        *self.shared.policy_override.lock() = policy;
    }

    /// Scan and wait for the result.
    pub fn refresh_blocking(&self) -> Result<ScanStats, IndexError> {
        let (tx, rx) = sync_channel(1);
        self.send(Job::Scan(Some(tx)))?;
        rx.recv().map_err(|_| IndexError::Closed)?
    }

    /// Queue a re-index of absolute `paths` and return immediately.
    pub fn queue_paths(&self, paths: Vec<PathBuf>) -> Result<(), IndexError> {
        self.send(Job::Paths(paths, None))
    }

    /// Re-index absolute `paths` and wait. Returns the vault-relative paths
    /// that were written or removed.
    /// The vault's note-timestamps switch may have changed: recompute `files.updated_at` now
    /// (otherwise the next job does).
    pub fn refresh_stamp_switch(&self) -> Result<(), IndexError> {
        self.jobs.send(Job::Switch).map_err(|_| IndexError::Closed)
    }

    pub fn index_paths_blocking(&self, paths: Vec<PathBuf>) -> Result<Vec<String>, IndexError> {
        let (tx, rx) = sync_channel(1);
        self.send(Job::Paths(paths, Some(tx)))?;
        rx.recv().map_err(|_| IndexError::Closed)?
    }

    pub(crate) fn read<T>(
        &self,
        f: impl FnOnce(&Connection) -> Result<T, IndexError>,
    ) -> Result<T, IndexError> {
        self.readers.with(f)
    }

    /// Stop the writer thread (aborting a running scan) and wait for it.
    pub fn close(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        let _ = self.jobs.send(Job::Shutdown);
        if let Some(handle) = self.worker.lock().take() {
            let _ = handle.join();
        }
    }
}

impl Drop for Index {
    fn drop(&mut self) {
        self.close();
    }
}

fn notify(shared: &Shared, paths: Vec<String>, full: bool) {
    if paths.is_empty() && !full {
        return;
    }
    if let Some(cb) = &shared.on_change {
        cb(ChangeBatch { paths, full });
    }
}

fn worker_main(
    mut conn: Connection,
    mut paths: PathIndex,
    shared: Arc<Shared>,
    rx: std::sync::mpsc::Receiver<Job>,
) {
    for job in rx {
        match job {
            Job::Shutdown => break,
            Job::Switch => shared.sync_kept(&conn),
            Job::Scan(reply) => {
                shared.sync_kept(&conn);
                shared.status.lock().scanning = true;
                let result = build::scan(&mut conn, &shared, &mut paths);
                let mut st = shared.status.lock();
                st.scanning = false;
                let outcome = match result {
                    Ok(o) => {
                        st.ready = true;
                        st.built_at = Some(build::now_ms());
                        st.last_error = None;
                        st.last_scan = Some(o.stats.clone());
                        drop(st);
                        notify(&shared, o.changed, o.full);
                        Ok(o.stats)
                    }
                    Err(IndexError::Cancelled) => {
                        drop(st);
                        Err(IndexError::Cancelled)
                    }
                    Err(e) => {
                        st.last_error = Some(e.to_string());
                        drop(st);
                        log::error!("vault index scan failed: {e}");
                        Err(e)
                    }
                };
                shared.epoch.fetch_add(1, Ordering::SeqCst);
                if let Some(r) = reply {
                    let _ = r.send(outcome);
                }
            }
            Job::Fts(op, reply) => {
                let result = search::run_fts_job(&conn, op);
                if let Some(r) = reply {
                    let _ = r.send(result);
                }
            }
            Job::Paths(abs, reply) => {
                shared.sync_kept(&conn);
                let result = if shared.cancelled() {
                    Err(IndexError::Cancelled)
                } else {
                    build::index_paths(&mut conn, &shared, &mut paths, &abs)
                };
                let outcome = match result {
                    Ok(changed) => {
                        log::debug!(
                            target: "index",
                            "paths job: {} written/removed, first: {}",
                            changed.len(),
                            changed.iter().take(5).cloned().collect::<Vec<_>>().join(", ")
                        );
                        notify(&shared, changed.clone(), false);
                        Ok(changed)
                    }
                    Err(e) => {
                        if !matches!(e, IndexError::Cancelled) {
                            shared.status.lock().last_error = Some(e.to_string());
                            log::error!("vault index update failed: {e}");
                        }
                        Err(e)
                    }
                };
                shared.epoch.fetch_add(1, Ordering::SeqCst);
                if let Some(r) = reply {
                    let _ = r.send(outcome);
                }
            }
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexStatus {
    pub state: IndexState,
    pub root: String,
    pub db_path: String,
    pub schema_version: &'static str,
    pub parser_version: &'static str,
    pub files: i64,
    pub markdown_files: i64,
    /// Files processed by the scan currently running (progress).
    pub scanned: u64,
    pub scanning: bool,
    pub built_at: Option<i64>,
    pub rebuilt_reason: Option<String>,
    pub last_error: Option<String>,
    pub last_scan: Option<ScanStats>,
}

impl Index {
    pub fn status(&self) -> Result<IndexStatus, IndexError> {
        let (files, markdown_files) = self.read(build::count_files)?;
        let st = self.shared.status.lock();
        let state = if st.last_error.is_some() {
            IndexState::Error
        } else if st.ready {
            IndexState::Ready
        } else {
            IndexState::Building
        };
        Ok(IndexStatus {
            state,
            root: self.shared.root.to_string_lossy().into_owned(),
            db_path: self.shared.db_path.to_string_lossy().into_owned(),
            schema_version: schema_version(),
            parser_version: PARSER_VERSION,
            files,
            markdown_files,
            scanned: self.shared.scanned.load(Ordering::Relaxed),
            scanning: st.scanning,
            built_at: st.built_at,
            rebuilt_reason: st.rebuilt_reason.clone(),
            last_error: st.last_error.clone(),
            last_scan: st.last_scan.clone(),
        })
    }
}
