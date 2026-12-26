use crate::config::{ConfigValue, Settings};
use crate::error::AppError;
use crate::state::{AppState, WorkspaceState};
use serde_json::Value;
use std::sync::Arc;
use tauri::Manager;

/// Look up the calling window's per-window settings and run `f` against them.
fn with_settings<T>(
    app: &tauri::AppHandle,
    label: &str,
    f: impl FnOnce(&Settings) -> T,
) -> Result<T, AppError> {
    let state = app.state::<AppState>().get_or_create(label);
    let guard = state.settings.read();
    match guard.as_ref() {
        Some(s) => Ok(f(s)),
        None => Err(AppError::Io("Settings not initialized".into())),
    }
}

fn with_settings_mut<T>(
    app: &tauri::AppHandle,
    label: &str,
    f: impl FnOnce(&mut Settings) -> T,
) -> Result<T, AppError> {
    let state = app.state::<AppState>().get_or_create(label);
    let mut guard = state.settings.write();
    match guard.as_mut() {
        Some(s) => Ok(f(s)),
        None => Err(AppError::Io("Settings not initialized".into())),
    }
}

/// Run a global-scope mutation under the process-wide settings lock, then push
/// the resulting telemetry state into the running client before the lock is
/// released. Doing it here, for every global write, means two windows cannot
/// interleave "persist A, persist B, apply A" and re-enable telemetry from a
/// stale snapshot, and a hand-edited `telemetry.enabled` picked up by the
/// reload inside `set_global`/`reset_global` reaches the client on the next
/// write to any key instead of at the next launch.
fn with_global_settings_mut<T>(
    app_state: &AppState,
    state: &WorkspaceState,
    f: impl FnOnce(&mut Settings) -> Result<T, AppError>,
) -> Result<T, AppError> {
    let _global_guard = app_state.global_settings_file_lock.lock();
    let mut settings_guard = state.settings.write();
    let settings = settings_guard
        .as_mut()
        .ok_or_else(|| AppError::Io("Settings not initialized".into()))?;
    let result = f(settings)?;
    let (enabled, email) = crate::telemetry::settings_snapshot(settings);
    crate::telemetry::apply_settings(enabled, email);
    crate::logging::apply_level_setting(crate::logging::level_setting(settings).as_deref());
    crate::features::apply_settings(settings);
    crate::device::apply_settings(settings);
    Ok(result)
}

fn init_window_settings_at(
    app_state: &AppState,
    state: &WorkspaceState,
    config_dir: std::path::PathBuf,
) -> Result<(), AppError> {
    let _global_guard = app_state.global_settings_file_lock.lock();
    let settings = Settings::new(config_dir).map_err(|error| AppError::Io(error.to_string()))?;
    crate::features::apply_settings(&settings);
    *state.settings.write() = Some(settings);
    Ok(())
}

fn string_setting(value: Option<ConfigValue>, key: &str) -> Result<String, AppError> {
    let value = value.ok_or_else(|| AppError::Io(format!("Missing setting: {key}")))?;
    value
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| AppError::Io(format!("Setting {key} must be a string")))
}

pub(crate) fn get_global_string_setting(
    app: &tauri::AppHandle,
    label: &str,
    key: &str,
) -> Result<String, AppError> {
    let value = with_settings(app, label, |settings| {
        settings.get_global_or_default(key).cloned()
    })?;
    string_setting(value, key)
}

/// A string setting as this window sees it: defaults, global and the workspace override merged.
pub(crate) fn get_merged_string_setting(
    app: &tauri::AppHandle,
    label: &str,
    key: &str,
) -> Result<String, AppError> {
    let value = with_settings(app, label, |settings| settings.get(key).cloned())?;
    string_setting(value, key)
}

/// Initialize a window's Settings layer. Called from the window setup path
/// (main window in `setup`, secondary windows in `open_workspace_in_new_window`
/// and the single-instance handler) so every window has its own merged view
/// of defaults + global + workspace settings.
pub fn init_window_settings<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &Arc<WorkspaceState>,
) -> Result<(), AppError> {
    let config_dir = app
        .path()
        .app_data_dir()
        .expect("failed to get app data dir");
    init_window_settings_at(app.state::<AppState>().inner(), state, config_dir)
}

pub fn config_value_to_json(v: &ConfigValue) -> Value {
    match v {
        ConfigValue::Bool(b) => Value::Bool(*b),
        ConfigValue::Number(n) => serde_json::Number::from_f64(*n)
            .map(Value::Number)
            .unwrap_or(Value::Null),
        ConfigValue::String(s) => Value::String(s.clone()),
        ConfigValue::List(items) => {
            Value::Array(items.iter().map(|s| Value::String(s.clone())).collect())
        }
    }
}

fn json_to_config_value(v: &Value) -> Option<ConfigValue> {
    match v {
        Value::Bool(b) => Some(ConfigValue::Bool(*b)),
        Value::Number(n) => n.as_f64().map(ConfigValue::Number),
        Value::String(s) => Some(ConfigValue::String(s.clone())),
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect();
            Some(ConfigValue::List(items))
        }
        _ => None,
    }
}

#[tauri::command]
pub async fn get_settings(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Value, AppError> {
    with_settings(&app, webview.label(), |settings| {
        let merged = settings.merged();
        let mut obj = serde_json::Map::new();
        for (k, v) in &merged {
            obj.insert(k.clone(), config_value_to_json(v));
        }
        Value::Object(obj)
    })
}

#[tauri::command]
pub async fn get_setting(
    key: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Value, AppError> {
    with_settings(&app, webview.label(), |settings| {
        settings
            .get(&key)
            .map(config_value_to_json)
            .unwrap_or(Value::Null)
    })
}

/// The part of a global write's reaction every runtime shares: every open window's global layer
/// reloads the shared file, then a feature's switch starts or stops it now.
fn finish_global_write<R: tauri::Runtime>(app: &tauri::AppHandle<R>, key: &str) {
    app.state::<AppState>().reload_global_settings();
    crate::features::settings_written(app, key);
}

/// What a written or reset global key sets going, with no settings lock held: every open window's
/// global layer reloads the shared file, then a feature's switch starts or stops it now and the
/// vault install of Writer's skills syncs or cleans every open vault.
fn after_global_write(app: &tauri::AppHandle, key: &str) {
    finish_global_write(app, key);
    if key == crate::managed_skills::SETTING_KEY {
        crate::commands::skills::install_setting_written(app);
    }
}

#[tauri::command]
pub async fn set_setting(
    key: String,
    value: Value,
    scope: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Value, AppError> {
    // Persisting writes the config file while holding the settings locks.
    let label = webview.label().to_string();
    super::blocking(move || set_setting_blocking(&key, &value, &scope, &label, &app)).await
}

fn set_setting_blocking(
    key: &str,
    value: &Value,
    scope: &str,
    label: &str,
    app: &tauri::AppHandle,
) -> Result<Value, AppError> {
    let config_value =
        json_to_config_value(value).ok_or_else(|| AppError::Io("Invalid value type".into()))?;

    let state = app.state::<AppState>().get_or_create(label);
    let persist = |settings: &mut Settings| {
        let result = match scope {
            "workspace" => settings.set_workspace(key, config_value),
            _ => settings.set_global(key, config_value),
        };
        result.map_err(|e| AppError::Io(e.to_string()))?;
        let value = match scope {
            "workspace" => settings.get(key),
            _ => settings.get_global_or_default(key),
        };
        value
            .cloned()
            .ok_or_else(|| AppError::Io(format!("Missing setting after write: {key}")))
    };
    let persisted = if scope == "workspace" {
        with_settings_mut(app, label, persist)??
    } else {
        with_global_settings_mut(app.state::<AppState>().inner(), &state, persist)?
    };
    if scope != "workspace" {
        after_global_write(app, key);
    } else if key == crate::note_stamp::SETTING_KEY {
        super::index::stamp_switch_changed(app, label);
    }
    Ok(config_value_to_json(&persisted))
}

#[tauri::command]
pub async fn reset_setting(
    key: String,
    scope: String,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    super::blocking(move || reset_setting_blocking(&key, &scope, &label, &app)).await
}

fn reset_setting_blocking(
    key: &str,
    scope: &str,
    label: &str,
    app: &tauri::AppHandle,
) -> Result<(), AppError> {
    let state = app.state::<AppState>().get_or_create(label);
    let reset = |settings: &mut Settings| {
        let result = match scope {
            "workspace" => settings.reset_workspace(key),
            _ => settings.reset_global(key),
        };
        result.map_err(|e| AppError::Io(e.to_string()))
    };
    if scope == "workspace" {
        with_settings_mut(app, label, reset)??;
        if key == crate::note_stamp::SETTING_KEY {
            super::index::stamp_switch_changed(app, label);
        }
        Ok(())
    } else {
        with_global_settings_mut(app.state::<AppState>().inner(), &state, reset)?;
        after_global_write(app, key);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn global_mutation_and_window_initialization_share_one_process_lock() {
        let config_dir = tempfile::tempdir().unwrap();
        let app_state = Arc::new(AppState::new());
        let writer_state = Arc::new(WorkspaceState::default());
        *writer_state.settings.write() =
            Some(Settings::new(config_dir.path().to_path_buf()).unwrap());
        let initializing_state = Arc::new(WorkspaceState::default());

        let (writer_entered_tx, writer_entered_rx) = mpsc::channel();
        let (release_writer_tx, release_writer_rx) = mpsc::channel();
        let writer_app_state = app_state.clone();
        let writer_window_state = writer_state.clone();
        let writer = std::thread::spawn(move || {
            // applying settings publishes the code-files policy: keep it off the process-wide one
            let _policy =
                crate::code_files::test_policy_guard(crate::code_files::Policy::default());
            with_global_settings_mut(&writer_app_state, &writer_window_state, |settings| {
                writer_entered_tx.send(()).unwrap();
                release_writer_rx.recv().unwrap();
                settings
                    .set_global(
                        "workspace.default-terminal",
                        ConfigValue::String("Ghostty".into()),
                    )
                    .map_err(|error| AppError::Io(error.to_string()))
            })
            .unwrap();
        });
        writer_entered_rx.recv().unwrap();

        let (initialized_tx, initialized_rx) = mpsc::channel();
        let init_app_state = app_state.clone();
        let init_window_state = initializing_state.clone();
        let init_config_dir = config_dir.path().to_path_buf();
        let initializer = std::thread::spawn(move || {
            // applying settings publishes the code-files policy: keep it off the process-wide one
            let _policy =
                crate::code_files::test_policy_guard(crate::code_files::Policy::default());
            init_window_settings_at(&init_app_state, &init_window_state, init_config_dir).unwrap();
            initialized_tx.send(()).unwrap();
        });

        assert!(initialized_rx
            .recv_timeout(Duration::from_millis(50))
            .is_err());
        assert!(initializing_state.settings.read().is_none());

        release_writer_tx.send(()).unwrap();
        writer.join().unwrap();
        initialized_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        initializer.join().unwrap();

        let initialized = initializing_state.settings.read();
        assert_eq!(
            initialized
                .as_ref()
                .unwrap()
                .get("workspace.default-terminal"),
            Some(&ConfigValue::String("Ghostty".into()))
        );
    }

    /// A global write from a secondary window is live in `main`'s settings layer right away,
    /// not on the next load: the global write path reloads every open window's layer before the
    /// feature switch reaction reads `main`.
    #[test]
    fn a_global_write_from_a_secondary_window_is_seen_by_main_and_its_feature_switch() {
        use crate::features::{Boot, Feature, Features, HostKind};
        struct Switched;
        impl Feature for Switched {
            fn manifest_source(&self) -> &'static str {
                r#"{"id":"settings-switched","name":"Switched","enabledByDefault":false}"#
            }
        }
        static SWITCHED: Switched = Switched;
        let _policy = crate::code_files::test_policy_guard(crate::code_files::Policy::default());
        let config_dir = tempfile::tempdir().unwrap();
        let app = tauri::test::mock_app();
        app.manage(AppState::new());
        let features = Arc::new(Features::new(
            Boot::none(),
            vec![&SWITCHED],
            HostKind::Desktop,
        ));
        app.manage(Arc::clone(&features));
        let state = app.state::<AppState>();
        for label in ["main", "w-1"] {
            let window = state.get_or_create(label);
            *window.settings.write() =
                Some(Settings::new(config_dir.path().to_path_buf()).unwrap());
        }
        let w1 = state.get_or_create("w-1");
        let key = "features.settings-switched.enabled";
        with_global_settings_mut(state.inner(), &w1, |settings| {
            settings
                .set_global(key, ConfigValue::Bool(true))
                .map_err(|e| AppError::Io(e.to_string()))
        })
        .unwrap();
        assert!(!crate::features::is_started(
            app.handle(),
            "settings-switched"
        ));
        finish_global_write(app.handle(), key);
        let main = state.get_or_create("main");
        let enabled = main
            .settings
            .read()
            .as_ref()
            .unwrap()
            .get_global_or_default(key)
            .and_then(|v| v.as_bool());
        assert_eq!(enabled, Some(true), "main's global layer is fresh");
        assert!(crate::features::is_started(
            app.handle(),
            "settings-switched"
        ));
    }
}
