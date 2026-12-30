//! Host-neutral workspace services (SPECs/server-mode-spec.md 2.2): opening a vault's
//! per-label runtime — the notify watcher, the ignore matcher, the vault index and the feature
//! hooks — through the [`Host`] port, with no Tauri app. `commands/workspace.rs` calls
//! [`open_host`] for a desktop window's bootstrap and `serve` calls it for its implicit `serve`
//! label; the desktop's window preparation (asset scope, recents, window settings) stays in
//! `commands/workspace.rs`.

use crate::error::AppError;
use crate::features::host::Host;
use crate::ignore::WorkspaceIgnore;
use crate::state::{WorkspaceRuntimeDrop, WorkspaceState};
use serde::Serialize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexCompleteEvent {
    workspace: crate::watcher::WorkspaceIdentity,
    file_count: usize,
}

/// The vault index could not be built or opened (`index:failed`): the web ends "indexing" and
/// shows the surfaces that need the index as unavailable. The reason stays in the log (it may
/// name paths), never in the event.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexFailedEvent {
    workspace: crate::watcher::WorkspaceIdentity,
}

/// The `index:failed` event of `label`'s workspace root at `epoch` (identity only).
pub(crate) fn emit_index_failed(host: &dyn Host, label: &str, root: &str, epoch: u64) {
    let payload = IndexFailedEvent {
        workspace: crate::watcher::WorkspaceIdentity {
            root: root.to_string(),
            epoch,
        },
    };
    host.emit_to(
        label,
        "index:failed",
        serde_json::to_value(payload).unwrap_or_default(),
    );
}

pub(crate) fn epoch_is_current(state: &WorkspaceState, captured: u64) -> bool {
    state.workspace_epoch.load(Ordering::SeqCst) == captured
}

/// Drop a replaced workspace's runtime off the calling thread: dropping the watcher can block
/// briefly (FSEvents unregistration, inotify watch removal).
pub(crate) fn drop_workspace_runtime_off_thread(runtime: WorkspaceRuntimeDrop) {
    std::thread::spawn(move || drop(runtime));
}

/// Open `root` for the host's `label`: transitions the host-owned per-label workspace state to
/// a fresh epoch, runs the features' `on_workspace_open` hooks, then starts the workspace
/// bootstrap off the calling thread (watcher, ignore matcher, index open and scan, events).
/// Returns the new epoch. `root` must already be canonical.
pub fn open_host(host: &dyn Host, label: &str, root: &Path) -> Result<u64, AppError> {
    open_host_tracked(host, label, root).map(|(epoch, _)| epoch)
}

/// [`open_host`] that also reports the background bootstrap's result (watcher, index open and
/// scan, name mirror): the host health reporter waits for `Ok(())` before marking the vault open
/// and leaves it closed on an `Err` (SPECs/server-mode-spec.md §2.1, B14).
pub fn open_host_tracked(
    host: &dyn Host,
    label: &str,
    root: &Path,
) -> Result<(u64, std::sync::mpsc::Receiver<Result<(), String>>), AppError> {
    let state = host
        .ensure_workspace_state(label)
        .ok_or_else(|| AppError::Io(format!("the host has no workspace state for {label}")))?;
    let (epoch, cancel, old_runtime) = state.transition_to_workspace(root.to_path_buf());
    drop_workspace_runtime_off_thread(old_runtime);
    crate::logging::register_vault_root(root);
    crate::features::lifecycle::workspace_open(host, label, root);
    Ok((epoch, spawn_bootstrap(host, label, root, epoch, cancel)?))
}

/// Opens a vault whose folder went away and came back while the host kept it open (a network
/// mount that dropped): a fresh watcher (the old one was bound to the folder that is gone) and a
/// fresh scan. The features saw no close, so their hooks do not run again.
pub fn reopen_host_tracked(
    host: &dyn Host,
    label: &str,
    root: &Path,
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, AppError> {
    let state = host
        .workspace_state(label)
        .ok_or_else(|| AppError::Io(format!("the host has no workspace state for {label}")))?;
    let (epoch, cancel, old_runtime) = state.transition_to_workspace(root.to_path_buf());
    drop_workspace_runtime_off_thread(old_runtime);
    spawn_bootstrap(host, label, root, epoch, cancel)
}

/// Runs [`bootstrap`] on its own thread; the receiver gets its result.
fn spawn_bootstrap(
    host: &dyn Host,
    label: &str,
    root: &Path,
    epoch: u64,
    cancel: Arc<AtomicBool>,
) -> Result<std::sync::mpsc::Receiver<Result<(), String>>, AppError> {
    let host = host.clone_host();
    let label = label.to_string();
    let root = root.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("workspace-open".into())
        .spawn(move || {
            let watcher = || crate::watcher::start_watcher(&*host, label.clone(), &root, epoch);
            let _ = tx.send(bootstrap(&*host, &label, &root, epoch, cancel, watcher));
        })
        .map_err(|e| AppError::Io(e.to_string()))?;
    Ok(rx)
}

/// Close `label`'s workspace on any host — the counterpart of [`open_host`]: the features'
/// `on_workspace_close` hooks under `limit`, then the workspace state cleared (the watcher
/// dropped off-thread, the snapshot gone) and its vault index stopped with the writer joined
/// inside the same budget.
pub fn close_host(host: &dyn Host, label: &str, root: &Path, limit: crate::close::Limit) {
    crate::features::lifecycle::workspace_close_bounded(host, label, limit);
    if let Some(state) = host.workspace_state(label) {
        if let Ok(runtime) = state.clear_workspace_if_current(root) {
            drop_workspace_runtime_off_thread(runtime);
        }
    }
    if let Some(registry) = host.index_registry() {
        if let Some(handle) = crate::commands::index::stop_window_in(&registry, label) {
            crate::close::step("vault index", limit.next(), move || {
                let _ = handle.join();
            });
        }
    }
}

/// The background half of [`open_host`]: starts the watcher, loads the full gitignore matcher,
/// opens the vault index and waits for its scan — each step guarded by `epoch`. A watcher that
/// cannot start (an inotify limit) is not a failed vault: its failure is logged and emitted as
/// `fs:watch-failed`, and the bootstrap finishes with `Ok(())` once the index and name mirror are
/// done; only outside changes go unseen (spec §2.2).
pub(crate) fn bootstrap(
    host: &dyn Host,
    label: &str,
    root: &Path,
    epoch: u64,
    cancel: Arc<AtomicBool>,
    start_watcher: impl FnOnce() -> Result<crate::watcher::WatcherHandle, notify::Error>,
) -> Result<(), String> {
    let Some(state) = host.workspace_state(label) else {
        return Err("the host has no workspace state".into());
    };
    if !epoch_is_current(&state, epoch) {
        return Ok(());
    }
    match start_watcher() {
        Ok(watcher) => {
            let mut watcher = Some(watcher);
            if state
                .with_workspace_snapshot(root, epoch, || {
                    *state.watcher_handle.write() = watcher.take();
                })
                .is_none()
            {
                return Ok(());
            }
        }
        Err(e) => {
            let message = crate::watcher::watch_failure_message(&e);
            log::error!("Failed to start file watcher: {e}");
            crate::watcher::emit_watch_failed(host, label, root, epoch, message);
        }
    }

    let new_ignore = Arc::new(WorkspaceIgnore::load(root));
    if state
        .with_workspace_snapshot(root, epoch, || {
            *state.workspace_ignore.write() = Some(new_ignore);
        })
        .is_none()
    {
        return Ok(());
    }
    let root_string = root.to_string_lossy().into_owned();
    let directory_changed = crate::watcher::FileChangeEvent {
        path: root_string.clone(),
        kind: "modified".to_string(),
        workspace: Some(crate::watcher::WorkspaceIdentity {
            root: root_string.clone(),
            epoch,
        }),
    };
    host.emit_to(
        label,
        "fs:directory-changed",
        serde_json::to_value(directory_changed).unwrap_or_default(),
    );

    let index = match crate::commands::index::ensure_index_with(host, label, &state, false) {
        Ok(index) => index,
        Err(e) => {
            log::error!("vault index open failed for window {label}: {e}");
            emit_index_failed(host, label, &root_string, epoch);
            return Err("the vault index could not be opened".into());
        }
    };
    if let Err(e) = index.refresh_blocking() {
        if cancel.load(Ordering::Relaxed) || matches!(e, crate::index::IndexError::Cancelled) {
            return Ok(());
        }
        log::error!("vault index scan failed for window {label}: {e}");
        if epoch_is_current(&state, epoch) {
            emit_index_failed(host, label, &root_string, epoch);
        }
        return Err("the vault index scan failed".into());
    }
    if !epoch_is_current(&state, epoch) {
        return Ok(());
    }
    let file_count = match state.names.sync() {
        Ok(_) => state.names.len(),
        Err(e) => {
            log::error!("file-name mirror load failed for window {label}: {e}");
            emit_index_failed(host, label, &root_string, epoch);
            return Err("the file-name mirror could not be loaded".into());
        }
    };
    let complete = IndexCompleteEvent {
        workspace: crate::watcher::WorkspaceIdentity {
            root: root_string,
            epoch,
        },
        file_count,
    };
    host.emit_to(
        label,
        "index:complete",
        serde_json::to_value(complete).unwrap_or_default(),
    );
    Ok(())
}

/// What the label's workspace state holds while its bootstrap runs (tests wait on an event or
/// poll the registry).
#[cfg(test)]
mod tests {
    use super::*;
    use crate::features::host::fake_host::TestHost;
    use crate::features::runtime::{Boot, Features};
    use crate::features::scope::FeatureScope;
    use crate::features::HostKind;
    use std::time::{Duration, Instant};

    fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(
                start.elapsed() < crate::test_script::PATIENCE,
                "timed out: {what}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A watcher that cannot start (the inotify limit) is not a failed vault (spec §2.2): the scan
    /// runs and says `index:complete` (or `index:failed` when the folder is gone too), and the
    /// bootstrap returns `Ok(())` so health and setup see the vault as open.
    #[test]
    fn a_watcher_that_cannot_start_still_ends_the_indexing_state() {
        for (folder, event) in [(".", Some("index:complete")), ("gone", None)] {
            let vault = tempfile::tempdir().unwrap();
            let data = tempfile::tempdir().unwrap();
            let root = vault.path().canonicalize().unwrap().join(folder);
            let features = Arc::new(Features::new(Boot::none(), Vec::new(), HostKind::Host));
            let host = TestHost::new(features).with_data_dir(data.path().to_path_buf());
            let state = host.ensure_workspace_state("serve").unwrap();
            let (epoch, cancel, old) = state.transition_to_workspace(root.clone());
            drop_workspace_runtime_off_thread(old);
            let result = bootstrap(&host, "serve", &root, epoch, cancel, || {
                Err(notify::Error::new(notify::ErrorKind::MaxFilesWatch))
            });
            if folder == "." {
                assert_eq!(result, Ok(()), "a watcher failure is not a failed vault");
            } else {
                assert!(result.is_err(), "the missing folder still fails the index");
            }
            let events: Vec<String> = host.emitted().into_iter().map(|(_, e, _)| e).collect();
            assert!(events.iter().any(|e| e == "fs:watch-failed"), "{events:?}");
            assert!(
                events.iter().any(|e| match event {
                    Some(want) => e == want,
                    None => e == "index:complete" || e == "index:failed",
                }),
                "{folder}: {events:?}"
            );
        }
    }

    /// `open_host` registers the vault root for log redaction, one place for both hosts.
    #[test]
    fn open_host_registers_the_vault_root_for_log_redaction() {
        let vault = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let features = Arc::new(Features::new(Boot::none(), Vec::new(), HostKind::Host));
        let host = TestHost::new(features).with_data_dir(data_dir.path().to_path_buf());

        open_host(&host, "serve", &root).unwrap();
        let note = root.join("a.md");
        assert_eq!(
            crate::logging::redact(&note.to_string_lossy()),
            "<vault>/a.md"
        );
        wait_for("the vault index finished its first scan", || {
            host.emitted()
                .iter()
                .any(|(_, event, _)| event == "index:complete")
        });
        close_host(
            &host,
            "serve",
            &root,
            crate::close::Limit::until(Instant::now() + Duration::from_secs(10)),
        );
        assert!(
            host.index_registry()
                .unwrap()
                .entries_lock()
                .lock()
                .get("serve")
                .is_none(),
            "no serve index entry remains"
        );
        assert!(
            host.workspace_state("serve")
                .expect("the workspace state stays")
                .workspace_snapshot()
                .is_none(),
            "the workspace snapshot is cleared"
        );
    }

    /// Starts the watcher and the vault index on a temp vault with no Tauri app, observes a file
    /// write through a `scope.observe` observer and resolves an index query.
    #[test]
    fn open_host_starts_the_watcher_and_index_without_tauri() {
        let vault = tempfile::tempdir().unwrap();
        let data_dir = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let features = Arc::new(Features::new(Boot::none(), Vec::new(), HostKind::Host));
        let host = TestHost::new(features).with_data_dir(data_dir.path().to_path_buf());

        let scope = FeatureScope::new("serve", None);
        let observed = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let seen = Arc::clone(&observed);
        scope
            .observe(Box::new(move |label, _root, paths, _own| {
                if label == "serve" {
                    let mut seen = seen.lock();
                    seen.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
                }
            }))
            .unwrap();

        open_host(&host, "serve", &root).unwrap();
        wait_for("the vault index finished its first scan", || {
            host.emitted()
                .iter()
                .any(|(_, event, _)| event == "index:complete")
        });

        let note = root.join("note.md");
        // One write is enough on Linux. On a loaded Mac the first one was sometimes never reported,
        // so it is written again there; the suspicion is that the system's event stream starts
        // after the watch call returned. A user's note could be missed the same way: `TODOS.md`,
        // "A note written right after the first scan".
        let rewrite = cfg!(target_os = "macos");
        let mut written: Option<Instant> = None;
        wait_for("the scope observer saw the new note", || {
            if written.is_none_or(|at| rewrite && at.elapsed() > Duration::from_secs(2)) {
                std::fs::write(&note, "# Hello\n\nA note the index should find.\n").unwrap();
                written = Some(Instant::now());
            }
            observed.lock().iter().any(|p| p.ends_with("note.md"))
        });

        let registry = host.index_registry().unwrap();
        let entries = registry.entries_lock().lock();
        let entry = entries.get("serve").expect("the serve index was opened");
        assert_eq!(entry.root, root);
        let index = Arc::clone(&entry.index);
        drop(entries);

        let mut found = false;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            let page = index
                .query_files(&crate::index::FileFilter::default())
                .unwrap();
            if page.rows.iter().any(|f| f.path == "note.md") {
                found = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(found, "the index query resolved the written note");

        scope.shutdown(Duration::from_secs(1));
        close_host(
            &host,
            "serve",
            &root,
            crate::close::Limit::until(Instant::now() + Duration::from_secs(10)),
        );
        assert!(
            host.index_registry()
                .unwrap()
                .entries_lock()
                .lock()
                .get("serve")
                .is_none(),
            "no serve index entry remains"
        );
        assert!(
            host.workspace_state("serve")
                .expect("the workspace state stays")
                .workspace_snapshot()
                .is_none(),
            "the workspace snapshot is cleared"
        );
    }
}
