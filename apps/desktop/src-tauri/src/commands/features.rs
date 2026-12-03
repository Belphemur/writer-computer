//! Failure containment for the webview (SPECs/builtin-plugins-spec.md "Failure containment and
//! recovery"): the recovery report and this session's failures, and "Restart normally" out of
//! safe mode. In-memory reads and one small file write; the logic is in `features/`.

use crate::commands::blocking;
use crate::error::AppError;
use crate::features::{self, secrets, Status};

#[tauri::command]
pub async fn features_status(app: tauri::AppHandle) -> Result<Status, crate::error::AppError> {
    Ok(features::status(&app))
}

/// Leaves safe mode: resets the failed-startup counter, then restarts the app.
#[tauri::command]
pub async fn features_restart_normally(
    app: tauri::AppHandle,
) -> Result<(), crate::error::AppError> {
    let handle = app.clone();
    blocking(move || {
        features::forget_failed_startups(&handle);
        Ok(())
    })
    .await?;
    app.restart()
}

// Feature secrets (`features::secrets`): the scope check (the feature declares the key) is in
// Rust. No command here returns a secret's value or takes one: the webview, where community
// plugins run too, can neither read nor replace a feature's secret. A value is typed in the
// secret-entry window (`feature_secret_entry_open`) and read in Rust (`secrets::secret_with`). A test
// pins that. Arguments are never logged.

/// "Set" or "Replace" on a feature's secret in Settings > Features (and the Git token row): opens
/// the secret-entry window for the declared key. The value is typed there and stored through
/// `features::secrets`, never in the main window.
#[tauri::command]
pub async fn feature_secret_entry_open(
    webview: tauri::Webview,
    app: tauri::AppHandle,
    id: String,
    key: String,
) -> Result<(), AppError> {
    if !secrets::declares(&id, &key) {
        return Err(AppError::Io(format!(
            "EINVAL: feature {id} declares no secret {key}"
        )));
    }
    let opener = webview.label().to_string();
    blocking(move || {
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: Some(key),
                suggested: None,
                purpose: crate::secret_entry::Purpose::Feature { id },
                done: crate::commands::secret_entry::tell_opener(app.clone(), opener.clone()),
                opener,
                prefill: None,
            },
        )
    })
    .await
}

#[tauri::command]
pub async fn feature_secret_delete(
    app: tauri::AppHandle,
    id: String,
    key: String,
) -> Result<(), AppError> {
    blocking(move || secrets::delete_secret(&app, &id, &key)).await
}

/// Which of the feature's declared secrets hold a value (keys only): Settings > Features shows
/// "set" or "not set" from it and never receives a value.
#[tauri::command]
pub async fn feature_secret_keys_set(
    app: tauri::AppHandle,
    id: String,
) -> Result<Vec<String>, AppError> {
    blocking(move || secrets::secret_keys_set(&app, &id)).await
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    /// The webview runs community plugins too, so no `feature_secret_*` command may hand it a
    /// feature's secret or take a value from it: none returns an `Option<String>` (the old
    /// `feature_secret_get`), none takes a `secret`/`value` string (the old `feature_secret_set`),
    /// and the app registers neither.
    #[test]
    fn no_feature_secret_command_returns_a_value_or_takes_one_and_neither_old_one_is_registered() {
        let src = include_str!("features.rs")
            .split("#[cfg(test)]")
            .next()
            .unwrap();
        let mut seen = 0;
        for chunk in src.split("pub async fn feature_secret_").skip(1) {
            seen += 1;
            let sig = &chunk[..chunk.find("{").unwrap()];
            assert!(!sig.contains("Option<String>"), "returns a value: {sig}");
            assert!(
                !sig.contains("secret: String") && !sig.contains("value: String"),
                "takes a value: {sig}"
            );
        }
        // entry_open, delete, keys_set
        assert_eq!(seen, 3);
        let lib = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/lib.rs"))
            .unwrap();
        assert!(!lib.contains("feature_secret_get") && !lib.contains("feature_secret_set"));
        for name in ["entry_open", "delete", "keys_set"] {
            assert!(lib.contains(&format!("commands::features::feature_secret_{name}")));
        }
    }
}
