use crate::commands::fs::{read_directory_impl, read_file_impl, DirEntry, FileContent};
use crate::commands::settings::get_global_string_setting;
use crate::error::AppError;
use crate::ignore::WorkspaceIgnore;
use crate::state::{AppState, WorkspaceRuntimeDrop, WorkspaceState};
use crate::terminals::{self, LaunchPlatform};
use crate::watcher::drop_watcher_off_thread;
use crate::PendingOpenPayload;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{Emitter, Manager};

#[derive(Debug, Clone, Serialize)]
pub struct WorkspaceInfo {
    pub root: String,
    pub name: String,
    pub file_count: usize,
    pub epoch: u64,
}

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

fn emit_index_failed<R: tauri::Runtime>(
    handle: &tauri::AppHandle<R>,
    label: &str,
    root: &str,
    epoch: u64,
) {
    let _ = handle.emit_to(
        label.to_string(),
        "index:failed",
        IndexFailedEvent {
            workspace: crate::watcher::WorkspaceIdentity {
                root: root.to_string(),
                epoch,
            },
        },
    );
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct TerminalLaunchSpec {
    program: OsString,
    args: Vec<OsString>,
    current_dir: PathBuf,
    new_console: bool,
    execution: TerminalExecution,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TerminalExecution {
    Detached,
    WaitForSuccess,
}

const DEFAULT_TERMINAL_SETTING_KEY: &str = "workspace.default-terminal";

fn drop_workspace_runtime_off_thread(runtime: WorkspaceRuntimeDrop) {
    std::thread::spawn(move || drop(runtime));
}

/// The launches to try, in order. `resolve` finds a Linux program the way detection does (the
/// login-shell PATH, `plugin_env::which`); a program it cannot find is skipped and the rest is
/// spawned by absolute path, so what the settings list shows is what launches.
fn terminal_launch_specs(
    platform: LaunchPlatform,
    target_dir: &Path,
    preferred_terminal: Option<&str>,
    terminal_env: Option<&str>,
    resolve: &dyn Fn(&str) -> Option<PathBuf>,
) -> Vec<TerminalLaunchSpec> {
    let spec = |program: &str,
                args: Vec<OsString>,
                new_console: bool,
                execution: TerminalExecution| TerminalLaunchSpec {
        program: program.into(),
        args,
        current_dir: target_dir.to_path_buf(),
        new_console,
        execution,
    };

    // A stored name that is in the table gets its folder flags; anything else is opaque and runs as
    // typed (an executable name or path on Linux). None when the program is not found.
    let linux_for = |name: &str| {
        let (program, args) = match terminals::find(name).and_then(|t| t.linux_command(target_dir))
        {
            Some((program, args)) => (program, args),
            None => (name, Vec::new()),
        };
        let found = resolve(program)?;
        let mut launch = spec(program, args, false, TerminalExecution::Detached);
        launch.program = found.into_os_string();
        Some(launch)
    };

    match platform {
        LaunchPlatform::MacOs => {
            let app = match preferred_terminal {
                Some(name) => terminals::find(name)
                    .and_then(|t| t.mac_app)
                    .unwrap_or(name),
                None => terminals::by_id(terminals::MAC_DEFAULT_ID)
                    .mac_app
                    .expect("the macOS default has an app"),
            };
            vec![spec(
                "open",
                vec!["-a".into(), app.into(), target_dir.into()],
                false,
                TerminalExecution::WaitForSuccess,
            )]
        }
        LaunchPlatform::Windows => match preferred_terminal {
            Some(program) => vec![spec(program, Vec::new(), true, TerminalExecution::Detached)],
            None => vec![spec(
                "cmd.exe",
                vec!["/K".into()],
                true,
                TerminalExecution::Detached,
            )],
        },
        LaunchPlatform::Linux => match preferred_terminal {
            Some(program) => linux_for(program).into_iter().collect(),
            None => {
                // `$TERMINAL`, then Debian's alternative, then each installed entry of the table
                // (a missing program fails to spawn and the next is tried).
                let mut names: Vec<String> = Vec::new();
                let env = terminal_env
                    .map(str::trim)
                    .filter(|value| !value.is_empty());
                names.extend(env.map(String::from));
                names.push(terminals::LINUX_ALTERNATIVE_ID.into());
                names.extend(
                    terminals::TERMINALS
                        .iter()
                        .filter(|t| t.linux.is_some())
                        .map(|t| t.id.to_string()),
                );
                let mut seen = Vec::new();
                names
                    .iter()
                    .filter_map(|name| linux_for(name))
                    .filter(|launch| {
                        let key = launch.program.clone();
                        let fresh = !seen.contains(&key);
                        seen.push(key);
                        fresh
                    })
                    .collect()
            }
        },
    }
}

fn validate_workspace_launch_root(path: &Path) -> Result<PathBuf, AppError> {
    if !path.is_dir() {
        return Err(AppError::NotFound(path.to_string_lossy().to_string()));
    }
    path.canonicalize()
        .map_err(|error| AppError::Io(error.to_string()))
}

fn validate_terminal_target(
    captured_root: &Path,
    requested_path: Option<&Path>,
) -> Result<PathBuf, AppError> {
    let canonical_root = validate_workspace_launch_root(captured_root)?;
    if canonical_root != captured_root {
        return Err(AppError::InvalidPath(
            captured_root.to_string_lossy().into_owned(),
        ));
    }

    let requested_path = requested_path.unwrap_or(captured_root);
    let target = validate_workspace_launch_root(requested_path)?;
    if target != canonical_root && !target.starts_with(&canonical_root) {
        return Err(AppError::InvalidPath(
            requested_path.to_string_lossy().into_owned(),
        ));
    }
    Ok(target)
}

#[cfg(test)]
fn validate_terminal_launch_snapshot(
    state: &WorkspaceState,
    captured_root: &Path,
    captured_epoch: u64,
) -> Result<(), AppError> {
    let root_is_current = state.workspace_root.read().as_deref() == Some(captured_root);
    if !root_is_current || !epoch_is_current(state, captured_epoch) {
        return Err(AppError::InvalidPath(
            "Workspace changed before the terminal could be opened".into(),
        ));
    }

    let live_root = validate_workspace_launch_root(captured_root)?;
    if live_root != captured_root {
        return Err(AppError::InvalidPath(
            "Workspace folder changed before the terminal could be opened".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
fn validate_terminal_launch_boundary(
    state: &WorkspaceState,
    captured_root: &Path,
    captured_epoch: u64,
    requested_path: Option<&Path>,
    captured_target: &Path,
) -> Result<(), AppError> {
    with_terminal_launch_snapshot(
        state,
        captured_root,
        captured_epoch,
        requested_path,
        captured_target,
        || Ok(()),
    )
}

fn with_terminal_launch_snapshot<T>(
    state: &WorkspaceState,
    captured_root: &Path,
    captured_epoch: u64,
    requested_path: Option<&Path>,
    captured_target: &Path,
    launch: impl FnOnce() -> Result<T, AppError>,
) -> Result<T, AppError> {
    state
        .with_workspace_snapshot(captured_root, captured_epoch, || {
            let live_target = validate_terminal_target(captured_root, requested_path)?;
            if live_target != captured_target {
                return Err(AppError::InvalidPath(
                    "Selected folder changed before the terminal could be opened".into(),
                ));
            }
            launch()
        })
        .ok_or_else(|| {
            AppError::InvalidPath("Workspace changed before the terminal could be opened".into())
        })?
}

fn open_workspace_in_file_manager_for_snapshot<T>(
    state: &WorkspaceState,
    captured_root: &Path,
    captured_epoch: u64,
    open: impl FnOnce(&Path) -> Result<T, AppError>,
) -> Result<T, AppError> {
    state
        .with_workspace_snapshot(captured_root, captured_epoch, || {
            let live_root = validate_workspace_launch_root(captured_root)?;
            if live_root != captured_root {
                return Err(AppError::InvalidPath(
                    "Workspace folder changed before it could be opened".into(),
                ));
            }
            open(&live_root)
        })
        .ok_or_else(|| {
            AppError::InvalidPath("Workspace changed before it could be opened".into())
        })?
}

fn terminal_launch_error(preferred_terminal: Option<&str>, reason: &str) -> AppError {
    if let Some(preferred_terminal) = preferred_terminal {
        AppError::Io(format!(
            "Could not launch configured terminal {preferred_terminal:?}: {reason}. Clear or reset Default Terminal in Preferences."
        ))
    } else {
        AppError::Io(reason.to_string())
    }
}

fn launch_terminal(
    target_dir: &Path,
    preferred_terminal: &str,
    mut spawn_command: impl FnMut(&mut Command) -> Result<Result<Child, String>, AppError>,
) -> Result<(), AppError> {
    let preferred_terminal = (!preferred_terminal.is_empty()).then_some(preferred_terminal);
    let terminal_env = std::env::var("TERMINAL").ok();
    let specs = terminal_launch_specs(
        terminals::current_platform(),
        target_dir,
        preferred_terminal,
        terminal_env.as_deref(),
        &|program| crate::plugin_env::which(program).ok().flatten(),
    );
    let mut last_error = None;

    for launch in specs {
        let mut command = Command::new(&launch.program);
        crate::host_env::apply(&mut command);
        command.args(&launch.args).current_dir(&launch.current_dir);

        #[cfg(target_os = "windows")]
        if launch.new_console {
            use std::os::windows::process::CommandExt;
            const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
            command.creation_flags(CREATE_NEW_CONSOLE);
        }
        #[cfg(not(target_os = "windows"))]
        let _ = launch.new_console;

        match launch.execution {
            TerminalExecution::Detached => match spawn_command(&mut command) {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(error)) => last_error = Some(error),
                Err(error) => return Err(error),
            },
            TerminalExecution::WaitForSuccess => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
                let output = match spawn_command(&mut command) {
                    Ok(Ok(child)) => child.wait_with_output(),
                    Ok(Err(error)) => {
                        last_error = Some(error);
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                match output {
                    Ok(output) if output.status.success() => return Ok(()),
                    Ok(output) => {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        let stderr = stderr.trim();
                        last_error = Some(if stderr.is_empty() {
                            format!(
                                "{} exited with {}",
                                launch.program.to_string_lossy(),
                                output.status
                            )
                        } else {
                            stderr.to_string()
                        });
                    }
                    Err(error) => last_error = Some(error.to_string()),
                }
            }
        }
    }

    Err(terminal_launch_error(
        preferred_terminal,
        last_error.as_deref().unwrap_or("terminal not found"),
    ))
}

#[tauri::command]
pub async fn open_workspace_in_file_manager(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, epoch) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    tauri::async_runtime::spawn_blocking(move || {
        open_workspace_in_file_manager_for_snapshot(&state, &root, epoch, |live_root| {
            crate::system_open::open_path(live_root).map_err(AppError::Io)
        })
    })
    .await
    .map_err(|error| AppError::Io(error.to_string()))?
}

/// Leaves the vault: ordered and uncut (the feature hooks finish before the state is cleared),
/// but off the main thread, which a slow hook (git's save) would freeze.
#[tauri::command]
pub async fn close_workspace(
    root: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    crate::commands::blocking(move || {
        let expected_root = PathBuf::from(&root);
        app.state::<AppState>()
            .with_switch(&label, |state| {
                crate::commands::plugins::stop_window_work(&app, &label);
                let runtime = state
                    .clear_workspace_if_current(&expected_root)
                    .map_err(|()| {
                        AppError::InvalidPath("Workspace changed before it could be closed".into())
                    })?;
                drop_workspace_runtime_off_thread(runtime);
                Ok(())
            })
            .unwrap_or_else(|| Err(window_gone()))
    })
    .await
}

/// The terminals found on this machine for the Default Terminal dropdown. Probes the disk (and the
/// login shell's PATH on Linux), so the settings page asks for it when it opens, never at startup.
#[tauri::command]
pub async fn list_terminals() -> Result<Vec<terminals::TerminalInfo>, AppError> {
    crate::commands::blocking(|| {
        let platform = terminals::current_platform();
        Ok(terminals::detect(platform, |terminal| {
            terminals::installed(platform, terminal)
        }))
    })
    .await
}

#[tauri::command]
pub async fn open_workspace_in_terminal(
    path: Option<String>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, epoch) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    let preferred_terminal =
        get_global_string_setting(&app, webview.label(), DEFAULT_TERMINAL_SETTING_KEY)?;
    tauri::async_runtime::spawn_blocking(move || {
        let requested_path = path.as_deref().map(Path::new);
        let target = validate_terminal_target(&root, requested_path)?;
        launch_terminal(&target, &preferred_terminal, |command| {
            with_terminal_launch_snapshot(&state, &root, epoch, requested_path, &target, || {
                Ok(command.spawn().map_err(|error| error.to_string()))
            })
        })
    })
    .await
    .map_err(|error| AppError::Io(error.to_string()))?
}

/// Synchronous workspace setup shared by `open_workspace` and the bundled
/// `restore_workspace` IPC.
///
/// Only the cheap, essential mutations happen on the IPC thread: validate
/// the path, bump the workspace epoch, flip the outgoing index-cancel flag
/// (so any still-running walker from the previous workspace exits within a
/// directory boundary), install a fresh cancel flag, reset the per-workspace
/// fields, and swap in the bootstrap ignore matcher. The expensive bits —
/// dropping the old watcher, starting the new one, loading the full
/// `WorkspaceIgnore`, and walking the tree — all move to a background thread
/// guarded by the captured epoch, so rapid A→B switches never block the
/// frontend's `await` on `open_workspace` / `restore_workspace`.
/// Validate that `path` exists and is a directory, then return its canonical
/// form. Extracted so the canonicalization round-trip can be unit-tested
/// without spinning up a Tauri runtime.
///
/// macOS aliases `/var → /private/var` (and friends) and FSEvents always
/// reports the canonical form; storing the canonical root means the
/// frontend's `path === root` equality check in the file-watcher hook
/// succeeds for workspaces opened via aliased paths.
pub(crate) fn canonicalize_workspace_root(path: &str) -> Result<PathBuf, AppError> {
    let raw_root = PathBuf::from(path);
    if !raw_root.exists() || !raw_root.is_dir() {
        return Err(AppError::NotFound(path.to_string()));
    }
    raw_root
        .canonicalize()
        .map_err(|e| AppError::Io(e.to_string()))
}

/// Grow the asset-protocol scope (`tauri.conf.json` starts it empty). The
/// scope is process-wide and tauri has no way to remove an allow (`forbid_*`
/// is permanent and wins over a later allow, which would break reopening the
/// same folder), so access is granted for the rest of the session to folders
/// the user has opened, never to the whole disk.
fn allow_asset_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>, dir: &Path, recursive: bool) {
    if let Err(e) = app.asset_protocol_scope().allow_directory(dir, recursive) {
        log::warn!("asset scope: could not allow {}: {e}", dir.display());
    }
}

/// The one place a hidden chat-images folder is granted to the asset protocol (Tauri hides
/// dot-folders from the vault-wide grant on unix, and only this folder, not its parent, may be
/// served). Flat: images sit directly in `assets/`.
pub(crate) fn allow_chat_assets_dir<R: tauri::Runtime>(app: &tauri::AppHandle<R>, assets: &Path) {
    allow_asset_dir(app, assets, false);
}

/// Grants the chat images folder of the vault itself and of every project that has chats, at
/// workspace open. A project or folder first used later is granted by the save that creates it
/// (`agent_save_chat_file`, `agent_import_chat_file`).
pub(crate) fn allow_chat_assets_in_vault<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    root: &Path,
) {
    use crate::agent::{chat_store, files::ASSETS_DIR};
    allow_chat_assets_dir(
        app,
        &root.join(chat_store::VAULT_CHATS_DIR).join(ASSETS_DIR),
    );
    for dir in chat_store::all_chat_dirs(root) {
        allow_chat_assets_dir(app, &dir.join(ASSETS_DIR));
    }
}

/// A standalone window shows images relative to its one file: the folder
/// itself (flat) and the `<stem>-assets` folder pasted images are saved to.
fn allow_standalone_assets(app: &tauri::AppHandle, file: &Path) {
    let Some(parent) = file.parent() else { return };
    allow_asset_dir(app, parent, false);
    if let Some(stem) = file.file_stem() {
        let assets = parent.join(format!("{}-assets", stem.to_string_lossy()));
        // a glob pattern: fine even before the folder exists (first paste)
        allow_asset_dir(app, &assets, true);
    }
}

/// The window closed while a switch waited for its lock.
fn window_gone() -> AppError {
    AppError::NotFound("the window was closed".into())
}

fn prepare_workspace_state(
    app: &tauri::AppHandle,
    label: &str,
    path: &str,
) -> Result<WorkspaceInfo, AppError> {
    let root = canonicalize_workspace_root(path)?;
    app.state::<AppState>()
        .with_switch(label, |state| prepare_locked(app, label, &root, state))
        .unwrap_or_else(|| Err(window_gone()))
}

/// The open, under the window's switch lock.
fn prepare_locked(
    app: &tauri::AppHandle,
    label: &str,
    root: &Path,
    state: &Arc<WorkspaceState>,
) -> Result<WorkspaceInfo, AppError> {
    let root = root.to_path_buf();
    crate::logging::register_vault_root(&root);
    let canonical_path = root.to_string_lossy().to_string();

    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| canonical_path.clone());

    // Plugin streams/processes belong to the vault being left.
    crate::commands::plugins::stop_window_work(app, label);
    allow_asset_dir(app, &root, true);
    allow_chat_assets_in_vault(app, &root);
    let (new_epoch, new_cancel, old_runtime) = state.transition_to_workspace(root.clone());
    drop_workspace_runtime_off_thread(old_runtime);

    // Save to recent workspaces (one small JSON write). The canonical form is
    // stored so opening the same workspace via different aliases dedupes.
    let _ = save_recent_workspace(app, &canonical_path);

    // Shared by the `open_workspace` IPC and the startup restore bundle, so a
    // session restore counts as an open. No path or name is sent.
    crate::telemetry::track("workspace_opened");

    // Everything below this line runs on a background thread, guarded by
    // `new_epoch`. Staggering the work this way means `open_workspace`
    // returns in constant time regardless of workspace size.
    let handle = app.clone();
    let root_for_bg = root.clone();
    let label_for_bg = label.to_string();
    std::thread::spawn(move || {
        run_workspace_bootstrap(handle, label_for_bg, root_for_bg, new_epoch, new_cancel);
    });

    // Writer-managed agent skills (`.agents/skills`, `.claude/skills`): their
    // own background thread, never blocks or fails the open.
    crate::commands::skills::spawn_workspace_sync(app, label, root.clone());

    // Sharing off: a list this device left in the vault goes (own file only).
    crate::commands::device_tabs::on_workspace_open(app, &root);

    // Feature hooks (`features::Feature::on_workspace_open`).
    crate::features::workspace_open(app, label, &root);

    Ok(WorkspaceInfo {
        root: canonical_path,
        name,
        file_count: 0,
        epoch: new_epoch,
    })
}

/// Background bootstrap for a freshly-opened workspace: starts the file
/// watcher, loads the full gitignore matcher, and walks the tree to build
/// the file index — each step guarded by `epoch`. The guard collapses any
/// work started for a workspace the user has already moved on from.
fn run_workspace_bootstrap(
    handle: tauri::AppHandle,
    label: String,
    root: PathBuf,
    epoch: u64,
    cancel: Arc<AtomicBool>,
) {
    let Some(state) = handle.state::<AppState>().get(&label) else {
        return;
    };

    if !epoch_is_current(&state, epoch) {
        return;
    }

    // Start the new watcher. This is usually fast on macOS (one FSEvents
    // subscription for the recursive root) but can be slower on Linux
    // (per-directory inotify watches) — either way it's off the IPC thread.
    match crate::watcher::start_watcher(handle.clone(), label.clone(), &root, epoch) {
        Ok(watcher) => {
            let mut watcher = Some(watcher);
            if state
                .with_workspace_snapshot(&root, epoch, || {
                    *state.watcher_handle.write() = watcher.take();
                })
                .is_none()
            {
                return;
            }
        }
        Err(e) => {
            let message = crate::watcher::watch_failure_message(&e);
            log::error!("Failed to start file watcher: {e}");
            crate::watcher::emit_watch_failed(&handle, &label, &root, epoch, message);
        }
    }

    // Load the full gitignore matcher. Walks every directory looking for
    // `.gitignore` files; bounded but not trivial on large repos.
    let new_ignore = Arc::new(WorkspaceIgnore::load(&root));
    if state
        .with_workspace_snapshot(&root, epoch, || {
            *state.workspace_ignore.write() = Some(new_ignore);
        })
        .is_none()
    {
        return;
    }
    let root_string = root.to_string_lossy().into_owned();
    let _ = handle.emit_to(
        label.clone(),
        "fs:directory-changed",
        crate::watcher::FileChangeEvent {
            path: root_string.clone(),
            kind: "modified".to_string(),
            workspace: Some(crate::watcher::WorkspaceIdentity {
                root: root_string.clone(),
                epoch,
            }),
        },
    );

    // Open the vault index and wait for its scan. This is the only walk: the
    // SQLite `files` table feeds quick open, recents and the sidebar through
    // `state.names`. A concurrent workspace switch flips `cancel`, which stops
    // the scan at the next directory boundary.
    let index = match crate::commands::index::ensure_index_with(&handle, &label, &state, false) {
        Ok(index) => index,
        Err(e) => {
            log::error!("vault index open failed for window {label}: {e}");
            emit_index_failed(&handle, &label, &root_string, epoch);
            return;
        }
    };
    if let Err(e) = index.refresh_blocking() {
        if cancel.load(Ordering::Relaxed) || matches!(e, crate::index::IndexError::Cancelled) {
            return;
        }
        // The index status carries the error (`fuzzy_search` surfaces it); `index:failed` tells
        // the web to stop showing "indexing" and mark the index unavailable.
        log::error!("vault index scan failed for window {label}: {e}");
        if epoch_is_current(&state, epoch) {
            emit_index_failed(&handle, &label, &root_string, epoch);
        }
        return;
    }
    if !epoch_is_current(&state, epoch) {
        return;
    }
    // Load the name mirror now so the sidebar's folder checks are O(1) at once.
    let file_count = match state.names.sync() {
        Ok(_) => state.names.len(),
        Err(e) => {
            log::error!("file-name mirror load failed for window {label}: {e}");
            emit_index_failed(&handle, &label, &root_string, epoch);
            return;
        }
    };
    let _ = handle.emit_to(
        label,
        "index:complete",
        IndexCompleteEvent {
            workspace: crate::watcher::WorkspaceIdentity {
                root: root_string,
                epoch,
            },
            file_count,
        },
    );
}

fn epoch_is_current(state: &WorkspaceState, captured: u64) -> bool {
    state.workspace_epoch.load(Ordering::SeqCst) == captured
}

/// Opens a vault in this window: the old vault's work is closed first, in order and uncut, off
/// the main thread (see `close_workspace`).
#[tauri::command]
pub async fn open_workspace(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<WorkspaceInfo, AppError> {
    let label = webview.label().to_string();
    crate::commands::blocking(move || prepare_workspace_state(&app, &label, &path)).await
}

/// Bundled workspace restore payload. Replaces the four-step `open_workspace`
/// → `read_directory` → `get_recent_workspaces` → `load_session` waterfall
/// (plus a follow-up `read_file` for the active tab) with a single struct.
/// Directory, recents, and session reads run in parallel; the active file
/// is fetched once the session resolves.
#[derive(Debug, Serialize)]
pub struct RestoreWorkspaceResponse {
    pub workspace: WorkspaceInfo,
    pub entries: Vec<DirEntry>,
    pub recent_workspaces: Vec<String>,
    pub session: Option<SessionData>,
    pub active_file: Option<FileContent>,
    pub open_file: Option<String>,
}

/// Shared workspace-restore body used by both the `restore_workspace` IPC
/// (user-initiated workspace switches) and `get_startup_state` (cold start).
/// Prepares workspace state synchronously, then fans out directory, recents,
/// and session reads in parallel via `spawn_blocking`, and finally prefetches
/// the active tab's file content when the session has one.
pub(crate) async fn build_restore_bundle(
    app: &tauri::AppHandle,
    label: &str,
    path: &str,
) -> Result<RestoreWorkspaceResponse, AppError> {
    // Workspace state mutations (watcher, ignore matcher, indexing thread)
    // happen synchronously up front so the parallel reads below see
    // consistent state.
    let workspace = prepare_workspace_state(app, label, path)?;

    // Use the canonical root for every downstream read. `read_directory_impl`
    // returns child entry paths prefixed with whatever string it was given,
    // and the frontend keys its `directoryCache` / `expandedDirs` by exact
    // string equality. If the raw input were `/var/foo` and the canonical
    // root `/private/var/foo`, the cache would hold un-canonical child paths
    // under a canonical-root key — and watcher events (always canonical) would
    // miss them, leaving the sidebar stale.
    let canonical_root = workspace.root.clone();

    let entries_handle = {
        let app = app.clone();
        let root = canonical_root.clone();
        let label = label.to_string();
        tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<AppState>().get_or_create(&label);
            read_directory_impl(&root, Some(&state))
        })
    };
    let recents_handle = {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            load_recent_workspaces(&app).unwrap_or_default()
        })
    };
    let session_handle = {
        let app = app.clone();
        let root = canonical_root.clone();
        tauri::async_runtime::spawn_blocking(move || load_session_impl(&app, &root))
    };

    let entries = entries_handle
        .await
        .map_err(|e| AppError::Io(e.to_string()))??;
    let recent_workspaces = recents_handle
        .await
        .map_err(|e| AppError::Io(e.to_string()))?;
    let session = session_handle
        .await
        .map_err(|e| AppError::Io(e.to_string()))??;

    // If the session has an active tab, pre-fetch its content so the editor
    // can mount with the file already loaded — saves another sequential IPC
    // and the 40 ms `OPEN_FILE_GRACE_MS` wait on the frontend side.
    let active_file = if let Some(active_path) = active_session_path(session.as_ref()) {
        tauri::async_runtime::spawn_blocking(move || read_file_impl(&active_path).ok())
            .await
            .map_err(|e| AppError::Io(e.to_string()))?
    } else {
        None
    };

    Ok(RestoreWorkspaceResponse {
        workspace,
        entries,
        recent_workspaces,
        session,
        active_file,
        open_file: None,
    })
}

#[tauri::command]
pub async fn restore_workspace(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<RestoreWorkspaceResponse, AppError> {
    let label = webview.label().to_string();
    build_restore_bundle(&app, &label, &path).await
}

fn active_session_path(session: Option<&SessionData>) -> Option<String> {
    let session = session?;
    let idx = session.active_index?;
    let tab = session.tabs.get(idx)?;
    if tab.location.kind != "file" {
        return None;
    }
    tab.location
        .payload
        .get("path")
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
}

#[tauri::command]
pub async fn get_recent_workspaces(app: tauri::AppHandle) -> Vec<String> {
    super::blocking(move || Ok(load_recent_workspaces(&app).unwrap_or_default()))
        .await
        .unwrap_or_default()
}

#[tauri::command]
pub async fn remove_recent_workspace(path: String, app: tauri::AppHandle) -> Result<(), AppError> {
    super::blocking(move || {
        let mut recents = load_recent_workspaces(&app).unwrap_or_default();
        recents.retain(|p| p != &path);
        save_recent_workspaces_list(&app, &recents)
    })
    .await
}

fn recent_workspaces_path(app: &tauri::AppHandle) -> Result<PathBuf, AppError> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Io(e.to_string()))?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("recent_workspaces.json"))
}

pub(crate) fn load_recent_workspaces(app: &tauri::AppHandle) -> Result<Vec<String>, AppError> {
    let path = recent_workspaces_path(app)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data = std::fs::read_to_string(&path)?;
    serde_json::from_str(&data).map_err(|e| AppError::Io(e.to_string()))
}

fn save_recent_workspace(app: &tauri::AppHandle, workspace_path: &str) -> Result<(), AppError> {
    let mut recents = load_recent_workspaces(app).unwrap_or_default();
    recents.retain(|p| p != workspace_path);
    recents.insert(0, workspace_path.to_string());
    recents.truncate(10); // Keep max 10 recent workspaces
    save_recent_workspaces_list(app, &recents)
}

fn save_recent_workspaces_list(app: &tauri::AppHandle, recents: &[String]) -> Result<(), AppError> {
    let path = recent_workspaces_path(app)?;
    let data = serde_json::to_string_pretty(recents).map_err(|e| AppError::Io(e.to_string()))?;
    std::fs::write(&path, data)?;
    Ok(())
}

#[tauri::command]
pub fn take_pending_open(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Option<PendingOpenPayload> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    state.pop_pending_open()
}

/// Open a workspace in a fresh window within the same process. If another
/// open window already hosts this workspace, focus it instead of spawning
/// a duplicate. Otherwise build a new `WebviewWindow` with a unique label,
/// pre-queuing a pending-open payload so the new window hydrates onto the
/// requested workspace (and optional file) as part of its normal startup
/// flow.
#[tauri::command]
pub fn open_workspace_in_new_window(
    path: String,
    file: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let workspace = PathBuf::from(&path);
    if !workspace.exists() || !workspace.is_dir() {
        return Err(AppError::NotFound(path.clone()));
    }

    crate::open_new_workspace_window(&app, path, file)
}

/// Open a single markdown file in a standalone compact window (no
/// workspace). Focuses the existing window when one already hosts the file.
#[tauri::command]
pub fn open_file_in_standalone_window(path: String, app: tauri::AppHandle) -> Result<(), AppError> {
    crate::open_standalone_file_window(&app, path)
}

/// Point this window's watcher at a single standalone file. Bumps the
/// workspace epoch so any previous watcher (workspace or file) goes stale,
/// drops it off-thread, and installs the lightweight parent-dir watcher.
/// Shared by the standalone startup path and the compact picker's file
/// switches.
pub(crate) fn watch_standalone_file_impl(
    app: &tauri::AppHandle,
    label: &str,
    path: &str,
) -> Result<(), AppError> {
    let raw = PathBuf::from(path);
    if !raw.is_file() {
        return Err(AppError::NotFound(path.to_string()));
    }
    let file = raw
        .canonicalize()
        .map_err(|e| AppError::Io(e.to_string()))?;

    app.state::<AppState>()
        .with_switch(label, |state| {
            watch_standalone_locked(app, label, &file, state)
        })
        .unwrap_or_else(|| Err(window_gone()))
}

/// The standalone file's watch, under the window's switch lock.
fn watch_standalone_locked(
    app: &tauri::AppHandle,
    label: &str,
    file: &Path,
    state: &Arc<WorkspaceState>,
) -> Result<(), AppError> {
    let file = file.to_path_buf();
    crate::commands::plugins::stop_window_work(app, label);
    allow_standalone_assets(app, &file);
    let epoch = state.workspace_epoch.fetch_add(1, Ordering::SeqCst) + 1;
    *state.standalone_file.write() = Some(file.clone());

    let old_watcher = state.watcher_handle.write().take();
    drop_watcher_off_thread(old_watcher);

    let watcher = crate::watcher::start_file_watcher(app.clone(), label.to_string(), &file, epoch)
        .map_err(|e| AppError::Io(e.to_string()))?;

    let mut guard = state.watcher_handle.write();
    if epoch_is_current(state, epoch) {
        *guard = Some(watcher);
    }
    Ok(())
}

#[tauri::command]
pub async fn watch_standalone_file(
    path: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    crate::commands::blocking(move || watch_standalone_file_impl(&app, &label, &path)).await
}

// --- Session persistence (stored in app data dir) ---

/// Session-persisted location. The `kind` tag plus a free-form payload lets
/// unknown kinds (from a newer client) round-trip without data loss.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerializedLocation {
    pub kind: String,
    #[serde(flatten)]
    pub payload: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTab {
    pub location: SerializedLocation,
    #[serde(default)]
    pub back: Vec<SerializedLocation>,
    #[serde(default)]
    pub forward: Vec<SerializedLocation>,
    /// Pinned tab (pinned tabs lead the strip). Absent in older session files: unpinned.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Index in the same list of the tab a link opened this one from (Navigate back returns
    /// there). Absent when none, and in older session files; a value that is not an index reads
    /// as none, so it never costs the rest of the session file.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_index"
    )]
    pub opener: Option<usize>,
}

/// Any JSON value: an index when it is one, else none (a hand-edited or future session file).
/// A number JSON cannot hold as an f64 (`1e400`) fails the file like in any other field: serde_json
/// refuses it before any visitor runs, and a raw-token read would break the IPC path (`save_session`
/// takes its tabs from a `serde_json::Value`).
fn lenient_index<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(value.as_u64().and_then(|n| usize::try_from(n).ok()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionData {
    #[serde(default)]
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub active_index: Option<usize>,
    /// The agent pane's open chats (spec "Restoring open chats"); absent in older files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_chats: Option<AgentChatsSession>,
}

/// One open chat of the agent pane: the chat note id and the CLI session id to resume lazily.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentChatRef {
    pub chat_id: String,
    #[serde(default)]
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentChatsSession {
    #[serde(default)]
    pub chats: Vec<AgentChatRef>,
    #[serde(default)]
    pub active_chat_id: Option<String>,
}

/// The editor tabs replace theirs and keep the agent chats as they were. An entry with nothing
/// left in it is dropped.
fn with_editor_tabs(
    existing: Option<SessionData>,
    tabs: Vec<SessionTab>,
    active_index: Option<usize>,
) -> Option<SessionData> {
    let agent_chats = existing.and_then(|s| s.agent_chats);
    if tabs.is_empty() && active_index.is_none() && agent_chats.is_none() {
        return None;
    }
    Some(SessionData {
        tabs,
        active_index,
        agent_chats,
    })
}

/// The agent chats replace theirs and keep the editor tabs as they were.
fn with_agent_chats(
    existing: Option<SessionData>,
    chats: Vec<AgentChatRef>,
    active_chat_id: Option<String>,
) -> Option<SessionData> {
    let agent_chats = if chats.is_empty() {
        None
    } else {
        Some(AgentChatsSession {
            chats,
            active_chat_id,
        })
    };
    let (tabs, active_index) = existing
        .map(|s| (s.tabs, s.active_index))
        .unwrap_or_default();
    if tabs.is_empty() && active_index.is_none() && agent_chats.is_none() {
        return None;
    }
    Some(SessionData {
        tabs,
        active_index,
        agent_chats,
    })
}

fn sessions_path(app: &tauri::AppHandle) -> Result<PathBuf, AppError> {
    let dir = app
        .path()
        .app_data_dir()
        .map_err(|e| AppError::Io(e.to_string()))?;
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join("sessions.json"))
}

fn load_all_sessions(app: &tauri::AppHandle) -> HashMap<String, SessionData> {
    let path = match sessions_path(app) {
        Ok(p) => p,
        Err(_) => return HashMap::new(),
    };
    if !path.exists() {
        return HashMap::new();
    }
    let data = match std::fs::read_to_string(&path) {
        Ok(d) => d,
        Err(_) => return HashMap::new(),
    };
    serde_json::from_str(&data).unwrap_or_default()
}

fn save_all_sessions(
    app: &tauri::AppHandle,
    sessions: &HashMap<String, SessionData>,
) -> Result<(), AppError> {
    let path = sessions_path(app)?;
    let data = serde_json::to_string_pretty(sessions).map_err(|e| AppError::Io(e.to_string()))?;
    std::fs::write(&path, data)?;
    Ok(())
}

#[tauri::command]
pub async fn save_session(
    workspace_root: String,
    tabs: Vec<SessionTab>,
    active_index: Option<usize>,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    super::blocking(move || {
        let key = workspace_root.trim_end_matches('/').to_string();
        // Hold the cross-window file lock for the full read-modify-write so two
        // windows saving sessions simultaneously don't drop each other's updates.
        let state = app.state::<AppState>();
        let _guard = state.sessions_file_lock.lock();
        let mut sessions = load_all_sessions(&app);

        if let Some(next) = with_editor_tabs(sessions.remove(&key), tabs, active_index) {
            sessions.insert(key, next);
        }

        save_all_sessions(&app, &sessions)
    })
    .await
}

/// Saves the agent pane's open chats beside the editor tabs of the same workspace entry.
#[tauri::command]
pub async fn save_agent_chats(
    workspace_root: String,
    chats: Vec<AgentChatRef>,
    active_chat_id: Option<String>,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    super::blocking(move || {
        let key = workspace_root.trim_end_matches('/').to_string();
        let state = app.state::<AppState>();
        let _guard = state.sessions_file_lock.lock();
        let mut sessions = load_all_sessions(&app);
        if let Some(next) = with_agent_chats(sessions.remove(&key), chats, active_chat_id) {
            sessions.insert(key, next);
        }
        save_all_sessions(&app, &sessions)
    })
    .await
}

pub(crate) fn load_session_impl(
    app: &tauri::AppHandle,
    workspace_root: &str,
) -> Result<Option<SessionData>, AppError> {
    let key = workspace_root.trim_end_matches('/').to_string();
    let sessions = load_all_sessions(app);
    Ok(sessions.get(&key).cloned())
}

#[tauri::command]
pub async fn load_session(
    workspace_root: String,
    app: tauri::AppHandle,
) -> Result<Option<SessionData>, AppError> {
    super::blocking(move || load_session_impl(&app, &workspace_root)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    /// The scope as `tauri.conf.json` declares it, applied to a mock app (the one place the
    /// shipped config meets Tauri's glob rules).
    fn app_with_shipped_asset_scope() -> tauri::App<tauri::test::MockRuntime> {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        let asset = serde_json::from_value(conf["app"]["security"]["assetProtocol"].clone())
            .expect("assetProtocol config");
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().app.security.asset_protocol = asset;
        tauri::test::mock_builder().build(context).unwrap()
    }

    /// A failed scan must end the web's "indexing": the event reaches the window, carries the
    /// workspace identity the web checks, and holds no reason (it may name paths).
    #[test]
    fn a_failed_index_emits_index_failed_with_the_workspace_identity_only() {
        use tauri::Listener;
        let app = app_with_shipped_asset_scope();
        let seen = Arc::new(parking_lot::Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        app.handle().listen_any("index:failed", move |e| {
            sink.lock().push(e.payload().to_string())
        });
        emit_index_failed(app.handle(), "main", "/v/Vault", 7);
        let got = seen.lock().clone();
        assert_eq!(got.len(), 1);
        let v: serde_json::Value = serde_json::from_str(&got[0]).unwrap();
        assert_eq!(
            v,
            serde_json::json!({"workspace": {"root": "/v/Vault", "epoch": 7}})
        );
    }

    /// Pasted chat images live in hidden folders (`.writer/chats/assets`, `<project>/.chats/assets`)
    /// that Tauri's asset scope hides from the vault-wide grant on unix. Only those folders are
    /// granted, never the rest of a dot-folder.
    #[test]
    fn only_the_chat_image_folders_are_served_from_hidden_folders() {
        let app = app_with_shipped_asset_scope();
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo/.chats")).unwrap();
        allow_asset_dir(app.handle(), &root, true);
        let scope = app.asset_protocol_scope();
        let served = |rel: &str| scope.is_allowed(root.join(rel));
        assert!(served("pics/a.png"));
        assert!(
            !served(".writer/chats/assets/x.png"),
            "hidden before the grant"
        );

        allow_chat_assets_in_vault(app.handle(), &root);
        assert!(served(".writer/chats/assets/x.png"));
        assert!(served("Projects/Demo/.chats/assets/x.png"));
        for rel in [
            ".git/config",
            ".env",
            ".obsidian/x.png",
            ".writer/other.json",
            ".writer/chats/other.json",
            "Projects/Demo/.chats/chat.md",
            "Projects/Demo/.hidden/x.png",
        ] {
            assert!(!served(rel), "{rel} must stay hidden");
        }
        let outside = TempDir::new().unwrap();
        assert!(!scope.is_allowed(outside.path().canonicalize().unwrap().join("x.png")));
    }

    /// A project made after the vault opened gets its folder served when its first image is
    /// saved (the save grants the folder it wrote into, before the path reaches the webview).
    #[test]
    fn a_project_created_after_open_gets_its_assets_folder_on_first_save() {
        let app = app_with_shipped_asset_scope();
        let dir = TempDir::new().unwrap();
        let root = dir.path().canonicalize().unwrap();
        allow_asset_dir(app.handle(), &root, true);
        allow_chat_assets_in_vault(app.handle(), &root);
        std::fs::create_dir_all(root.join("New project")).unwrap();
        let scope = app.asset_protocol_scope();
        let img = root.join("New project/.chats/assets/x.png");
        assert!(!scope.is_allowed(&img));
        let saved =
            crate::agent::files::save_bytes(&root, Some("New project"), "x.png", &[1, 2]).unwrap();
        allow_chat_assets_dir(app.handle(), saved.abs_path.parent().unwrap());
        assert!(scope.is_allowed(&img));
        assert!(!scope.is_allowed(root.join("New project/.chats/chat.md")));
    }

    #[test]
    fn agent_chats_and_editor_tabs_do_not_clobber_each_other() {
        let chats = vec![AgentChatRef {
            chat_id: "c1".into(),
            session_id: Some("s1".into()),
        }];
        // chats alone make an entry; an editor save keeps them
        let a = with_agent_chats(None, chats.clone(), Some("c1".into())).unwrap();
        let b = with_editor_tabs(Some(a), vec![], None).unwrap();
        assert_eq!(b.agent_chats.as_ref().unwrap().chats, chats);
        // editor tabs survive a chats save
        let tab: SessionTab =
            serde_json::from_str(r#"{"location":{"kind":"file","path":"/x"}}"#).expect("tab");
        let c = with_editor_tabs(None, vec![tab], Some(0)).unwrap();
        let d = with_agent_chats(Some(c), chats, None).unwrap();
        assert_eq!(d.tabs.len(), 1);
        assert!(d.agent_chats.is_some());
        // nothing left: the entry goes
        let e = with_agent_chats(Some(d), vec![], None).unwrap();
        assert!(e.agent_chats.is_none());
        assert!(with_editor_tabs(with_agent_chats(None, vec![], None), vec![], None).is_none());
        // an older file without the field still parses
        let old: SessionData = serde_json::from_str(r#"{"tabs":[],"active_index":null}"#).unwrap();
        assert!(old.agent_chats.is_none());
    }

    #[test]
    fn session_tab_pinned_defaults_false_and_round_trips() {
        let legacy: SessionTab =
            serde_json::from_str(r#"{"location":{"kind":"launcher"}}"#).unwrap();
        assert!(!legacy.pinned);
        assert!(!serde_json::to_string(&legacy).unwrap().contains("pinned"));
        let pinned: SessionTab =
            serde_json::from_str(r#"{"location":{"kind":"settings"},"pinned":true}"#).unwrap();
        assert!(pinned.pinned);
        assert!(serde_json::to_string(&pinned)
            .unwrap()
            .contains("\"pinned\":true"));
    }

    #[test]
    fn session_tab_opener_is_optional_and_round_trips() {
        let legacy: SessionTab =
            serde_json::from_str(r#"{"location":{"kind":"launcher"}}"#).unwrap();
        assert_eq!(legacy.opener, None);
        assert!(!serde_json::to_string(&legacy).unwrap().contains("opener"));
        let opened: SessionTab =
            serde_json::from_str(r#"{"location":{"kind":"settings"},"opener":2}"#).unwrap();
        assert_eq!(opened.opener, Some(2));
        assert!(serde_json::to_string(&opened)
            .unwrap()
            .contains("\"opener\":2"));
    }

    #[test]
    fn a_malformed_opener_reads_as_none_and_keeps_the_rest() {
        for bad in [
            r#""x""#,
            "-1",
            "1.5",
            "null",
            "{}",
            "[1]",
            "184467440737095516160", // past u64
            "1e300",
        ] {
            let json =
                format!(r#"{{"location":{{"kind":"settings"}},"pinned":true,"opener":{bad}}}"#);
            let tab: SessionTab = serde_json::from_str(&json).unwrap();
            assert_eq!(tab.opener, None, "{bad}");
            assert!(tab.pinned);
        }
    }

    #[test]
    fn canonicalize_rejects_missing_path() {
        let err = canonicalize_workspace_root("/this/path/does/not/exist/ever").unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn canonicalize_rejects_non_directory() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("a-file.md");
        std::fs::write(&file, "x").unwrap();
        let err = canonicalize_workspace_root(file.to_str().unwrap()).unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn canonicalize_round_trips_existing_directory() {
        let dir = TempDir::new().unwrap();
        let raw = dir.path().to_string_lossy().to_string();
        let canonical = canonicalize_workspace_root(&raw).unwrap();
        assert!(canonical.is_absolute());
        assert_eq!(canonical, std::fs::canonicalize(&raw).unwrap());
    }

    #[test]
    fn terminal_launch_specs_cover_defaults_and_explicit_preferences_exactly() {
        let root = Path::new("/workspace with spaces");
        let as_typed = |name: &str| Some(PathBuf::from(name));

        let mac = terminal_launch_specs(LaunchPlatform::MacOs, root, None, None, &as_typed);
        assert_eq!(mac.len(), 1);
        assert_eq!(mac[0].program, "open");
        assert_eq!(mac[0].args, ["-a", "Terminal", "/workspace with spaces"]);
        assert_eq!(mac[0].current_dir, root);
        assert!(!mac[0].new_console);
        assert_eq!(mac[0].execution, TerminalExecution::WaitForSuccess);

        let custom_mac =
            terminal_launch_specs(LaunchPlatform::MacOs, root, Some("iTerm"), None, &as_typed);
        assert_eq!(custom_mac.len(), 1);
        assert_eq!(custom_mac[0].program, "open");
        assert_eq!(
            custom_mac[0].args,
            ["-a", "iTerm", "/workspace with spaces"]
        );
        assert_eq!(custom_mac[0].execution, TerminalExecution::WaitForSuccess);

        let windows = terminal_launch_specs(LaunchPlatform::Windows, root, None, None, &as_typed);
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].program, "cmd.exe");
        assert_eq!(windows[0].args, ["/K"]);
        assert_eq!(windows[0].current_dir, root);
        assert!(windows[0].new_console);
        assert_eq!(windows[0].execution, TerminalExecution::Detached);

        let custom_windows = terminal_launch_specs(
            LaunchPlatform::Windows,
            root,
            Some("C:\\Apps\\wt.exe"),
            None,
            &as_typed,
        );
        assert_eq!(custom_windows.len(), 1);
        assert_eq!(custom_windows[0].program, "C:\\Apps\\wt.exe");
        assert!(custom_windows[0].args.is_empty());
        assert_eq!(custom_windows[0].current_dir, root);
        assert!(custom_windows[0].new_console);
        assert_eq!(custom_windows[0].execution, TerminalExecution::Detached);

        let programs = |specs: &[TerminalLaunchSpec]| {
            specs
                .iter()
                .map(|spec| spec.program.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        let table_order = [
            "ghostty",
            "kitty",
            "wezterm",
            "alacritty",
            "foot",
            "gnome-terminal",
            "kgx",
            "konsole",
            "xfce4-terminal",
        ];

        // `$TERMINAL` first (with its folder flags), then `x-terminal-emulator`, then the table.
        let linux = terminal_launch_specs(
            LaunchPlatform::Linux,
            root,
            None,
            Some(" kitty "),
            &as_typed,
        );
        let mut expected = vec!["kitty", "x-terminal-emulator", "ghostty"];
        expected.extend(
            table_order
                .iter()
                .filter(|p| !["kitty", "ghostty"].contains(p)),
        );
        assert_eq!(programs(&linux), expected);
        assert_eq!(linux[0].args, ["--directory", "/workspace with spaces"]);
        assert!(linux[1].args.is_empty());
        assert_eq!(
            linux[2].args,
            ["--working-directory=/workspace with spaces"]
        );
        assert!(linux.iter().all(|spec| spec.current_dir == root));
        assert!(linux.iter().all(|spec| !spec.new_console));
        assert!(linux
            .iter()
            .all(|spec| spec.execution == TerminalExecution::Detached));

        let linux_without_env =
            terminal_launch_specs(LaunchPlatform::Linux, root, None, None, &as_typed);
        let mut expected = vec!["x-terminal-emulator"];
        expected.extend(table_order);
        assert_eq!(programs(&linux_without_env), expected);

        // An unknown `$TERMINAL` runs as typed, once, ahead of the rest.
        let odd_env = terminal_launch_specs(
            LaunchPlatform::Linux,
            root,
            None,
            Some("my-term"),
            &as_typed,
        );
        assert_eq!(odd_env[0].program, "my-term");
        assert!(odd_env[0].args.is_empty());

        // A table id carries its folder flags on Linux and its app name on macOS.
        let picked = terminal_launch_specs(
            LaunchPlatform::Linux,
            root,
            Some("wezterm"),
            None,
            &as_typed,
        );
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].program, "wezterm");
        assert_eq!(picked[0].args, ["start", "--cwd", "/workspace with spaces"]);
        let iterm =
            terminal_launch_specs(LaunchPlatform::MacOs, root, Some("iterm2"), None, &as_typed);
        assert_eq!(iterm[0].args, ["-a", "iTerm", "/workspace with spaces"]);
        let ghostty = terminal_launch_specs(
            LaunchPlatform::MacOs,
            root,
            Some("ghostty"),
            None,
            &as_typed,
        );
        assert_eq!(ghostty[0].args, ["-a", "Ghostty", "/workspace with spaces"]);

        let opaque = "ghostty --execute 'not a flag'";
        let custom_linux = terminal_launch_specs(
            LaunchPlatform::Linux,
            root,
            Some(opaque),
            Some("other"),
            &as_typed,
        );
        assert_eq!(custom_linux.len(), 1);
        assert_eq!(custom_linux[0].program, opaque);
        assert!(custom_linux[0].args.is_empty());
    }

    #[test]
    fn linux_terminals_launch_by_the_path_detection_found_and_skip_the_missing() {
        let root = Path::new("/notes");
        let only_kitty = |name: &str| (name == "kitty").then(|| PathBuf::from("/opt/bin/kitty"));

        let specs = terminal_launch_specs(LaunchPlatform::Linux, root, None, None, &only_kitty);
        assert_eq!(specs.len(), 1);
        assert_eq!(specs[0].program, "/opt/bin/kitty");
        assert_eq!(specs[0].args, ["--directory", "/notes"]);

        let picked = terminal_launch_specs(
            LaunchPlatform::Linux,
            root,
            Some("kitty"),
            None,
            &only_kitty,
        );
        assert_eq!(picked[0].program, "/opt/bin/kitty");
        let missing =
            terminal_launch_specs(LaunchPlatform::Linux, root, Some("foot"), None, &only_kitty);
        assert!(missing.is_empty());

        // The resolver is not asked on macOS: `open` is always there.
        let mac = terminal_launch_specs(LaunchPlatform::MacOs, root, None, None, &|_| None);
        assert_eq!(mac[0].program, "open");
    }

    #[test]
    fn custom_terminal_errors_identify_the_preference_and_recovery() {
        let error =
            terminal_launch_error(Some("Missing Terminal"), "application could not be found");
        let message = error.to_string();
        assert!(message.contains("Missing Terminal"));
        assert!(message.contains("Default Terminal"));
        assert!(message.contains("Preferences"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_invalid_terminal_app_surfaces_the_open_helper_failure() {
        let dir = TempDir::new().unwrap();
        let preference = "Writer Definitely Missing Terminal 8B112EE0";
        let error = launch_terminal(dir.path(), preference, |command| {
            Ok(command.spawn().map_err(|error| error.to_string()))
        })
        .unwrap_err();
        let message = error.to_string();

        assert!(message.contains(preference));
        assert!(message.contains("Default Terminal"));
        assert!(message.contains("Preferences"));
    }

    #[test]
    fn launch_root_validation_rejects_files_and_missing_paths() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("note.md");
        std::fs::write(&file, "# Note").unwrap();

        assert!(matches!(
            validate_workspace_launch_root(&file).unwrap_err(),
            AppError::NotFound(_)
        ));
        assert!(matches!(
            validate_workspace_launch_root(&dir.path().join("missing")).unwrap_err(),
            AppError::NotFound(_)
        ));
    }

    #[test]
    fn terminal_target_validation_accepts_root_and_nested_directories() {
        let workspace = TempDir::new().unwrap();
        let nested = workspace.path().join("drafts").join("chapter one");
        std::fs::create_dir_all(&nested).unwrap();
        let root = workspace.path().canonicalize().unwrap();

        assert_eq!(validate_terminal_target(&root, None).unwrap(), root);
        assert_eq!(
            validate_terminal_target(&root, Some(&nested)).unwrap(),
            nested.canonicalize().unwrap()
        );
    }

    #[test]
    fn terminal_target_validation_rejects_files_missing_paths_and_siblings() {
        let workspace = TempDir::new().unwrap();
        let sibling = TempDir::new().unwrap();
        let file = workspace.path().join("note.md");
        std::fs::write(&file, "# Note").unwrap();
        let root = workspace.path().canonicalize().unwrap();

        assert!(matches!(
            validate_terminal_target(&root, Some(&file)).unwrap_err(),
            AppError::NotFound(_)
        ));
        assert!(matches!(
            validate_terminal_target(&root, Some(&workspace.path().join("missing"))).unwrap_err(),
            AppError::NotFound(_)
        ));
        assert!(matches!(
            validate_terminal_target(&root, Some(sibling.path())).unwrap_err(),
            AppError::InvalidPath(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_target_validation_accepts_internal_symlinks_and_rejects_external_ones() {
        use std::os::unix::fs::symlink;

        let workspace = TempDir::new().unwrap();
        let nested = workspace.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let internal_link = workspace.path().join("internal-link");
        symlink(&nested, &internal_link).unwrap();

        let outside = TempDir::new().unwrap();
        let external_link = workspace.path().join("external-link");
        symlink(outside.path(), &external_link).unwrap();
        let root = workspace.path().canonicalize().unwrap();

        assert_eq!(
            validate_terminal_target(&root, Some(&internal_link)).unwrap(),
            nested.canonicalize().unwrap()
        );
        assert!(matches!(
            validate_terminal_target(&root, Some(&external_link)).unwrap_err(),
            AppError::InvalidPath(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_target_validation_rejects_a_replaced_workspace_root() {
        use std::os::unix::fs::symlink;

        let parent = TempDir::new().unwrap();
        let root_path = parent.path().join("workspace");
        std::fs::create_dir(&root_path).unwrap();
        let captured_root = root_path.canonicalize().unwrap();
        std::fs::rename(&root_path, parent.path().join("moved-workspace")).unwrap();
        let outside = TempDir::new().unwrap();
        symlink(outside.path(), &root_path).unwrap();

        assert!(matches!(
            validate_terminal_target(&captured_root, None).unwrap_err(),
            AppError::InvalidPath(_)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn terminal_launch_boundary_rejects_delayed_target_and_root_replacement() {
        use std::os::unix::fs::symlink;

        let parent = TempDir::new().unwrap();
        let root_path = parent.path().join("workspace");
        let selected_path = root_path.join("drafts");
        std::fs::create_dir_all(&selected_path).unwrap();
        let root = root_path.canonicalize().unwrap();
        let target = validate_terminal_target(&root, Some(&selected_path)).unwrap();
        let state = WorkspaceState::default();
        let epoch = state.replace_workspace_root(root.clone());

        let outside = TempDir::new().unwrap();
        std::fs::rename(&selected_path, root_path.join("moved-drafts")).unwrap();
        symlink(outside.path(), &selected_path).unwrap();
        assert!(matches!(
            validate_terminal_launch_boundary(&state, &root, epoch, Some(&selected_path), &target,)
                .unwrap_err(),
            AppError::InvalidPath(_)
        ));

        std::fs::remove_file(&selected_path).unwrap();
        let root_target = validate_terminal_target(&root, None).unwrap();
        std::fs::rename(&root_path, parent.path().join("moved-workspace")).unwrap();
        symlink(outside.path(), &root_path).unwrap();
        assert!(matches!(
            validate_terminal_launch_boundary(&state, &root, epoch, None, &root_target)
                .unwrap_err(),
            AppError::InvalidPath(_)
        ));
    }

    #[test]
    fn terminal_launch_snapshot_rejects_workspace_switches_and_epoch_aba() {
        let first = TempDir::new().unwrap();
        let second = TempDir::new().unwrap();
        let first_root = first.path().canonicalize().unwrap();
        let second_root = second.path().canonicalize().unwrap();
        let state = WorkspaceState::default();
        let first_epoch = state.replace_workspace_root(first_root.clone());
        let (snapshotted_root, snapshotted_epoch) = state.workspace_snapshot().unwrap();
        assert_eq!(
            (snapshotted_root, snapshotted_epoch),
            (first_root.clone(), first_epoch)
        );

        validate_terminal_launch_snapshot(&state, &first_root, first_epoch).unwrap();

        state.replace_workspace_root(second_root);
        assert!(matches!(
            validate_terminal_launch_snapshot(&state, &first_root, first_epoch).unwrap_err(),
            AppError::InvalidPath(_)
        ));

        state.replace_workspace_root(first_root.clone());
        assert!(matches!(
            validate_terminal_launch_snapshot(&state, &first_root, first_epoch).unwrap_err(),
            AppError::InvalidPath(_)
        ));
    }

    #[test]
    fn guarded_launch_helpers_reject_stale_callbacks_and_hold_the_workspace_read_guard() {
        let first = TempDir::new().unwrap();
        let second = TempDir::new().unwrap();
        let first_root = first.path().canonicalize().unwrap();
        let state = WorkspaceState::default();
        let epoch = state.replace_workspace_root(first_root.clone());

        let terminal_ran = std::cell::Cell::new(false);
        with_terminal_launch_snapshot(&state, &first_root, epoch, None, &first_root, || {
            terminal_ran.set(true);
            assert!(state.workspace_root.try_write().is_none());
            Ok(())
        })
        .unwrap();
        assert!(terminal_ran.get());

        state.replace_workspace_root(second.path().canonicalize().unwrap());
        terminal_ran.set(false);
        assert!(matches!(
            with_terminal_launch_snapshot(&state, &first_root, epoch, None, &first_root, || {
                terminal_ran.set(true);
                Ok(())
            },)
            .unwrap_err(),
            AppError::InvalidPath(_)
        ));
        assert!(!terminal_ran.get());

        let file_manager_ran = std::cell::Cell::new(false);
        assert!(matches!(
            open_workspace_in_file_manager_for_snapshot(&state, &first_root, epoch, |_| {
                file_manager_ran.set(true);
                Ok(())
            })
            .unwrap_err(),
            AppError::InvalidPath(_)
        ));
        assert!(!file_manager_ran.get());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn canonicalize_resolves_var_alias_on_macos() {
        // macOS exposes `/var` as an alias for `/private/var`. TempDir hands
        // out paths under whichever the system reports — TMPDIR is normally
        // `/var/folders/...` (un-canonical) — so canonicalization must collapse
        // it to `/private/var/folders/...`. This is the exact aliasing class
        // the spec was written to fix; if it ever stops happening, the
        // sidebar regression returns.
        let dir = TempDir::new().unwrap();
        let raw = dir.path().to_string_lossy().to_string();
        if let Some(stripped) = raw.strip_prefix("/private") {
            let aliased = stripped.to_string();
            assert!(std::path::Path::new(&aliased).exists());
            let canonical = canonicalize_workspace_root(&aliased).unwrap();
            assert_eq!(
                canonical.to_string_lossy(),
                raw,
                "aliased input must canonicalize back to the /private/... form"
            );
        }
        // If `raw` doesn't start with `/private`, the test target isn't on
        // an aliased filesystem; fall through silently rather than skip — the
        // round-trip test above still covers the non-aliased case.
    }
}
