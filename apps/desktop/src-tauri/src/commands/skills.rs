//! Tauri glue for the Writer-managed agent skills (`managed_skills`, spec
//! `SPECs/managed-vault-skills-spec.md`): sync on workspace open and startup
//! restore, and an on-demand command.

use crate::error::AppError;
use crate::managed_skills::{self, Mode, SyncReport};
use crate::state::AppState;
use serde::Serialize;
use tauri::{Emitter, Manager};

/// Emitted to the window after a sync that changed something or found
/// something the user should know (a user-owned skill in the way, a skill from a
/// newer Writer, a dangling or looping skills link, an error). `log_report` warns once for each. The UI may show a notice; nothing listens yet.
const REPORT_EVENT: &str = "skills:sync-report";

#[derive(Serialize, Clone)]
struct ReportEvent {
    root: String,
    report: Option<SyncReport>,
    error: Option<String>,
}

/// Sent to a window when the migration of its vault took copies out, as a nudge to ask for the
/// notice (`take_skills_notice`): the notice itself is kept as a pending one, so it shows exactly
/// once even when the migration ends before the web has mounted. Payload: the count only.
const MIGRATED_EVENT: &str = "skills:migrated";

#[derive(Serialize, Clone)]
struct MigratedEvent {
    removed: usize,
}

fn log_report(root: &std::path::Path, report: &SyncReport) {
    for o in &report.outcomes {
        if o.action.is_change() {
            log::info!(
                "managed skills: {} {} ({})",
                o.dir,
                o.action.as_str(),
                o.detail
            );
        } else if o.action.is_problem() {
            log::warn!(
                "managed skills in {}: {} {} ({})",
                root.display(),
                o.dir,
                o.action.as_str(),
                o.detail
            );
        }
    }
}

/// Run `job` for the vault at `root` off the calling thread, the one place a skills job is
/// spawned and its outcome logged (spec "Triggers"). The job reads the install setting itself,
/// inside the sync lock (`managed_skills::run_job`), so what this caller knew when it spawned
/// never decides. Needs the app data folder the bundle lives in; a runtime without it (tests)
/// runs nothing. Never blocks or panics the caller.
fn spawn_skills_job(
    app: &tauri::AppHandle,
    label: &str,
    root: std::path::PathBuf,
    job: managed_skills::Job,
) {
    let Some(home) = app.try_state::<crate::features::SkillsBundleHome>() else {
        return;
    };
    let data_dir = home.0.clone();
    let epoch = app
        .state::<AppState>()
        .get_or_create(label)
        .workspace_epoch
        .load(std::sync::atomic::Ordering::SeqCst);
    let app = app.clone();
    let label = label.to_string();
    let spawned = std::thread::Builder::new()
        .name("managed-skills".into())
        .spawn(move || {
            // a skill of a feature that is off is left as it is
            let held = crate::features::held_skills_live(&app);
            let root_string = root.to_string_lossy().into_owned();
            match managed_skills::run_job(&data_dir, &root, &held, job) {
                Ok(managed_skills::Outcome::Synced(report)) => {
                    log_report(&root, &report);
                    if report.notable() {
                        let event = ReportEvent {
                            root: root_string,
                            report: Some(report),
                            error: None,
                        };
                        let _ = app.emit_to(label, REPORT_EVENT, event);
                    }
                }
                Ok(managed_skills::Outcome::Migrated(managed_skills::Migration::Done(c)))
                    if c.removed > 0 =>
                {
                    let state = app.state::<AppState>().get_or_create(&label);
                    *state.skills_notice.lock() = Some((epoch, c.removed));
                    let _ =
                        app.emit_to(label, MIGRATED_EVENT, MigratedEvent { removed: c.removed });
                }
                Ok(managed_skills::Outcome::Migrated(managed_skills::Migration::Failed(c))) => {
                    log::warn!(
                        "managed skills: migration left {} folders, it retries on the next open",
                        c.failed
                    );
                }
                Ok(_) => {}
                Err(e) => log::warn!("managed skills: job failed: {e}"),
            }
        });
    if let Err(e) = spawned {
        log::warn!("managed skills: could not start the skills thread: {e}");
    }
}

/// The skills of a workspace that was just opened: with the vault install on, the sync; with it
/// off (the default), the once-per-vault migration that takes Writer's old copies out.
pub fn spawn_workspace_sync(app: &tauri::AppHandle, label: &str, root: std::path::PathBuf) {
    spawn_skills_job(app, label, root, managed_skills::Job::Open);
}

/// The install setting changed (Settings or a reset): every open vault gets what it now says,
/// the sync when it is on, the same cleanup as the migration when it is off.
pub fn install_setting_written(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    for label in state.labels() {
        if let Some(root) = state
            .get(&label)
            .and_then(|s| s.workspace_root.read().clone())
        {
            spawn_skills_job(app, &label, root, managed_skills::Job::Setting);
        }
    }
}

/// The notice of the migration of this window's vault, once: `Some(removed)` the first time it is
/// asked for after the migration took copies out, then `None`. A vault switched since (the
/// window's epoch moved) never shows the old vault's notice.
#[tauri::command]
pub async fn take_skills_notice(webview: tauri::Webview, app: tauri::AppHandle) -> Option<usize> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (epoch, removed) = state.skills_notice.lock().take()?;
    (state
        .workspace_epoch
        .load(std::sync::atomic::Ordering::SeqCst)
        == epoch)
        .then_some(removed)
}

/// How many copies the migration took out of this window's vault, `None` while it has not run
/// (or the install is on): the line in Settings > Agent.
#[tauri::command]
pub async fn skills_migration(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Option<usize>, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let Some(root) = state.workspace_root.read().clone() else {
        return Ok(None);
    };
    let Some(home) = app.try_state::<crate::features::SkillsBundleHome>() else {
        return Ok(None);
    };
    let data_dir = home.0.clone();
    super::blocking(move || {
        Ok(managed_skills::migration_recorded(&data_dir, &root).map(|e| e.removed))
    })
    .await
}

/// Resync the calling window's workspace now (ignores the setting: it is an
/// explicit request). `check` reports without writing.
#[tauri::command]
pub async fn sync_managed_skills(
    check: Option<bool>,
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<SyncReport, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let root = state
        .workspace_root
        .read()
        .clone()
        .ok_or(AppError::NoWorkspace)?;
    let mode = if check.unwrap_or(false) {
        Mode::Check
    } else {
        Mode::Apply
    };
    // A skill of a feature that is off is left as it is (neither installed nor updated).
    let held = crate::features::held_skills_live(&app);
    tauri::async_runtime::spawn_blocking(move || {
        let report = managed_skills::sync_except(&root, mode, &held).map_err(AppError::Io)?;
        log_report(&root, &report);
        Ok(report)
    })
    .await
    .map_err(|e| AppError::Io(e.to_string()))?
}

/// Absolute paths of the Writer-managed skill folders of this window's workspace (marker in
/// `SKILL.md`), as listed and by real path when they are reached through a link, for the sidebar badge and the "overwritten on update" editor warning.
#[tauri::command]
pub async fn list_managed_skill_dirs(
    webview: tauri::Webview,
    app: tauri::AppHandle,
) -> Result<Vec<String>, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let root = state
        .workspace_root
        .read()
        .clone()
        .ok_or(AppError::NoWorkspace)?;
    super::blocking(move || {
        Ok(managed_skills::managed_dirs_with_real(&root)
            .into_iter()
            .map(|rel| root.join(rel).to_string_lossy().into_owned())
            .collect())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The nudge carries the count and nothing else: no vault path reaches the event.
    #[test]
    fn the_migrated_event_payload_has_only_the_count() {
        let v = serde_json::to_value(MigratedEvent { removed: 3 }).unwrap();
        let keys: Vec<&String> = v.as_object().unwrap().keys().collect();
        assert_eq!(keys, ["removed"]);
    }
}
