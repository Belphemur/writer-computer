//! Whether scripts run at all where Writer is a headless host (ADR 2026-12-30, spec
//! `SPECs/server-mode-spec.md` 2.3). A run is staged in folders the script's user writes and its
//! results are copied back by Writer. On the desktop both are one user. In the server image they
//! are not: the script would be the agent's user and the copy-back the host's, so a link the script
//! leaves there would be read with the host's rights, its private data folder included. Until the
//! copy-back is made for two users, such a host refuses a run.
//!
//! One fact, asked by what runs a script (`app_run::engine_of`), what offers or promises one (the
//! tools' gates, the guidance) and what sends the agent to one (`agent/gate_source.rs`), so none
//! of them names a tool that would refuse. The host's `writer` children read it from the settings
//! copy the host publishes (`settings_snapshot`).

use crate::spawn_identity::SpawnIdentity;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The refusal of a run on such a host.
pub const REFUSAL: &str = "Python scripts cannot run on this Writer server: don't retry.";

/// The data folders of this process's hosts that run no script.
static REFUSING: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// Would a script of a host with this identity run as another user than the host itself?
pub fn refuses(identity: Option<&SpawnIdentity>) -> bool {
    #[cfg(unix)]
    // SAFETY: geteuid(2) takes nothing and cannot fail.
    let own = unsafe { libc::geteuid() };
    #[cfg(not(unix))]
    let own = u32::MAX;
    identity.is_some_and(|i| i.uid != own)
}

/// Records what the host over `data_dir` answers, and returns it. Called by the host before any
/// feature starts.
pub fn note(data_dir: &Path, identity: Option<&SpawnIdentity>) -> bool {
    let refuses = refuses(identity);
    let mut known = REFUSING.lock().unwrap_or_else(|p| p.into_inner());
    let known = known.get_or_insert_default();
    if refuses {
        known.insert(data_dir.to_path_buf());
    } else {
        known.remove(data_dir);
    }
    refuses
}

/// Why no script runs for a caller that knows its data folder only (the CLI, a tool's gate, the
/// guidance), in the host or in a child of it; `None` where scripts run.
pub fn refusal(data_dir: Option<&Path>) -> Option<&'static str> {
    let refused = crate::settings_snapshot::no_scripts().unwrap_or_else(|| {
        let known = REFUSING.lock().unwrap_or_else(|p| p.into_inner());
        data_dir.is_some_and(|d| known.as_ref().is_some_and(|k| k.contains(d)))
    });
    refused.then_some(REFUSAL)
}
