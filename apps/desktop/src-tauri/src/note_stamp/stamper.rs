//! The stamper: what stamps an edit another program made to a note (ADR 2026-12-18 section 5,
//! spec `SPECs/note-timestamps-spec.md` rule 6). Tauri-free; the clock, the zone and the gate are
//! arguments, so no test waits for the quiet period.
//!
//! **Where candidates come from.** The index feed (`index/build.rs`) is where a note's old row and
//! its new parse meet. A note is a [`Candidate`] when its `stamp_hash` changed from a non-null old
//! value and its `updated_at` property did not, and no exemption (`index::exempt`) accounts for the
//! content. A first build, a rebuild and a re-parse have no old hash, so they produce none. The
//! feed [`deliver`]s them here; they are kept only for a vault that has a stamper ([`register`]:
//! Writer's git is live in it, the feature owning that knowledge) and whose switch is on.
//!
//! **What stamps.** [`Stamper::poll`], called by the git ticker once a second, writes a candidate
//! after [`QUIET_MS`] without a new event for the file, when the gate says go, with the file's
//! mtime as `updated_at` (`vault_ops::stamp_outside_edit`, which re-reads the note under the write
//! lock and gives up when it is no longer what was observed). A stamp changes `updated_at` and
//! nothing else, so it is never a candidate itself, and a sync brings in a newer `updated_at`, so
//! two devices never stamp each other's stamps.
//!
//! **What never stamps:** a note whose only change is the two keys, an exempt write, Writer's own
//! stamped write, a first build or a rebuild, a conflicted, read-only or unpatchable note, an
//! agent memory file (Writer's own writes only), anything while the switch is off, anything while
//! an agent turn runs in the vault (it waits).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

/// How long a note has to stay quiet (no new event for it) before an outside edit is stamped. It
/// is shorter than the shortest commit delay of Writer's git, so edit and stamp land in one
/// version.
pub const QUIET_MS: i64 = 5_000;

/// After a note is stamped it is not stamped again for this long: a tool that rewrites its file
/// whenever the file changes cannot ping-pong with Writer (each stamp changes the file, the tool
/// rewrites it, each rewrite would be an outside edit). The edit waits, it is not dropped: it is
/// stamped when the interval is over, if it is still what was observed.
pub const BACKOFF_MS: i64 = 10 * 60 * 1000;

/// A note an outside program changed, as the index feed observed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Vault-relative, forward slashes.
    pub rel: String,
    /// The note's `stamp_hash` now.
    pub stamp_hash: i64,
    /// Its `updated_at` property's instant when observed (`None`: absent or unreadable). The
    /// stamper writes only while the file still says this.
    pub updated_at: Option<i64>,
    /// The file's modified time (UTC epoch ms) and size when observed: a note whose file has moved
    /// since is still being written and waits a new quiet period.
    pub mtime_ms: i64,
    pub size: u64,
}

/// Whether a poll may write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// Stamp what is due.
    Go,
    /// Not now (an agent turn runs, Writer's git is busy): keep the candidates and wait.
    Wait,
    /// Nothing is to be stamped in this vault (the switch is off, git is not live): forget them.
    Off,
}

struct Pending {
    candidate: Candidate,
    /// When the feed last saw the note change (the stamper's clock).
    last_event_ms: i64,
    /// `due` has vouched for it once: it is an edit, not what the repository holds. A note kept
    /// waiting by the backoff is not asked again, Writer's own commit may have saved it meanwhile.
    checked: bool,
}

/// The stamper of one vault root.
#[derive(Default)]
pub struct Stamper {
    pending: parking_lot::Mutex<HashMap<String, Pending>>,
    /// When each note was last stamped (the stamper's clock), for [`BACKOFF_MS`].
    stamped_at: parking_lot::Mutex<HashMap<String, i64>>,
    /// Outside edits are being stamped in this vault now: the switch is on and Writer's git is live
    /// (set by its ticker). The index reads `updated_at` from the property only while it is.
    live: std::sync::atomic::AtomicBool,
    /// The vault's last window closed or the feature stopped ([`unregister`]).
    closed: std::sync::atomic::AtomicBool,
}

/// What one poll did, for the log (counts only) and for tests.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Polled {
    pub stamped: usize,
    /// Candidates dropped: the note was no longer what was observed, or could not be stamped.
    pub dropped: usize,
    /// Candidates still waiting (quiet period not over, or the gate said wait).
    pub waiting: usize,
}

impl Stamper {
    /// Records `candidates` seen at `now_ms`; a note seen again restarts its quiet period and
    /// replaces what was observed.
    pub fn observe(&self, candidates: Vec<Candidate>, now_ms: i64) {
        let mut pending = self.pending.lock();
        for candidate in candidates {
            pending.insert(
                candidate.rel.clone(),
                Pending {
                    candidate,
                    last_event_ms: now_ms,
                    checked: false,
                },
            );
        }
    }

    /// How many notes wait.
    pub fn len(&self) -> usize {
        self.pending.lock().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Records whether outside edits are stamped in this vault now; `true` when that changed.
    pub fn set_live(&self, live: bool) -> bool {
        self.live.swap(live, std::sync::atomic::Ordering::SeqCst) != live
    }

    pub fn is_live(&self) -> bool {
        self.live.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Stamps the candidates that have been quiet for [`QUIET_MS`] at `now_ms` in the vault
    /// `root`, reading `zone` for a zone-less stored value. With [`Gate::Off`] it forgets them all.
    /// `due` is asked for each candidate about to be stamped: `false` forgets it (the git feature
    /// says the file is what the repository already holds, a checkout or a pull, not an edit).
    pub fn poll(
        &self,
        root: &Path,
        now_ms: i64,
        zone: Option<crate::local_time::Zone>,
        gate: Gate,
        due: &dyn Fn(&Candidate) -> bool,
    ) -> Polled {
        let mut out = Polled::default();
        if gate == Gate::Off {
            let mut pending = self.pending.lock();
            out.dropped = pending.len();
            pending.clear();
            return out;
        }
        let ready: Vec<(Candidate, bool)> = {
            let pending = self.pending.lock();
            if gate == Gate::Wait {
                out.waiting = pending.len();
                return out;
            }
            pending
                .values()
                .filter(|p| now_ms - p.last_event_ms >= QUIET_MS)
                .map(|p| (p.candidate.clone(), p.checked))
                .collect()
        };
        {
            let mut stamped = self.stamped_at.lock();
            stamped.retain(|_, at| now_ms - *at < BACKOFF_MS);
        }
        for (candidate, checked) in ready {
            if self.closed.load(std::sync::atomic::Ordering::SeqCst) {
                break;
            }
            if !checked {
                if !due(&candidate) {
                    self.forget(&candidate);
                    out.dropped += 1;
                    continue;
                }
                if let Some(p) = self
                    .pending
                    .lock()
                    .get_mut(&candidate.rel)
                    .filter(|p| p.candidate == candidate)
                {
                    p.checked = true;
                }
            }
            // stamped a moment ago: the edit waits for its interval
            if self
                .stamped_at
                .lock()
                .get(&candidate.rel)
                .is_some_and(|at| now_ms - *at < BACKOFF_MS)
            {
                continue;
            }
            let outcome = crate::vault_ops::stamp_outside_edit(root, &candidate, now_ms, zone);
            match outcome {
                crate::vault_ops::OutsideStamp::Moving { mtime_ms, size } => {
                    // still being written: observed again as it is now, a new quiet period
                    let mut pending = self.pending.lock();
                    if let Some(p) = pending
                        .get_mut(&candidate.rel)
                        .filter(|p| p.candidate == candidate)
                    {
                        p.candidate.mtime_ms = mtime_ms;
                        p.candidate.size = size;
                        p.last_event_ms = now_ms;
                    }
                    continue;
                }
                crate::vault_ops::OutsideStamp::Stamped => {
                    self.stamped_at.lock().insert(candidate.rel.clone(), now_ms);
                    out.stamped += 1;
                }
                crate::vault_ops::OutsideStamp::Dropped => out.dropped += 1,
            }
            self.forget(&candidate);
        }
        out.waiting = self.len();
        out
    }

    /// Drops `candidate` unless the note was seen again meanwhile (then it is a new candidate).
    fn forget(&self, candidate: &Candidate) {
        let mut pending = self.pending.lock();
        if pending
            .get(&candidate.rel)
            .is_some_and(|p| p.candidate == *candidate)
        {
            pending.remove(&candidate.rel);
        }
    }
}

static REGISTRY: LazyLock<parking_lot::Mutex<HashMap<PathBuf, Arc<Stamper>>>> =
    LazyLock::new(Default::default);

/// The stamper of the vault at `root` (canonical), created on first use: one per vault root, never
/// one per window.
pub fn register(root: &Path) -> Arc<Stamper> {
    Arc::clone(REGISTRY.lock().entry(root.to_path_buf()).or_default())
}

/// The vault's last window closed or the feature stopped: drops the stamper and what waits in it,
/// at once (nothing is written, nothing is waited for).
pub fn unregister(root: &Path) {
    if let Some(s) = REGISTRY.lock().remove(root) {
        // a pass that already holds it writes nothing more
        s.closed.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// The stamper of `root`, if there is one.
pub fn of(root: &Path) -> Option<Arc<Stamper>> {
    REGISTRY.lock().get(root).cloned()
}

/// Does the index feed of `root` have to look for candidates: a stamper exists and the vault keeps
/// the two keys? Asked once per pass, so a vault with the switch off or without live git pays
/// nothing per file.
pub fn tracking(root: &Path) -> bool {
    of(root).is_some() && super::keeps(root)
}

/// Hands the feed's candidates to the vault's stamper (dropped when it has none).
pub fn deliver(root: &Path, candidates: Vec<Candidate>, now_ms: i64) {
    if candidates.is_empty() {
        return;
    }
    if let Some(s) = of(root) {
        s.observe(candidates, now_ms);
    }
}
