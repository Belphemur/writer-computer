//! The write plumbing every feature that edits a vault note by text shares (the Bases cell
//! editor's property edits, the tasks feature's toggles and quick add): confine the path to the
//! window's vault, mark the write as ours so the watcher ignores its echo, run the edit on the
//! blocking pool, refresh the index row and tell the sidebar. The edit itself is `vault_ops` /
//! `tasks::ops` (Tauri-free). And the one way a command makes a new file for the user
//! ([`create_vault_file`], [`WindowCreates`]).

use crate::commands::blocking;
use crate::commands::index::{app_err, window_index};
use crate::error::AppError;
use crate::index::Index;
use crate::state::{AppState, WorkspaceState};
use crate::vault_ops::{self, VaultOpError};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{Emitter, Manager, Runtime};

pub(crate) fn op_err(e: VaultOpError) -> AppError {
    match e {
        VaultOpError::NotFound(m) => AppError::NotFound(m),
        VaultOpError::Invalid(m) => AppError::InvalidPath(m),
        VaultOpError::Refused(m) => AppError::Refused(m),
        other => AppError::Io(other.to_string()),
    }
}

/// Record both spellings of the path the watcher may report (`shown`, as the user reaches it, and
/// `abs`, its links resolved), so Writer's own write is not taken for a change from outside.
fn record_own_write(state: &WorkspaceState, shown: &Path, abs: &Path) {
    crate::watcher::record_write(state, abs);
    if shown != abs {
        crate::watcher::record_write(state, shown);
    }
}

/// The window a command makes a new file in for its user. Every command that does says so here
/// ([`WindowCreates::made`]), so the file is never taken for one an agent's shell command made (its
/// Undo would delete it) and the sidebar lists it at once. Taken before the file is made: one made
/// while the window went to another vault is told as the old vault's, which the web drops.
pub(crate) struct WindowCreates<R: Runtime> {
    app: tauri::AppHandle<R>,
    label: String,
    state: Arc<WorkspaceState>,
    /// The vault as the window holds it (`None`: a window on one file, which lists nothing).
    vault: Option<(PathBuf, u64)>,
}

impl<R: Runtime> WindowCreates<R> {
    pub(crate) fn of(app: &tauri::AppHandle<R>, label: &str) -> Self {
        let state = app.state::<AppState>().get_or_create(label);
        WindowCreates {
            app: app.clone(),
            label: label.to_string(),
            vault: state.workspace_snapshot(),
            state,
        }
    }

    /// The file `at` was just made (absolute, as the sidebar spells it): marks it as Writer's own
    /// write (in time when the file came through a temporary name, whose own event opens the
    /// watcher's debounce; a file made directly under its final name can be seen first), reads it into `index` when the caller needs its
    /// name to resolve at once, and tells the window. Blocking.
    pub(crate) fn made(&self, at: &Path, index: Option<&Index>) {
        let abs = at.canonicalize().unwrap_or_else(|_| at.to_path_buf());
        record_own_write(&self.state, at, &abs);
        if let Some(index) = index {
            // a failed refresh is the watcher's to repair
            let _ = index.index_paths_blocking(vec![abs]);
        }
        if let Some((root, epoch)) = &self.vault {
            crate::watcher::emit_file_created(
                &crate::features::host::TauriHost::for_workspace(&self.app),
                &self.label,
                at,
                root,
                *epoch,
            );
        }
    }
}

/// Runs `create` on the blocking pool with the canonical root of the window's vault: it makes one new
/// file, which is then [`WindowCreates::made`] (with `index`, indexed). Answers its vault-relative
/// path.
pub(crate) async fn create_vault_file<R: Runtime>(
    webview: &tauri::Webview<R>,
    app: &tauri::AppHandle<R>,
    index: Option<Arc<Index>>,
    create: impl FnOnce(&Path) -> Result<vault_ops::Confined, VaultOpError> + Send + 'static,
) -> Result<String, AppError> {
    let window = WindowCreates::of(app, webview.label());
    let (root, _) = window.vault.clone().ok_or(AppError::NoWorkspace)?;
    blocking(move || {
        let made = create(&root.canonicalize()?).map_err(op_err)?;
        window.made(&root.join(&made.rel), index.as_deref());
        Ok(made.rel)
    })
    .await
}

/// The "New ..." command of a feature whose files are its own (a chart, a drawing): `text` in the
/// first free `<base><suffix>` of `folder` in the window's vault (`vault_ops::create_numbered`).
/// Answers its vault-relative path.
pub(crate) async fn create_new_file<R: Runtime>(
    folder: String,
    (base, suffix): (&'static str, &'static str),
    text: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    create_vault_file(&webview, &app, None, move |root| {
        vault_ops::create_numbered(root, &folder, base, suffix, text.as_bytes())
    })
    .await
}

/// Confine `path` (a markdown note when `markdown_only`, else any vault file; it may not exist
/// yet) to the window's vault and run
/// `edit(root, relative path)`, which answers whether it changed the file and its result.
/// `edit` gets the vault root and the confined path and writes through `vault_ops`.
pub(crate) async fn edit_vault_file<R: Runtime, T: Send + 'static>(
    path: String,
    markdown_only: bool,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    edit: impl FnOnce(&Path, &vault_ops::Confined) -> Result<(bool, T), VaultOpError> + Send + 'static,
) -> Result<T, AppError> {
    let label = webview.label().to_string();
    let (state, index) = window_index(&app, &webview)?;
    let c = if markdown_only {
        vault_ops::confine_markdown(index.root(), &path)
    } else {
        vault_ops::confine(index.root(), &path)
    }
    .map_err(op_err)?;
    record_own_write(&state, &index.root().join(&c.rel), &c.abs);
    let confined = c.clone();
    let abs = c.abs.clone();
    let root = index.root().to_path_buf();
    let idx = Arc::clone(&index);
    let (changed, out) = blocking(move || {
        let (changed, out) = edit(&root, &confined).map_err(op_err)?;
        if changed {
            idx.index_paths_blocking(vec![abs]).map_err(app_err)?;
        }
        Ok((changed, out))
    })
    .await?;
    if changed {
        let modified_at = crate::commands::fs::modified_time(&c.abs);
        state.update_index_modified_at(&c.abs, modified_at);
        let _ = app.emit_to(
            label,
            "sidebar:metadata-changed",
            &crate::commands::fs::WriteResult {
                path: c.abs.to_string_lossy().into_owned(),
                modified_at,
                written: None,
            },
        );
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::commands::fs::{
        create_file, create_sidebar_entry, duplicate_file, SidebarEntryKind,
    };
    use crate::commands::images::drop_import;
    use tauri::async_runtime::block_on;
    use tauri::test::{mock_builder, mock_context, noop_assets, MockRuntime};
    use tauri::{Listener, Webview, WebviewWindowBuilder};

    /// What the window heard: (event, path, kind).
    type Told = Arc<parking_lot::Mutex<Vec<(&'static str, String, String)>>>;

    /// A window with a vault open that has the folder `Notes`.
    pub(crate) struct Fixture {
        pub(crate) app: tauri::App<MockRuntime>,
        state: Arc<WorkspaceState>,
        root: PathBuf,
        told: Told,
        _dir: tempfile::TempDir,
    }

    pub(crate) fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("Notes")).unwrap();
        let app = mock_builder().build(mock_context(noop_assets())).unwrap();
        app.manage(AppState::new());
        WebviewWindowBuilder::new(&app, "main", Default::default())
            .build()
            .unwrap();
        let state = app.state::<AppState>().get_or_create("main");
        let epoch = state.replace_workspace_root(root.clone());
        let told = Told::default();
        for event in ["fs:file-changed", "fs:directory-changed"] {
            let sink = told.clone();
            let identity = serde_json::json!({"root": root.to_string_lossy(), "epoch": epoch});
            app.listen_any(event, move |e| {
                let v: serde_json::Value = serde_json::from_str(e.payload()).unwrap();
                // the web drops an event of another vault
                assert_eq!(v["workspace"], identity);
                let text = |key: &str| v[key].as_str().unwrap().to_string();
                sink.lock().push((event, text("path"), text("kind")));
            });
        }
        Fixture {
            app,
            state,
            root,
            told,
            _dir: dir,
        }
    }

    impl Fixture {
        pub(crate) fn webview(&self) -> Webview<MockRuntime> {
            let window = self.app.get_webview_window("main").unwrap();
            window.as_ref().clone()
        }

        fn at(&self, rel: &str) -> String {
            self.root.join(rel).to_string_lossy().into_owned()
        }

        /// Each of `rels` is marked as Writer's own write, and the window was told of them, and of
        /// nothing else, as of new files.
        pub(crate) fn own_and_told(&self, rels: &[&str]) {
            let mut expected = Vec::new();
            for rel in rels {
                let path = self.root.join(rel);
                let real = path.canonicalize().unwrap();
                for spelled in [&path, &real] {
                    assert!(crate::watcher::is_self_write(&self.state, spelled), "{rel}");
                }
                let folder = path.parent().unwrap().to_string_lossy().into_owned();
                expected.push(("fs:file-changed", self.at(rel), "created".to_string()));
                expected.push(("fs:directory-changed", folder, "modified".to_string()));
            }
            assert_eq!(std::mem::take(&mut *self.told.lock()), expected);
        }
    }

    #[test]
    fn a_file_made_through_the_helper_is_the_windows_own_write_and_is_told() {
        let f = fixture();
        let new = |folder: &str| {
            let (app, folder) = (f.app.handle().clone(), folder.to_string());
            block_on(create_new_file(
                folder,
                ("Thing", ".x"),
                String::new(),
                f.webview(),
                app,
            ))
        };
        assert_eq!(new("Notes").unwrap(), "Notes/Thing.x");
        f.own_and_told(&["Notes/Thing.x"]);
        assert!(new("Gone").is_err());
        assert!(f.told.lock().is_empty(), "nothing was made");
        #[cfg(unix)]
        {
            // told as the user reaches it, marked under both names
            std::os::unix::fs::symlink(f.root.join("Notes"), f.root.join("Linked")).unwrap();
            assert_eq!(new("Linked").unwrap(), "Linked/Thing 2.x");
            f.own_and_told(&["Linked/Thing 2.x"]);
        }
    }

    #[test]
    fn every_new_file_of_the_app_is_the_windows_own_write_and_is_told() {
        let f = fixture();
        let app = || f.app.handle().clone();
        block_on(create_file(f.at("Notes/Plan.md"), f.webview(), app())).unwrap();
        f.own_and_told(&["Notes/Plan.md"]);
        let text = "text".to_string();
        let plan = f.at("Notes/Plan.md");
        let made = block_on(duplicate_file(plan, text, f.webview(), app())).unwrap();
        assert_eq!(made, f.at("Notes/Plan copy.md"));
        f.own_and_told(&["Notes/Plan copy.md"]);
        let kind = SidebarEntryKind::File;
        let entry = block_on(create_sidebar_entry(
            f.at("Notes"),
            kind,
            f.webview(),
            app(),
        ));
        assert_eq!(entry.unwrap().name, "Untitled.md");
        f.own_and_told(&["Notes/Untitled.md"]);
        // one dropped from outside
        let outside = tempfile::tempdir().unwrap();
        let source = outside.path().join("Theirs.md");
        std::fs::write(&source, "theirs").unwrap();
        let sources = vec![source.to_string_lossy().into_owned()];
        block_on(drop_import(f.at("Notes"), sources, f.webview(), app())).unwrap();
        f.own_and_told(&["Notes/Theirs.md"]);
        // a folder is not a file an agent's command is listed with: the watcher tells of it
        let kind = SidebarEntryKind::Folder;
        block_on(create_sidebar_entry(f.at(""), kind, f.webview(), app())).unwrap();
        assert!(f.told.lock().is_empty());
    }
}
