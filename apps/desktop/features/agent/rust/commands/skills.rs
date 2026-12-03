//! Tauri glue for the `/` menu's skills on disk (`agent/skills.rs`, Tauri-free). Resolves the
//! window's workspace root (never taken from the UI) and does the IO through `blocking`.

use crate::agent::skills::{self, BundleSource, DiskSkill, SkillsError};
use crate::commands::blocking;
use crate::error::AppError;
use crate::state::AppState;
use tauri::{Manager, Runtime};

/// Skills in `.claude/skills` and, while the Skills feature is on, `.agents/skills` (only those on
/// and valid) of `project_path` (vault-relative), the vault
/// root and, read-only, the user's home (`~/.claude/skills`, `~/.agents/skills`), de-duplicated by
/// name, and Writer's own bundled skills (scope `writer`; a copy of one of their names elsewhere
/// is left out and listed in the bundled entry's `shadows`). Plugin-provided skills are not here:
/// the CLI reports those in `session-started`. `backend` is the chat's (`None`: the core's), whose
/// adapter gives each bundled skill's `invoke` name. Logs counts only.
#[tauri::command]
#[specta::specta]
pub async fn agent_list_skills<R: Runtime>(
    project_path: Option<String>,
    backend: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<DiskSkill>, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, _) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    let bundle_dir = app.path().app_data_dir().ok();
    // the Skills feature's switches while it is on; none: Writer's own storage is left out
    let points = super::super::sessions(&app)?.points().clone();
    // the chat's backend names the bundled skills (`/writer:<name>` for Claude)
    let backend = super::super::sessions(&app)?
        .backend_for(backend.as_deref())
        .map_err(|r| AppError::InvalidPath(r.0))?;
    blocking(move || {
        let root = root
            .canonicalize()
            .map_err(|e| AppError::Io(e.to_string()))?;
        let home = crate::plugin_env::home_dir();
        // Writer's own skills, from the bundle folder of this run (read-only, bounded)
        let bundle = bundle_dir.and_then(|d| crate::managed_skills::Bundle::open(&d));
        let switches = points.ask(
            &crate::agent::api::USER_SKILLS,
            &crate::agent::api::UserSkillsAsk { root: root.clone() },
        );
        let mut found = skills::list_skills_with(
            &root,
            project_path.as_deref(),
            home.as_deref(),
            bundle
                .as_ref()
                .map(|b| BundleSource {
                    path: b.path(),
                    names: Some(backend.skills()),
                })
                .as_ref(),
            switches.as_ref(),
        )
        .map_err(|SkillsError::Invalid(m)| AppError::InvalidPath(m))?;
        skills::name_user_skills(&mut found, backend.skills());
        let global = found.iter().filter(|s| s.scope == "global").count();
        log::info!("agent skills: {} found ({global} global)", found.len());
        Ok(found)
    })
    .await
}
