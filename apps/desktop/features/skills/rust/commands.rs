//! Tauri wrappers for the Settings page and the New skill form. All logic is Tauri-free
//! (`core.rs`, `skills_store`, `skills_state`); this file owns the per-window plumbing: the
//! window's vault root, the app data folder and `commands::blocking`. A path from the page is a
//! vault-relative skill folder, confined here; a secret value goes to the seam
//! (`secrets::AgentSecrets`) and is never logged.

use super::core::{self, CheckDraft, Checked, Created, FormDraft, Inventory, ReviewAnswer};
use super::review::{self, Preview};
use super::run_allow::Allowance;
use super::secrets;
use crate::agent::skills::{TwinRelation, AGENTS_DIR, CLAUDE_DIR};
use crate::commands::blocking;
use crate::error::AppError;
use crate::skills_state;
use crate::skills_store;
use crate::state::AppState;
use crate::vault_ops;
use std::path::PathBuf;
use tauri::{Manager, Runtime};

fn root_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
) -> Result<PathBuf, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, _) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    root.canonicalize().map_err(|e| AppError::Io(e.to_string()))
}

fn data_dir<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<PathBuf, AppError> {
    app.path()
        .app_data_dir()
        .map_err(|e| AppError::Io(e.to_string()))
}

fn invalid(m: impl Into<String>) -> AppError {
    AppError::InvalidPath(m.into())
}

/// A skill's folder as the listing gave it: vault-relative, `<place>/<skills folder>/<name>`.
fn skill_folder(dir: &str) -> Result<(), AppError> {
    let ok = [AGENTS_DIR, CLAUDE_DIR].iter().any(|f| {
        dir.rsplit_once(&format!("{f}/"))
            .is_some_and(|(_, n)| !n.is_empty() && !n.contains('/'))
    });
    if ok && !dir.split('/').any(|c| c == "..") {
        Ok(())
    } else {
        Err(invalid("not a skill folder"))
    }
}

/// The name of the feature that owns a bundled skill, from the registry.
fn owner_of<R: Runtime>(skill: &str) -> Option<String> {
    crate::features::registry::<R>()
        .into_iter()
        .find(|f| f.skills().iter().any(|s| s.name == skill))
        .and_then(|f| f.manifest().ok())
        .map(|m| m.name)
}

/// Every skill Settings lists: the vault, each project, the home and Writer's own.
#[tauri::command]
#[specta::specta]
pub async fn skills_inventory<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Inventory, AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app).ok();
    blocking(move || {
        let bundle = data
            .as_deref()
            .and_then(crate::managed_skills::Bundle::open);
        core::inventory(
            &root,
            data.as_deref(),
            crate::plugin_env::home_dir().as_deref(),
            bundle.as_ref(),
            &owner_of::<R>,
        )
        .map_err(AppError::Io)
    })
    .await
}

/// The findings of the form as it stands (the one validator) and the limits it shows; writes
/// nothing, and is given names only, never a typed value.
#[tauri::command]
#[specta::specta]
pub async fn skills_check<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    form: CheckDraft,
) -> Result<Checked, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || Ok(core::check(&root, &form))).await
}

/// Create: writes the files, stores the typed secrets, and answers the `SKILL.md` to open.
#[tauri::command]
#[specta::specta]
pub async fn skills_create<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    form: FormDraft,
) -> Result<Created, AppError> {
    let root = root_of(&app, &webview)?;
    let store = secrets::of(&app);
    blocking(move || core::create(&root, store.as_ref(), &form).map_err(AppError::InvalidPath))
        .await
}

/// Switches a skill on or off. `scope` is `global` (then `name` is the key, in the app data
/// folder) or anything else (then `dir` is the skill's folder, in `.writer/skills.json`).
#[tauri::command]
#[specta::specta]
pub async fn skills_set_enabled<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    scope: String,
    dir: String,
    name: String,
    on: bool,
) -> Result<(), AppError> {
    if scope == "global" {
        let data = data_dir(&app)?;
        return blocking(move || skills_state::set_global(&data, &name, on).map_err(AppError::Io))
            .await;
    }
    let root = root_of(&app, &webview)?;
    // only Writer's storage has a switch
    if !dir.contains(&format!("{AGENTS_DIR}/")) {
        return Err(invalid("only a skill of .agents/skills has a switch"));
    }
    skill_folder(&dir)?;
    blocking(move || {
        vault_ops::confine(&root, &dir).map_err(|e| invalid(e.to_string()))?;
        skills_state::set_vault(&root, &dir, on).map_err(AppError::Io)
    })
    .await
}

/// Moves a skill's folder to the trash (only the user deletes) and forgets its switch.
#[tauri::command]
#[specta::specta]
pub async fn skills_delete<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    dir: String,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    skill_folder(&dir)?;
    blocking(move || {
        // the folder's own entry goes to the trash: a skill that is a link costs the link only
        skills_store::delete(&root, &dir, |p| trash::delete(p).map_err(|e| e.to_string()))
            .map_err(|e| invalid(e.to_string()))?;
        skills_state::forget_vault(&root, &dir).map_err(AppError::Io)
    })
    .await
}

/// The row's "Remove the .claude copy": the `.claude/skills` copy of a skill of `.agents/skills`
/// to the trash, only while the two are separate folders (a linked pair is refused, so its target
/// is never trashed). Answers whether the copies differed.
#[tauri::command]
#[specta::specta]
pub async fn skills_remove_claude_copy<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    dir: String,
) -> Result<TwinRelation, AppError> {
    let root = root_of(&app, &webview)?;
    skill_folder(&dir)?;
    blocking(move || {
        skills_store::remove_claude_copy(&root, &dir, |p| {
            trash::delete(p).map_err(|e| e.to_string())
        })
        .map_err(|e| invalid(e.to_string()))
    })
    .await
}

/// A `.claude/skills` skill to `.agents/skills`: the row's "Move to .agents". Answers the new
/// folder.
#[tauri::command]
#[specta::specta]
pub async fn skills_move_to_agents<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    dir: String,
) -> Result<String, AppError> {
    let root = root_of(&app, &webview)?;
    skill_folder(&dir)?;
    blocking(move || skills_store::move_to_agents(&root, &dir).map_err(|e| invalid(e.to_string())))
        .await
}

/// The names of the secrets stored and granted to Agent, for the form's "Already stored".
#[tauri::command]
#[specta::specta]
pub async fn skills_secret_names<R: Runtime>(
    app: tauri::AppHandle<R>,
) -> Result<Vec<String>, AppError> {
    let store = secrets::of(&app);
    blocking(move || store.names().map_err(AppError::Io)).await
}

/// What the card of review `id` shows: every file the call would write or run, in full.
#[tauri::command]
#[specta::specta]
pub async fn skills_review_get<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    id: String,
) -> Result<Preview, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        review::global()
            .get(&id, &root, std::time::Instant::now())
            .map_err(|e| invalid(e.to_string()))
    })
    .await
}

/// The user's answer on a card. Approve stores the values typed for the secrets the card named
/// (to the store and nowhere else), then mints the ticket the agent's retried call consumes.
#[tauri::command]
#[specta::specta]
pub async fn skills_review_answer<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    answer: ReviewAnswer,
) -> Result<bool, AppError> {
    let root = root_of(&app, &webview)?;
    let store = secrets::of(&app);
    let allow = secrets::allowances_of(&app);
    let confirm = app
        .state::<crate::commands::confirm::ConfirmPort>()
        .0
        .clone();
    blocking(move || {
        core::answer_review(
            review::global(),
            store.as_ref(),
            confirm.as_ref(),
            allow.as_ref(),
            &root,
            &answer,
            std::time::Instant::now(),
        )
        .map_err(AppError::InvalidPath)
    })
    .await
}

/// The skills allowed to run their scripts without a card ("Always allow"), for this vault, with
/// the project each is in. The skill and its project, never a hash.
#[tauri::command]
#[specta::specta]
pub async fn skills_allowances<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<Allowance>, AppError> {
    let root = root_of(&app, &webview)?;
    let allow = secrets::allowances_of(&app);
    blocking(move || allow.list(&root).map_err(AppError::Io)).await
}

/// Revokes one "Always allow": the skill asks on its next run, through the same write path as the
/// grant.
#[tauri::command]
#[specta::specta]
pub async fn skills_allowance_revoke<R: Runtime>(
    app: tauri::AppHandle<R>,
    key: String,
) -> Result<(), AppError> {
    let allow = secrets::allowances_of(&app);
    blocking(move || allow.revoke_allowance(&key).map_err(AppError::Io)).await
}
