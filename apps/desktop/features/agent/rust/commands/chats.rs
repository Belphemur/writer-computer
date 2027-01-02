//! Tauri glue for chat history and the persisted permission rules (spec
//! `SPECs/native-agent-spec.md` sections 6.3, 9, 11). The logic lives in `agent/chat_store.rs`
//! and `agent/permission_rules.rs` (Tauri-free); this file resolves the window's workspace root,
//! maps errors and runs the IO through `blocking`. Never logs titles or note text.

use super::root_of;
use crate::agent::backend::{ForgetCtx, HelperCtx};
use crate::agent::branch::{self, BranchError, BranchSummary, Fallback};
use crate::agent::branch_notes::Links;
use crate::agent::chat_store::{
    self, ChatAction, ChatStoreError, ListOptions, ListScope, ReplaySeed, Writes,
};
use crate::agent::events::ChatSummary;
use crate::agent::files::{self, ChatFile};
use crate::agent::pending_delete;
use crate::agent::permission_rules::{self, PermissionRules};
use crate::agent::title;
use crate::commands::blocking;
use crate::error::AppError;
use crate::features;
use crate::features::{host_text, TauriHost};
use crate::state::AppState;
#[cfg(test)]
use crate::state::WorkspaceState;
use crate::vault_ops::VaultOpError;
use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(test)]
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

fn store_err(e: ChatStoreError) -> AppError {
    match e {
        ChatStoreError::Invalid(m) => AppError::InvalidPath(m),
        ChatStoreError::NotFound(m) => AppError::NotFound(m),
        ChatStoreError::Io(m) => AppError::Io(m),
        ChatStoreError::OwnershipChanged { .. } => {
            AppError::Refused(chat_ownership_refused().to_string())
        }
    }
}

/// The stable refusal the pane recognizes when the note on disk is owned by another device
/// (spec 3.1: a note whose owner is another device is read-only on this device). One shared
/// source: `shared/agent-chat-errors.json`.
pub fn chat_ownership_refused() -> &'static str {
    chat_store::ownership_refused_message()
}

/// This device's id resolved from the app data folder (minted once, rotated when the host name
/// changed): the one identity every chat write and check acts as.
fn device_id<R: Runtime>(app: &tauri::AppHandle<R>) -> Option<String> {
    app.path()
        .app_data_dir()
        .ok()
        .and_then(|dir| crate::device::desktop_id(&dir))
}

/// The ownership gate of a read/start/action: refuses a note owned by another device (spec
/// 3.1) and reports whether the note exists on disk (a missing note is left to the save, C8).
pub(crate) fn note_owner_gate(
    root: &Path,
    chat_id: &str,
    device: Option<&str>,
) -> Result<bool, AppError> {
    if device.is_some_and(|d| !chat_store::valid_owner_id(d)) {
        return Err(store_err(ChatStoreError::Invalid(
            "the device id is not a valid one-line device id".into(),
        )));
    }
    let meta = match chat_store::load(root, chat_id) {
        Ok((_, markdown)) => chat_store::meta_from_text(&markdown).map_err(store_err)?,
        Err(ChatStoreError::NotFound(_)) => {
            chat_store::note_missing_hint(root, chat_id);
            return Ok(false);
        }
        Err(e) => return Err(store_err(e)),
    };
    if let Some(meta) = meta {
        chat_store::owner_allows(&meta, device).map_err(store_err)?;
    }
    Ok(true)
}

/// [`note_owner_gate`] for callers that only need the refusal.
pub(crate) fn check_note_owner(
    root: &Path,
    chat_id: &str,
    device: Option<&str>,
) -> Result<(), AppError> {
    note_owner_gate(root, chat_id, device).map(|_| ())
}

/// The body of `agent_save_chat`: ownership refusal, then the store write.
#[allow(clippy::too_many_arguments)]
pub(crate) fn save_chat_in(
    root: &Path,
    chat_id: &str,
    markdown: &str,
    title_hint: Option<&str>,
    expected: &chat_store::ExpectedWriter,
    device: Option<&str>,
    on_write: chat_store::OnWrite,
) -> Result<ChatSummary, AppError> {
    // an empty, whitespace-carrying or malformed device id has no identity to write or claim
    // under: refuse before any write (a new note must not be created unowned only for the claim
    // to fail)
    if device.is_some_and(|d| !chat_store::valid_owner_id(d)) {
        return Err(store_err(ChatStoreError::Invalid(
            "the device id is not a valid one-line device id".into(),
        )));
    }
    let summary = chat_store::save_with_device(
        root, chat_id, markdown, title_hint, expected, device, on_write,
    )
    .map_err(store_err)?;
    // a new (or legacy) note is claimed for this device on its first save (spec 3.1): the
    // ownership write stays in `claim_if_unowned` alone
    if summary.owner.is_none() {
        if let Some(device) = device {
            return chat_store::claim_if_unowned(
                root,
                chat_id,
                device,
                chat_store::now_ms(),
                on_write,
            )
            .map_err(store_err);
        }
    }
    // a note owned by an id this device replaced (a host-name change) is re-claimed with an
    // epoch bump on its next save, so the stale id is fenced off
    if let Some(device) = device {
        if let Some(updated) = chat_store::reclaim_replaced_owner(
            root,
            chat_id,
            device,
            chat_store::now_ms(),
            on_write,
        )
        .map_err(store_err)?
        {
            return Ok(updated);
        }
    }
    Ok(summary)
}

/// What the store tells the watcher about its own writes: each file it changes, renames or
/// removes is Writer's, so the watcher does not echo it back as an outside change (the pane
/// reloads its own saves itself, `chat-editor-sync.ts`). The store reports a path as it acts, so
/// the mark is there before the file system event.
#[cfg(test)]
fn own_writes(state: Arc<WorkspaceState>) -> impl Fn(&Path) {
    move |path| crate::watcher::record_write(&state, path)
}

/// A [`chat_store::Writes`] whose rename of a chat's file goes through `relocate`
/// (`commands::fs::relocate_in_filtered`), the one rename of a vault file: every note that links
/// to the chat is rewritten, like a rename in the sidebar. Chat-note referrers are gated by
/// ownership (`LinkEdits::All(device)`): this device's own and legacy notes are rewritten, a
/// foreign-owned chat note is skipped (the store's child relink stays the safety net). `mark` is
/// told of each file written. The chat's identity is its id, not its name: a move that fails (the
/// index is not ready, a name taken) leaves the links as they are (logged, no text) and the store
/// keeps the file where it is.
struct ThroughIndex<'a> {
    index: Option<&'a crate::index::Index>,
    mark: &'a dyn Fn(&Path),
    device: Option<&'a str>,
}

impl chat_store::Writes for ThroughIndex<'_> {
    fn wrote(&self, path: &Path) {
        (self.mark)(path);
    }

    fn rename(
        &self,
        root: &Path,
        from: &Path,
        to: &Path,
        device: Option<&str>,
    ) -> std::io::Result<bool> {
        let (Some(from), Some(to)) = (from.to_str(), to.to_str()) else {
            return Err(std::io::Error::other("path is not valid UTF-8"));
        };
        let result = crate::commands::fs::relocate_in_filtered(
            root,
            self.index,
            from,
            to,
            crate::relocate::LinkEdits::All(device.or(self.device)),
        )
        .map_err(std::io::Error::other)?;
        if !result.links_updated {
            log::debug!(target: "agent", "agent: a chat was renamed before the index was ready, its links stay");
        } else if result.skipped > 0 {
            log::warn!(target: "agent", "agent: {} link(s) to a renamed chat could not be rewritten", result.skipped);
        }
        Ok(result.links_updated)
    }
}

/// The desktop window's own-write marks: the shared [`chat_store::WindowWrites`] for the
/// window's label/state, plus the Tauri [`ThroughIndex`] rename once the window's index answers.
struct DesktopWindowWrites<R: Runtime> {
    app: AppHandle<R>,
    webview: tauri::Webview<R>,
    device: Option<String>,
    own: chat_store::WindowWrites,
}

impl<R: Runtime> DesktopWindowWrites<R> {
    fn new(app: &AppHandle<R>, webview: &tauri::Webview<R>, device: Option<&str>) -> Self {
        let state = app.state::<AppState>().get_or_create(webview.label());
        Self {
            app: app.clone(),
            webview: webview.clone(),
            device: device.map(str::to_string),
            own: chat_store::WindowWrites::for_state(webview.label(), Some(state)),
        }
    }
}

impl<R: Runtime> Writes for DesktopWindowWrites<R> {
    fn wrote(&self, path: &Path) {
        self.own.wrote(path);
    }

    fn window(&self) -> &str {
        self.own.window()
    }

    fn rename(
        &self,
        root: &Path,
        from: &Path,
        to: &Path,
        device: Option<&str>,
    ) -> std::io::Result<bool> {
        let index = crate::commands::index::window_index(&self.app, &self.webview)
            .ok()
            .map(|(_, index)| index);
        let mark = |p: &Path| self.wrote(p);
        ThroughIndex {
            index: index.as_deref(),
            mark: &mark,
            device: self.device.as_deref(),
        }
        .rename(root, from, to, device)
    }
}

fn vault_err(e: VaultOpError) -> AppError {
    store_err(e.into())
}

#[tauri::command]
pub async fn agent_list_chats<R: Runtime>(
    project_path: Option<String>,
    include_archived: Option<bool>,
    all: Option<bool>,
    query: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<ChatSummary>, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let scope = if all.unwrap_or(false) {
            ListScope::All
        } else {
            ListScope::Project(project_path)
        };
        chat_store::list(
            &root,
            &ListOptions {
                scope,
                include_archived: include_archived.unwrap_or(false),
                query,
            },
        )
        .map_err(store_err)
    })
    .await
}

#[derive(Debug, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct LoadedChat {
    pub summary: ChatSummary,
    pub markdown: String,
    /// A note owned by another device (spec 3.1) is read-only here: the pane disables the
    /// composer and shows the read-only state from the load itself.
    pub read_only: bool,
}

fn loaded_chat(summary: ChatSummary, markdown: String, device: Option<&str>) -> LoadedChat {
    let read_only = match chat_store::meta_from_text(&markdown) {
        Ok(Some(meta)) => chat_store::owner_allows(&meta, device).is_err(),
        _ => true,
    };
    LoadedChat {
        summary,
        markdown,
        read_only,
    }
}

#[tauri::command]
pub async fn agent_load_chat<R: Runtime>(
    chat_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<LoadedChat, AppError> {
    let entered = std::time::Instant::now();
    let short = chat_store::id8(&chat_id);
    log::debug!(target: "agent", "agent: load chat {short} entered");
    let root = root_of(&app, &webview)?;
    let window = webview.label().to_string();
    blocking(move || {
        log::debug!(target: "agent", "agent: load chat {short} started on the blocking pool after {}ms", entered.elapsed().as_millis());
        // resolving the device id may create the app data folder and write the id: it stays on
        // the blocking pool, and it is the same resolver every chat command uses
        let device = device_id(&app);
        let loaded = chat_store::load_for_pane(&root, &chat_id, &window)
            .map(|(summary, markdown)| loaded_chat(summary, markdown, device.as_deref()))
            .map_err(store_err);
        log::debug!(target: "agent", "agent: load chat {short} read in {}ms in all", entered.elapsed().as_millis());
        loaded
    })
    .await
}

/// A read that records nothing: the pane may decline the text (`agent_adopt_chat` is what it
/// calls once it took it).
#[tauri::command]
pub async fn agent_peek_chat<R: Runtime>(
    chat_id: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<LoadedChat, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let device = device_id(&app);
        chat_store::load(&root, &chat_id)
            .map(|(summary, markdown)| loaded_chat(summary, markdown, device.as_deref()))
            .map_err(store_err)
    })
    .await
}

/// The pane took the note's text `markdown` (after a peek): that is what this window holds now,
/// the baseline a later save carries outside link changes against.
#[tauri::command]
pub async fn agent_adopt_chat<R: Runtime>(
    chat_id: String,
    markdown: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    let window = webview.label().to_string();
    blocking(move || {
        chat_store::adopt_for_pane(&root, &chat_id, &window, &markdown);
        Ok(())
    })
    .await
}

#[tauri::command]
pub async fn agent_save_chat<R: Runtime>(
    chat_id: String,
    markdown: String,
    title_hint: Option<String>,
    owner: Option<String>,
    epoch: Option<u32>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChatSummary, AppError> {
    let root = root_of(&app, &webview)?;
    let expected = chat_store::ExpectedWriter::at(owner, epoch);
    blocking(move || {
        // the device-id file read is disk work: keep it on the blocking pool
        let device = device_id(&app);
        let own = DesktopWindowWrites::new(&app, &webview, device.as_deref());
        save_chat_in(
            &root,
            &chat_id,
            &markdown,
            title_hint.as_deref(),
            &expected,
            device.as_deref(),
            &own,
        )
    })
    .await
}

#[derive(Debug, Clone, Copy, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum ChatActionName {
    Rename,
    AutoTitle,
    Pin,
    Unpin,
    Archive,
    Unarchive,
    Delete,
}

impl From<ChatActionName> for ChatAction {
    fn from(a: ChatActionName) -> Self {
        match a {
            ChatActionName::Rename => ChatAction::Rename,
            ChatActionName::AutoTitle => ChatAction::AutoTitle,
            ChatActionName::Pin => ChatAction::Pin,
            ChatActionName::Unpin => ChatAction::Unpin,
            ChatActionName::Archive => ChatAction::Archive,
            ChatActionName::Unarchive => ChatAction::Unarchive,
            ChatActionName::Delete => ChatAction::Delete,
        }
    }
}

/// Rename, pin, archive and delete (to the system Trash). `None` after a delete.
#[tauri::command]
pub async fn agent_chat_action<R: Runtime>(
    chat_id: String,
    action: ChatActionName,
    title: Option<String>,
    owner: Option<String>,
    epoch: Option<u32>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<ChatSummary>, AppError> {
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    let expected = chat_store::ExpectedWriter::at(owner, epoch);
    blocking(move || {
        let device = device_id(&app);
        let own = DesktopWindowWrites::new(&app, &webview, device.as_deref());
        check_note_owner(&root, &chat_id, device.as_deref())?;
        let sessions = super::super::sessions(&app).ok();
        let app_data = app.path().app_data_dir().ok();
        // the backends a feature brings: the one registered list (Claude plus every feature
        // extending `agent.backends`), the same list the gateway host agent offers
        let known: Vec<String> = features::registered_agent_backends();
        chat_action_in(
            sessions.as_deref(),
            (app_data.as_deref(), &known),
            &label,
            &root,
            &chat_id,
            action,
            title.as_deref(),
            &expected,
            device.as_deref(),
            &own,
        )
    })
    .await
}

/// [`agent_chat_action`] without the window: a deleted chat takes its backend's own copy of the
/// session with it (`BackendOps::forget`); archiving, renaming and pinning keep it.
// the window's pieces (sessions, label, write marker) are all separate inputs of one call
#[allow(clippy::too_many_arguments)]
pub(crate) fn chat_action_in(
    sessions: Option<&crate::agent::session::AgentSessions>,
    // where a session that cannot be deleted now is kept, and the backends that may keep one
    pending: (Option<&std::path::Path>, &[String]),
    label: &str,
    root: &std::path::Path,
    chat_id: &str,
    action: ChatActionName,
    title: Option<&str>,
    expected: &chat_store::ExpectedWriter,
    device: Option<&str>,
    on_write: chat_store::OnWrite,
) -> Result<Option<ChatSummary>, AppError> {
    // read before the note goes
    let doomed = matches!(action, ChatActionName::Delete)
        .then(|| session_of(root, chat_id))
        .flatten();
    let done = chat_store::action_with(
        root,
        chat_id,
        action.into(),
        title,
        false,
        expected,
        device,
        on_write,
    )
    .map_err(store_err)?;
    if let Some((backend_id, session_id)) = doomed {
        match sessions.map(|s| s.backend_for(Some(&backend_id))) {
            Some(Ok(backend)) => backend.ops().forget(&ForgetCtx {
                label,
                root,
                session_id: &session_id,
            }),
            // the backend's feature is off: nobody can delete its session now, so the id is kept
            // (core's own file, no feature needed) for the next start of its server for the vault
            _ => {
                if let (Some(dir), known) = pending {
                    pending_delete::record(dir, known, &backend_id, root, &session_id);
                }
            }
        }
    }
    Ok(done)
}

/// The backend and the backend's own session id a chat note holds, `None` for a chat that never
/// ran (nothing to forget) or a note that cannot be read.
fn session_of(root: &std::path::Path, chat_id: &str) -> Option<(String, String)> {
    let (_, markdown) = chat_store::load(root, chat_id).ok()?;
    let meta = chat_store::meta_from_text(&markdown).ok().flatten()?;
    Some((meta.backend?, meta.session_id?))
}

/// Automatic chat title (spec "Automatic chat titles"): one small `claude -p` call for a title,
/// applied through the chat store only while the user has not renamed the chat. Never an error
/// for the user: no live session, a failed call or a refused title all answer `None` and the
/// placeholder title stays. The note must already be saved (the pane flushes first): the title
/// input is read from it, exactly as for "Regenerate title".
#[tauri::command]
pub async fn agent_auto_title<R: Runtime>(
    chat_id: String,
    title_model: Option<String>,
    chat_model: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Option<ChatSummary>, AppError> {
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        let device = device_id(&app);
        let own = DesktopWindowWrites::new(&app, &webview, device.as_deref());
        // never an error for the user: a note owned by another device is quiet too (Ok(None))
        if !auto_title_owner_ok(&root, &chat_id, device.as_deref())? {
            return Ok(None);
        }
        let sessions = super::super::sessions(&app)?;
        let Some(session) = sessions.get(&label, &chat_id).ok() else {
            log::debug!(target: "agent", "agent: no title call (no live session)");
            return Ok(None);
        };
        let Some((program, cwd)) = session.helper_target() else {
            log::debug!(target: "agent", "agent: no title call (no live session)");
            return Ok(None);
        };
        let spawner = sessions.spawner();
        let injected = sessions
            .ports()
            .credentials()
            .injected_env_for(session.backend().id);
        let Some(asker) = session.backend().ops().titler(&HelperCtx {
            spawner: &spawner,
            program: &program,
            cwd: &cwd,
            label: &label,
            root: &root,
            injected_env: &injected,
        }) else {
            return Ok(None);
        };
        // a failed call or an apply failure (the note is gone, a lock error) is quiet
        Ok(title::title_chat(
            &*asker,
            &root,
            &chat_id,
            device.as_deref(),
            title_model.as_deref(),
            title::TitleRequest::Auto {
                chat_model: chat_model.as_deref(),
            },
            &own,
        )
        .inspect_err(|e| log::warn!(target: "agent", "agent: no automatic title applied ({})", title::reason(e)))
        .ok())
    })
    .await
}

/// The quiet ownership gate of `agent_auto_title`: a note owned by another device (or half-owned)
/// answers `false` so the automatic title call is skipped with `Ok(None)`; any other read error
/// stays an error.
fn auto_title_owner_ok(root: &Path, chat_id: &str, device: Option<&str>) -> Result<bool, AppError> {
    match check_note_owner(root, chat_id, device) {
        Ok(()) => Ok(true),
        Err(AppError::Refused(_)) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Why "Regenerate title" did nothing; the history list words each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum RegenerateRefusal {
    /// The chat's program was not found.
    NoBinary,
    /// The chat's agent is switched off (Settings > Features): there is nothing to ask.
    Unavailable,
    /// The chat has no assistant reply yet.
    NoReply,
    /// The call failed or answered nothing usable; the old title stays.
    Failed,
    /// The model's provider failed or refused (a usage or rate limit, a 5xx); the old title stays.
    ProviderFailed,
    /// No usable model to ask (none set, none of the chat's, all switched off).
    NoModel,
}

#[derive(Debug, Serialize, specta::Type)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum RegenerateOutcome {
    Done { summary: Box<ChatSummary> },
    Refused { reason: RegenerateRefusal },
}

/// "Regenerate title" for ANY chat of the vault, open or not (spec "Automatic chat titles"): the
/// same title input and call as the automatic title, applied as `RegenerateTitle` (the user asked,
/// so it replaces even their own title and leaves an automatic one). Needs no live session of the
/// chat: it runs the `claude` program `binary::find` locates. `hint` is the user's guidance for
/// the title (`/regenerate-title <hint>`), never logged. For an open chat the pane flushes
/// its pending save first (the note is the input).
#[tauri::command]
pub async fn agent_regenerate_title<R: Runtime>(
    chat_id: String,
    title_model: Option<String>,
    hint: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<RegenerateOutcome, AppError> {
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        let device = device_id(&app);
        let own = DesktopWindowWrites::new(&app, &webview, device.as_deref());
        check_note_owner(&root, &chat_id, device.as_deref())?;
        let sessions = super::super::sessions(&app)?;
        let (summary, markdown) = chat_store::load(&root, &chat_id).map_err(store_err)?;
        let cwd = sessions
            .ports()
            .project()
            .resolve_cwd(&root, summary.project_path.as_deref())
            .map_err(AppError::InvalidPath)?;
        // the chat's own backend writes its title (a backend that is off has no program to run)
        let note_backend = chat_store::meta_from_text(&markdown)
            .ok()
            .flatten()
            .and_then(|m| m.backend);
        let refused = |reason| Ok(RegenerateOutcome::Refused { reason });
        let Ok(backend) = sessions.backend_for(note_backend.as_deref()) else {
            return refused(RegenerateRefusal::Unavailable);
        };
        let override_path = host_text(
            &TauriHost::for_workspace(&app),
            &label,
            backend.ops().binary_setting(),
        );
        let spawner = sessions.spawner();
        let Some(program) = backend.ops().find(&spawner, override_path.as_deref()) else {
            return refused(RegenerateRefusal::NoBinary);
        };
        let injected = sessions.ports().credentials().injected_env_for(backend.id);
        let Some(asker) = backend.ops().titler(&HelperCtx {
            spawner: &spawner,
            program: &program,
            cwd: &cwd,
            label: &label,
            root: &root,
            injected_env: &injected,
        }) else {
            return refused(RegenerateRefusal::NoBinary);
        };
        let result = title::title_chat(
            &*asker,
            &root,
            &chat_id,
            device.as_deref(),
            title_model.as_deref(),
            title::TitleRequest::Regenerate {
                hint: hint.as_deref(),
            },
            &own,
        );
        if let Err(e) = &result {
            log::warn!(target: "agent", "agent: regenerate title refused ({})", title::reason(e));
        }
        Ok(match result {
            Ok(summary) => RegenerateOutcome::Done {
                summary: Box::new(summary),
            },
            Err(title::TitleError::NoReply) => RegenerateOutcome::Refused {
                reason: RegenerateRefusal::NoReply,
            },
            Err(title::TitleError::Failed(why)) => RegenerateOutcome::Refused {
                reason: match why {
                    title::TitleFailure::NoModel => RegenerateRefusal::NoModel,
                    title::TitleFailure::Provider => RegenerateRefusal::ProviderFailed,
                    title::TitleFailure::Rejected => RegenerateRefusal::Failed,
                    title::TitleFailure::Other => RegenerateRefusal::Failed,
                },
            },
            Err(title::TitleError::Store(e)) => return Err(store_err(e)),
        })
    })
    .await
}

/// The summary a branched chat starts from (ADR 2026-12-01, spec "Chat branching"): the chat's own
/// agent writes it from the saved note, up to and including `up_to` (a message id; `None`: the
/// whole chat), as one side request like the title; when it cannot answer the result is the capped
/// replay of the note and says so. Needs no live session and never touches the chat's transcript
/// (the pane flushes its pending save first: the note is the input). `title_model` is the user's
/// cheap-tier model, as for the title. `replay_only` skips the agent (the pane's Cancel).
#[tauri::command]
pub async fn agent_branch_summary<R: Runtime>(
    chat_id: String,
    up_to: Option<String>,
    title_model: Option<String>,
    replay_only: Option<bool>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<BranchSummary, AppError> {
    let root = root_of(&app, &webview)?;
    let label = webview.label().to_string();
    blocking(move || {
        let sessions = super::super::sessions(&app)?;
        let (summary, markdown) = chat_store::load(&root, &chat_id).map_err(store_err)?;
        let cwd = sessions
            .ports()
            .project()
            .resolve_cwd(&root, summary.project_path.as_deref())
            .map_err(AppError::InvalidPath)?;
        // the chat's own backend writes it (a backend that is off or has no program: the replay)
        let note_backend = chat_store::meta_from_text(&markdown)
            .ok()
            .flatten()
            .and_then(|m| m.backend);
        let spawner = sessions.spawner();
        let backend = sessions.backend_for(note_backend.as_deref()).ok();
        let program = backend.as_ref().and_then(|b| {
            let override_path = host_text(
                &TauriHost::for_workspace(&app),
                &label,
                b.ops().binary_setting(),
            );
            b.ops().find(&spawner, override_path.as_deref())
        });
        let injected = backend
            .as_ref()
            .map(|b| sessions.ports().credentials().injected_env_for(b.id))
            .unwrap_or_default();
        let asker = match (&backend, &program) {
            // the pane cancelled the agent's call (it cannot be stopped: its late result is
            // dropped there) and asks for the replay alone, which asks nobody
            _ if replay_only == Some(true) => Err(Fallback::Cancelled),
            (None, _) => Err(Fallback::Unavailable),
            (Some(_), None) => Err(Fallback::NoProgram),
            (Some(b), Some(program)) => Ok(b.ops().titler(&HelperCtx {
                spawner: &spawner,
                program,
                cwd: &cwd,
                label: &label,
                root: &root,
                injected_env: &injected,
            }))
            .and_then(|a| a.ok_or(Fallback::NoProgram)),
        };
        let asker = asker.as_ref().map(|b| &**b).map_err(|f| *f);
        // the vault's link rule needs the index; without a ready one the notes list names files
        let paths = crate::commands::index::window_index(&app, &webview)
            .ok()
            .map(|(_, index)| index)
            .filter(|index| index.is_ready())
            .and_then(|index| index.cached_paths().ok());
        branch::summarize(
            asker,
            &root,
            &chat_id,
            up_to.as_deref(),
            title_model.as_deref(),
            None,
            Links {
                paths: paths.as_deref(),
                tools: backend.as_ref().map(|b| b.tools()),
            },
        )
        .map_err(|e| {
            log::warn!(target: "agent", "agent: no branch summary ({})", branch::reason(&e));
            match e {
                BranchError::Store(e) => store_err(e),
                BranchError::NoSuchMessage => AppError::NotFound("that message".into()),
                BranchError::Empty => {
                    AppError::Refused("The chat has nothing to summarize yet".into())
                }
            }
        })
    })
    .await
}

/// The chat a chat note is, from its vault-relative path (a search hit): opened in the pane by the
/// caller.
#[tauri::command]
pub async fn agent_chat_by_path<R: Runtime>(
    path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChatSummary, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || chat_store::summary_of_path(&root, &path).map_err(store_err)).await
}

/// The capped replay text for a new CLI session when the old one is gone (spec section 9).
/// Not in `AgentCommandMap` of the contract; added for the runner/store glue.
#[tauri::command]
pub async fn agent_chat_replay<R: Runtime>(
    chat_id: String,
    max_tokens: Option<usize>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ReplaySeed, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let (_, markdown) = chat_store::load(&root, &chat_id).map_err(store_err)?;
        Ok(chat_store::replay_seed(
            &markdown,
            max_tokens.unwrap_or(chat_store::DEFAULT_REPLAY_TOKENS),
        ))
    })
    .await
}

/// A saved chat image, with the folder it sits in granted to the asset protocol first, so the
/// thumbnail and the image tab can load it (the folder is hidden).
fn served<R: Runtime>(app: &AppHandle<R>, saved: crate::attachments::Saved) -> ChatFile {
    if let Some(dir) = saved.abs_path.parent() {
        crate::commands::workspace::allow_chat_assets_dir(app, dir);
    }
    ChatFile::from(saved)
}

/// Saves a pasted or browser-dropped image (bytes as base64) into the chat's hidden `assets/`
/// folder; the composer then attaches the returned path (spec "Images in the composer").
#[tauri::command]
pub async fn agent_save_chat_file<R: Runtime>(
    project_path: Option<String>,
    name: String,
    data_base64: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChatFile, AppError> {
    use base64::Engine as _;
    let root = root_of(&app, &webview)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|_| AppError::InvalidPath("the image data is not valid base64".into()))?;
    blocking(move || {
        files::save_bytes(&root, project_path.as_deref(), &name, &bytes)
            .map(|saved| served(&app, saved))
            .map_err(|e| AppError::Refused(e.to_string()))
    })
    .await
}

/// A file or folder dropped from Finder (absolute path), any type: copied into the chat's `assets/`
/// folder, or, already in the vault, returned to be referenced in place (`files::import_path`).
#[tauri::command]
pub async fn agent_import_chat_file<R: Runtime>(
    project_path: Option<String>,
    source_path: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<ChatFile, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let file = files::import_path(
            &root,
            project_path.as_deref(),
            std::path::Path::new(&source_path),
        )
        .map_err(AppError::InvalidPath)?;
        if file.copied {
            if let Some(dir) = root.join(&file.path).parent() {
                crate::commands::workspace::allow_chat_assets_dir(&app, dir);
            }
        }
        Ok(file)
    })
    .await
}

#[tauri::command]
pub async fn agent_permission_rules<R: Runtime>(
    project_path: Option<String>,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<PermissionRules, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        permission_rules::read_rules(&root, project_path.as_deref()).map_err(vault_err)
    })
    .await
}

#[tauri::command]
pub async fn agent_remove_permission_rule<R: Runtime>(
    project_path: Option<String>,
    rule: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        permission_rules::remove_rule(&root, project_path.as_deref(), &rule).map_err(vault_err)
    })
    .await
}

/// One of Writer's own saved "Always allow" rules for shell commands, as Settings lists it: the
/// project (vault-relative, empty for the vault's own) and the rule as the card offered it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ShellRule {
    pub project: String,
    pub rule: String,
}

/// The saved rules (`(project path, rule)`) of the projects inside `root`, project by vault-relative
/// path. A project outside the vault is another vault's.
fn shell_rules_in(root: &Path, all: Vec<(String, String)>) -> Vec<ShellRule> {
    all.into_iter()
        .filter_map(|(project, rule)| {
            let rel = Path::new(&project).strip_prefix(root).ok()?;
            Some(ShellRule {
                project: rel.to_string_lossy().into_owned(),
                rule,
            })
        })
        .collect()
}

/// The key the store holds a project under: the one the chat's `cwd` makes (`ApprovalsPort`).
fn shell_rule_project(root: &Path, project: &str) -> String {
    let path = if project.is_empty() {
        root.to_path_buf()
    } else {
        root.join(project)
    };
    path.to_string_lossy().into_owned()
}

fn secrets_of<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<tauri::State<'_, crate::plugin_secrets::PluginSecrets>, AppError> {
    app.try_state::<crate::plugin_secrets::PluginSecrets>()
        .ok_or_else(|| AppError::Io("no secret store".into()))
}

/// Writer's own saved shell rules of this vault's projects, both backends (ADR 2026-12-02, point 3).
#[tauri::command]
pub async fn agent_shell_rules<R: Runtime>(
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<Vec<ShellRule>, AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        let all = secrets_of(&app)?.shell_rule_list().map_err(AppError::Io)?;
        Ok(shell_rules_in(&root, all))
    })
    .await
}

/// Removes one saved shell rule (Settings' Remove): the next call that it covered asks again.
#[tauri::command]
pub async fn agent_remove_shell_rule<R: Runtime>(
    project: String,
    rule: String,
    webview: tauri::Webview<R>,
    app: tauri::AppHandle<R>,
) -> Result<(), AppError> {
    let root = root_of(&app, &webview)?;
    blocking(move || {
        secrets_of(&app)?
            .shell_rule_revoke(&shell_rule_project(&root, &project), &rule)
            .map_err(AppError::Io)
    })
    .await
}

#[cfg(test)]
mod shell_rule_tests {
    use super::*;

    #[test]
    fn only_the_rules_of_projects_inside_the_vault_are_listed_by_relative_path() {
        let root = Path::new("/v");
        let all = vec![
            ("/v".to_string(), "ls:*".to_string()),
            ("/v/Projects/A".to_string(), "git status:*".to_string()),
            ("/other".to_string(), "rm:*".to_string()),
            ("/vault2/P".to_string(), "x:*".to_string()),
        ];
        assert_eq!(
            shell_rules_in(root, all),
            [
                ShellRule {
                    project: String::new(),
                    rule: "ls:*".into()
                },
                ShellRule {
                    project: "Projects/A".into(),
                    rule: "git status:*".into()
                },
            ]
        );
        // the key a removal builds is the key the chat's cwd made
        assert_eq!(shell_rule_project(root, ""), "/v");
        assert_eq!(shell_rule_project(root, "Projects/A"), "/v/Projects/A");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::backend::{Backend, BackendOps};
    use crate::agent::binary::AgentBinaryInfo;
    use crate::agent::claude_adapter::ClaudeAdapter;
    use crate::agent::events::McpServerStatus;
    use crate::agent::session::{AgentSessions, Timing};
    use crate::agent::title::TitleAsker;
    use crate::agent::transport::{Transport, TransportInit};
    use crate::features::scope::Spawner;
    use parking_lot::Mutex;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::Duration;

    const ID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

    /// A backend that only records which sessions it was told to forget.
    struct Recorder(Arc<Mutex<Vec<String>>>);

    impl BackendOps for Recorder {
        fn label(&self) -> &'static str {
            "A test"
        }

        fn setting_keys(&self) -> &'static crate::agent::backend::SettingKeys {
            crate::agent::backend::SettingKeys::of_a_test()
        }
        fn find(&self, _: &Spawner, _: Option<&str>) -> Option<PathBuf> {
            None
        }
        fn detect(&self, _: &Spawner, _: Option<&str>, _: &[(String, String)]) -> AgentBinaryInfo {
            unreachable!("not used by a chat action")
        }
        fn skills_installed(&self, _: &Path) -> bool {
            false
        }
        fn session_id_ok(&self, _: &str) -> bool {
            true
        }
        fn mcp_switches(&self) -> Option<crate::agent::mcp_menu::SwitchSpec> {
            Some(crate::agent::backend::FAKE_SWITCHES)
        }
        fn mcp_list(
            &self,
            _: &HelperCtx<'_>,
            _: &dyn crate::agent::config_sync::McpProbe,
        ) -> Result<Vec<McpServerStatus>, String> {
            Ok(vec![])
        }
        fn connect(&self, _: TransportInit) -> Result<Arc<dyn Transport>, String> {
            Err("not used".into())
        }
        fn titler<'a>(&self, _: &HelperCtx<'a>) -> Option<Box<dyn TitleAsker + 'a>> {
            None
        }
        fn forget(&self, ctx: &ForgetCtx<'_>) {
            self.0.lock().push(ctx.session_id.to_string());
        }
    }

    fn timing() -> Timing {
        Timing {
            cancel_grace: Duration::from_millis(500),
            close_grace: Duration::from_secs(60),
            term_to_kill: Duration::from_secs(60),
            idle_after: Duration::from_secs(1800),
            reaper_every: Duration::from_secs(60),
            config_debounce: Duration::from_millis(150),
            mcp_backoff: [Duration::from_millis(200); 3],
            mcp_probe_timeout: Duration::from_secs(5),
            steer_ack: Duration::from_millis(400),
            unqueue_ack: Duration::from_millis(1500),
            route_grace: Duration::from_secs(300),
            hook_answer_wait: Duration::from_secs(10),
            turn_started_limit: Duration::from_secs(10),
        }
    }

    fn sessions(forgotten: &Arc<Mutex<Vec<String>>>) -> AgentSessions {
        let sessions = AgentSessions::with_timing(timing());
        let log = Arc::clone(forgotten);
        sessions
            .points()
            .provide_raw(&crate::agent::api::BACKENDS, "fake-feature", move |id| {
                (id == "fake").then(|| {
                    Arc::new(Backend::new(
                        "fake",
                        &ClaudeAdapter,
                        Arc::new(Recorder(Arc::clone(&log))),
                    ))
                })
            });
        sessions
    }

    /// The golden chat note, saved in a vault as a chat of the fake backend.
    fn vault_with_chat() -> (tempfile::TempDir, PathBuf) {
        vault_with_chat_of("fake")
    }

    fn vault_with_chat_of(backend: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let note = include_str!("../../../../tests/fixtures/agent-chat-notes/basic.md")
            .replace(
                "writer-chat-backend: claude",
                &format!("writer-chat-backend: {backend}"),
            )
            .replace(
                &format!("writer-chat-session-id: {ID}"),
                "writer-chat-session-id: ses_abc123",
            );
        chat_store::save(&root, ID, &note, None).unwrap();
        (dir, root)
    }

    #[test]
    fn auto_title_on_a_foreign_owned_note_is_quiet() {
        let (_dir, root) = vault_with_chat();
        chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &chat_store::Quiet).unwrap();
        assert!(
            !auto_title_owner_ok(&root, ID, Some("dev-b")).unwrap(),
            "a foreign-owned note answers Ok(None), never an error"
        );
        assert!(auto_title_owner_ok(&root, ID, Some("dev-a")).unwrap());
    }

    #[test]
    fn deleting_a_chat_has_its_backend_forget_the_session_and_archiving_does_not() {
        let forgotten = Arc::new(Mutex::new(Vec::new()));
        let sessions = sessions(&forgotten);
        let (_dir, root) = vault_with_chat();
        // archive, rename and pin keep the backend's session
        for action in [
            ChatActionName::Archive,
            ChatActionName::Unarchive,
            ChatActionName::Pin,
        ] {
            chat_action_in(
                Some(&sessions),
                (None, &[]),
                "main",
                &root,
                ID,
                action,
                None,
                &chat_store::ExpectedWriter::none(),
                None,
                &chat_store::Quiet,
            )
            .unwrap();
        }
        chat_action_in(
            Some(&sessions),
            (None, &[]),
            "main",
            &root,
            ID,
            ChatActionName::Rename,
            Some("Renamed"),
            &chat_store::ExpectedWriter::none(),
            None,
            &chat_store::Quiet,
        )
        .unwrap();
        assert!(forgotten.lock().is_empty(), "nothing is forgotten yet");
        // delete: the session the note named is forgotten, once, after the note went
        let done = chat_action_in(
            Some(&sessions),
            (None, &[]),
            "main",
            &root,
            ID,
            ChatActionName::Delete,
            None,
            &chat_store::ExpectedWriter::none(),
            None,
            &chat_store::Quiet,
        )
        .unwrap();
        assert!(done.is_none());
        assert_eq!(*forgotten.lock(), ["ses_abc123"]);
        assert!(chat_store::load(&root, ID).is_err());
    }

    #[test]
    fn deleting_a_chat_of_a_backend_that_is_off_deletes_the_note_and_keeps_its_session_to_delete() {
        let (_dir, root) = vault_with_chat();
        let data = tempfile::tempdir().unwrap();
        // no feature answers for "fake": it is off
        let sessions = AgentSessions::with_timing(timing());
        chat_action_in(
            Some(&sessions),
            (Some(data.path()), &["fake".to_string()]),
            "main",
            &root,
            ID,
            ChatActionName::Delete,
            None,
            &chat_store::ExpectedWriter::none(),
            None,
            &chat_store::Quiet,
        )
        .unwrap();
        assert!(chat_store::load(&root, ID).is_err());
        // the session id waits for the backend's next server for this vault, outside the vault
        let owed = pending_delete::PendingDeletes::new(data.path().join("fake"))
            .take(&pending_delete::vault_id(&root));
        assert_eq!(owed, ["ses_abc123"]);
        assert!(std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .all(|e| !e.file_name().to_string_lossy().contains("pending")));
    }

    #[test]
    fn a_chat_note_naming_a_traversal_or_unknown_backend_keeps_nothing() {
        for backend in ["../../escape", "unlisted", "a/b"] {
            let (_dir, root) = vault_with_chat_of(backend);
            let outer = tempfile::tempdir().unwrap();
            let data = outer.path().join("data");
            std::fs::create_dir_all(&data).unwrap();
            let sessions = AgentSessions::with_timing(timing());
            chat_action_in(
                Some(&sessions),
                (Some(&data), &["fake".to_string()]),
                "main",
                &root,
                ID,
                ChatActionName::Delete,
                None,
                &chat_store::ExpectedWriter::none(),
                None,
                &chat_store::Quiet,
            )
            .unwrap();
            assert!(
                chat_store::load(&root, ID).is_err(),
                "{backend}: the note went"
            );
            assert!(
                std::fs::read_dir(&data).unwrap().next().is_none(),
                "{backend}: nothing was kept"
            );
            assert!(
                std::fs::read_dir(outer.path()).unwrap().count() == 1,
                "{backend}: nothing outside the data folder"
            );
        }
    }
    const CHILD: &str = "aaaaaaaa-0000-4000-8000-00000000000c";

    fn fresh_state() -> Arc<WorkspaceState> {
        Arc::new(WorkspaceState::default())
    }

    fn mine(state: &WorkspaceState, root: &Path, rel: &str) -> bool {
        crate::watcher::is_self_write(state, &root.join(rel))
    }

    #[test]
    fn opening_a_legacy_note_does_not_claim_it_and_the_first_save_claims_it() {
        let (_dir, root) = vault_with_chat();
        // a read never claims: the legacy note stays unowned until the first save
        let before = chat_store::load(&root, ID).unwrap().1;
        assert!(chat_store::meta_from_text(&before)
            .unwrap()
            .unwrap()
            .owner
            .is_none());
        let loaded = loaded_chat(
            chat_store::load(&root, ID).unwrap().0,
            before.clone(),
            Some("dev-a"),
        );
        assert!(!loaded.read_only, "a legacy note is writable by any device");
        assert_eq!(chat_store::load(&root, ID).unwrap().1, before);
        // the first save claims it for this device (epoch 1)
        let claimed = save_chat_in(
            &root,
            ID,
            &before,
            None,
            &chat_store::ExpectedWriter::none(),
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(claimed.owner.as_deref(), Some("dev-a"));
        assert_eq!(claimed.owner_epoch, Some(1));
        let claimed = chat_store::load(&root, ID).unwrap().1;
        let meta = chat_store::meta_from_text(&claimed).unwrap().unwrap();
        assert_eq!(meta.owner.as_deref(), Some("dev-a"));
        assert_eq!(meta.owner_epoch, Some(1));
        // loading the note as another device reports read-only
        let other = loaded_chat(
            chat_store::load(&root, ID).unwrap().0,
            claimed.clone(),
            Some("dev-b"),
        );
        assert!(other.read_only);
        // dev-b passing the loaded dev-a/1 expectation back is refused and writes nothing
        let incoming = claimed.replace("Plan the Q4 review", "Stolen title");
        let expected = chat_store::ExpectedWriter::at(Some("dev-a".into()), Some(1));
        let err = save_chat_in(
            &root,
            ID,
            &incoming,
            None,
            &expected,
            Some("dev-b"),
            &chat_store::Quiet,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::Refused(_)), "{err:?}");
        assert_eq!(chat_store::load(&root, ID).unwrap().1, claimed);
        let err = check_note_owner(&root, ID, Some("dev-b")).unwrap_err();
        assert!(matches!(err, AppError::Refused(_)), "{err:?}");
        // the owner device itself may save
        save_chat_in(
            &root,
            ID,
            &incoming,
            None,
            &expected,
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap();
        let (meta, _) = chat_store::parse_note(&chat_store::load(&root, ID).unwrap().1).unwrap();
        assert_eq!(meta.title, "Stolen title");
        assert_eq!(meta.owner.as_deref(), Some("dev-a"));
    }

    #[test]
    fn a_non_owner_device_cannot_start_a_session_or_rewrite_a_note() {
        let (_dir, root) = vault_with_chat();
        chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &chat_store::Quiet).unwrap();
        let before = chat_store::load(&root, ID).unwrap().1;
        let before_path = chat_store::find(&root, ID).unwrap().unwrap();

        let err = check_note_owner(&root, ID, Some("dev-b")).unwrap_err();
        assert!(
            matches!(&err, AppError::Refused(m) if m == chat_ownership_refused()),
            "{err:?}"
        );
        assert_eq!(chat_store::load(&root, ID).unwrap().1, before);
        assert_eq!(chat_store::find(&root, ID).unwrap().unwrap(), before_path);

        // the starter refuses the same way, the owner and a legacy note pass
        assert!(matches!(
            check_note_owner(&root, ID, Some("dev-b")),
            Err(AppError::Refused(_))
        ));
        assert!(check_note_owner(&root, ID, Some("dev-a")).is_ok());
        let (_dir2, legacy) = vault_with_chat();
        assert!(check_note_owner(&legacy, ID, Some("dev-b")).is_ok());
        assert!(check_note_owner(&legacy, ID, None).is_ok());
    }

    #[test]
    fn save_chat_in_claims_a_new_or_legacy_note_for_this_device() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let id = "aaaaaaaa-0000-4000-8000-00000000000c";
        let note =
            include_str!("../../../../tests/fixtures/agent-chat-notes/basic.md").replace(ID, id);
        let s = save_chat_in(
            &root,
            id,
            &note,
            None,
            &chat_store::ExpectedWriter::none(),
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(s.owner.as_deref(), Some("dev-a"));
        assert_eq!(s.owner_epoch, Some(1));
        let disk = chat_store::load(&root, id).unwrap().1;
        let meta = chat_store::meta_from_text(&disk).unwrap().unwrap();
        assert_eq!(meta.owner.as_deref(), Some("dev-a"));
        assert_eq!(meta.owner_epoch, Some(1));
        // a following save with the claimed expectation succeeds
        let next = disk.replace("Plan the Q4 review", "Claimed title");
        let s2 = save_chat_in(
            &root,
            id,
            &next,
            None,
            &chat_store::ExpectedWriter::at(Some("dev-a".into()), Some(1)),
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(s2.title, "Claimed title");
        assert_eq!(s2.owner.as_deref(), Some("dev-a"));
        // dev-b on the owned note is still refused and writes nothing
        let before = chat_store::load(&root, id).unwrap().1;
        let err = save_chat_in(
            &root,
            id,
            &before.replace("Claimed title", "Stolen"),
            None,
            &chat_store::ExpectedWriter::at(Some("dev-a".into()), Some(1)),
            Some("dev-b"),
            &chat_store::Quiet,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::Refused(_)), "{err:?}");
        assert_eq!(chat_store::load(&root, id).unwrap().1, before);

        // an existing legacy note is claimed the same way when saved by the device
        let (_dir2, legacy_root) = vault_with_chat();
        let legacy_before = chat_store::load(&legacy_root, ID).unwrap().1;
        assert!(chat_store::meta_from_text(&legacy_before)
            .unwrap()
            .unwrap()
            .owner
            .is_none());
        let legacy_next = legacy_before.replace("Plan the Q4 review", "Legacy claimed");
        let ls = save_chat_in(
            &legacy_root,
            ID,
            &legacy_next,
            None,
            &chat_store::ExpectedWriter::none(),
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(ls.owner.as_deref(), Some("dev-a"));
        assert_eq!(ls.owner_epoch, Some(1));
        let lmeta = chat_store::meta_from_text(&chat_store::load(&legacy_root, ID).unwrap().1)
            .unwrap()
            .unwrap();
        assert_eq!(lmeta.owner.as_deref(), Some("dev-a"));
        assert_eq!(lmeta.owner_epoch, Some(1));
    }

    #[test]
    fn the_ownership_refusal_reads_the_one_shared_string() {
        let shared: serde_json::Value =
            serde_json::from_str(include_str!("../../../../shared/agent-chat-errors.json"))
                .unwrap();
        let expected = &shared["ownershipRefused"];
        assert_eq!(
            chat_ownership_refused().to_string(),
            expected.as_str().unwrap()
        );
        let refused =
            serde_json::to_value(AppError::Refused(chat_ownership_refused().to_string())).unwrap();
        assert_eq!(&refused, expected);
        let mapped = serde_json::to_value(store_err(ChatStoreError::OwnershipChanged {
            owner: Some("dev-a".into()),
            epoch: Some(1),
        }))
        .unwrap();
        assert_eq!(&mapped, expected);
        // the distinct missing-note error is its own shared string, never the handoff message
        let expected_missing = shared["notFound"].as_str().unwrap();
        assert_eq!(chat_store::chat_missing_message(), expected_missing);
        assert_ne!(expected_missing, expected.as_str().unwrap());
        let missing = store_err(ChatStoreError::NotFound(
            chat_store::chat_missing_message().to_string(),
        ));
        assert!(matches!(missing, AppError::NotFound(_)));
        assert!(
            missing.to_string().contains(expected_missing),
            "{missing:?}"
        );
    }

    #[test]
    fn a_missing_chat_note_is_not_reported_as_an_ownership_handoff() {
        let (_dir, root) = vault_with_chat();
        chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &chat_store::Quiet).unwrap();
        let before = chat_store::load(&root, ID).unwrap().1;
        let path = chat_store::find(&root, ID).unwrap().unwrap();
        std::fs::remove_file(&path).unwrap();
        let err = save_chat_in(
            &root,
            ID,
            &before.replace("Plan the Q4 review", "Lost"),
            None,
            &chat_store::ExpectedWriter::at(Some("dev-a".into()), Some(1)),
            Some("dev-a"),
            &chat_store::Quiet,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)), "{err:?}");
        assert!(err.to_string().contains(chat_store::chat_missing_message()));
        assert!(!err
            .to_string()
            .contains(chat_store::ownership_refused_message()));
        // the note is not recreated behind the pane's back
        assert!(chat_store::find(&root, ID).unwrap().is_none());
    }

    #[test]
    fn a_saved_chat_note_is_marked_as_the_windows_own_write() {
        let (_dir, root) = vault_with_chat();
        let state = fresh_state();
        let note = chat_store::load(&root, ID).unwrap().1;
        // a first save of another chat, and a save of the existing one
        let other = note.replace(ID, CHILD);
        let s = chat_store::save_with(
            &root,
            CHILD,
            &other,
            None,
            &chat_store::ExpectedWriter::none(),
            &own_writes(state.clone()),
        )
        .unwrap();
        assert!(mine(&state, &root, &s.path));
        let again = fresh_state();
        let s = chat_store::save_with(
            &root,
            ID,
            &note,
            None,
            &chat_store::ExpectedWriter::none(),
            &own_writes(again.clone()),
        )
        .unwrap();
        assert!(mine(&again, &root, &s.path));
        // nothing was marked that was not written
        assert!(!mine(&again, &root, "Projects/Demo/other.md"));
    }

    #[test]
    fn save_chat_in_refuses_an_empty_device_id_before_any_write() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Projects/Demo")).unwrap();
        let id = "aaaaaaaa-0000-4000-8000-00000000000d";
        let note =
            include_str!("../../../../tests/fixtures/agent-chat-notes/basic.md").replace(ID, id);
        for bad in ["", "   ", "\t "] {
            let err = save_chat_in(
                &root,
                id,
                &note,
                None,
                &chat_store::ExpectedWriter::none(),
                Some(bad),
                &chat_store::Quiet,
            )
            .unwrap_err();
            assert!(matches!(err, AppError::InvalidPath(_)), "{bad:?}: {err:?}");
            assert!(
                chat_store::find(&root, id).unwrap().is_none(),
                "no note for {bad:?}"
            );
        }
        // an existing legacy note is refused too and its bytes stay untouched
        let (_dir2, legacy_root) = vault_with_chat();
        let before = chat_store::load(&legacy_root, ID).unwrap().1;
        let changed = before.replace("Plan the Q4 review", "Bad device title");
        let err = save_chat_in(
            &legacy_root,
            ID,
            &changed,
            None,
            &chat_store::ExpectedWriter::none(),
            Some("  "),
            &chat_store::Quiet,
        )
        .unwrap_err();
        assert!(matches!(err, AppError::InvalidPath(_)), "{err:?}");
        assert_eq!(chat_store::load(&legacy_root, ID).unwrap().1, before);
        // None still saves and leaves the note unowned
        let s = save_chat_in(
            &root,
            id,
            &note,
            None,
            &chat_store::ExpectedWriter::none(),
            None,
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(s.owner, None);
        assert_eq!(s.owner_epoch, None);
        let disk = chat_store::load(&root, id).unwrap().1;
        assert!(chat_store::meta_from_text(&disk)
            .unwrap()
            .unwrap()
            .owner
            .is_none());
    }

    #[test]
    fn a_rename_with_no_index_marks_the_old_and_new_name_and_the_children_the_store_relinks() {
        let (_dir, root) = vault_with_chat();
        let note = chat_store::load(&root, ID).unwrap().1;
        // a child of the chat: it names its parent by id
        let child = note.replace(ID, CHILD).replacen(
            "---\n",
            &format!("---\nwriter-chat-parent: {ID}\n"),
            1,
        );
        let kid = chat_store::save(&root, CHILD, &child, None).unwrap();
        let old = chat_store::load(&root, ID).unwrap().0.path;
        let state = fresh_state();
        let done = chat_action_in(
            None,
            (None, &[]),
            "main",
            &root,
            ID,
            ChatActionName::Rename,
            Some("A brand new name"),
            &chat_store::ExpectedWriter::none(),
            None,
            &own_writes(state.clone()),
        )
        .unwrap()
        .unwrap();
        assert_ne!(done.path, old, "the file followed the title");
        assert!(mine(&state, &root, &old), "the old name");
        assert!(mine(&state, &root, &done.path), "the new name");
        // with no index the store relinks the child itself: its own write (with an index,
        // `relocate` rewrites it and the watcher reports it, see the test above)
        assert!(mine(&state, &root, &kid.path), "the relinked child");
        // a pin writes the note too; a chat that was not touched is not marked
        let pinned = fresh_state();
        chat_action_in(
            None,
            (None, &[]),
            "main",
            &root,
            ID,
            ChatActionName::Pin,
            None,
            &chat_store::ExpectedWriter::none(),
            None,
            &own_writes(pinned.clone()),
        )
        .unwrap();
        assert!(mine(&pinned, &root, &done.path));
        assert!(!mine(&pinned, &root, &kid.path));
    }

    /// A vault with the golden chat (of `backend`), an index over it and a note that links to the
    /// chat by its file name.
    fn vault_with_linked_chat(
        backend: &str,
        in_project: bool,
        ready: bool,
    ) -> (
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
        crate::index::Index,
        String,
    ) {
        let (dir, root) = vault_with_chat_of(backend);
        if !in_project {
            // a chat without a project lives in `.writer/chats`
            let (_, text) = chat_store::load(&root, ID).unwrap();
            let loose = text.replace("writer-chat-project-path: Projects/Demo\n", "");
            let at = chat_store::find(&root, ID).unwrap().unwrap();
            std::fs::remove_file(at).unwrap();
            chat_store::forget_location(&root, ID);
            chat_store::save(&root, ID, &loose, None).unwrap();
        }
        let old = chat_store::load(&root, ID).unwrap().0.path;
        assert_eq!(old.starts_with(".writer/chats/"), !in_project, "{old}");
        let stem = Path::new(&old)
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        std::fs::write(
            root.join("Home.md"),
            format!("See [[{stem}]] and [[{stem}|that chat]].\n"),
        )
        .unwrap();
        let data = tempfile::tempdir().unwrap();
        let index = if ready {
            crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap()
        } else {
            // opened, never scanned: the cold build has not finished
            crate::index::Index::open(crate::index::OpenParams {
                root: root.clone(),
                app_data_dir: data.path().to_path_buf(),
                cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
                on_change: None,
            })
            .unwrap()
        };
        (dir, data, root, index, stem)
    }

    fn through(marked: &Mutex<Vec<PathBuf>>) -> impl Fn(&Path) + '_ {
        move |p| marked.lock().push(p.to_path_buf())
    }

    #[test]
    fn an_indexed_chat_rename_rewrites_own_and_legacy_chat_body_links_and_skips_foreign() {
        let (_dir, root) = vault_with_chat();
        chat_store::claim_if_unowned(&root, ID, "dev-a", 1000, &chat_store::Quiet).unwrap();
        let old = chat_store::load(&root, ID).unwrap().0.path;
        let old_stem = Path::new(&old)
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let basic = include_str!("../../../../tests/fixtures/agent-chat-notes/basic.md");
        let fm_end = basic.find("\n---\n").unwrap() + 5;
        let fm = &basic[..fm_end];
        let referrer = |id: &str, owner: Option<(&str, u32)>| {
            let mut note = fm.replace(ID, id).replace("Plan the Q4 review", "Ref chat");
            if let Some((device, epoch)) = owner {
                let close = note.rfind("\n---\n").unwrap();
                note.insert_str(
                    close,
                    &format!("\nwriter-chat-owner: {device}\nwriter-chat-owner-epoch: {epoch}"),
                );
            }
            note.push_str(&format!(
                "\n## user · 2026-11-17 09:12\n<!-- writer:msg {{\"id\":\"m-user-2\",\"at\":1794906725123}} -->\n\nSee [[{old_stem}]].\n"
            ));
            note
        };
        const OWN_REF: &str = "a1a1a1a1-0000-4000-8000-0000000000f1";
        const FOREIGN_REF: &str = "b2b2b2b2-0000-4000-8000-0000000000f2";
        const LEGACY_REF: &str = "c3c3c3c3-0000-4000-8000-0000000000f3";
        chat_store::save(&root, OWN_REF, &referrer(OWN_REF, None), None).unwrap();
        chat_store::claim_if_unowned(&root, OWN_REF, "dev-a", 1000, &chat_store::Quiet).unwrap();
        chat_store::save(&root, FOREIGN_REF, &referrer(FOREIGN_REF, None), None).unwrap();
        chat_store::claim_if_unowned(&root, FOREIGN_REF, "dev-b", 1000, &chat_store::Quiet)
            .unwrap();
        chat_store::save(&root, LEGACY_REF, &referrer(LEGACY_REF, None), None).unwrap();
        let foreign_before = chat_store::load(&root, FOREIGN_REF).unwrap().1;
        let ref_path = root.join("Ref.md");
        std::fs::write(&ref_path, format!("See [[{old_stem}]].\n")).unwrap();
        let data = tempfile::tempdir().unwrap();
        let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
        let marked = Mutex::new(Vec::new());
        let mark = through(&marked);
        let writes = ThroughIndex {
            index: Some(&index),
            mark: &mark,
            device: Some("dev-a"),
        };
        let done = chat_store::action_with(
            &root,
            ID,
            ChatAction::Rename,
            Some("Renamed chat"),
            true,
            &chat_store::ExpectedWriter::at(Some("dev-a".into()), Some(1)),
            Some("dev-a"),
            &writes,
        )
        .unwrap()
        .unwrap();
        let new_stem = Path::new(&done.path).file_stem().unwrap().to_str().unwrap();
        assert_ne!(new_stem, old_stem);
        assert!(
            chat_store::load(&root, OWN_REF)
                .unwrap()
                .1
                .contains(&format!("[[{new_stem}]]")),
            "this device's own chat note body link follows the rename"
        );
        assert_eq!(
            chat_store::load(&root, FOREIGN_REF).unwrap().1,
            foreign_before,
            "another device's chat note is byte-identical"
        );
        assert!(
            chat_store::load(&root, LEGACY_REF)
                .unwrap()
                .1
                .contains(&format!("[[{new_stem}]]")),
            "a legacy/unowned chat note body link follows the rename"
        );
        assert_eq!(
            std::fs::read_to_string(&ref_path).unwrap(),
            format!("See [[{new_stem}]].\n"),
            "a non-chat referrer is still rewritten"
        );
    }

    #[test]
    fn renaming_a_chat_rewrites_the_notes_that_link_to_it_and_a_restart_finds_it_by_id() {
        // a note of a backend whose session id is not a uuid (`ses_...`, the fake backend's) and Claude's
        for (backend, in_project) in [("claude", true), ("fake", true), ("claude", false)] {
            let (_dir, _data, root, index, stem) =
                vault_with_linked_chat(backend, in_project, true);
            let old = chat_store::load(&root, ID).unwrap().0.path;
            let marked = Mutex::new(Vec::new());
            let mark = through(&marked);
            let writes = ThroughIndex {
                index: Some(&index),
                mark: &mark,
                device: None,
            };
            let done = chat_store::action_with(
                &root,
                ID,
                ChatAction::Rename,
                Some("A brand new name"),
                true,
                &chat_store::ExpectedWriter::none(),
                None,
                &writes,
            )
            .unwrap()
            .unwrap();
            assert_ne!(done.path, old, "{backend}: the file followed the title");
            assert!(!root.join(&old).exists(), "{backend}: the old name is gone");
            let new_stem = Path::new(&done.path)
                .file_stem()
                .unwrap()
                .to_str()
                .unwrap()
                .to_string();
            // every link to the chat follows the file name
            assert_eq!(
                std::fs::read_to_string(root.join("Home.md")).unwrap(),
                format!("See [[{new_stem}]] and [[{new_stem}|that chat]].\n"),
                "{backend}: links were {stem}"
            );
            // the rewritten note is NOT Writer's own write: the watcher must report it, so an open
            // tab of it reloads and never saves the old link back
            assert!(
                !marked.lock().contains(&root.join("Home.md")),
                "{backend}: a referrer is not marked"
            );
            assert!(
                marked.lock().contains(&root.join(&done.path)),
                "{backend}: the chat's own new name is"
            );
            // a restart: the locations in memory are gone; the id, the list and the load agree
            chat_store::forget_location(&root, ID);
            assert_eq!(
                chat_store::find(&root, ID).unwrap().unwrap(),
                root.join(&done.path)
            );
            let (summary, markdown) = chat_store::load(&root, ID).unwrap();
            assert_eq!(summary.path, done.path);
            assert_eq!(summary.title, "A brand new name");
            let meta = chat_store::meta_from_text(&markdown).unwrap().unwrap();
            assert_eq!(meta.backend.as_deref(), Some(backend));
            let listed = chat_store::list(
                &root,
                &chat_store::ListOptions {
                    scope: chat_store::ListScope::All,
                    include_archived: true,
                    query: None,
                },
            )
            .unwrap();
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].path, done.path);
            assert_eq!(
                chat_store::summary_of_path(&root, &listed[0].path)
                    .unwrap()
                    .chat_id,
                ID,
                "{backend}: the history list opens the renamed note"
            );
        }
    }

    #[test]
    fn an_automatic_title_rewrites_links_like_a_rename_and_a_stale_save_leaves_it() {
        let (_dir, _data, root, index, _stem) = vault_with_linked_chat("fake", true, true);
        let marked = Mutex::new(Vec::new());
        let mark = through(&marked);
        let writes = ThroughIndex {
            index: Some(&index),
            mark: &mark,
            device: None,
        };
        let stale_note = chat_store::load(&root, ID).unwrap().1;
        let done = chat_store::action_with(
            &root,
            ID,
            ChatAction::AutoTitle,
            Some("Quarterly review"),
            true,
            &chat_store::ExpectedWriter::none(),
            None,
            &writes,
        )
        .unwrap()
        .unwrap();
        let home = std::fs::read_to_string(root.join("Home.md")).unwrap();
        let stem = Path::new(&done.path).file_stem().unwrap().to_str().unwrap();
        assert!(home.contains(&format!("[[{stem}]]")), "{home}");
        // the pane's debounced save still carries the placeholder title and the old file name's
        // era: it neither renames the file back nor makes a second copy of the chat
        chat_store::save_with(
            &root,
            ID,
            &stale_note,
            None,
            &chat_store::ExpectedWriter::none(),
            &writes,
        )
        .unwrap();
        chat_store::forget_location(&root, ID);
        let files: Vec<_> = std::fs::read_dir(root.join("Projects/Demo/.chats"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(files.len(), 1, "one note for the chat");
        assert_eq!(
            chat_store::find(&root, ID).unwrap().unwrap(),
            root.join(&done.path)
        );
        assert_eq!(
            chat_store::load(&root, ID).unwrap().0.title,
            "Quarterly review"
        );
    }

    #[test]
    fn a_rename_before_the_index_is_ready_still_renames_and_leaves_the_links() {
        let (_dir, _data, root, index, stem) = vault_with_linked_chat("claude", true, false);
        assert!(!index.is_ready());
        let old = chat_store::load(&root, ID).unwrap().0.path;
        let marked = Mutex::new(Vec::new());
        let mark = through(&marked);
        let writes = ThroughIndex {
            index: Some(&index),
            mark: &mark,
            device: None,
        };
        let done = chat_store::action_with(
            &root,
            ID,
            ChatAction::Rename,
            Some("Plain"),
            true,
            &chat_store::ExpectedWriter::none(),
            None,
            &writes,
        )
        .unwrap()
        .unwrap();
        assert_ne!(done.path, old);
        assert!(root.join(&done.path).is_file() && !root.join(&old).exists());
        // the links stay (the link graph is partial while the index builds)
        let home = std::fs::read_to_string(root.join("Home.md")).unwrap();
        assert!(home.contains(&format!("[[{stem}]]")), "{home}");
        // and `relocate_in` says so
        let again = root.join(&done.path);
        let to = again.with_file_name("moved-again.md");
        let r = crate::commands::fs::relocate_in(
            &root,
            Some(&index),
            again.to_str().unwrap(),
            to.to_str().unwrap(),
            None,
        )
        .unwrap();
        assert!(!r.links_updated);
    }
    #[test]
    fn a_replaced_device_id_stays_mine_and_is_reclaimed_on_save() {
        // which ids this device replaced is what the process read last (`device::identity_of`), and
        // other tests read an identity of their own at any moment: this one runs alone
        use crate::git::test_child::{arg, in_child};
        if arg().is_none() {
            let test = "features::agent::commands::chats::tests::a_replaced_device_id_stays_mine_and_is_reclaimed_on_save";
            let out = in_child(test, &[], "alone");
            assert!(out.contains("test result: ok. 1 passed"), "{out}");
            return;
        }
        let (_dir, root) = vault_with_chat();
        let app = tempfile::tempdir().unwrap();
        let a = crate::device::identity_on(app.path(), "host-A").unwrap().id;
        let b = crate::device::identity_on(app.path(), "host-B").unwrap();
        assert_eq!(b.previous, vec![a.clone()]);
        let c = crate::device::identity_on(app.path(), "host-C").unwrap();
        assert_eq!(c.previous, vec![b.id.clone(), a.clone()]);
        chat_store::claim_if_unowned(&root, ID, &a, 1000, &chat_store::Quiet).unwrap();
        let before = chat_store::load(&root, ID).unwrap().1;
        // loading under C: the note owned by replaced id A is writable here (not read-only)
        let (summary, _) = chat_store::load(&root, ID).unwrap();
        assert!(!loaded_chat(summary, before.clone(), Some(&c.id)).read_only);
        // save sends the expectation the pane loaded (owner A, epoch 1); it succeeds and
        // re-claims the note to C with the epoch bumped once
        let next = before.replace("Plan the Q4 review", "Plan the Q4 follow-up");
        let saved = save_chat_in(
            &root,
            ID,
            &next,
            None,
            &chat_store::ExpectedWriter::at(Some(a.clone()), Some(1)),
            Some(&c.id),
            &chat_store::Quiet,
        )
        .unwrap();
        assert_eq!(saved.owner.as_deref(), Some(c.id.as_str()));
        assert_eq!(saved.owner_epoch, Some(2));
        let (meta, _) = chat_store::parse_note(&chat_store::load(&root, ID).unwrap().1).unwrap();
        assert_eq!(meta.owner.as_deref(), Some(c.id.as_str()));
        assert_eq!(meta.owner_epoch, Some(2));
        // the start gate of the same device still accepts the note
        check_note_owner(&root, ID, Some(&c.id)).unwrap();
        // a stale writer still holding A/1 is now fenced off
        let stale = save_chat_in(
            &root,
            ID,
            &before.replace("Plan the Q4 review", "Stale"),
            None,
            &chat_store::ExpectedWriter::at(Some(a.clone()), Some(1)),
            Some(&a),
            &chat_store::Quiet,
        )
        .unwrap_err();
        assert!(matches!(stale, AppError::Refused(_)), "{stale:?}");
        // a note owned by another device loads read-only
        let (summary, markdown) = chat_store::load(&root, ID).unwrap();
        assert!(loaded_chat(summary, markdown, Some("dev-other")).read_only);
    }
}
