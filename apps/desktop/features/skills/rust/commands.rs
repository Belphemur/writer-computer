//! Tauri wrappers for the Settings page and the New skill form. All logic is Tauri-free
//! (`core.rs`, `skills_store`, `skills_state`); this file owns the per-window plumbing: the
//! window's vault root, the app data folder and `commands::blocking`. A path from the page is a
//! vault-relative skill folder, confined here. No command here takes a secret's value: it is
//! typed in the secret-entry window (`skills_open_secret_entry`, `skills_form_secret_entry`).

use super::core::{self, CheckDraft, Checked, Created, Inventory, ReviewAnswer};
use super::review::{self, Preview};
use super::run_allow::Allowance;
use super::secrets;
use super::trust;
use crate::agent::skills::{TwinRelation, AGENTS_DIR, CLAUDE_DIR};
use crate::commands::blocking;
use crate::error::AppError;
use crate::features::{Host, TauriHost};
use crate::open_folder;
use crate::skills_state;
use crate::skills_store;
use crate::state::AppState;
use crate::vault_ops;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Manager, Runtime};

fn root_of<R: Runtime>(
    app: &tauri::AppHandle<R>,
    webview: &tauri::Webview<R>,
) -> Result<PathBuf, AppError> {
    let state = app.state::<AppState>().get_or_create(webview.label());
    let (root, _) = state.workspace_snapshot().ok_or(AppError::NoWorkspace)?;
    root.canonicalize().map_err(|e| AppError::Io(e.to_string()))
}

fn host_of<R: Runtime>(app: &tauri::AppHandle<R>) -> Arc<dyn Host> {
    Arc::new(TauriHost::for_workspace(app))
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
fn owner_of(skill: &str) -> Option<String> {
    crate::features::registry()
        .iter()
        .copied()
        .find(|f| f.skills().iter().any(|s| s.name == skill))
        .and_then(|f| f.manifest().ok())
        .map(|m| m.name)
}

/// The backend whose refusals the rows say (`agent.default-backend`, as `agent_start` resolves a
/// chat's: through the sessions, so an agent that is off falls back to Claude's).
fn default_backend<R: Runtime>(
    app: &tauri::AppHandle<R>,
    data_dir: Option<&std::path::Path>,
) -> std::sync::Arc<crate::agent::backend::Backend> {
    let id = data_dir.and_then(|d| crate::config::read_global_string(d, "agent.default-backend"));
    crate::features::state_of::<R, crate::agent::session::AgentSessions>(app, "agent")
        .and_then(|sessions| sessions.backend_for(id.as_deref()).ok())
        .unwrap_or_else(crate::agent::backend::claude_shared)
}

/// Every skill Settings lists: the vault, each project, the home and Writer's own.
#[tauri::command]
pub async fn skills_inventory<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Inventory, AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app).ok();
    let backend = default_backend(&app, data.as_deref());
    let allow = secrets::allowances_of(&host_of(&app));
    blocking(move || {
        // one read of the allowances for every row
        let runs = allow.runs().unwrap_or_default();
        // decided once for the page: the same decision a run is made on
        let layered = crate::pysandbox::app_run::layer_of(None, data.clone(), &root)
            != crate::pysandbox::Layer::Mounts;
        let bundle = data
            .as_deref()
            .and_then(crate::managed_skills::Bundle::open);
        core::inventory(
            &root,
            data.as_deref(),
            crate::plugin_env::home_dir().as_deref(),
            bundle.as_ref(),
            &owner_of,
            &|all, bundled| backend.skills().refusals(all, bundled),
            &|skill| trust::status(&runs, &root, skill, layered),
        )
        .map(|inv| inv.say_data_writes(&runs, &root))
        .map_err(AppError::Io)
    })
    .await
}

/// "Reveal" and "Open SKILL.md" of a row Settings lists (a global or Writer one included): the
/// file manager shows the folder or its `SKILL.md`, found in the scan by (`scope`, `dir`) so
/// nothing but a listed skill is reachable. Nothing is widened: no path from the page is used.
#[tauri::command]
pub async fn skills_reveal<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    scope: String,
    dir: String,
    file: bool,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app).ok();
    blocking(move || {
        let bundle = data
            .as_deref()
            .and_then(crate::managed_skills::Bundle::open);
        let path = core::locate(
            &root,
            data.as_deref(),
            crate::plugin_env::home_dir().as_deref(),
            bundle.as_ref(),
            &scope,
            &dir,
            file,
        )
        .map_err(AppError::InvalidPath)?;
        crate::commands::fs::reveal_in_file_manager_impl(&path.to_string_lossy())
    })
    .await
}

/// The findings of the form as it stands (the one validator) and the limits it shows; writes
/// nothing, and is given names only, never a typed value.
#[tauri::command]
pub async fn skills_check<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    form: CheckDraft,
) -> Result<Checked, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || Ok(core::check(&root, &form))).await
}

/// Create: writes the files and answers the `SKILL.md` to open. The secrets are names.
#[tauri::command]
pub async fn skills_create<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    form: CheckDraft,
) -> Result<Created, AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app)?;
    let choices = secrets::allowances_of(&host_of(&app)).folder_choices();
    blocking(move || {
        let home = crate::plugin_env::home_dir();
        let layered = crate::pysandbox::app_run::layer_of(None, Some(data.clone()), &root)
            != crate::pysandbox::Layer::Mounts;
        let rows = core::resolve_lines(
            &root,
            home.as_deref(),
            Some(&data),
            &choices,
            &form.folders,
            layered,
        )
        .map_err(AppError::InvalidPath)?;
        core::create(&root, &form, &rows).map_err(AppError::InvalidPath)
    })
    .await
}

/// The form's folder lines resolved as a card would show them (the real folder, its mode, what is
/// hidden), for the picker. Writes nothing; the first line that breaks a rule is the error.
#[tauri::command]
pub async fn skills_form_folders<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    lines: Vec<String>,
) -> Result<Vec<crate::pysandbox::grants::Folder>, AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app)?;
    let choices = secrets::allowances_of(&host_of(&app)).folder_choices();
    blocking(move || {
        let home = crate::plugin_env::home_dir();
        let layered = crate::pysandbox::app_run::layer_of(None, Some(data.clone()), &root)
            != crate::pysandbox::Layer::Mounts;
        core::resolve_lines(
            &root,
            home.as_deref(),
            Some(&data),
            &choices,
            &lines,
            layered,
        )
        .map_err(AppError::InvalidPath)
    })
    .await
}

/// Switches a skill on or off. `scope` is `global` (then `name` is the key, in the app data
/// folder) or anything else (then `dir` is the skill's folder, in `.writer/skills.json`).
#[tauri::command]
pub async fn skills_set_enabled<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    scope: String,
    dir: String,
    name: String,
    on: bool,
) -> Result<(), AppError> {
    let allow = secrets::allowances_of(&host_of(&app));
    // the vault this window has open: what is trusted is per vault, so a global skill's switch
    // records it here
    let root = root_of(&app, &webview);
    if scope == "global" {
        let data = data_dir(&app)?;
        let root = root.ok();
        return blocking(move || {
            skills_state::set_global(&data, &name, on).map_err(AppError::Io)?;
            if !on {
                // the chats' allowances for a global skill are in every vault
                secrets::drop_chat_allowances(&*host_of(&app), &|r| r.folder == dir);
            }
            if let Some(root) = root {
                let home = crate::plugin_env::home_dir();
                trust::switched(
                    allow.as_ref(),
                    &root,
                    Some(&data),
                    home.as_deref(),
                    &dir,
                    true,
                    on,
                );
            } else if !on {
                // no vault is open here, yet a global skill's entries in the others still go
                trust::switched(
                    allow.as_ref(),
                    std::path::Path::new(""),
                    Some(&data),
                    None,
                    &dir,
                    true,
                    false,
                );
            }
            Ok(())
        })
        .await;
    }
    let root = root?;
    let data = data_dir(&app).ok();
    // a `.claude/skills` skill has one too: Writer's Claude launch refuses it by name when off
    skill_folder(&dir)?;
    blocking(move || {
        vault_ops::confine(&root, &dir).map_err(|e| invalid(e.to_string()))?;
        skills_state::set_vault(&root, &dir, on).map_err(AppError::Io)?;
        if !on {
            secrets::drop_chat_allowances(&*host_of(&app), &secrets::under(&root, &dir));
        }
        let home = crate::plugin_env::home_dir();
        trust::switched(
            allow.as_ref(),
            &root,
            data.as_deref(),
            home.as_deref(),
            &dir,
            false,
            on,
        );
        Ok(())
    })
    .await
}

/// Moves a skill's folder to the trash (only the user deletes) and forgets its switch.
#[tauri::command]
pub async fn skills_delete<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    dir: String,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    skill_folder(&dir)?;
    blocking(move || {
        // the folder's own entry goes to the trash: a skill that is a link costs the link only
        skills_store::delete(&root, &dir, |p| open_folder::trash_in(&root, p))
            .map_err(|e| invalid(e.to_string()))?;
        secrets::drop_chat_allowances(&*host_of(&app), &secrets::under(&root, &dir));
        skills_state::forget_vault(&root, &dir).map_err(AppError::Io)
    })
    .await
}

/// The row's "Remove the .claude copy": the `.claude/skills` copy of a skill of `.agents/skills`
/// to the trash, only while the two are separate folders (a linked pair is refused, so its target
/// is never trashed). Answers whether the copies differed.
#[tauri::command]
pub async fn skills_remove_claude_copy<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    dir: String,
) -> Result<TwinRelation, AppError> {
    let root = root_of(&app, &webview)?;
    skill_folder(&dir)?;
    blocking(move || {
        skills_store::remove_claude_copy(&root, &dir, |p| open_folder::trash_in(&root, p))
            .map_err(|e| invalid(e.to_string()))
    })
    .await
}

/// A `.claude/skills` skill to `.agents/skills`: the row's "Move to .agents". Answers the new
/// folder.
#[tauri::command]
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

/// The names of the secrets stored and granted to Agent, for "Already stored". Without a chat (the
/// New skill form) they are the ones granted in any project; for a review card in `chat_id` they
/// are the ones the agent may use in that chat's project, the same check the card's prompt count
/// uses (`write::names_unstored`): a secret granted only to another project is not stored here.
#[tauri::command]
pub async fn skills_secret_names<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    chat_id: Option<String>,
) -> Result<Vec<String>, AppError> {
    let store = secrets::of(&host_of(&app));
    let label = webview.label().to_string();
    blocking(move || {
        let Some(chat_id) = chat_id else {
            return store.names().map_err(AppError::Io);
        };
        let sessions =
            crate::features::state_of::<R, crate::agent::session::AgentSessions>(&app, "agent")
                .ok_or_else(|| AppError::FeatureUnavailable("agent".into()))?;
        let project = sessions
            .project_of(&label, &chat_id)
            .map_err(|e| invalid(e.0))?;
        store.names_in(&project).map_err(AppError::Io)
    })
    .await
}

/// What the web reads in an error to tell "this review is gone" (answered, expired, another
/// vault's or chat's) from any other failure: the one word of `shared/skill-review-gone.json`,
/// which `web/lib/review-errors.ts` reads too.
pub static REVIEW_GONE: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| review::SETTLED.word.clone());

/// A review error as the card needs it: gone (`NotFound`, carrying the word) or the message. A
/// review of another vault or chat is gone for this card: nothing it can do answers it.
fn review_error(e: review::ReviewError) -> AppError {
    use review::ReviewError::*;
    match e {
        Gone | OtherVault | OtherChat => AppError::NotFound(REVIEW_GONE.clone()),
        // a "Keep these changes?" card taken back: its own word, and the text it settles to
        NotKept => AppError::NotFound(format!(
            "{}: {}",
            review::SETTLED.not_kept_word,
            review::SETTLED.not_kept
        )),
        other => invalid(other.to_string()),
    }
}

/// An answer's error as the card needs it (`review_error` for a review's, the message else).
fn answer_error(e: core::AnswerError) -> AppError {
    match e {
        core::AnswerError::Review(r) => review_error(r),
    }
}

/// What the card of review `id` shows: every file the call would write or run, in full. Only for
/// the chat the card is in.
#[tauri::command]
pub async fn skills_review_get<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    id: String,
    chat_id: Option<String>,
) -> Result<Preview, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        review::global()
            .get(&id, &root, chat_id.as_deref(), std::time::Instant::now())
            .map_err(review_error)
    })
    .await
}

/// The user's answer on a card. Approve mints the ticket the agent's retried call consumes. The
/// answer has no value: a secret the card names is entered in the entry window. Answers whether
/// "Always allow" was recorded and whether the agent was told.
#[tauri::command]
pub async fn skills_review_answer<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    answer: ReviewAnswer,
) -> Result<core::ReviewAnswered, AppError> {
    let root = root_of(&app, &webview)?;
    let allow = secrets::allowances_of(&host_of(&app));
    let confirm = app
        .state::<crate::commands::confirm::ConfirmPort>()
        .0
        .clone();
    let label = webview.label().to_string();
    blocking(move || {
        let chat = answer.chat.clone();
        let answered = core::answer_review(
            review::global(),
            confirm.as_ref(),
            allow.as_ref(),
            &root,
            &answer,
            std::time::Instant::now(),
        )
        .map_err(answer_error)?;
        // the card is closed: the agent is told what the user chose, and an automatic reload that
        // waited for the card runs before that message is written (with the agent off, nobody to
        // tell)
        let sessions =
            crate::features::state_of::<R, crate::agent::session::AgentSessions>(&app, "agent");
        // "Allow for this chat": the chat's session holds it before the agent hears the answer, so
        // the call that takes it (or its retry) already finds it. A chat that ended holds nothing:
        // the run is approved this once
        let for_chat = core::hold_for_chat(sessions.as_deref(), &label, chat.as_deref(), &answered);
        let told = core::tell_agent(
            sessions.as_deref(),
            &label,
            chat.as_deref(),
            &answer.id,
            &answered.note,
            review::global(),
        );
        Ok(core::ReviewAnswered {
            recorded: answered.recorded,
            not_saved: answered.not_saved,
            for_chat,
            told,
        })
    })
    .await
}

/// The skills allowed to run their scripts without a card ("Always allow"), for this vault, with
/// the project each is in. The skill and its project, never a hash.
#[tauri::command]
pub async fn skills_allowances<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<Allowance>, AppError> {
    let root = root_of(&app, &webview)?;
    let allow = secrets::allowances_of(&host_of(&app));
    // a skill trusted because it uses no secret (`trust.rs`) is no "Always allow": its row says so
    blocking(move || {
        allow
            .list(&root)
            .map(|rows| {
                rows.into_iter()
                    .filter(|r| !r.secrets.is_empty() || !r.folders.is_empty())
                    .collect()
            })
            .map_err(AppError::Io)
    })
    .await
}

/// Revokes one "Always allow": the skill asks on its next run, through the same write path as the
/// grant.
#[tauri::command]
pub async fn skills_allowance_revoke<R: Runtime>(
    app: tauri::AppHandle<R>,
    key: String,
) -> Result<(), AppError> {
    let allow = secrets::allowances_of(&host_of(&app));
    blocking(move || allow.revoke_allowance(&key).map_err(AppError::Io)).await
}

/// "Save…" on a secret a skill's review card names: opens the secret-entry window for that name,
/// for the project of the chat the card is in. Only a name the card shows (`core::review_secret`).
/// The card itself was counted against the chat's limits (3 a turn, 10 a chat, none once the user
/// chose "Don't ask again in this chat") when the agent's call made it (`write::handle_write`), so
/// a skill tool cannot open cards past them; pressing Save… is the user's own act and is not
/// counted. The value is typed in that window, granted to the agent for this chat's project only,
/// after the native dialog.
#[tauri::command]
pub async fn skills_open_secret_entry<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    review_id: String,
    name: String,
    chat_id: Option<String>,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    let opener = webview.label().to_string();
    blocking(move || {
        let name = core::review_secret(
            review::global(),
            &root,
            &review_id,
            &name,
            chat_id.as_deref(),
            std::time::Instant::now(),
        )
        .map_err(invalid)?;
        let chat_id =
            chat_id.ok_or_else(|| invalid("Save the secret from the chat that asked for it"))?;
        let sessions =
            crate::features::state_of::<R, crate::agent::session::AgentSessions>(&app, "agent")
                .ok_or_else(|| AppError::FeatureUnavailable("agent".into()))?;
        let project = sessions
            .project_of(&opener, &chat_id)
            .map_err(|e| invalid(e.0))?
            .to_string_lossy()
            .into_owned();
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: Some(name),
                suggested: None,
                purpose: crate::secret_entry::Purpose::Agent {
                    project: Some(project),
                },
                done: crate::commands::secret_entry::tell_opener(app.clone(), opener.clone()),
                opener,
                prefill: None,
            },
        )
    })
    .await
}

const NOT_RUNNING: &str = "the skills feature is not running";

/// What waits for the user in `.claude/skills` of this vault: the links to `.agents/skills`
/// turning on would replace (the confirmation), the folders Writer may not change and the skills
/// it did not link.
#[tauri::command]
pub async fn skills_claude_folder_plan<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<super::ClaudeFolderPending, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let q = super::state_of::<super::claude_folder::Queue>(&*host_of(&app))
            .ok_or_else(|| AppError::Io(NOT_RUNNING.into()))?;
        Ok(q.status(&root))
    })
    .await
}

/// "Save…" in the New skill form: the same window for a secret the user's own skill names,
/// granted to the agent in every project (the user wrote the skill). The name must be the shape
/// of a secret name; the window asks the person and nobody else can answer it.
#[tauri::command]
pub async fn skills_form_secret_entry<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    name: String,
) -> Result<(), AppError> {
    if !crate::skills_spec::is_secret_name(&name) {
        return Err(invalid(format!("{name} is not a secret name")));
    }
    let opener = webview.label().to_string();
    blocking(move || {
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: Some(name),
                suggested: None,
                purpose: crate::secret_entry::Purpose::Agent { project: None },
                done: crate::commands::secret_entry::tell_opener(app.clone(), opener.clone()),
                opener,
                prefill: None,
            },
        )
    })
    .await
}

/// Brings `.claude/skills` to what the setting says, now, in every open vault (the page calls it
/// right after writing the setting, a global one). `confirmed` are the folders of this vault the
/// user agreed to replace (labels as the plan gave them); any other link stays. Answers this
/// vault's pending.
#[tauri::command]
pub async fn skills_claude_folder_apply<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
    confirmed: Vec<String>,
) -> Result<super::ClaudeFolderPending, AppError> {
    let root = root_of(&app, &webview)?;
    let data = data_dir(&app)?;
    let mut roots = app.state::<AppState>().open_roots();
    if !roots.contains(&root) {
        roots.push(root.clone());
    }
    blocking(move || {
        let q = super::state_of::<super::claude_folder::Queue>(&*host_of(&app))
            .ok_or_else(|| AppError::Io(NOT_RUNNING.into()))?;
        let mut mine = super::ClaudeFolderPending::default();
        for r in &roots {
            let own = *r == root;
            let given: &[String] = if own { &confirmed } else { &[] };
            if let Some(p) = q.refresh(r, &data, given, true) {
                if own {
                    mine = p;
                }
            }
        }
        Ok(mine)
    })
    .await
}

#[cfg(test)]
mod review_error_tests {
    use super::*;
    use review::ReviewError::*;

    #[test]
    fn a_review_that_is_gone_carries_the_word_the_web_reads() {
        for e in [Gone, OtherVault, OtherChat] {
            assert!(review_error(e).to_string().contains(REVIEW_GONE.as_str()));
        }
        assert!(!review_error(NoChat)
            .to_string()
            .contains(REVIEW_GONE.as_str()));
        assert!(answer_error(core::AnswerError::Review(Gone))
            .to_string()
            .contains(REVIEW_GONE.as_str()));
    }

    #[test]
    fn the_word_is_the_shared_one() {
        assert_eq!(REVIEW_GONE.as_str(), "skill-review-gone");
    }
}
