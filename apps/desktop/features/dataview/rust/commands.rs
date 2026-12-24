//! Tauri wrappers for Dataview. The language lives in the Tauri-free `crate::dql` (parser and
//! lowering onto the Bases engine); a block runs through the Bases feature's `base_query_text`
//! with the text `dql_lower` returns, so this file only lowers a query for the web side and
//! writes "Convert to Base". Nothing here runs JavaScript or reads note contents beyond the
//! query text the caller passes.

use crate::commands::blocking;
use crate::commands::index::{ensure_ready, window_index};
use crate::dql;
use crate::error::AppError;
use crate::vault_ops::{self, Confined, VaultOpError};
use serde::Serialize;
use std::path::Path;
use tauri::Runtime;

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DqlLine {
    pub message: String,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DqlUnmapped {
    pub clause: String,
    pub reason: String,
    pub line: u32,
    pub col: u32,
}

/// What the block renderer needs of a query. Exactly one of `error` and `live_text` is set.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DqlLowered {
    /// `table | list | task | calendar`.
    pub kind: Option<String>,
    /// `.base` text that runs the query live (the DQL dialect on): what the embedded base
    /// queries.
    pub live_text: Option<String>,
    /// Whether the query has an equivalent plain `.base` ("Convert to Base").
    pub convertible: bool,
    /// The clauses with no Bases form, when `convertible` is false.
    pub unmapped: Vec<DqlUnmapped>,
    /// A query that does not parse or cannot be lowered, with its position.
    pub error: Option<DqlLine>,
}

pub(crate) fn lower_text(text: &str) -> DqlLowered {
    match dql::lower(text) {
        Ok(l) => DqlLowered {
            kind: serde_json::to_value(l.kind)
                .ok()
                .and_then(|v| v.as_str().map(str::to_string)),
            live_text: Some(l.live_text()),
            convertible: l.unmapped.is_empty(),
            unmapped: l
                .unmapped
                .iter()
                .map(|u| DqlUnmapped {
                    clause: u.clause.clone(),
                    reason: u.reason.clone(),
                    line: u.line as u32,
                    col: u.col as u32,
                })
                .collect(),
            error: None,
        },
        Err(e) => DqlLowered {
            kind: None,
            live_text: None,
            convertible: false,
            unmapped: Vec::new(),
            error: Some(DqlLine {
                message: e.message,
                line: e.line as u32,
                col: e.col as u32,
            }),
        },
    }
}

/// Lower DQL text for the block renderer. Pure: no index, no path, no I/O.
#[tauri::command]
pub async fn dql_lower(text: String) -> Result<DqlLowered, AppError> {
    Ok(lower_text(&text))
}

/// "Convert to Base": write the query as a plain `.base` next to `note_path` (`Dataview query.base`,
/// numbered when taken) and return its vault-relative path. A query with a clause that has no
/// Bases form is refused, naming the first such clause; the note is not touched (the block is
/// replaced by `![[...]]` in the editor, on the user's confirm).
#[tauri::command]
pub async fn dql_convert<R: Runtime>(
    text: String,
    note_path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<String, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        ensure_ready(&index)?;
        let lowered = dql::lower(&text).map_err(|e| AppError::Refused(e.to_string()))?;
        let base = lowered.base_text().map_err(|u| {
            AppError::Refused(format!(
                "Cannot convert: {} has no Bases form ({})",
                u[0].clause, u[0].reason
            ))
        })?;
        let made = create_base(index.root(), &note_path, &base).map_err(op_err)?;
        // the embed `![[...]]` resolves at once; a failed refresh is the watcher's to repair
        let _ = index.index_paths_blocking(vec![made.abs]);
        Ok(made.rel)
    })
    .await
}

/// The converted query as a new file beside its note, never over another.
fn create_base(root: &Path, note_path: &str, base: &str) -> Result<Confined, VaultOpError> {
    let note = vault_ops::confine_markdown(root, note_path)?;
    let folder = note.rel.rsplit_once('/').map_or("", |(folder, _)| folder);
    vault_ops::create_numbered(root, folder, "Dataview query", ".base", base.as_bytes())
}

fn op_err(e: VaultOpError) -> AppError {
    match e {
        VaultOpError::NotFound(m) => AppError::NotFound(m),
        VaultOpError::Invalid(m) => AppError::InvalidPath(m),
        other => AppError::Io(other.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_good_query_is_live_text_and_a_bad_one_an_error_with_a_position() {
        let ok = lower_text("TABLE status FROM \"x\"");
        assert!(ok.error.is_none());
        assert!(ok.live_text.as_deref().unwrap().contains("dialect: dql"));
        assert_eq!(ok.kind.as_deref(), Some("table"));
        assert!(ok.convertible);
        let bad = lower_text("TABLE\nFROM\n");
        let e = bad.error.unwrap();
        assert_eq!((e.line, e.col), (3, 1));
        assert!(bad.live_text.is_none());
    }

    #[test]
    fn a_grouped_query_runs_live_but_names_why_it_cannot_convert() {
        let l = lower_text("TABLE x GROUP BY y");
        assert!(l.live_text.is_some());
        assert!(!l.convertible);
        assert_eq!(l.unmapped[0].clause, "GROUP BY");
    }

    #[test]
    fn a_converted_query_is_a_new_base_beside_its_note_and_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("Notes")).unwrap();
        std::fs::write(root.join("Notes/Plan.md"), "").unwrap();
        std::fs::write(root.join("Top.md"), "").unwrap();
        let convert = |note: &str| create_base(&root, note, "views: []\n").unwrap();
        let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
        assert_eq!(convert("Top.md").rel, "Dataview query.base");
        // another program makes the file between the look and the write
        let made = crate::cli::testkit::while_another_program_saves(
            root.join("Notes/Dataview query.base"),
            "theirs",
            || convert(root.join("Notes/Plan.md").to_str().unwrap()),
        );
        assert_eq!(read("Notes/Dataview query.base"), "theirs");
        assert_eq!(made.rel, "Notes/Dataview query 2.base");
        assert_eq!(made.abs, root.join(&made.rel));
        assert_eq!(read(&made.rel), "views: []\n");
        #[cfg(unix)]
        {
            // a link to nothing holds its name
            let link = root.join("Dataview query 2.base");
            std::os::unix::fs::symlink(root.join("gone.base"), link).unwrap();
            assert_eq!(convert("Top.md").rel, "Dataview query 3.base");
            assert!(!root.join("gone.base").exists());
        }
    }
}
