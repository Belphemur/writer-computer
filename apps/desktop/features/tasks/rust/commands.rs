//! Tauri wrappers for the tasks feature. The logic is Tauri-free (`crate::tasks`); this file owns
//! the per-window plumbing: the window's settings and vault root, `commands::blocking`, and for
//! every write the shared `commands::vault_edit` path (confine, mark our own write, reindex,
//! tell the sidebar).
//!
//! The web passes `today` as `YYYY-MM-DD` (its local day): Rust never guesses the user's time
//! zone from the webview.

use crate::commands::blocking;
use crate::commands::index::window_index;
use crate::commands::vault_edit::{create_vault_file, edit_vault_file};
use crate::error::AppError;
use crate::state::WorkspaceState;
use crate::tasks::block::{self, Unmapped};
use crate::tasks::date::Day;
use crate::tasks::edit::{self, parse_field, FieldValue, StatusChange};
use crate::tasks::grammar::{parse_task, Field};
use crate::tasks::ops::{self, Change};
use crate::tasks::page::{Section, SECTIONS};
use crate::tasks::settings::{shown_statuses, Overrides, TaskSettings};
use crate::vault_ops::{self, Confined, VaultOpError};
use serde::{Deserialize, Serialize};
use std::path::Path;
use tauri::Runtime;

fn invalid(m: impl Into<String>) -> AppError {
    AppError::InvalidPath(m.into())
}

fn parse_today(today: &str) -> Result<Day, AppError> {
    Day::parse(today).ok_or_else(|| invalid("today is not a date (YYYY-MM-DD)"))
}

fn field_of(name: &str) -> Result<Field, AppError> {
    parse_field(name).ok_or_else(|| invalid(format!("unknown task field \"{name}\"")))
}

/// The window's `tasks.*` settings; the vault's own files are layered on in `load`.
fn overrides(state: &WorkspaceState) -> Overrides {
    let guard = state.settings.read();
    let Some(s) = guard.as_ref() else {
        return Overrides::default();
    };
    Overrides::from_lookup(
        |k| s.get(k).and_then(|v| v.as_str()).map(str::to_string),
        |k| s.get(k).and_then(|v| v.as_bool()),
    )
}

/// The settings an editor line is changed with.
fn load(root: &Path, o: &Overrides) -> Result<TaskSettings, AppError> {
    TaskSettings::load(root, o).map_err(|e| invalid(e.to_string()))
}

/// A task on a field edit: `value` null clears the field.
#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FieldInput {
    pub field: String,
    pub value: Option<String>,
}

/// Toggle (to the next status of the cycle) or complete the task on `line` (1-based) of `path`.
/// `expect` is the description the caller listed: a changed line is refused, not guessed.
/// A recurring task writes its next occurrence (`Change.lines` has both lines).
#[tauri::command]
pub async fn task_toggle<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    path: String,
    line: u32,
    expect: Option<String>,
    today: String,
) -> Result<Change, AppError> {
    let today = parse_today(&today)?;
    let (state, _) = window_index(&app, &webview)?;
    let o = overrides(&state);
    edit_vault_file(path, true, webview, app, move |root, c| {
        let s = TaskSettings::load(root, &o)?;
        let change = ops::change_status(
            root,
            &c.rel,
            line as usize,
            expect.as_deref(),
            StatusChange::Toggle,
            &s,
            today,
        )?;
        Ok((true, change))
    })
    .await
}

/// Set or clear one field of the task on `line` of `path`.
#[tauri::command]
pub async fn task_set_field<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    path: String,
    line: u32,
    expect: Option<String>,
    edit: FieldInput,
) -> Result<Change, AppError> {
    let field = field_of(&edit.field)?;
    let value = edit.value.map_or(FieldValue::Clear, FieldValue::Set);
    let (state, _) = window_index(&app, &webview)?;
    let o = overrides(&state);
    edit_vault_file(path, true, webview, app, move |root, c| {
        let s = TaskSettings::load(root, &o)?;
        let change = ops::set_field(
            root,
            &c.rel,
            line as usize,
            expect.as_deref(),
            field,
            &value,
            &s,
        )?;
        Ok((true, change))
    })
    .await
}

/// Append a task to `path` (the `tasks.inbox` note when absent), creating the note on first use.
#[tauri::command]
pub async fn task_add<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    text: String,
    fields: Vec<FieldInput>,
    path: Option<String>,
) -> Result<Change, AppError> {
    let mut parsed: Vec<(Field, String)> = Vec::new();
    for f in fields {
        if let Some(v) = f.value {
            parsed.push((field_of(&f.field)?, v));
        }
    }
    let (state, _) = window_index(&app, &webview)?;
    let o = overrides(&state);
    let target = path.unwrap_or_else(|| o.inbox.clone());
    edit_vault_file(target, true, webview, app, move |root, c| {
        let s = TaskSettings::load(root, &o)?;
        let change = ops::add(root, &c.rel, &text, &parsed, &s)?;
        Ok((true, change))
    })
    .await
}

/// What the editor needs to know about a task line.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LineInfo {
    pub symbol: String,
    /// `todo`, `in_progress`, `done`, `cancelled` or `non_task`.
    pub kind: String,
    pub description: String,
    pub due: Option<String>,
    pub scheduled: Option<String>,
    pub start: Option<String>,
    pub priority: Option<String>,
    pub recurrence: Option<String>,
}

/// The parsed state of a task line, or null when the line is not a task. Pure: nothing is read
/// from a file, so an unsaved editor line answers the same as a saved one.
#[tauri::command]
pub async fn task_line_info<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    line: String,
) -> Result<Option<LineInfo>, AppError> {
    let (_, index) = window_index(&app, &webview)?;
    let root = index.root().to_path_buf();
    blocking(move || {
        let Some(p) = parse_task(&line) else {
            return Ok(None);
        };
        let statuses = shown_statuses(&root);
        let day = |d: Option<Day>| d.map(|d| d.to_string());
        Ok(Some(LineInfo {
            symbol: p.status.to_string(),
            kind: statuses.kind_of(p.status).as_str().to_string(),
            description: p.fields.description.clone(),
            due: day(p.fields.due),
            scheduled: day(p.fields.scheduled),
            start: day(p.fields.start),
            priority: p.fields.priority.map(|p| p.name().to_string()),
            recurrence: p.fields.recurrence.clone(),
        }))
    })
    .await
}

/// The lines a toggle of one editor line leaves: one, two for a recurring task (the next
/// occurrence is above or below, per setting), none for `on completion: delete`.
#[tauri::command]
pub async fn task_line_toggle<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    line: String,
    today: String,
) -> Result<Vec<String>, AppError> {
    let today = parse_today(&today)?;
    let (state, index) = window_index(&app, &webview)?;
    let o = overrides(&state);
    let root = index.root().to_path_buf();
    blocking(move || {
        edit::toggle_line(&line, 1, &load(&root, &o)?, today).map_err(|e| invalid(e.to_string()))
    })
    .await
}

/// One editor line with a field set or cleared (value null).
#[tauri::command]
pub async fn task_line_set<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    line: String,
    edit: FieldInput,
) -> Result<String, AppError> {
    let field = field_of(&edit.field)?;
    let value = edit.value.map_or(FieldValue::Clear, FieldValue::Set);
    let (state, index) = window_index(&app, &webview)?;
    let o = overrides(&state);
    let root = index.root().to_path_buf();
    blocking(move || {
        edit::set_field_line(&line, 1, field, &value, &load(&root, &o)?)
            .map_err(|e| invalid(e.to_string()))
    })
    .await
}

/// The built-in sections of the Tasks page (each a `rows: tasks` base).
#[tauri::command]
pub async fn tasks_sections() -> Result<Vec<Section>, AppError> {
    Ok(SECTIONS.to_vec())
}

/// What lowering a ```` ```tasks ```` block gave.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Converted {
    /// The base text when every instruction mapped.
    pub base: Option<String>,
    /// Instructions that could not be expressed, by line.
    pub unmapped: Vec<Unmapped>,
    /// Vault-relative path of the base written (only with `write`).
    pub written: Option<String>,
    /// The `![[Name.base]]` to put where the block was (only with `write`).
    pub embed: Option<String>,
}

/// The converted block as a new file beside its note (`<note> tasks.base`, numbered when taken),
/// never over another.
fn create_base(root: &Path, note_path: &str, base: &str) -> Result<Confined, VaultOpError> {
    let note = vault_ops::confine_markdown(root, note_path)?;
    let stem = Path::new(&note.rel)
        .file_stem()
        .and_then(|s| s.to_str())
        .ok_or_else(|| VaultOpError::Invalid("the note has no name".into()))?;
    vault_ops::create_beside(
        root,
        &note,
        &format!("{stem} tasks"),
        ".base",
        base.as_bytes(),
    )
}

/// Lower a ```` ```tasks ```` block to a base. Without `write` this is a dry run (the base text
/// or the unmapped instructions); with it, and only when everything mapped, the base is written
/// next to `path` and the embed to put in the note is returned. The note itself is the
/// editor's to change.
#[tauri::command]
pub async fn tasks_convert_block<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    path: String,
    source: String,
    write: bool,
) -> Result<Converted, AppError> {
    let conv = block::convert(&source);
    let Some(base) = conv.base.clone().filter(|_| write) else {
        return Ok(Converted {
            base: conv.base,
            unmapped: conv.unmapped,
            written: None,
            embed: None,
        });
    };
    // indexed, so the embed `![[...]]` resolves at once
    let (_, index) = window_index(&app, &webview)?;
    let create = move |root: &Path| create_base(root, &path, &base);
    let rel = create_vault_file(&webview, &app, Some(index), create).await?;
    let file = rel.rsplit('/').next().unwrap_or(&rel);
    let embed = format!("![[{file}]]");
    Ok(Converted {
        base: conv.base,
        unmapped: conv.unmapped,
        written: Some(rel),
        embed: Some(embed),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_converted_block_is_a_new_base_named_after_its_note_and_never_replaces_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("Notes")).unwrap();
        std::fs::write(root.join("Notes/Plan.md"), "").unwrap();
        std::fs::write(root.join("Top.md"), "").unwrap();
        let convert = |note: &str| create_base(&root, note, "rows: tasks\n").unwrap();
        let read = |rel: &str| std::fs::read_to_string(root.join(rel)).unwrap();
        assert_eq!(convert("Top.md").rel, "Top tasks.base");
        // another program makes the file between the look and the write
        let made = crate::cli::testkit::while_another_program_saves(
            root.join("Notes/Plan tasks.base"),
            "theirs",
            || convert("Notes/Plan.md"),
        );
        assert_eq!(read("Notes/Plan tasks.base"), "theirs");
        assert_eq!(made.rel, "Notes/Plan tasks 2.base");
        assert_eq!(read(&made.rel), "rows: tasks\n");
        #[cfg(unix)]
        {
            // a link to nothing holds its name
            let link = root.join("Top tasks 2.base");
            std::os::unix::fs::symlink(root.join("gone.base"), &link).unwrap();
            assert_eq!(convert("Top.md").rel, "Top tasks 3.base");
            assert!(link.is_symlink() && !root.join("gone.base").exists());
        }
    }
}
