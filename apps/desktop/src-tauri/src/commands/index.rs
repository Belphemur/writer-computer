//! Tauri wrappers around [`crate::index`]. The index itself is Tauri-free so
//! the `writer` CLI can share it; this file only owns the per-window
//! registry, path authorisation, and the `index://changed` event.

use crate::error::AppError;
use crate::index::{
    ChangeBatch, FileFilter, FilePage, Index, IndexError, IndexState, IndexStatus, MetaSelector,
    MetadataResult, OpenParams, SearchOptions, SearchPage,
};
use crate::state::{AppState, WorkspaceState};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, Runtime};

struct Entry {
    root: PathBuf,
    epoch: u64,
    index: Arc<Index>,
}

/// One index per window, bound to the workspace root and epoch it was opened
/// for. A workspace switch (new epoch) replaces the entry.
#[derive(Default)]
pub struct IndexRegistry {
    entries: Mutex<HashMap<String, Entry>>,
    /// Windows with an enum auto-add already scheduled (the debounce, see [`schedule_enum_sync`]).
    enum_sync: Mutex<std::collections::HashSet<String>>,
}

/// Makes `index` the one of the window `label` for the vault it has open, so a test's command never
/// opens one in the real app data folder.
#[cfg(test)]
pub(crate) fn use_test_index<R: Runtime>(app: &tauri::AppHandle<R>, label: &str, index: Index) {
    app.manage(IndexRegistry::default());
    let state = app.state::<AppState>().get_or_create(label);
    let (root, epoch) = state.workspace_snapshot().unwrap();
    let index = Arc::new(index);
    let entry = Entry { root, epoch, index };
    let registry = app.state::<IndexRegistry>();
    registry.entries.lock().insert(label.to_string(), entry);
}

/// How long index changes settle before enum lists are brought up to date (a burst of saves is
/// one pass).
const ENUM_SYNC_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(750);

/// The one place a value an enum property does not list yet is detected, whoever changed the note
/// (the app, the CLI, an agent, an external editor): every change reaches the index, and every
/// index change batch ends here. One pass per window after the changes settle appends the new
/// text values to the type's list through [`crate::property_types::sync_enum_values`] (the one
/// write of `.writer/property-types.json`) and tells the window to reload the types. A pass
/// with nothing to add writes nothing, so its own write never starts another.
fn schedule_enum_sync<R: Runtime>(handle: &tauri::AppHandle<R>, label: &str) {
    let Some(registry) = handle.try_state::<IndexRegistry>() else {
        return;
    };
    if !registry.enum_sync.lock().insert(label.to_string()) {
        return; // a pass is already waiting
    }
    let (handle, label) = (handle.clone(), label.to_string());
    std::thread::spawn(move || {
        std::thread::sleep(ENUM_SYNC_DEBOUNCE);
        let registry = handle.state::<IndexRegistry>();
        registry.enum_sync.lock().remove(&label);
        let index = registry
            .entries
            .lock()
            .get(&label)
            .map(|e| Arc::clone(&e.index));
        let Some(index) = index else { return };
        if index
            .status()
            .map(|s| s.state != IndexState::Ready)
            .unwrap_or(true)
        {
            return; // a cold index would miss values; its finishing batch comes back here
        }
        match crate::property_types::sync_enum_values(index.root(), |name| index.text_values(name))
        {
            Ok(grown) if !grown.is_empty() => {
                let _ = handle.emit_to(label, "property-types://changed", ());
            }
            Ok(_) => {}
            Err(e) => log::warn!("enum values could not be updated: {e}"),
        }
    });
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexChangedEvent {
    root: String,
    epoch: u64,
    /// Vault-relative paths written or removed. Empty with `full` set.
    paths: Vec<String>,
    full: bool,
}

pub(crate) fn app_err(e: IndexError) -> AppError {
    match e {
        IndexError::Invalid(m) => AppError::InvalidPath(m),
        other => AppError::Io(other.to_string()),
    }
}

use super::blocking;

/// Queries over a cold index would silently miss rows: fail instead (search, Bases, the graph).
pub(crate) fn ensure_ready(index: &Index) -> Result<(), AppError> {
    if index.status().map_err(app_err)?.state == IndexState::Building {
        return Err(index_building());
    }
    Ok(())
}

/// What every index command answers while the cold build runs: the web knows the state by this text
/// (`isIndexBuildingError`) and asks again on `index://changed`. One text for both sides:
/// `shared/index-building.json`.
const INDEX_BUILDING_MESSAGE: &str =
    "the vault index is still being built; try again when it is ready";

pub(crate) fn index_building() -> AppError {
    AppError::Io(INDEX_BUILDING_MESSAGE.into())
}

/// The wall clock in the operating system's time zone, read in Rust (never sent by the webview);
/// an error when the system cannot tell it.
pub(crate) fn system_clock() -> Result<crate::bases::context::SystemClock, AppError> {
    crate::local_time::Zone::system()
        .map(|zone| crate::bases::context::SystemClock { zone })
        .map_err(|e| AppError::Io(e.to_string()))
}

/// Return this window's index, opening it (and queueing a warm scan) when the
/// window has none for the current workspace and epoch.
fn ensure_index<R: Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    state: &Arc<WorkspaceState>,
) -> Result<Arc<Index>, AppError> {
    ensure_index_with(app, label, state, true)
}

/// [`ensure_index`], optionally without queueing the warm scan (the workspace
/// bootstrap runs its own scan and waits for it).
pub(crate) fn ensure_index_with<R: Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    state: &Arc<WorkspaceState>,
    scan: bool,
) -> Result<Arc<Index>, AppError> {
    let (root, epoch) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    let registry = app.state::<IndexRegistry>();
    let mut entries = registry.entries.lock();
    if let Some(e) = entries.get(label) {
        if e.root == root && e.epoch == epoch {
            return Ok(Arc::clone(&e.index));
        }
    }
    // Close the outgoing index first so two writers never share a database.
    if let Some(old) = entries.remove(label) {
        old.index.close();
    }
    let app_data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Io(e.to_string()))?;
    let handle = app.clone();
    let event_label = label.to_string();
    let event_root = root.clone();
    // The name mirror (quick open, recents) follows the same feed as the UI.
    let names_generation = state.names.reset();
    let on_change = Arc::new(move |batch: ChangeBatch| {
        // Drop batches from a workspace the window has since left.
        let window = handle.state::<AppState>().get(&event_label);
        let current = window.as_ref().and_then(|s| s.workspace_snapshot());
        if current.as_ref() != Some(&(event_root.clone(), epoch)) {
            return;
        }
        if let Some(window) = &window {
            if let Err(e) = window.names.apply(names_generation, &batch) {
                log::error!("file-name mirror update failed for window {event_label}: {e}");
                window.names.mark_stale(names_generation);
            }
        }
        let payload = IndexChangedEvent {
            root: event_root.to_string_lossy().into_owned(),
            epoch,
            paths: batch.paths,
            full: batch.full,
        };
        let _ = handle.emit_to(event_label.clone(), "index://changed", &payload);
        schedule_enum_sync(&handle, &event_label);
    });
    let index = Arc::new(
        Index::open(OpenParams {
            root: root.clone(),
            app_data_dir,
            cancel: Arc::clone(&state.cancel_index.read()),
            on_change: Some(on_change),
        })
        .map_err(app_err)?,
    );
    state.names.bind(
        names_generation,
        index.root().to_path_buf(),
        index.db_path().to_path_buf(),
    );
    if scan {
        index.start_scan().map_err(app_err)?;
    }
    entries.insert(
        label.to_string(),
        Entry {
            root,
            epoch,
            index: Arc::clone(&index),
        },
    );
    Ok(index)
}

/// Watcher feed: forward changed absolute paths (and `.gitignore` changes as a
/// rescan) to this window's index. Does nothing when the window has not opened
/// an index for this workspace epoch; the next open diffs against disk.
pub fn feed(
    app: &tauri::AppHandle,
    label: &str,
    root: &Path,
    epoch: u64,
    paths: Vec<PathBuf>,
    rescan: bool,
) {
    if paths.is_empty() && !rescan {
        return;
    }
    let Some(registry) = app.try_state::<IndexRegistry>() else {
        return;
    };
    let index = {
        let entries = registry.entries.lock();
        match entries.get(label) {
            Some(e) if e.root == root && e.epoch == epoch => Arc::clone(&e.index),
            _ => return,
        }
    };
    let result = if rescan {
        index.start_scan()
    } else {
        index.queue_paths(paths)
    };
    if let Err(e) = result {
        log::warn!("index feed failed for window {label}: {e}");
    }
}

/// The vault's note-timestamps switch was written in window `label`: forget the cached answer and
/// have the window's index recompute `files.updated_at` now (`Shared::sync_kept`; the other
/// windows' indexes do it before their next job). Nothing is written to any note.
pub fn stamp_switch_changed<R: Runtime>(app: &tauri::AppHandle<R>, label: &str) {
    let Some(registry) = app.try_state::<IndexRegistry>() else {
        return;
    };
    let entry = registry
        .entries
        .lock()
        .get(label)
        .map(|e| (e.root.clone(), Arc::clone(&e.index)));
    if let Some((root, index)) = entry {
        crate::note_stamp::forget_switch(&root);
        if let Err(e) = index.refresh_stamp_switch() {
            log::warn!("index: could not refresh the note times for window {label}: {e}");
        }
    }
}

/// A window closed: stop its index (off-thread; joining waits for the writer).
pub fn stop_window(app: &tauri::AppHandle, label: &str) {
    let Some(registry) = app.try_state::<IndexRegistry>() else {
        return;
    };
    let removed = registry.entries.lock().remove(label);
    if let Some(entry) = removed {
        std::thread::spawn(move || entry.index.close());
    }
}

/// Accept a workspace-relative path or an absolute path inside the workspace
/// and return the vault-relative form the index uses.
fn to_vault_relative(
    state: &WorkspaceState,
    index: &Index,
    path: &str,
) -> Result<String, AppError> {
    let p = Path::new(path);
    let rel: PathBuf = if p.is_absolute() {
        let resolved = state.authorize_path(p)?;
        resolved
            .strip_prefix(index.root())
            .map_err(|_| AppError::InvalidPath(format!("{path} is outside the workspace")))?
            .to_path_buf()
    } else {
        if p.components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        }) {
            return Err(AppError::InvalidPath(format!(
                "{path} must stay inside the workspace"
            )));
        }
        p.to_path_buf()
    };
    crate::index::paths::rel_to_string(&rel)
        .ok_or_else(|| AppError::InvalidPath(format!("{path} is not valid UTF-8")))
}

pub(crate) fn window_index<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
) -> Result<(Arc<WorkspaceState>, Arc<Index>), AppError> {
    let label = webview.label();
    let state = app.state::<AppState>().get_or_create(label);
    let index = ensure_index(app, label, &state)?;
    Ok((state, index))
}

/// Content search leaves out `exclusion` (the folder a live feature keeps out of search), unless
/// the request is scoped to a folder inside it (`archive::scoped`).
fn apply_exclusion(options: &mut SearchOptions, exclusion: Option<String>) {
    options.exclude_folder = crate::archive::scoped(exclusion, options.folder.as_deref());
}

#[tauri::command]
pub async fn index_status(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<IndexStatus, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        index.status().map_err(app_err)
    })
    .await
}

/// Every frontmatter property name in the vault with its note count and value
/// types (`[{key, count, types}]`), for the Bases property pickers.
#[tauri::command]
pub async fn index_properties(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<crate::index::PropertyCount>, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        index.properties().map_err(app_err)
    })
    .await
}

/// Every vault property with its effective type (recorded in Writer's or Obsidian's file, else
/// inferred) and how many notes hold a value that does not fit it.
#[tauri::command]
pub async fn property_types(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<crate::property_types::PropertyTypeInfo>, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        let counts = index.properties_for_types().map_err(app_err)?;
        Ok(crate::property_types::report(index.root(), counts))
    })
    .await
}

/// Record a property's type vault-wide in `.writer/property-types.json` (never `.obsidian`).
/// `values` is an enum's whole ordered list; without it a new enum is seeded from the values the
/// vault already holds under that name. `icons` is an enum's whole value -> icon map (absent keeps
/// the recorded one).
#[tauri::command]
pub async fn property_type_set(
    name: String,
    ty: crate::property_types::PropertyType,
    values: Option<Vec<String>>,
    icons: Option<std::collections::BTreeMap<String, String>>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        let seed = ty == crate::property_types::PropertyType::Enum && values.is_none();
        let observed = if seed {
            index.property_values(&name).map_err(app_err)?
        } else {
            Vec::new()
        };
        crate::property_types::set_type_with_icons(index.root(), &name, ty, values, icons, observed)
            .map_err(|e| match e {
                crate::property_types::PropertyTypeError::Invalid(m) => AppError::InvalidPath(m),
                other => AppError::Io(other.to_string()),
            })
    })
    .await
}

/// Pin or unpin a property vault-wide (the properties panel shows pinned ones in its collapsed
/// header): a flag in `.writer/property-types.json`, never `.obsidian`.
#[tauri::command]
pub async fn property_pin_set(
    name: String,
    pinned: bool,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        crate::property_types::set_pinned(index.root(), &name, pinned).map_err(|e| match e {
            crate::property_types::PropertyTypeError::Invalid(m) => AppError::InvalidPath(m),
            other => AppError::Io(other.to_string()),
        })
    })
    .await
}

#[tauri::command]
pub async fn index_query_files(
    filter: FileFilter,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<FilePage, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        index.query_files(&filter).map_err(app_err)
    })
    .await
}

/// `paths: null` returns every markdown note (the plugin host's bulk
/// hydration); otherwise only the listed notes, with unknown ones in `missing`.
#[tauri::command]
pub async fn index_get_metadata(
    paths: Option<Vec<String>>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<MetadataResult, AppError> {
    blocking(move || {
        let (state, index) = window_index(&app, &webview)?;
        let selector = match paths {
            None => MetaSelector::All,
            Some(list) => MetaSelector::Paths(
                list.iter()
                    .map(|p| to_vault_relative(&state, &index, p))
                    .collect::<Result<_, _>>()?,
            ),
        };
        index.get_metadata(&selector).map_err(app_err)
    })
    .await
}

/// Full-text search request: the query string plus [`SearchOptions`]
/// (`folder`, `tags`, `limit`, `offset`, `snippetLen`, `maxSnippets`,
/// `asYouType`, `caseSensitive`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchRequest {
    pub query: String,
    #[serde(flatten)]
    pub options: SearchOptions,
}

/// The file kinds the vault lists right now, in registry order: the chips of quick open and content
/// search. The registry is the one list (`index::kinds`); the UI never keeps a copy. No disk or
/// lock work: the answer is the registry under the current policy.
#[tauri::command]
pub async fn search_kinds() -> Result<Vec<crate::index::kinds::KindInfo>, AppError> {
    Ok(crate::index::kinds::listed(&crate::code_files::policy()))
}

#[tauri::command]
pub async fn index_search(
    request: SearchRequest,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<SearchPage, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        ensure_ready(&index)?;
        let mut options = request.options;
        let exclusion = crate::commands::archive::folder(&app, webview.label(), index.root());
        apply_exclusion(&mut options, exclusion);
        if options.recency {
            options.opened = crate::commands::recents::opened_under(&app, index.root());
        }
        crate::index::search_filtered(&index, &request.query, &options).map_err(app_err)
    })
    .await
}

#[cfg(test)]
mod exclusion_tests {
    use super::*;

    #[test]
    fn content_search_applies_the_exclusion_unless_scoped_inside_it() {
        let mut o = SearchOptions::default();
        apply_exclusion(&mut o, Some("Archive/Projects".into()));
        assert_eq!(o.exclude_folder.as_deref(), Some("Archive/Projects"));
        let mut o = SearchOptions {
            folder: Some("Archive/Projects/Demo/.chats".into()),
            ..SearchOptions::default()
        };
        apply_exclusion(&mut o, Some("Archive/Projects".into()));
        assert_eq!(o.exclude_folder, None);
        let mut o = SearchOptions::default();
        apply_exclusion(&mut o, None);
        assert_eq!(o.exclude_folder, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The web tells "still indexing" from a failure by this text (`isIndexBuildingError`).
    #[test]
    fn the_building_message_is_the_one_the_web_looks_for() {
        let shared: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/index-building.json")).unwrap();
        assert_eq!(shared["message"], INDEX_BUILDING_MESSAGE);
        assert!(index_building()
            .to_string()
            .contains(INDEX_BUILDING_MESSAGE));
    }
}
