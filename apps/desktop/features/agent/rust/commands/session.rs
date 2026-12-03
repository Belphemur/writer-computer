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
use crate::agent::binary::{self, AgentBinaryInfo};
use crate::agent::cli_launcher;
use crate::agent::events::*;
use crate::agent::ports::InjectAgentsMd;
use crate::agent::session::{Rejected, Sink, StartParams, StartedIds};
use crate::commands::blocking;
use crate::error::AppError;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{Emitter, Manager, Runtime};

fn rejected(r: Rejected) -> AppError {
    AppError::InvalidPath(r.0)
}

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
) -> (Option<crate::managed_skills::UserSkills>, Vec<String>) {
    let none = (None, Vec::new());
    let Ok(sessions) = sessions(app) else {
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
#[specta::specta]
pub async fn agent_detect_binary<R: Runtime>(
    binary_override: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<AgentBinaryInfo, AppError> {
    let override_path = binary_override
        .or_else(|| crate::config::global_string(&app, webview.label(), "agent.binary-path"));
    let spawner = super::super::sessions(&app)?.spawner();
    blocking(move || Ok(binary::detect(&spawner, override_path.as_deref()))).await
}

// the chat, its project, resume id, settings, system prompt and backend, then the two handles
#[allow(clippy::too_many_arguments)]
#[tauri::command]
#[specta::specta]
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
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    let project = project_path.clone();
    let params = StartParams {
        label: label.clone(),
        root: root.clone(),
        request: StartSessionRequest {
            chat_id,
            project_path,
            resume_session_id,
            settings,
            append_system_prompt,
            backend,
        },
        inject_agents_md: inject_setting(&app, &label),
        cli_dir: None,
        skills_bundle: None,
        user_skills: None,
        denied_skills: Vec::new(),
        sink: sink_for(&app, &label),
    };
    blocking(move || {
        let (user_skills, denied_skills) = user_skills(&app, &root, project.as_deref());
        let params = StartParams {
            cli_dir: launcher_dir(&app),
            skills_bundle: skills_bundle(&app),
            user_skills,
            denied_skills,
            ..params
        };
        sessions(&app)?.start(params).map_err(rejected)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn agent_send<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    // `message_id` is the UI's key for the optimistic card; the CLI has no use for it
    let _ = message_id;
    blocking(move || {
        sessions(&app)?
            .send(&label, &chat_id, text, &context)
            .map_err(rejected)
    })
    .await
}

/// A steer: like `agent_send`, but forced into the running turn at once (`priority:"now"`: the
/// running tool or text is aborted) instead of queued after it (spec 3.13). `message_id` is the
/// receipt id the CLI echoes. With no running turn it is an ordinary send.
#[tauri::command]
#[specta::specta]
pub async fn agent_steer<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .steer(&label, &chat_id, &message_id, text, &context)
            .map_err(rejected)
    })
    .await
}

/// A message sent with Enter while a turn runs: written to the CLI at once as a plain line, which
/// it injects after the next tool result or runs after the turn (spec 3.13). `message_id` is the
/// receipt id the CLI echoes (`message-received`). Where no turn can take it, an ordinary send.
#[tauri::command]
#[specta::specta]
pub async fn agent_queue<R: Runtime>(
    chat_id: ChatId,
    message_id: MessageId,
    text: String,
    context: Vec<ContextRef>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .queue_line(&label, &chat_id, &message_id, text, &context)
            .map_err(rejected)
    })
    .await
}

/// Takes a message written by `agent_queue` back before the CLI took it: `true` when it was still
/// waiting and will never run, `false` when the CLI already took it.
#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn agent_cancel<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || sessions(&app)?.cancel(&label, &chat_id).map_err(rejected)).await
}

#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

/// Answers an open question card; `answers` `None` declines it.
#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

/// The user's answer to a secret request card (ADR 2026-12-02 addendum).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SecretAnswer {
    /// Store `value` under the requested name and grant it to the agent.
    Save,
    /// Grant the existing secret of that name to the agent; no value.
    Grant,
    NotNow,
}

/// Answers an open secret request. The name is the request's own (never the card's), the value goes
/// from here straight to the secrets store (the Keychain) and nowhere else: not an event, not the
/// agent's next message, not a log line. A store that cannot be written leaves the request open.
#[tauri::command]
#[specta::specta]
pub async fn agent_answer_secret<R: Runtime>(
    chat_id: ChatId,
    request_id: String,
    answer: SecretAnswer,
    value: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    let consumers = crate::features::live_secret_consumers(&app);
    blocking(move || {
        let sessions = sessions(&app)?;
        let name = sessions
            .open_secret_name(&label, &chat_id, &request_id)
            .map_err(rejected)?;
        let outcome = match answer {
            SecretAnswer::NotNow => SecretOutcome::Declined,
            _ => {
                let consumer = consumers
                    .iter()
                    .find(|c| c.id == crate::secret_consumers::AGENT)
                    .ok_or_else(|| AppError::Io("the agent cannot use secrets right now".into()))?;
                let store = app.state::<crate::plugin_secrets::PluginSecrets>();
                // a plugin can invoke this command too: whatever it would store or grant is
                // confirmed in a native dialog first (`secret_confirm`)
                let confirm = &*app.state::<crate::commands::confirm::ConfirmPort>().0;
                let io = |e: String| AppError::Io(e);
                match answer {
                    SecretAnswer::Save => {
                        let value = value
                            .filter(|v| !v.is_empty())
                            .ok_or_else(|| AppError::Io("enter a value".into()))?;
                        let replaced = crate::secret_confirm::save_from_card(
                            &store, confirm, &name, &value, consumer,
                        )
                        .map_err(io)?;
                        if replaced {
                            SecretOutcome::Replaced
                        } else {
                            SecretOutcome::Saved
                        }
                    }
                    _ => {
                        if !store.list_ids().map_err(io)?.contains(&name) {
                            return Err(AppError::Io("no such secret".into()));
                        }
                        crate::secret_confirm::grant_from_card(&store, confirm, &name, consumer)
                            .map_err(io)?;
                        SecretOutcome::Granted
                    }
                }
            }
        };
        sessions
            .finish_secret(&label, &chat_id, &request_id, outcome)
            .map_err(rejected)
    })
    .await
}

/// Answers Writer's own approval of an online run's secrets (Allow once, Always allow, Deny). The
/// decision is the app's: a one-shot ticket for exactly the call that asked, or the project's
/// remembered approval in the keyring. A store that cannot be written keeps the card open.
#[tauri::command]
#[specta::specta]
pub async fn agent_answer_secret_run<R: Runtime>(
    chat_id: ChatId,
    request_id: String,
    answer: SecretRunAnswer,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        sessions(&app)?
            .answer_secret_run(&label, &chat_id, &request_id, answer)
            .map_err(rejected)
    })
    .await
}

#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

/// "Reload session": restart an idle chat's process with `--resume` so it re-reads skills, MCP
/// servers and settings. `busy` (nothing done) while a turn or a permission card is open.
#[tauri::command]
#[specta::specta]
pub async fn agent_reload<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ReloadOutcome, AppError> {
    let label = webview.label().to_string();
    blocking(move || sessions(&app)?.reload(&label, &chat_id).map_err(rejected)).await
}

#[tauri::command]
#[specta::specta]
pub async fn agent_close<R: Runtime>(
    chat_id: ChatId,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let label = webview.label().to_string();
    blocking(move || sessions(&app)?.close(&label, &chat_id).map_err(rejected)).await
}

/// Rebind an open chat to another CLI session; the next spawn `--resume`s it. (Opening a saved
/// chat normally passes `resumeSessionId` to `agent_start` instead.)
#[tauri::command]
#[specta::specta]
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
            .map_err(rejected)
    })
    .await
}

#[derive(Serialize, specta::Type)]
pub struct SnapshotReply {
    pub state: AgentSessionState,
    pub events: Vec<AgentEventEnvelope>,
}

/// Events with `seq > afterSeq` still in the ring (the last 2,000), plus the current state.
#[tauri::command]
#[specta::specta]
pub async fn agent_snapshot<R: Runtime>(
    chat_id: ChatId,
    after_seq: u64,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<SnapshotReply, AppError> {
    let label = webview.label().to_string();
    blocking(move || {
        let (state, events) = sessions(&app)?.snapshot(&label, &chat_id, after_seq);
        Ok(SnapshotReply { state, events })
    })
    .await
}

/// The diffs of one finished turn, or `null` when the in-memory snapshot is gone (the app was
/// restarted, or the turn was dropped to stay under the memory cap). Spec "Turn changes".
#[tauri::command]
#[specta::specta]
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
#[specta::specta]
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
#[specta::specta]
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
