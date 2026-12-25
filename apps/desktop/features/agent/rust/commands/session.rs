//! Tauri commands of the agent pane's process runner (spec section 11, lane 1): thin glue that
//! resolves the calling window and its vault, then calls `agent::session::AgentSessions`.
//! Project and chat-store commands live in `projects.rs` / `chats.rs`.
//!
//! Failure policy. Bad input (not a uuid, a context path outside the vault, a chat that belongs
//! to another window) is an `Err`. Failures to START the CLI (binary not found, spawn failed,
//! too many processes) are `error` events of the chat, so
//! the pane's error cards have one source; `agent_start` / `agent_send` return `Ok` for them.

use super::super::sessions;
use super::root_of;
use crate::agent::backend::AgentModel;
use crate::agent::binary::{self, AgentBinaryInfo};
use crate::agent::chat_store::id8;
use crate::agent::cli_launcher;
use crate::agent::events::*;
use crate::agent::model_cache;
use crate::agent::ports::InjectAgentsMd;
use crate::agent::project_context::SourceIndex;
use crate::agent::session::{Sink, StartedIds};
use crate::agent::start_assembly::{assemble_start, StartInput};
use crate::commands::blocking;
use crate::error::AppError;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Emitter, Manager, Runtime};

fn sink_for<R: Runtime>(app: &tauri::AppHandle<R>, label: &str) -> Sink {
    let app = app.clone();
    let label = label.to_string();
    Arc::new(move |env| {
        // the window may be gone; the ring still holds the event for `agent_snapshot`
        let _ = app.emit_to(label.as_str(), AGENT_EVENT_CHANNEL, env);
    })
}

/// `agent.inject-agents-md`; the key is added to the schema by the settings lane, a missing key
/// (or any unknown value) is `auto`.
fn inject_setting<R: Runtime>(app: &tauri::AppHandle<R>, label: &str) -> InjectAgentsMd {
    InjectAgentsMd::parse(
        crate::config::global_string(app, label, "agent.inject-agents-md").as_deref(),
    )
}

/// The directory holding the `writer` launcher (`agent::cli_launcher::shared_dir`). Blocking:
/// file IO.
fn launcher_dir<R: Runtime>(app: &tauri::AppHandle<R>) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .and_then(|d| cli_launcher::shared_dir(&d))
}

/// Writer's skill bundle as written for this run (`features::refresh_skills_bundle`), `None`
/// before it exists. Blocking: file IO.
fn skills_bundle<R: Runtime>(app: &tauri::AppHandle<R>) -> Option<crate::managed_skills::Bundle> {
    let dir = app.path().app_data_dir().ok()?;
    crate::managed_skills::Bundle::open(&dir)
}

/// The chat's user skills (ADR 2026-12-02): what the Skills feature says is on, as the folder of
/// links the backend is handed, and the global skills a backend must refuse. `None` while the feature is off (nothing answers the point), when
/// no skill is on, and when the folder cannot be made (logged: the chat starts without them).
/// Blocking: file IO.
fn user_skills<R: Runtime>(
    app: &tauri::AppHandle<R>,
    root: &std::path::Path,
    project: Option<&str>,
    backend: Option<&str>,
) -> (Option<crate::managed_skills::UserSkills>, Vec<String>) {
    let none = (None, Vec::new());
    let Ok(sessions) = sessions(app) else {
        return none;
    };
    let Ok(backend) = sessions.backend_for(backend) else {
        return none;
    };
    let Some(switches) = sessions.points().ask(
        &crate::agent::api::USER_SKILLS,
        &crate::agent::api::UserSkillsAsk {
            root: root.to_path_buf(),
        },
    ) else {
        return none;
    };
    let (Ok(data_dir), Ok(root)) = (app.path().app_data_dir(), root.canonicalize()) else {
        return none;
    };
    match crate::agent::skills::user_skills_folder(
        &data_dir,
        &root,
        project,
        crate::plugin_env::home_dir().as_deref(),
        &switches,
        backend.skills(),
    ) {
        Ok(set) => {
            log::info!(
                "user skills handed to a chat: {}",
                set.folder.as_ref().map_or(0, |f| f.skills().len())
            );
            (set.folder, set.denied)
        }
        Err(e) => {
            log::warn!("user skills: {e}");
            none
        }
    }
}

/// `{ binaryOverride?: string | null }` -> where `claude` is and its version. Without an override
/// the `agent.binary-path` setting is used.
#[tauri::command]
pub async fn agent_detect_binary<R: Runtime>(
    binary_override: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<AgentBinaryInfo, AppError> {
    let override_path = binary_override
        .or_else(|| crate::config::global_string(&app, webview.label(), "agent.binary-path"));
    let sessions = super::super::sessions(&app)?;
    let spawner = sessions.spawner();
    let injected = sessions
        .ports()
        .credentials()
        .injected_env_for(crate::agent::api::BACKEND_CLAUDE);
    blocking(move || {
        Ok(binary::detect(
            &spawner,
            override_path.as_deref(),
            &injected,
        ))
    })
    .await
}

/// `{ backend?: string | null }` -> the models the backend's program says it can run (Claude's
/// own `initialize` answer), asked once in the temp folder with no chat and no turn, and kept as
/// the last known list (`agent_known_models`). The one command that runs the program for its
/// list: Settings (opening it, Retry, Re-detect) and the first launch with no list known. A
/// failure says why in a few words and logs its class only; the web keeps the last list it had.
#[tauri::command]
pub async fn agent_list_models<R: Runtime>(
    backend: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<AgentModel>, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        let sessions = super::super::sessions(&app)?;
        let backend = sessions
            .backend_for(backend.as_deref())
            .map_err(AppError::from)?;
        let override_path =
            crate::config::global_string(&app, &label, backend.ops().binary_setting());
        let data_dir = app.path().app_data_dir().ok();
        let kept = || {
            data_dir
                .as_deref()
                .and_then(|dir| model_cache::read(dir, backend.id))
        };
        // two callers that meet share one probe of the same program (`Probes`)
        sessions.model_probes().run(
            override_path.as_deref().unwrap_or(""),
            kept,
            || {
                let spawner = sessions.spawner();
                let injected = sessions
                    .ports()
                    .credentials()
                    .injected_env_for(backend.id);
                let program = backend
                    .ops()
                    .find(&spawner, override_path.as_deref())
                    .ok_or_else(|| {
                        log::warn!(target: "agent", "agent: model list failed: the program was not found");
                        AppError::Refused("the program was not found".into())
                    })?;
                let models = model_cache::ask_and_keep(
                    backend.ops(),
                    &spawner,
                    &program,
                    data_dir.as_deref(),
                    backend.id,
                    &injected,
                )
                .map_err(|failure| {
                    log::warn!(target: "agent", "agent: model list failed: {}", failure.describe());
                    AppError::Refused(failure.describe().into())
                })?;
                log::debug!(target: "agent", "agent: {} models listed", models.len());
                Ok(models)
            },
        )
    })
    .await
}

/// `{ backend?: string | null }` -> the last list the backend's program gave (kept in the app
/// data by `agent_list_models`), or null when Writer never had one. Reads a file: the program is
/// never run. What the model chip asks, so it never starts the program when a list is known.
#[tauri::command]
pub async fn agent_known_models<R: Runtime>(
    backend: Option<String>,
    app: tauri::AppHandle<R>,
) -> Result<Option<Vec<AgentModel>>, AppError> {
    blocking(move || {
        let sessions = super::super::sessions(&app)?;
        let backend = sessions
            .backend_for(backend.as_deref())
            .map_err(AppError::from)?;
        Ok(app
            .path()
            .app_data_dir()
            .ok()
            .and_then(|dir| model_cache::read(&dir, backend.id)))
    })
    .await
}

// the chat, its project, resume id, settings, system prompt and backend, then the two handles
#[allow(clippy::too_many_arguments)]
#[tauri::command]
pub async fn agent_start<R: Runtime>(
    chat_id: ChatId,
    project_path: Option<String>,
    resume_session_id: Option<String>,
    settings: AgentSettings,
    append_system_prompt: Option<String>,
    backend: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<StartedIds, AppError> {
    let began = std::time::Instant::now();
    let short = id8(&chat_id);
    log::info!(
        target: "agent",
        "agent: start entered for chat {short} (resume {}, backend {})",
        resume_session_id.is_some(),
        backend.as_deref().unwrap_or("default")
    );
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    let project = project_path.clone();
    let backend_id = backend.clone();
    let request = StartSessionRequest {
        chat_id,
        project_path,
        resume_session_id,
        settings,
        append_system_prompt,
        backend,
    };
    let inject_agents_md = inject_setting(&app, &label);
    let sink = sink_for(&app, &label);
    blocking(move || {
        // spec 3.1: a note owned by another device is read-only here, so no session starts
        let device = app
            .path()
            .app_data_dir()
            .ok()
            .and_then(|dir| crate::device::desktop_id(&dir));
        let note_exists =
            super::chats::note_owner_gate(&root, &request.chat_id, device.as_deref())?;
        let (user_skills, denied_skills) =
            user_skills(&app, &root, project.as_deref(), backend_id.as_deref());
        // a project's sources resolve through the window's index, as the preview does
        // (the spawn asks it only while it serves this root: `SourceIndex::serves`)
        let sources = project.as_ref().and_then(|_| {
            match crate::commands::index::window_index(&app, &webview) {
                Ok((_, index)) => Some(index as Arc<dyn SourceIndex + Send + Sync>),
                Err(_) => {
                    // no detail: the error can name a path
                    log::warn!(target: "agent", "agent: no vault index for a project chat's sources");
                    None
                }
            }
        });
        let sessions = sessions(&app)?;
        let params = assemble_start(
            sessions.ports(),
            Arc::new(super::super::desktop_chats(&app)),
            StartInput {
                label,
                root,
                request,
                inject_agents_md,
                cli_dir: launcher_dir(&app),
                skills_bundle: skills_bundle(&app),
                user_skills,
                denied_skills,
                sources,
                sink,
                origin: crate::agent::session::SessionOrigin::Desktop,
                credentials: Arc::new(crate::agent::ports::NoCredentials),
                note_exists: Some(note_exists),
            },
        );
        let started = sessions.start(params).map_err(AppError::from);
        log::info!(
            target: "agent",
            "agent: start for chat {short} returned in {}ms (ok {})",
            began.elapsed().as_millis(),
            started.is_ok()
        );
        started
    })
    .await
}

#[tauri::command]
pub async fn agent_send<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<HandOff, AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    let began = std::time::Instant::now();
    let short = id8(&chat_id);
    log::info!(target: "agent", "agent: send entered for chat {short} ({} context ref(s))", context.len());
    blocking(move || {
        let sent = sessions(&app)?
            .send(&label, &chat_id, &message_id, text, &context)
            .map_err(AppError::from);
        log::info!(target: "agent", "agent: send for chat {short} returned in {}ms (ok {})", began.elapsed().as_millis(), sent.is_ok());
        sent
    })
    .await
}

/// A steer: like `agent_send`, but forced into the running turn at once (`priority:"now"`: the
/// running tool or text is aborted) instead of queued after it (spec 3.13). `message_id` is the
/// receipt id the CLI echoes. With no running turn it is an ordinary send.
#[tauri::command]
pub async fn agent_steer<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<HandOff, AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .steer(&label, &chat_id, &message_id, text, &context)
            .map_err(AppError::from)
    })
    .await
}

/// A message sent with Enter while a turn runs: written to the CLI at once as a plain line, which
/// it injects after the next tool result or runs after the turn (spec 3.13). `message_id` is the
/// receipt id the CLI echoes (`message-received`). Where no turn can take it, an ordinary send.
#[tauri::command]
pub async fn agent_queue<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<HandOff, AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .queue_line(&label, &chat_id, &message_id, text, &context)
            .map_err(AppError::from)
    })
    .await
}

/// Takes a message written by `agent_queue` back before the CLI took it: `true` when it was still
/// waiting and will never run, `false` when the CLI already took it.
#[tauri::command]
pub async fn agent_unqueue<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<bool, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .unqueue(&label, &chat_id, &message_id)
            .map_err(AppError::from)
    })
    .await
}

#[tauri::command]
pub async fn agent_cancel<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<HandOff, AppError> {
    let label = webview.label().to_string();
    let short = id8(&chat_id);
    log::info!(target: "agent", "agent: stop entered for chat {short}");
    blocking(move || {
        let found = sessions(&app)?.cancel(&label, &chat_id).map_err(AppError::from);
        match &found {
            Ok(stopped) => {
                log::info!(target: "agent", "agent: stop for chat {short} answered (a turn was found: {}, {} message(s) dropped)", stopped.stopped, stopped.dropped.len())
            }
            Err(_) => log::info!(target: "agent", "agent: stop for chat {short} found no session"),
        }
        found
    })
    .await
}

#[tauri::command]
#[allow(clippy::too_many_arguments)] // the IPC command's flat arguments
pub async fn agent_permission<R: Runtime>(
    chat_id: ChatId,
    request_id: PermissionRequestId,
    decision: PermissionDecision,
    persist: Option<PermissionPersist>,
    rules: Option<Vec<String>>,
    message: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .permission(
                &label,
                &chat_id,
                &request_id,
                decision,
                persist,
                rules,
                message,
            )
            .map_err(AppError::from)
    })
    .await
}

/// Answers an open question card; `answers` `None` declines it.
#[tauri::command]
pub async fn agent_answer_question<R: Runtime>(
    chat_id: ChatId,
    request_id: PermissionRequestId,
    answers: Option<Vec<QuestionAnswer>>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .answer_question(&label, &chat_id, &request_id, answers)
            .map_err(AppError::from)
    })
    .await
}

/// The user's answer to a secret request card (ADR 2026-12-02 addendum). There is no "save" here:
/// the value is typed in the secret-entry window (`agent_open_secret_entry`), never in the main
/// window, so no command of this card carries one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SecretAnswer {
    /// Grant the existing secret of that name to the agent for this chat's project; no value.
    Grant,
    NotNow,
    /// "Don't ask again in this chat": this request is declined and the chat's later ones are
    /// refused.
    Mute,
}

/// Answers an open secret request without a value. `Grant` is for one row of the card, named by
/// `name` (one the request asked for, never an arbitrary one); `NotNow` and `Mute` are for the whole
/// card. Granting asks in a native dialog first (a plugin can call this command too) and is for this
/// chat's project only.
#[tauri::command]
pub async fn agent_answer_secret<R: Runtime>(
    chat_id: ChatId,
    request_id: String,
    answer: SecretAnswer,
    name: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    let consumers = crate::features::live_secret_consumers(&app);
    blocking(move || {
        let sessions = sessions(&app)?;
        match answer {
            SecretAnswer::NotNow => sessions
                .decline_secrets(&label, &chat_id, &request_id)
                .map_err(AppError::from),
            SecretAnswer::Mute => sessions
                .mute_secret_asks(&label, &chat_id, &request_id)
                .map_err(AppError::from),
            SecretAnswer::Grant => {
                let name = sessions
                    .grantable_secret_row(
                        &label,
                        &chat_id,
                        &request_id,
                        &name.ok_or_else(|| AppError::Refused("which secret?".into()))?,
                    )
                    .map_err(AppError::from)?;
                let consumer = consumers
                    .iter()
                    .find(|c| c.id == crate::secret_consumers::AGENT)
                    .ok_or_else(|| AppError::Io("the agent cannot use secrets right now".into()))?;
                let store = app.state::<crate::plugin_secrets::PluginSecrets>();
                let confirm = &*app.state::<crate::commands::confirm::ConfirmPort>().0;
                let io = |e: String| AppError::Io(e);
                if !store.list_ids().map_err(io)?.contains(&name) {
                    return Err(AppError::Io("no such secret".into()));
                }
                let project = sessions
                    .project_of(&label, &chat_id)
                    .map_err(AppError::from)?
                    .to_string_lossy()
                    .into_owned();
                crate::secret_confirm::grant_from_card(
                    &store,
                    confirm,
                    &name,
                    consumer,
                    Some(&project),
                )
                .map_err(io)?;
                sessions
                    .finish_secret_row(&label, &chat_id, &request_id, &name, SecretOutcome::Granted)
                    .map_err(AppError::from)
            }
        }
    })
    .await
}

/// Opens the secret-entry window for a row of an open request card ("Save" or "Replace"): the
/// value is typed there and stored for the agent in this chat's project, after the native
/// confirmation. The card is told only by the request's own events (`secret-row-stored`,
/// `secret-resolved`). Nothing about a value passes through this command.
#[tauri::command]
pub async fn agent_open_secret_entry<R: Runtime>(
    chat_id: ChatId,
    request_id: String,
    name: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        let agents = sessions(&app)?;
        let name = agents
            .open_secret_row(&label, &chat_id, &request_id, &name)
            .map_err(AppError::from)?;
        let project = agents
            .project_of(&label, &chat_id)
            .map_err(AppError::from)?
            .to_string_lossy()
            .into_owned();
        let done: Box<dyn FnOnce(&crate::secret_entry::Saved) + Send> = {
            let (app, label, chat_id, request_id, name) = (
                app.clone(),
                label.clone(),
                chat_id.clone(),
                request_id.clone(),
                name.clone(),
            );
            Box::new(move |saved| {
                let outcome = if saved.replaced {
                    SecretOutcome::Replaced
                } else {
                    SecretOutcome::Saved
                };
                if let Ok(sessions) = sessions(&app) {
                    let _ =
                        sessions.finish_secret_row(&label, &chat_id, &request_id, &name, outcome);
                }
            })
        };
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: Some(name),
                suggested: None,
                purpose: crate::secret_entry::Purpose::Agent {
                    project: Some(project),
                },
                opener: label,
                prefill: None,
                done,
            },
        )
    })
    .await
}

/// Opens the secret-entry window for a token the composer found in a message the user is about to
/// send ("Save as secret"): the window asks for the name and holds the value. The value comes from
/// the composer once, here, and is held by the window's request alone. It is saved for the agent in
/// the chat's project only. `project_path` is the chat's project (vault-relative), checked like
/// the one a chat starts with.
#[tauri::command]
pub async fn agent_open_secret_entry_with_value<R: Runtime>(
    project_path: Option<String>,
    suggested_name: Option<String>,
    value: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    let root = root_of(&app, &webview)?;
    blocking(move || {
        if value.is_empty() {
            return Err(AppError::Refused("nothing to save".into()));
        }
        let project = crate::agent::project::resolve_cwd(&root, project_path.as_deref())
            .map_err(|e| AppError::InvalidPath(e.to_string()))?
            .to_string_lossy()
            .into_owned();
        let suggested = suggested_name.filter(|n| crate::secret_consumers::is_env_name(n));
        crate::commands::secret_entry::open(
            &app,
            crate::secret_entry::Request {
                name: None,
                suggested,
                purpose: crate::secret_entry::Purpose::Agent {
                    project: Some(project),
                },
                opener: label.clone(),
                prefill: Some(crate::secret_entry::Prefill::new(value)),
                done: crate::commands::secret_entry::tell_opener(app.clone(), label),
            },
        )
    })
    .await
}

/// Answers Writer's own approval of an online run's secrets (Allow once, Always allow, Deny). The
/// decision is the app's: a one-shot ticket for exactly the call that asked, or the project's
/// remembered approval in the keyring. A store that cannot be written keeps the card open.
/// `read_only` is the real folders the user made read-only on the card (stricter than the run
/// asked; anything else in it is ignored).
#[tauri::command]
pub async fn agent_answer_secret_run<R: Runtime>(
    chat_id: ChatId,
    request_id: String,
    answer: SecretRunAnswer,
    read_only: Option<Vec<String>>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .answer_secret_run(
                &label,
                &chat_id,
                &request_id,
                answer,
                &read_only.unwrap_or_default(),
            )
            .map_err(AppError::from)
    })
    .await
}

/// Stops one "allowed for this chat" of a run's secrets: the next run that names them asks again.
#[tauri::command]
pub async fn agent_revoke_chat_allow<R: Runtime>(
    chat_id: ChatId,
    allow_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .revoke_chat_allow(&label, &chat_id, &allow_id)
            .map_err(AppError::from)
    })
    .await
}

#[tauri::command]
pub async fn agent_set_permission_mode<R: Runtime>(
    chat_id: ChatId,
    mode: AgentPermissionMode,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .set_permission_mode(&label, &chat_id, mode)
            .map_err(AppError::from)
    })
    .await
}

#[tauri::command]
pub async fn agent_set_model<R: Runtime>(
    chat_id: ChatId,
    model: Option<String>,
    effort: Option<Effort>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .set_model(&label, &chat_id, model, effort)
            .map_err(AppError::from)
    })
    .await
}

/// "Reload session": restart an idle chat's process with `--resume` so it re-reads skills, MCP
/// servers and settings. `busy` (nothing done) while a turn or a permission card is open.
#[tauri::command]
pub async fn agent_reload<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ReloadOutcome, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .reload(&label, &chat_id)
            .map_err(AppError::from)
    })
    .await
}

#[tauri::command]
pub async fn agent_close<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<HandOff, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .close(&label, &chat_id)
            .map_err(AppError::from)
    })
    .await
}

/// Rebind an open chat to another CLI session; the next spawn `--resume`s it. (Opening a saved
/// chat normally passes `resumeSessionId` to `agent_start` instead.)
#[tauri::command]
pub async fn agent_resume<R: Runtime>(
    chat_id: ChatId,
    session_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .resume(&label, &chat_id, &session_id)
            .map_err(AppError::from)
    })
    .await
}

#[derive(Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotReply {
    pub state: AgentSessionState,
    pub events: Vec<AgentEventEnvelope>,
    /// The chat's "Allow for this chat" list now: session state, not only an event of the ring.
    pub allowances: Vec<crate::agent::events::ChatAllowance>,
    /// The cards a running call waits on now.
    pub card_waits: Vec<crate::agent::events::CardWaitRow>,
    /// The runs the chat has in flight now (a late run goes on after the turn).
    pub runs_in_flight: u32,
}

/// Events with `seq > afterSeq` still in the ring (the last 2,000), plus the current state.
#[tauri::command]
pub async fn agent_snapshot<R: Runtime>(
    chat_id: ChatId,
    after_seq: u64,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<SnapshotReply, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        let sessions = sessions(&app)?;
        let (state, events) = sessions.snapshot(&label, &chat_id, after_seq);
        let allowances = sessions.allowances(&label, &chat_id);
        let card_waits = sessions.card_waits(&label, &chat_id);
        let runs_in_flight = sessions.runs_in_flight(&label, &chat_id) as u32;
        Ok(SnapshotReply {
            state,
            events,
            allowances,
            card_waits,
            runs_in_flight,
        })
    })
    .await
}

/// The diffs of one finished turn, or `null` when the in-memory snapshot is gone (the app was
/// restarted, or the turn was dropped to stay under the memory cap). Spec "Turn changes".
#[tauri::command]
pub async fn agent_turn_changes<R: Runtime>(
    chat_id: ChatId,
    turn_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<TurnChanges>, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || Ok(sessions(&app)?.changes().detail(&chat_id, &turn_id, &root))).await
}

/// The chat's session diff: every note it changed against its first-touch version since Writer
/// started (`null`: the chat has touched no file since). Spec "Turn changes".
#[tauri::command]
pub async fn agent_session_changes<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<SessionChanges>, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || Ok(sessions(&app)?.changes().session_detail(&chat_id, &root))).await
}

/// Undo: restore the pre-turn content of `paths`. One outcome per path; a file that changed since
/// the turn ended is refused, never overwritten. `null` when the snapshot is gone.
#[tauri::command]
pub async fn agent_revert_changes<R: Runtime>(
    chat_id: ChatId,
    turn_id: String,
    paths: Vec<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<Vec<RevertOutcome>>, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        Ok(sessions(&app)?
            .changes()
            .revert(&chat_id, &turn_id, &root, &paths))
    })
    .await
}
