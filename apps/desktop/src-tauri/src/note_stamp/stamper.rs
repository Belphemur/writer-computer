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
}

/// The stamper of one vault root.
#[derive(Default)]
pub struct Stamper {
    pending: parking_lot::Mutex<HashMap<String, Pending>>,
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

    /// Stamps the candidates that have been quiet for [`QUIET_MS`] at `now_ms` in the vault
    /// `root`, reading `zone` for a zone-less stored value. With [`Gate::Off`] it forgets them all.
    pub fn poll(
        &self,
        root: &Path,
        now_ms: i64,
        zone: Option<crate::local_time::Zone>,
        gate: Gate,
    ) -> Polled {
        let mut out = Polled::default();
        if gate == Gate::Off {
            let mut pending = self.pending.lock();
            out.dropped = pending.len();
            pending.clear();
            return out;
        }
        let due: Vec<Candidate> = {
            let pending = self.pending.lock();
            if gate == Gate::Wait {
                out.waiting = pending.len();
                return out;
            }
            pending
                .values()
                .filter(|p| now_ms - p.last_event_ms >= QUIET_MS)
                .map(|p| p.candidate.clone())
                .collect()
        };
        for candidate in due {
            // a note seen again while this runs is not this candidate any more: keep it
            let still = |p: &Pending| p.candidate == candidate;
            let outcome = crate::vault_ops::stamp_outside_edit(root, &candidate, now_ms, zone);
            let mut pending = self.pending.lock();
            if pending.get(&candidate.rel).is_some_and(still) {
                pending.remove(&candidate.rel);
            }
            match outcome {
                crate::vault_ops::OutsideStamp::Stamped => out.stamped += 1,
                crate::vault_ops::OutsideStamp::Dropped => out.dropped += 1,
            }
        }
        out.waiting = self.len();
        out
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
    REGISTRY.lock().remove(root);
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
