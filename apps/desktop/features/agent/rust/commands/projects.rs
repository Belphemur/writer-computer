//! Tauri glue for agent projects (spec `SPECs/native-agent-spec.md` section 4). The logic lives
//! in `agent/project.rs` and `agent/project_context.rs` (Tauri-free); this file resolves the
//! window's workspace root and maps errors. Every command is `async` and does its IO through
//! `blocking`.

use crate::agent::events::NewProjectRequest;
use crate::agent::project::{
    self, MakeOptions, ProjectDetail, ProjectError, ProjectUpdate, WriteReport, AGENTS_FILE,
    PROJECT_FILE,
};
use crate::agent::project_context::{self, Manifest};
use crate::commands::blocking;
use crate::commands::index::window_index;
use crate::commands::vault_edit::WindowCreates;
use crate::error::AppError;
use crate::state::AppState;
use serde::Serialize;
use std::path::{Path, PathBuf};
use tauri::{Manager, Runtime};

fn map_err(e: ProjectError) -> AppError {
    match e {
        ProjectError::Invalid(m) => AppError::InvalidPath(m),
        ProjectError::NotFound(m) => AppError::NotFound(m),
        ProjectError::Exists(m) => AppError::AlreadyExists(m),
        ProjectError::Io(m) => AppError::Io(m),
    }
}

fn root_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
) -> Result<PathBuf, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, _) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    Ok(root)
}

/// The project of a report, the files made for it being the window's own new ones.
fn made<R: Runtime>(window: &WindowCreates<R>, root: &Path, report: WriteReport) -> ProjectDetail {
    let folder = root.join(&report.project.info.path);
    let files = [
        (report.created_project_md, PROJECT_FILE),
        (report.created_agents_md, AGENTS_FILE),
    ];
    for (_, file) in files.into_iter().filter(|(created, _)| *created) {
        window.made(&folder.join(file), None);
    }
    report.project
}

#[tauri::command]
pub async fn agent_list_projects<R: Runtime>(
    include_archived: Option<bool>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<ProjectDetail>, AppError> {
    let root = root_of(&app, &webview)?;
    let include = include_archived.unwrap_or(false);
    blocking(move || project::list(&root, include).map_err(map_err)).await
}

#[tauri::command]
pub async fn agent_read_project<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ProjectDetail, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || project::read(&root, &path).map_err(map_err)).await
}

#[tauri::command]
pub async fn agent_create_project<R: Runtime>(
    name: String,
    parent: Option<String>,
    description: String,
    inclusions: Vec<String>,
    instructions: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ProjectDetail, AppError> {
    let root = root_of(&app, &webview)?;
    let request = NewProjectRequest {
        name,
        parent,
        description,
        inclusions,
        instructions,
    };
    let window = WindowCreates::of(&app, webview.label());
    blocking(move || {
        project::create(&root, &request, project::now_ms())
            .map(|r| made(&window, &root, r))
            .map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn agent_make_project<R: Runtime>(
    path: String,
    create_agents_md: bool,
    instructions: Option<String>,
    description: Option<String>,
    inclusions: Option<Vec<String>>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ProjectDetail, AppError> {
    let root = root_of(&app, &webview)?;
    let window = WindowCreates::of(&app, webview.label());
    blocking(move || {
        let opts = MakeOptions {
            create_agents_md,
            instructions: instructions.unwrap_or_default(),
            description: description.unwrap_or_default(),
            inclusions: inclusions.unwrap_or_default(),
        };
        project::make_with(&root, &path, &opts, project::now_ms())
            .map(|r| made(&window, &root, r))
            .map_err(map_err)
    })
    .await
}

#[tauri::command]
pub async fn agent_update_project<R: Runtime>(
    path: String,
    update: ProjectUpdate,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ProjectDetail, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || project::update(&root, &path, &update, project::now_ms()).map_err(map_err))
        .await
}

/// Archive or unarchive a project (spec 4.6): the one `project::archive`, after the project's idle
/// chats are closed (their processes run inside the folder that moves). Refused, nothing changed,
/// while a chat of it runs a turn or waits on a permission. Returns the project at its new path.
#[tauri::command]
pub async fn agent_archive_project<R: Runtime>(
    path: String,
    archived: bool,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ProjectDetail, AppError> {
    let root = root_of(&app, &webview)?;
    let setting = crate::commands::archive::setting(&app, webview.label());
    blocking(move || {
        let folder =
            crate::archive::resolve(&root, setting.as_deref()).map_err(|e| map_err(e.into()))?;
        if let Some(sessions) = super::super::sessions_if_started(&app) {
            let cwd = project::resolve_cwd(&root, Some(&path)).map_err(map_err)?;
            sessions
                .stop_idle_in(&cwd)
                .map_err(|busy| AppError::Refused(busy.to_string()))?;
        }
        let index = crate::commands::index::window_index(&app, &webview)
            .ok()
            .map(|(_, index)| index);
        let device = app
            .path()
            .app_data_dir()
            .ok()
            .and_then(|dir| crate::device::desktop_id(&dir));
        project::archive(
            &root,
            index.as_deref(),
            &path,
            archived,
            &folder,
            project::now_ms(),
            device.as_deref(),
        )
        .map_err(map_err)
    })
    .await
}

/// The folder Archive would move the project into (`<archive folder>/Projects`), or `null` when
/// the project is already inside the archive folder and Archive only marks it. Shown by the
/// Archive dialog, so the web keeps no copy of the rule.
#[tauri::command]
pub async fn agent_archive_destination<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<String>, AppError> {
    let root = root_of(&app, &webview)?;
    let setting = crate::commands::archive::setting(&app, webview.label());
    blocking(move || {
        let folder =
            crate::archive::resolve(&root, setting.as_deref()).map_err(|e| map_err(e.into()))?;
        project::archive_destination(&root, &path, &folder).map_err(map_err)
    })
    .await
}

/// What "Make project" would do to a folder, for the dialog's convert mode.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FolderInspection {
    pub path: String,
    pub name: String,
    pub is_project: bool,
    pub has_project_md: bool,
    pub has_agents_md: bool,
    pub has_claude_md: bool,
}

#[tauri::command]
pub async fn agent_inspect_folder<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<FolderInspection, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let root = root.canonicalize()?;
        let c = crate::vault_ops::confine(&root, &path)
            .map_err(|e| AppError::InvalidPath(e.to_string()))?;
        if !c.abs.is_dir() {
            return Err(AppError::NotFound(format!("{} is not a folder", c.rel)));
        }
        let has = |n: &str| c.abs.join(n).is_file();
        Ok(FolderInspection {
            name: c.rel.rsplit('/').next().unwrap_or(&c.rel).to_string(),
            is_project: project::read(&root, &c.rel).is_ok(),
            has_project_md: has(project::PROJECT_FILE),
            has_agents_md: has(project::AGENTS_FILE),
            has_claude_md: has(project::CLAUDE_FILE),
            path: c.rel,
        })
    })
    .await
}

/// The project's source manifest resolved through the window's vault index, with the exact text
/// the agent receives (the project home's "Preview manifest").
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ManifestPreview {
    pub manifest: Manifest,
    pub text: String,
}

#[tauri::command]
pub async fn agent_project_manifest<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ManifestPreview, AppError> {
    blocking(move || {
        let (_, index) = window_index(&app, &webview)?;
        // the spawn's root and resolution: the index while it serves this vault, else the walk
        let root = super::root_of(&app, &webview)?;
        let detail = project::read(&root, &path).map_err(map_err)?;
        let manifest = project_context::resolve_manifest(&root, &detail, Some(index.as_ref()));
        let text = manifest.render();
        Ok(ManifestPreview { manifest, text })
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::async_runtime::block_on;

    #[test]
    fn the_files_of_a_new_project_are_the_windows_own_writes() {
        let f = crate::commands::vault_edit::tests::fixture();
        let app = || f.app.handle().clone();
        let text = String::new;
        let name = "Demo".to_string();
        let new = agent_create_project(name, None, text(), vec![], text(), f.webview(), app());
        block_on(new).unwrap();
        f.own_and_told(&["Projects/Demo/project.md", "Projects/Demo/AGENTS.md"]);
        let make = || {
            let folder = "Notes".to_string();
            agent_make_project(folder, false, None, None, None, f.webview(), app())
        };
        block_on(make()).unwrap();
        f.own_and_told(&["Notes/project.md"]);
        // a project already: nothing is made
        block_on(make()).unwrap();
        f.own_and_told(&[]);
    }
}
