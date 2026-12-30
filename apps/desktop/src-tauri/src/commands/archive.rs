//! The window's archive folder setting (`files.archive-folder`) for the commands: one reader of
//! the setting, read at each call so a change applies to the next search. The rule itself is
//! `crate::archive`.

use crate::features::{host_text, TauriHost};
use std::path::Path;
use tauri::{AppHandle, Runtime};

/// The setting as window `label` holds it now (blank or absent: the default folder).
pub fn setting<R: Runtime>(app: &AppHandle<R>, label: &str) -> Option<String> {
    host_text(
        &TauriHost::for_workspace(app),
        label,
        crate::archive::SETTING_FOLDER,
    )
}

/// The folder a search or listing leaves out for window `label` over `root`
/// ([`crate::archive::folder`]); `None` when the setting is refused.
pub fn folder<R: Runtime>(app: &AppHandle<R>, label: &str, root: &Path) -> Option<String> {
    crate::archive::folder(root, setting(app, label).as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigValue, Settings};
    use crate::state::AppState;
    use tauri::test::mock_app;
    use tauri::Manager;

    #[test]
    fn the_window_setting_names_the_folder_and_a_change_applies_to_the_next_read() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let app = mock_app();
        app.manage(AppState::default());
        let handle = app.handle().clone();
        let state = handle.state::<AppState>().get_or_create("main");
        *state.settings.write() = Some(Settings::new(data.path().to_path_buf()).unwrap());
        // unset: the default folder, with no feature involved
        assert_eq!(folder(&handle, "main", &root).as_deref(), Some("Archive"));
        let set = |v: &str| {
            state
                .settings
                .write()
                .as_mut()
                .unwrap()
                .set_global(
                    crate::archive::SETTING_FOLDER,
                    ConfigValue::String(v.into()),
                )
                .unwrap();
        };
        set("Old/Stuff");
        assert_eq!(folder(&handle, "main", &root).as_deref(), Some("Old/Stuff"));
        set("");
        assert_eq!(folder(&handle, "main", &root).as_deref(), Some("Archive"));
        // a refused value archives nothing
        set("../out");
        assert_eq!(folder(&handle, "main", &root), None);
        assert!(setting(&handle, "other-window").is_none());
    }
}
