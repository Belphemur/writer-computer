//! The one Tauri command of the feature: "New drawing". The rest of its Rust half is the CLI's and the
//! socket's.

use super::excalidraw_md::{self as md, Format};
use crate::commands::vault_edit::create_new_file;
use crate::error::AppError;
use tauri::Runtime;

/// What a new drawing is called.
const NEW: (&str, &str) = ("Drawing", md::PLAIN_SUFFIX);

/// "New drawing": an empty native drawing named `Drawing` (`Drawing 2`, `Drawing 3`… while one is
/// there) in `folder` (vault-relative, empty for the vault itself). The answer is its
/// vault-relative path.
#[tauri::command]
pub async fn drawing_new<R: Runtime>(
    folder: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    let text = md::new_drawing_text(Format::Plain, &md::empty_scene());
    create_new_file(folder, NEW, text, webview, app).await
}
