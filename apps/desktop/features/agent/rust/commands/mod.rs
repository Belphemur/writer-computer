//! The agent's Tauri commands, one file per concern; all thin glue that resolves the calling
//! window and its vault and calls the Tauri-free `crate::agent` core.
pub mod chats;
pub mod mcp;
pub mod memory;
pub mod projects;
pub mod session;
pub mod skills;

use crate::agent::session::Rejected;
use crate::error::AppError;
use crate::state::AppState;
use std::path::PathBuf;
use tauri::{Manager, Runtime};

/// The calling window's canonical workspace root: the one authorization every agent command
/// uses, like the core fs commands. The agent feature being enabled is its approval; it does not
/// depend on the Obsidian community-plugin vault trust (ADR 2026-11-17).
pub(super) fn root_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
) -> Result<PathBuf, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, _) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    root.canonicalize().map_err(|e| AppError::Io(e.to_string()))
}

/// A refusal of the session is a sentence for the person (a card's answer that could not be
/// saved, a chat that is gone, an unknown backend), shown as it is: not a path, so no "Invalid
/// path:" in front. The one mapping of `Rejected` for every agent command.
impl From<Rejected> for AppError {
    fn from(r: Rejected) -> Self {
        AppError::Refused(r.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rejection_is_shown_as_its_own_sentence() {
        let e = AppError::from(Rejected("Too many saved shell rules".into()));
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            "\"Too many saved shell rules\""
        );
    }
}
