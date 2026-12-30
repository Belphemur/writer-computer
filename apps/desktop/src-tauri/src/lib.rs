pub mod agent;
mod app_menu;
pub mod app_start;
pub mod archive;
pub mod attachments;
pub mod bases;
pub mod bounded;
pub mod cli;
#[cfg(unix)]
pub mod cli_install;
pub mod close;
pub mod code_files;
#[cfg(test)]
mod code_files_tests;
mod commands;
mod config;
pub mod control;
pub mod device;
pub mod device_tabs;
#[cfg(target_os = "macos")]
mod dock_menu;
pub mod dql;
pub mod dropped;
mod error;
mod features;
pub mod fs_entry;
pub mod git;
mod hash;
pub mod host_env;
mod hotkeys;
pub mod icons;
mod ignore;
pub mod index;
pub mod ipc;
pub mod lint;
pub mod local_time;
pub mod logging;
#[cfg(target_os = "macos")]
mod macos;
pub mod managed_skills;
pub mod markdown_mask;
pub mod md_table;
pub mod note_stamp;
mod open_folder;
pub mod open_target;
#[cfg(test)]
mod path_inventory_tests;
mod plain_text;
pub mod platform;
mod plugin_consent;
mod plugin_env;
mod plugin_home_files;
mod plugin_http;
mod plugin_proc;
mod plugin_secrets;
mod plugin_store;
mod plugins;
pub mod previews;
mod process_run;
pub mod property_types;
pub mod pysandbox;
pub mod relocate;
mod secret_confirm;
mod secret_consumers;
mod secret_entry;
pub mod serve;
pub mod skills_edit;
pub mod skills_run;
pub mod skills_script;
pub mod skills_spec;
pub mod skills_state;
pub mod skills_store;
pub mod spawn_identity;
pub mod spellcheck;
mod state;
mod system_open;
pub mod tasks;
mod telemetry;
pub mod terminals;
#[cfg(all(test, unix))]
mod test_script;
pub mod text_diff;
mod tls;
mod told_once;
pub mod tool_kind;
#[cfg(desktop)]
mod updater;
pub mod url_value;
pub mod vault_events;
pub mod vault_ops;
pub mod version;
mod watcher;
pub mod workspace;
pub mod writer_cli;

use commands::settings::init_window_settings;
use error::AppError;
use open_target::resolve_path;
pub use open_target::PendingOpenPayload;
use state::AppState;
#[cfg(target_os = "macos")]
use std::path::Path;
use std::path::PathBuf;
#[cfg(unix)]
use tauri::menu::MenuItem;
#[cfg(target_os = "macos")]
use tauri::RunEvent;
use tauri::{DragDropEvent, Emitter, Manager, PhysicalPosition, WebviewWindow, WindowEvent};

#[cfg(unix)]
use app_menu::{
    CLI_INSTALL_LABEL as CLI_MENU_INSTALL_LABEL, CLI_UNINSTALL_LABEL as CLI_MENU_UNINSTALL_LABEL,
};

#[cfg(unix)]
struct CliMenuItem(MenuItem<tauri::Wry>);

pub(crate) const MAIN_WINDOW_LABEL: &str = "main";

/// Push an open payload into the target window's pending-open queue and emit
/// the notification so the frontend in that window drains it. Events are
/// routed via `emit_to` so a drop onto window A never triggers window B.
fn queue_open_event<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: &str,
    payload: PendingOpenPayload,
) {
    if let Some(state) = app.state::<AppState>().get(label) {
        state.push_pending_open(payload.clone());
    }
    let _ = app.emit_to(label, "open:from-drop", payload);
}

/// Show a window and bring it forward. `set_focus` alone does nothing for a
/// window the user hid with the last Cmd+W, so every "focus the existing
/// window" path goes through here.
pub(crate) fn reveal_window<R: tauri::Runtime>(window: &WebviewWindow<R>) {
    let _ = window.show();
    let _ = window.set_focus();
}

/// Wire up per-window event handlers: drag-drop routes to the window's own
/// pending-open queue, a close request on the main window hides it instead
/// of destroying it (destroying the last window would quit the app; hiding
/// keeps its state so a Dock click brings it straight back), and the destroy
/// event tears down the window's `WorkspaceState` (which drops the watcher,
/// stopping FSEvents / inotify subscriptions).
fn attach_window_handlers<R: tauri::Runtime>(app: &tauri::AppHandle<R>, window: &WebviewWindow<R>) {
    let label = window.label().to_string();
    let handle = app.clone();
    let this_window = window.clone();
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            match platform::Os::current().close_action(&label) {
                platform::CloseAction::Hide => {
                    log::info!("close: requested, hiding the window");
                    api.prevent_close();
                    let _ = this_window.hide();
                }
                // Off macOS (Writer's X, the desktop's frame, the menu, Ctrl+W): the window's web
                // half saves its dirty files and destroys the window, and Rust destroys it anyway
                // when the web does not answer (`close.rs`).
                platform::CloseAction::AskWeb => {
                    log::info!("close: requested");
                    api.prevent_close();
                    close::ask_web_to_close(&this_window);
                }
                platform::CloseAction::Close => log::info!("close: requested, closing the window"),
            }
        }
        WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
            for path in paths {
                if let Some(payload) = resolve_path(path) {
                    queue_open_event(&handle, &label, payload);
                    break;
                }
            }
        }
        WindowEvent::Destroyed => {
            log::info!("close: window destroyed");
            // The whole ordered teardown leaves the main thread: a feature's close hook that
            // is slow (git's commit, a server's stop) must never freeze the event loop. The
            // exit waits for it (`close::Teardowns::wait`). The `WorkspaceState`'s
            // `RecommendedWatcher` drops on the last `Arc` release, unregistering
            // FSEvents/inotify.
            let app = handle.clone();
            let label = label.clone();
            // the same total deadline as the exit's: this teardown is over by then
            let until = std::time::Instant::now() + close::CLOSE_TOTAL;
            close::teardowns(&handle).begin(&label.clone(), move || {
                // under the window's switch lock: an open, a close or a standalone watch of
                // this window that is still running finishes first, and its hooks are then
                // closed here (never the reverse, which would leave an entry for a dead window)
                let done = app.state::<AppState>().with_switch(&label, |_| {
                    commands::plugins::stop_window_work_with(
                        &app,
                        &label,
                        Some(close::Limit::until(until)),
                    );
                    commands::index::stop_window(&app, &label);
                    commands::ipc::window_gone(&app, &label);
                    commands::logs::window_gone(&label);
                    app.state::<AppState>().remove(&label);
                });
                if done.is_some() {
                    log::info!("close: window state released");
                } else {
                    log::info!("close: window already released");
                }
            });
        }
        _ => {}
    });
}

/// Open a new `WebviewWindow` inside this process for the given workspace.
/// Used by the `open_workspace_in_new_window` IPC and by the
/// single-instance plugin when a second Writer launch arrives with a path.
///
/// If any existing window already hosts `workspace_path`, focus it rather
/// than building a duplicate — the spec states each workspace gets at most
/// one window at a time.
pub(crate) fn open_new_workspace_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    workspace_path: String,
    file: Option<String>,
) -> Result<(), AppError> {
    let raw_workspace = PathBuf::from(&workspace_path);
    if !raw_workspace.exists() || !raw_workspace.is_dir() {
        return Err(AppError::NotFound(workspace_path));
    }

    // Canonicalize before lookup and pending-open queueing so aliased paths
    // (`/var/foo` vs. `/private/var/foo`, symlinked workspaces) don't spawn
    // duplicate windows and the watcher's canonical workspace_root matches
    // the pending-open record.
    let workspace = raw_workspace
        .canonicalize()
        .map_err(|e| AppError::Io(e.to_string()))?;
    let workspace_str = workspace.to_string_lossy().to_string();

    if let Some(existing_label) = app.state::<AppState>().find_by_workspace(&workspace) {
        if let Some(window) = app.get_webview_window(&existing_label) {
            reveal_window(&window);
            queue_open_event(
                app,
                &existing_label,
                PendingOpenPayload {
                    workspace: Some(workspace_str),
                    file,
                },
            );
            return Ok(());
        }
    }

    let label = format!("w-{}", uuid::Uuid::new_v4().simple());
    let state = app.state::<AppState>().get_or_create(&label);
    init_window_settings(app, &state)?;
    state.set_startup_open(PendingOpenPayload {
        workspace: Some(workspace_str),
        file,
    });

    build_secondary_window(app, label)
}

/// Open a new standalone compact window for a single markdown file — no
/// workspace, no indexing. If a standalone window already hosts this file,
/// focus it instead of duplicating.
pub(crate) fn open_standalone_file_window(
    app: &tauri::AppHandle,
    file_path: String,
) -> Result<(), AppError> {
    let raw = PathBuf::from(&file_path);
    if !raw.is_file() {
        return Err(AppError::NotFound(file_path));
    }

    // Canonicalize so lookup, pending-open dedupe, and the watcher's path
    // equality all agree (`/var` vs. `/private/var` aliasing).
    let file = raw
        .canonicalize()
        .map_err(|e| AppError::Io(e.to_string()))?;

    if let Some(existing_label) = app.state::<AppState>().find_by_standalone_file(&file) {
        if let Some(window) = app.get_webview_window(&existing_label) {
            reveal_window(&window);
            return Ok(());
        }
    }

    let label = format!("w-{}", uuid::Uuid::new_v4().simple());
    let state = app.state::<AppState>().get_or_create(&label);
    init_window_settings(app, &state)?;
    state.set_startup_open(PendingOpenPayload {
        workspace: None,
        file: Some(file.to_string_lossy().to_string()),
    });

    build_secondary_window(app, label)
}

/// Build a secondary `WebviewWindow` whose `WorkspaceState` has already been
/// seeded with a startup-open payload. Shared by workspace and standalone
/// window creation.
fn build_secondary_window<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    label: String,
) -> Result<(), AppError> {
    // Clone the main window's config (titlebar overlay, traffic-light
    // position, transparency, hudWindow vibrancy, `visible: false`) so
    // secondary windows look and animate identically. Rewrite the label,
    // strip `center` so subsequent windows aren't stacked directly on top
    // of the previous one.
    let window_config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or_else(|| AppError::Io("no window config in tauri.conf.json".into()));
    let mut window_config = match window_config {
        Ok(c) => c,
        Err(e) => {
            app.state::<AppState>().remove(&label);
            return Err(e);
        }
    };
    window_config.label = label.clone();
    window_config.center = false;

    let window = (|| -> Result<WebviewWindow<R>, AppError> {
        tauri::WebviewWindowBuilder::from_config(app, &window_config)
            .map_err(|e| AppError::Io(e.to_string()))?
            .build()
            .map_err(|e| AppError::Io(e.to_string()))
    })();

    let window = match window {
        Ok(w) => w,
        Err(e) => {
            // Prevent an orphaned `WorkspaceState` from lingering in the
            // registry for a window that never opened (so `Destroyed` never
            // fires). Drops the watcher (none yet) and reclaims memory.
            app.state::<AppState>().remove(&label);
            return Err(e);
        }
    };

    attach_window_handlers(app, &window);
    position_new_window(app, &window);

    Ok(())
}

/// Place a freshly built secondary window at a random on-screen position so
/// multiple open windows don't stack on top of each other — scattering them
/// makes it obvious that more than one window is open. Each window gets a
/// random `(x, y)` inside the target monitor's work area (the screen minus the
/// menu bar / dock), clamped so the whole window stays visible. Runs while the
/// window is still `visible: false`, so there's no visible jump when it's shown.
///
/// Fail-soft: any missing monitor info or platform error leaves the window at
/// its OS-default position — a positioning hiccup must never stop a window from
/// opening.
fn position_new_window<R: tauri::Runtime>(app: &tauri::AppHandle<R>, window: &WebviewWindow<R>) {
    // Prefer the monitor under the cursor (where the user is working), then the
    // window's own monitor, then the primary monitor.
    let monitor = app
        .cursor_position()
        .ok()
        .and_then(|p| app.monitor_from_point(p.x, p.y).ok().flatten())
        .or_else(|| window.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let Ok(win_size) = window.outer_size() else {
        return;
    };

    let area = monitor.work_area();
    // Span of valid top-left positions that keep the whole window inside the
    // work area. `saturating_sub` guards a window larger than the work area
    // (span collapses to 0 → pinned to the work-area origin).
    let span_x = area.size.width.saturating_sub(win_size.width) as f64;
    let span_y = area.size.height.saturating_sub(win_size.height) as f64;

    // Two random fractions in [0, 1] from a fresh v4 UUID's bytes — `uuid` is
    // already a dependency, so no extra crate just for randomness.
    let bytes = uuid::Uuid::new_v4().into_bytes();
    let frac_x = bytes[0] as f64 / u8::MAX as f64;
    let frac_y = bytes[1] as f64 / u8::MAX as f64;

    let x = area.position.x + (span_x * frac_x).round() as i32;
    let y = area.position.y + (span_y * frac_y).round() as i32;

    let _ = window.set_position(PhysicalPosition::new(x, y));
}

/// Build the app menu from the one definition (`app_menu`) and wire its events: the native menu
/// bar on macOS, the popup menu behind the chrome bar's menu button elsewhere (no menu-bar row).
#[cfg(desktop)]
fn install_app_menu(
    app: &tauri::AppHandle,
    app_data_dir: PathBuf,
) -> Result<(), Box<dyn std::error::Error>> {
    let os = platform::Os::current();
    let mut built = app_menu::build(app, os)?;
    let check_item = built
        .items
        .remove(app_menu::UPDATER_CHECK_ID)
        .expect("the menu definition has the updater item");

    match os {
        platform::Os::MacOs => {
            app.set_menu(built.menu.clone())?;
        }
        platform::Os::Linux => {
            app.manage(app_menu::PopupMenu::new(built.menu.clone()));
        }
    }

    let menu_items = updater::UpdaterMenuItems { check: check_item };
    app.manage(updater::UpdaterManager::new(menu_items, app_data_dir));

    // Plugin secrets (`app.secretStorage`) live in the OS credential store (memory in the e2e
    // build); `os_backend` owns that choice.
    app.manage(plugin_secrets::PluginSecrets::new(
        plugin_secrets::os_backend(plugin_secrets::PluginSecrets::service_name(
            &app.config().identifier,
        )),
    ));
    // the native dialog every grant, replace and "Always allow" goes through
    app.manage(commands::confirm::ConfirmPort::native(app.clone()));

    #[cfg(unix)]
    if let Some(cli_item) = built.items.remove(app_menu::CLI_ID) {
        app.manage(CliMenuItem(cli_item));
        refresh_cli_menu(app);
    }

    app.on_menu_event(|app, event| {
        use app_menu::Action;
        let Some(action) = Action::from_id(&event.id().0) else {
            return;
        };
        match action {
            Action::CheckForUpdates => updater::start_check(app.clone(), true),
            Action::OpenPreferences => emit_to_focused_window(app, "menu:open-preferences"),
            #[cfg(unix)]
            Action::ToggleCli => run_cli_toggle(app.clone()),
            #[cfg(not(unix))]
            Action::ToggleCli => {}
            // Ordinary items standing in for predefined ones GTK lacks (see `app_menu`). Quit
            // goes through `exit`, the same path as the macOS quit item; the window ones act on
            // the window the popup was opened on.
            Action::Quit => app_menu::quit(app),
            Action::Minimize => {
                if let Some(w) = menu_window(app) {
                    let _ = w.minimize();
                }
            }
            Action::ToggleFullscreen => {
                if let Some(w) = menu_window(app) {
                    let _ = w.set_fullscreen(!w.is_fullscreen().unwrap_or(false));
                }
            }
            Action::CloseWindow => {
                if let Some(w) = menu_window(app) {
                    let _ = w.close();
                }
            }
        }
    });

    Ok(())
}

/// Send an event to whichever webview window currently has focus, scoped to
/// that window so other windows don't react. The native menu handler runs on
/// the `AppHandle` and isn't tied to a window, so we resolve the target here.
///
/// Fallback order if no window reports focus (focus race, platform error
/// from `is_focused`): the main window if visible, else any visible window.
/// `webview_windows()` returns a `HashMap` whose iteration order is
/// non-deterministic, so the explicit main-window preference matters.
fn focused_window(app: &tauri::AppHandle) -> Option<WebviewWindow> {
    let windows = app.webview_windows();
    windows
        .values()
        .find(|w| w.is_focused().unwrap_or(false))
        .or_else(|| {
            windows
                .get(MAIN_WINDOW_LABEL)
                .filter(|w| w.is_visible().unwrap_or(false))
        })
        .or_else(|| windows.values().find(|w| w.is_visible().unwrap_or(false)))
        .cloned()
}

/// The window a menu action applies to: the one the Linux popup was opened on, else the focused
/// one (the macOS menu bar has no popup).
fn menu_window(app: &tauri::AppHandle) -> Option<WebviewWindow> {
    app.try_state::<app_menu::PopupMenu>()
        .and_then(|p| p.window_label())
        .and_then(|label| app.get_webview_window(&label))
        .or_else(|| focused_window(app))
}

fn emit_to_focused_window(app: &tauri::AppHandle, event: &str) {
    if let Some(window) = focused_window(app) {
        let _ = app.emit_to(window.label(), event, ());
    }
}

#[cfg(unix)]
pub(crate) fn refresh_cli_menu(app: &tauri::AppHandle) {
    let installed = commands::shell_install::cli_status_blocking().is_ok_and(|s| s.installed);
    let label = if installed {
        CLI_MENU_UNINSTALL_LABEL
    } else {
        CLI_MENU_INSTALL_LABEL
    };
    if let Some(item) = app.try_state::<CliMenuItem>() {
        let _ = item.0.set_text(label);
    }
}

#[cfg(unix)]
fn run_cli_toggle(app: tauri::AppHandle) {
    if commands::shell_install::cli_status_blocking().is_ok_and(|s| s.installed) {
        run_cli_uninstall(app);
    } else {
        run_cli_install(app);
    }
}

#[cfg(unix)]
fn run_cli_install(app: tauri::AppHandle) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    tauri::async_runtime::spawn_blocking(
        move || match commands::shell_install::install_cli_blocking() {
            Ok(status) => {
                refresh_cli_menu(&app);
                app.dialog()
                    .message(format!(
                        "The `writer` command is now installed at {}.\n\nRun `writer .` from any terminal to open the current folder.",
                        status.target
                    ))
                    .kind(MessageDialogKind::Info)
                    .title("Writer CLI Installed")
                    .show(|_| {});
            }
            Err(err) => {
                app.dialog()
                    .message(format!("Could not install the writer command.\n\n{err}"))
                    .kind(MessageDialogKind::Error)
                    .title("Writer CLI")
                    .show(|_| {});
            }
        },
    );
}

#[cfg(unix)]
fn run_cli_uninstall(app: tauri::AppHandle) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    tauri::async_runtime::spawn_blocking(move || {
        match commands::shell_install::uninstall_cli_blocking() {
            Ok(status) => {
                refresh_cli_menu(&app);
                app.dialog()
                    .message(format!(
                        "The `writer` command has been removed from {}.",
                        status.target
                    ))
                    .kind(MessageDialogKind::Info)
                    .title("Writer CLI Removed")
                    .show(|_| {});
            }
            Err(err) => {
                app.dialog()
                    .message(format!("Could not remove the writer command.\n\n{err}"))
                    .kind(MessageDialogKind::Error)
                    .title("Writer CLI")
                    .show(|_| {});
            }
        }
    });
}

/// Handle a second Writer launch while one is already running. With
/// `tauri-plugin-single-instance` the OS routes the second process's argv
/// here via the existing process; we translate that into either opening a
/// new window for the argv path or surfacing the existing windows if the
/// user just re-launched the app without an argument.
fn handle_single_instance(app: &tauri::AppHandle, argv: Vec<String>) {
    let path_arg = argv.into_iter().nth(1);
    match path_arg.and_then(|arg| resolve_path(&PathBuf::from(arg))) {
        Some(payload) => {
            let result = match (&payload.workspace, &payload.file) {
                (Some(workspace), file) => {
                    open_new_workspace_window(app, workspace.clone(), file.clone())
                }
                (None, Some(file)) => open_standalone_file_window(app, file.clone()),
                (None, None) => Ok(()),
            };
            if let Err(err) = result {
                log::error!("failed to open new window from single-instance argv: {err:?}");
            }
        }
        None => {
            // Re-launch with no path: bring an existing window forward.
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                reveal_window(&window);
                return;
            }
            // Fallback: focus any known window.
            if let Some(label) = app.state::<AppState>().labels().first() {
                if let Some(window) = app.get_webview_window(label) {
                    reveal_window(&window);
                }
            }
        }
    }
}

/// The one expansion of `generate_context!` (it can expand once per crate): `run` builds the app
/// with it and the mock-runtime tests reuse it, so they see the real build-time ACL.
pub(crate) fn context<R: tauri::Runtime>() -> tauri::Context<R> {
    tauri::generate_context!()
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    logging::init_app();
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
            handle_single_instance(app, argv);
        }))
        // the plugin's own click handler for web links would start the browser with the raw
        // environment (and needs `opener:allow-open-url`): links go through `open_external_url`
        .plugin(
            tauri_plugin_opener::Builder::new()
                .open_js_links_on_click(false)
                .build(),
        )
        .plugin(commands::secret_entry::plugin())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_store::Builder::default().build());

    // Embed a W3C WebDriver server when built with `--features e2e` so the
    // local E2E suite can drive the WKWebView via `tauri-webdriver`. Never
    // enabled in release builds shipped to users.
    #[cfg(feature = "e2e")]
    let builder = builder.plugin(tauri_plugin_webdriver::init());

    builder
        .register_uri_scheme_protocol(plugins::SCHEME, |ctx, request| {
            commands::plugins::handle_scheme(ctx.app_handle(), ctx.webview_label(), &request)
        })
        .manage(AppState::new())
        .manage(close::Teardowns::default())
        .manage(plugin_http::StreamRegistry::default())
        .manage(plugin_proc::ProcManager::default())
        .manage(plugin_env::PluginEnv::default())
        .manage(state::IndexRegistry::default())
        .manage(ipc::bridge::WindowBridge::default())
        // The first finished page load means this launch got far enough to reset the
        // startup-failure counter (`features::recovery`).
        .on_page_load(|webview, payload| {
            match payload.event() {
                tauri::webview::PageLoadEvent::Started => {
                    // a reload forgets the page's feeds without closing them
                    commands::logs::window_gone(webview.label());
                }
                tauri::webview::PageLoadEvent::Finished => {
                    features::mark_ready(webview.app_handle());
                }
            }
        })
        .setup(|app| {
            // first, before anything uses the identifier: the e2e build refuses to run as the
            // release app (its data dir, sockets, telemetry and keychain service)
            #[cfg(feature = "e2e")]
            plugin_secrets::check_e2e_identifier(&app.config().identifier)?;
            // Initialize the main window's per-window state (settings layer,
            // pending-open queue). `get_or_create` lazily builds the
            // `WorkspaceState` for the `"main"` label.
            let main_state = app.state::<AppState>().get_or_create(MAIN_WINDOW_LABEL);
            init_window_settings(app.handle(), &main_state)?;

            // The log level setting is global, so it is readable right after the settings
            // layer exists; `WRITER_LOG` still wins.
            if let Some(settings) = main_state.settings.read().as_ref() {
                logging::apply_level_setting(logging::level_setting(settings).as_deref());
                device::apply_settings(settings);
            }

            // First-party features (SPECs/builtin-plugins-spec.md): add the Tauri plugin of every
            // enabled feature (`setup` hook, then its plugin). Needs the settings layer above. A
            // feature whose setup fails is logged and skipped; the app still starts.
            // Recovery first: what the last run left behind turns a crashed feature's setting off
            // and decides safe mode (a settings write, so before the read lock below).
            let boot = {
                let dir = app
                    .path()
                    .app_data_dir()
                    .expect("failed to get app data dir");
                match main_state.settings.write().as_mut() {
                    Some(settings) => features::boot(&dir, settings),
                    None => features::Boot::none(),
                }
            };
            // Writer's skill bundle lives in the app data folder; `install` writes it once the
            // features have their state, and every later switch rewrites it
            if let Ok(dir) = app.path().app_data_dir() {
                agent::vault_identity::use_data_dir(&dir);
                // the key files an earlier version kept for its chats go (no listing, link-safe)
                if let Err(e) = agent::mcp_wiring::remove_run_dir(&dir) {
                    log::warn!("agent: the old run folder could not be removed: {e}");
                }
                // a crash (or a quit whose close did not get to it) leaves chats' temp folders
                // behind: the ones of an earlier app start go now, this start's stay (ADR
                // 2026-12-17, 1). Core's start, not the agent's: safe mode starts no feature
                // and must clear them too
                {
                    let dir = dir.clone();
                    if let Err(e) = std::thread::Builder::new()
                        .name("chat-temp-sweep".into())
                        .spawn(move || pysandbox::chat_tmp::sweep_earlier_starts(&dir))
                    {
                        log::warn!("chat temp folders: no sweep: {e}");
                    }
                }
                app.manage(features::SkillsBundleHome(dir));
            }
            if let Some(settings) = main_state.settings.read().as_ref() {
                features::install(app.handle(), settings, boot);
            }
            // The CLI-to-app socket (ADR 2026-11-18): after the features, whose IPC commands
            // it serves.
            commands::ipc::start(app.handle());
            // Other devices' open-tabs files changing in a vault (kept for the life of the app).
            app.manage(commands::device_tabs::watch(app.handle()));

            // Telemetry reads its enabled/email values out of the settings
            // layer above, so it must come after `init_window_settings` and
            // before anything that can emit an event.
            {
                let (enabled, email) = main_state
                    .settings
                    .read()
                    .as_ref()
                    .map(telemetry::settings_snapshot)
                    .unwrap_or((false, None));
                telemetry::init(app.handle(), enabled, email);
                telemetry::report_app_opened();
            }

            // On macOS, `open -a Writer /path` delivers the path via
            // RunEvent::Opened, not argv. On Linux/Windows the path
            // arrives through argv (or the single-instance plugin).
            #[cfg(not(target_os = "macos"))]
            {
                let args: Vec<String> = std::env::args().collect();
                if args.len() > 1 {
                    let path = PathBuf::from(&args[1]);
                    if let Some(payload) = resolve_path(&path) {
                        main_state.set_startup_open(payload);
                    }
                }
            }

            #[cfg(desktop)]
            {
                let config_dir = app
                    .path()
                    .app_data_dir()
                    .expect("failed to get app data dir");
                app.handle()
                    .plugin(tauri_plugin_updater::Builder::new().build())?;
                install_app_menu(app.handle(), config_dir)?;
                #[cfg(target_os = "macos")]
                dock_menu::install(app.handle());

                // Kick off the launch check once the window is ready to show
                // any follow-up dialogs on top of a visible app.
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    updater::start_check(handle.clone(), false);
                    updater::spawn_daily_check(handle);
                });
            }

            // Attach drag-drop + close handlers on the main window.
            if let Some(window) = app.get_webview_window(MAIN_WINDOW_LABEL) {
                attach_window_handlers(app.handle(), &window);
            }

            Ok(())
        })
        // The plugin host's commands are gated by the `obsidian-host` feature (switch, failure).
        .invoke_handler(features::obsidian_host::gated(tauri::generate_handler![
            app_menu::app_menu_popup,
            app_menu::quit_app,
            commands::ipc::ipc_ready,
            commands::ipc::ipc_reply,
            commands::logs::log_event,
            commands::logs::log_info,
            commands::logs::open_log_folder,
            commands::logs::recent_log_errors,
            commands::logs::log_tail,
            commands::logs::log_watch,
            commands::logs::log_unwatch,
            commands::features::features_status,
            commands::features::features_restart_normally,
            commands::features::feature_secret_entry_open,
            commands::features::feature_secret_delete,
            commands::features::feature_secret_keys_set,
            commands::fs::read_directory,
            commands::fs::read_recent_files,
            commands::fs::read_file_entries,
            commands::fs::read_file,
            commands::fs::write_file,
            commands::fs::create_file,
            commands::fs::create_directory,
            commands::fs::create_sidebar_entry,
            commands::fs::duplicate_file,
            commands::fs::relocate_entry,
            commands::fs::retitle_note,
            commands::fs::delete_entry,
            commands::fs::file_exists,
            commands::fs::reveal_in_file_manager,
            commands::fs::open_external_url,
            commands::fs::open_file_in_default_app,
            commands::fs::read_document,
            commands::workspace::open_workspace,
            commands::workspace::open_workspace_in_file_manager,
            commands::workspace::close_workspace,
            commands::workspace::open_workspace_in_terminal,
            commands::workspace::open_workspace_in_new_window,
            commands::workspace::restore_workspace,
            commands::workspace::get_recent_workspaces,
            commands::workspace::remove_recent_workspace,
            commands::workspace::take_pending_open,
            commands::workspace::save_session,
            commands::workspace::save_agent_chats,
            commands::workspace::load_session,
            commands::device_tabs::device_tabs_publish,
            commands::device_tabs::device_tabs_list,
            commands::device_tabs::device_tabs_remove_own,
            commands::workspace::open_file_in_standalone_window,
            commands::workspace::watch_standalone_file,
            commands::fonts::list_system_fonts,
            commands::workspace::list_terminals,
            commands::hotkeys::hotkeys_read,
            commands::hotkeys::hotkeys_write,
            commands::hotkeys::hotkeys_read_obsidian,
            commands::recents::record_recent_file,
            commands::recents::remove_recent_file,
            commands::recents::get_recent_files_global,
            commands::index::index_status,
            commands::index::index_query_files,
            commands::index::index_properties,
            commands::index::property_types,
            commands::index::property_type_set,
            commands::index::property_pin_set,
            commands::index::index_get_metadata,
            commands::index::index_search,
            commands::index::search_kinds,
            commands::search::fuzzy_search,
            commands::search::find_file_by_name,
            commands::search::find_files_by_exact_name,
            commands::search::resolve_wiki_link,
            commands::images::save_attachment,
            commands::images::import_attachment_file,
            commands::images::drop_import,
            commands::images::import_attachment_url,
            commands::settings::get_settings,
            commands::settings::get_setting,
            commands::settings::set_setting,
            commands::settings::reset_setting,
            commands::skills::sync_managed_skills,
            commands::skills::list_managed_skill_dirs,
            commands::skills::skills_migration,
            commands::skills::take_skills_notice,
            telemetry::telemetry_should_prompt,
            telemetry::telemetry_mark_prompted,
            telemetry::telemetry_report_declined,
            commands::startup::get_startup_state,
            commands::plugins::plugins_state,
            commands::plugins::plugins_set_trust,
            commands::plugins::plugins_set_enabled,
            commands::plugins::plugin_read_asset,
            commands::plugins::plugin_data_read,
            commands::plugins::plugin_data_write,
            commands::plugins::plugin_secrets_load,
            commands::plugins::plugin_secret_set,
            commands::plugins::plugin_secret_delete,
            commands::plugins::secrets_list_ids,
            commands::plugins::secrets_list_entries,
            commands::plugins::secrets_set_access,
            commands::plugins::secrets_folder_choices,
            commands::plugins::secrets_folder_choice_allow,
            commands::plugins::secrets_folder_choice_forget,
            commands::plugins::secrets_approvals,
            commands::plugins::secrets_revoke_approval,
            commands::plugins::secrets_entry_open,
            commands::plugins::secrets_widen_agent,
            commands::plugins::secrets_delete,
            commands::plugins::plugin_store_list,
            commands::plugins::plugin_store_detail,
            commands::plugins::plugin_store_install,
            commands::plugins::plugin_store_uninstall,
            commands::plugins::plugin_http_request,
            commands::plugins::plugin_http_stream_start,
            commands::plugins::plugin_http_stream_cancel,
            commands::plugins::plugin_proc_spawn,
            commands::plugins::plugin_proc_write,
            commands::plugins::plugin_proc_close_stdin,
            commands::plugins::plugin_proc_kill,
            commands::plugins::plugins_consent_list,
            commands::plugins::plugins_consent_revoke,
            commands::plugins::plugin_which,
            commands::plugins::plugin_resolve_login_path,
            commands::plugins::plugin_os_info,
            commands::plugins::plugin_fs_probe,
            commands::plugins::plugin_home_file_read,
            commands::plugins::plugin_home_file_write,
            commands::plugins::plugin_open_path,
            commands::plugins::plugin_open_url,
            #[cfg(unix)]
            commands::shell_install::cli_status,
            #[cfg(unix)]
            commands::shell_install::install_cli,
            #[cfg(unix)]
            commands::shell_install::uninstall_cli,
        ]))
        .build(context())
        .expect("error while building tauri application")
        .run(|_app, _event| {
            if let tauri::RunEvent::ExitRequested { code, .. } = &_event {
                logging::log_exit("exit-requested", *code);
            }
            if matches!(_event, tauri::RunEvent::Exit) {
                logging::log_exit("exit", None);
                // One deadline for the whole exit: the window teardowns still running (git's
                // save at close), then the exit hooks. Nothing is cut sooner than a feature's
                // own deadline (`close.rs`).
                let until = std::time::Instant::now() + close::CLOSE_TOTAL;
                log::info!("close: waiting for the window teardowns");
                let late = close::teardowns(_app).wait(until);
                log::info!(
                    "close: window teardowns done ({} still running)",
                    late.len()
                );
                let app = _app.clone();
                close::step("child processes", close::step_limit(until), move || {
                    app.state::<plugin_proc::ProcManager>().kill_all();
                });
                let app = _app.clone();
                close::step("cli socket", close::step_limit(until), move || {
                    commands::ipc::stop(&app);
                });
                log::info!("close: feature exit hooks");
                features::exit_until(_app, until);
                log::info!("close: exit done");
                logging::shutdown();
            }
            // Dock click with every window hidden or closed: bring the main
            // window back. It is only ever hidden (never destroyed) by the
            // close-requested handler, so it still holds its workspace.
            #[cfg(target_os = "macos")]
            if let RunEvent::Reopen {
                has_visible_windows: false,
                ..
            } = &_event
            {
                if let Some(window) = _app.get_webview_window(MAIN_WINDOW_LABEL) {
                    reveal_window(&window);
                }
            }

            // On macOS, dragging a folder/file to the dock icon sends file:// URLs
            // via the RunEvent::Opened event. The variant only exists in the
            // macOS build of Tauri, so the handler must be gated behind a cfg.
            #[cfg(target_os = "macos")]
            if let RunEvent::Opened { urls } = &_event {
                for url in urls {
                    if let Ok(path) = url.to_file_path() {
                        if let Some(payload) = resolve_path(&path) {
                            let app_state = _app.state::<AppState>();
                            let existing = match (&payload.workspace, &payload.file) {
                                (Some(workspace), _) => {
                                    app_state.find_by_workspace(Path::new(workspace))
                                }
                                (None, Some(file)) => {
                                    app_state.find_by_standalone_file(Path::new(file))
                                }
                                (None, None) => None,
                            };
                            match existing {
                                Some(label) => {
                                    if payload.workspace.is_some() {
                                        queue_open_event(_app, &label, payload);
                                    } else if let Some(window) = _app.get_webview_window(&label) {
                                        // Standalone window already hosts this
                                        // exact file — just bring it forward.
                                        reveal_window(&window);
                                    }
                                }
                                None => {
                                    let main_state = app_state.get_or_create(MAIN_WINDOW_LABEL);
                                    match main_state.try_set_startup_open(payload) {
                                        Ok(()) => {}
                                        Err(payload) => {
                                            let main_visible = _app
                                                .get_webview_window(MAIN_WINDOW_LABEL)
                                                .is_some_and(|window| {
                                                    window.is_visible().unwrap_or(false)
                                                });

                                            if main_visible {
                                                // Warm start: the app is already
                                                // running with its main window
                                                // visible. Open in a new window so
                                                // the user's current editor state
                                                // is preserved.
                                                let _ = match (&payload.workspace, &payload.file) {
                                                    (Some(workspace), file) => {
                                                        open_new_workspace_window(
                                                            _app,
                                                            workspace.clone(),
                                                            file.clone(),
                                                        )
                                                    }
                                                    (None, Some(file)) => {
                                                        open_standalone_file_window(
                                                            _app,
                                                            file.clone(),
                                                        )
                                                    }
                                                    (None, None) => Ok(()),
                                                };
                                            } else {
                                                // Startup state has already been
                                                // read, but the hidden main window
                                                // is still hydrating. Queue the
                                                // open for the startup drainer
                                                // instead of spawning a duplicate
                                                // empty main-adjacent window.
                                                queue_open_event(_app, MAIN_WINDOW_LABEL, payload);
                                            }
                                        }
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
            }
        });
}
