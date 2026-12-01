//! Tauri wrappers for the open tabs of this vault's devices. The logic is Tauri-free
//! (`crate::device_tabs`, identity in `crate::device`); this file owns the window's vault root,
//! the app data dir, the watcher observer and `commands::blocking`.

use super::blocking;
use crate::device;
use crate::device_tabs::{self, Listing, Tab};
use crate::error::AppError;
use crate::state::AppState;
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager};

/// What a window gets when another device's open-tabs file changed in its vault.
pub const CHANGED_EVENT: &str = "device-tabs:changed";

fn err(e: device_tabs::DeviceTabsError) -> AppError {
    match e {
        device_tabs::DeviceTabsError::Invalid(m) => AppError::InvalidPath(m),
        device_tabs::DeviceTabsError::Io(m) => AppError::Io(m),
    }
}

/// The window's vault root and the app data dir. `claimed` (the root the web side believes it is
/// in) must be the window's current root: a stale window never writes into another vault.
fn context(
    app: &tauri::AppHandle,
    label: &str,
    claimed: Option<&str>,
) -> Result<(PathBuf, PathBuf), AppError> {
    let root = app
        .state::<AppState>()
        .get_or_create(label)
        .workspace_root
        .read()
        .clone()
        .ok_or(AppError::NoWorkspace)?;
    check_root(&root, claimed)?;
    let app_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Io(e.to_string()))?;
    Ok((root, app_dir))
}

/// `claimed` names the window's root (a trailing slash does not matter), else it is refused.
fn check_root(root: &Path, claimed: Option<&str>) -> Result<(), AppError> {
    match claimed {
        Some(c) if Path::new(c.trim_end_matches('/')) != root => Err(AppError::InvalidPath(
            "the workspace of this window changed".into(),
        )),
        _ => Ok(()),
    }
}

/// Writes this device's open tabs into the vault (`.writer/sessions/<device-id>.json`) of
/// `workspace_root`, which must be the window's current root. Returns whether the file was
/// written; nothing happens while `workspace.sync-open-tabs` is off.
#[tauri::command]
pub async fn device_tabs_publish(
    workspace_root: String,
    tabs: Vec<Tab>,
    active_index: Option<usize>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<bool, AppError> {
    let (root, app_dir) = context(&app, webview.label(), Some(&workspace_root))?;
    blocking(move || {
        device_tabs::publish(
            &root,
            &app_dir,
            tabs,
            active_index,
            super::recents::now_secs(),
        )
        .map_err(err)
    })
    .await
}

/// The tabs open on this vault's other devices; empty while sharing is off.
#[tauri::command]
pub async fn device_tabs_list(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Listing, AppError> {
    let (root, app_dir) = context(&app, webview.label(), None)?;
    blocking(move || device_tabs::list(&root, &app_dir, super::recents::now_secs()).map_err(err))
        .await
}

/// Sharing was turned off: deletes this device's own file (only if it exists).
#[tauri::command]
pub async fn device_tabs_remove_own(
    workspace_root: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<bool, AppError> {
    let (root, app_dir) = context(&app, webview.label(), Some(&workspace_root))?;
    blocking(move || device_tabs::remove_own(&root, &app_dir).map_err(err)).await
}

/// Keeps `device-tabs:changed` coming to the window of a vault when another device's file in
/// `.writer/sessions/` changes, from the app's one file watcher. The observer runs on the watcher
/// thread: it only compares paths, and reads this device's id (a tiny file) when a path of the
/// folder is seen, which is rare. Hold the handle for the life of the app.
pub fn watch(app: &tauri::AppHandle) -> crate::watcher::ObserverHandle {
    let app = app.clone();
    crate::watcher::observe_paths(Box::new(move |label, root, paths, _own| {
        if !device::sharing_open_tabs()
            || !paths
                .iter()
                .any(|p| p.starts_with(root.join(device_tabs::REL_DIR)))
        {
            return;
        }
        let Ok(app_dir) = app.path().app_data_dir() else {
            return;
        };
        let Some(own) = device::existing_id(&app_dir) else {
            return;
        };
        if paths
            .iter()
            .any(|p| device_tabs::is_other_device_file(root, p, &own))
        {
            let _ = app.emit_to(label, CHANGED_EVENT, ());
        }
    }))
}

/// A vault opened: with sharing off, any list this device left in it (sharing was turned off while
/// the vault was closed, or on another run) goes. Only this device's own file, only if it exists:
/// one small read and, at most, one delete, on a background thread.
pub fn on_workspace_open(app: &tauri::AppHandle, root: &Path) {
    if device::sharing_open_tabs() {
        return;
    }
    let Ok(app_dir) = app.path().app_data_dir() else {
        return;
    };
    let root = root.to_path_buf();
    std::thread::spawn(move || {
        if let Err(e) = device_tabs::remove_own(&root, &app_dir) {
            log::debug!("device tabs: could not remove this device's list: {e}");
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_is_refused_for_a_root_that_is_not_the_windows() {
        let root = Path::new("/vault/a");
        assert!(check_root(root, Some("/vault/a")).is_ok());
        assert!(check_root(root, Some("/vault/a/")).is_ok());
        assert!(check_root(root, None).is_ok());
        assert!(matches!(
            check_root(root, Some("/vault/b")),
            Err(AppError::InvalidPath(_))
        ));
        assert!(check_root(root, Some("/vault/a/sub")).is_err());
    }
}
