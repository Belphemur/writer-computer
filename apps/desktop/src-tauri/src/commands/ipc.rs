//! Tauri glue of the CLI-to-app socket (`ipc/`, ADR 2026-11-18): the [`Host`] over the app's
//! windows and features, starting and stopping the server, and the two commands the web half
//! uses to answer (`ipc_ready`, `ipc_reply`). Logic lives in `ipc/`; nothing here parses a
//! request or touches the socket.

use crate::commands::blocking;
use crate::error::AppError;
use crate::features;
use crate::ipc::bridge::WindowBridge;
use crate::ipc::host::BoxFuture;
use crate::ipc::protocol::{ErrorCode, IpcError};
use crate::ipc::server::{self, Dispatcher, ServerHandle};
use crate::ipc::{Host, Registry};
use crate::state::AppState;
use parking_lot::Mutex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

/// The event a window listens to for requests: `{ id, topic, payload }`.
const REQUEST_EVENT: &str = "ipc:request";

/// The running server, managed so `RunEvent::Exit` can stop it.
pub struct IpcServer(Mutex<Option<ServerHandle>>);

/// The launch's one dispatcher, which the socket and the app's in-process tools share (ADR
/// 2026-12-15). Managed before the socket is bound: the in-process tools work without the socket.
pub struct InAppIpc(Arc<Dispatcher>);

/// The agent's [`crate::agent::ports::AppLinkPort`]: a tool Writer serves to a chat in-process asks
/// the app through the launch's dispatcher, bound to that chat ([`server::DirectLink`]).
pub struct AppDispatch<R: tauri::Runtime>(pub AppHandle<R>);

impl<R: tauri::Runtime> crate::agent::ports::AppLinkPort for AppDispatch<R> {
    fn link(&self, call: crate::agent::ports::InAppCall) -> Arc<dyn crate::cli::AppLink> {
        match self.0.try_state::<InAppIpc>() {
            Some(ipc) => Arc::new(server::DirectLink {
                dispatcher: Arc::clone(&ipc.0),
                runtime: tauri::async_runtime::handle().inner().clone(),
                caller: crate::ipc::InAppCaller {
                    chat: call.chat,
                    tool_call: call.tool_call,
                },
                alive: call.alive,
            }),
            // not set up yet (or no app data folder): said as the app not answering
            None => Arc::new(crate::agent::ports::NoAppLink),
        }
    }
}

/// A command that panicked fails its feature (`fail`); a core command's (`None`) fails nothing.
fn report_panic(feature: Option<&'static str>, fail: impl FnOnce(&'static str)) {
    if let Some(id) = feature {
        fail(id);
    }
}

// The four app-state reads of the IPC host, generic over the runtime so the test runtime can
// exercise them.
fn app_version_of<R: tauri::Runtime>(app: &AppHandle<R>) -> String {
    app.package_info().version.to_string()
}

fn data_dir_of<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<PathBuf> {
    app.path().app_data_dir().ok()
}

fn secrets_of<R: tauri::Runtime>(
    app: &AppHandle<R>,
) -> Option<&crate::plugin_secrets::PluginSecrets> {
    app.try_state::<crate::plugin_secrets::PluginSecrets>()
        .map(|s| s.inner())
}

fn points_of<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<features::points::Points> {
    app.try_state::<std::sync::Arc<features::Features>>()
        .map(|f| f.points.clone())
}

struct TauriIpcHost {
    app: AppHandle,
}

impl TauriIpcHost {
    fn new(app: &AppHandle) -> Self {
        Self { app: app.clone() }
    }

    fn label_of(&self, root: &Path) -> Result<String, IpcError> {
        self.app
            .state::<AppState>()
            .find_by_workspace(root)
            .ok_or_else(|| {
                IpcError::new(ErrorCode::VaultNotOpen, "that vault is not open in Writer")
            })
    }
}

impl Host for TauriIpcHost {
    fn app_version(&self) -> String {
        app_version_of(&self.app)
    }

    fn open_vaults(&self) -> Vec<PathBuf> {
        self.app.state::<AppState>().open_roots()
    }

    fn feature_live(&self, id: &str) -> bool {
        features::is_live(&self.app, id)
    }

    fn secrets(&self) -> Option<&crate::plugin_secrets::PluginSecrets> {
        secrets_of(&self.app)
    }

    fn data_dir(&self) -> Option<PathBuf> {
        data_dir_of(&self.app)
    }

    fn points(&self) -> Option<features::points::Points> {
        points_of(&self.app)
    }

    fn python_spawner(&self) -> Option<crate::features::scope::Spawner> {
        features::scope_of::<tauri::Wry>(&self.app, "python").map(|s| s.spawner())
    }

    /// A chat with a live agent only: a session that ended is not a chat that can ask.
    fn chat(&self, chat_id: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        let session = features::state_of::<tauri::Wry, crate::agent::session::AgentSessions>(
            &self.app, "agent",
        )?
        .by_chat(chat_id)
        .filter(|s| s.is_live())?;
        Some(Arc::new(SessionChat(session)))
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        let session = features::state_of::<tauri::Wry, crate::agent::session::AgentSessions>(
            &self.app, "agent",
        )?
        .by_backend_session(session)
        .filter(|s| s.is_live())?;
        Some(Arc::new(SessionChat(session)))
    }

    fn command_panicked(&self, feature: Option<&'static str>) {
        report_panic(feature, |id| features::fail_ipc_command(&self.app, id));
    }

    fn open_vault_window<'a>(
        &'a self,
        root: &'a Path,
        focus: bool,
    ) -> BoxFuture<'a, Result<(), IpcError>> {
        Box::pin(async move {
            let app = self.app.clone();
            let root = root.to_path_buf();
            blocking(move || {
                let existing = app.state::<AppState>().find_by_workspace(&root);
                match existing {
                    Some(label) => {
                        if focus {
                            if let Some(window) = app.get_webview_window(&label) {
                                crate::reveal_window(&window);
                            }
                        }
                        Ok(())
                    }
                    // The same path a second `writer <folder>` takes: a new window that
                    // opens the vault from its startup payload.
                    None => crate::open_new_workspace_window(
                        &app,
                        root.to_string_lossy().into_owned(),
                        None,
                    ),
                }
            })
            .await
            .map_err(|e| IpcError::new(ErrorCode::Unavailable, e.to_string()))
        })
    }

    fn ask_window<'a>(
        &'a self,
        root: &'a Path,
        topic: &'a str,
        payload: Value,
    ) -> BoxFuture<'a, Result<Value, IpcError>> {
        Box::pin(async move {
            // The window may have been created a moment ago (`open_vault_window`): resolve its
            // label now, then wait for it to be ready.
            let label = self.label_of(root)?;
            let bridge = self.app.state::<WindowBridge>();
            bridge
                .ask(&label, topic, payload, |id, topic, payload| {
                    self.app
                        .emit_to(
                            label.as_str(),
                            REQUEST_EVENT,
                            json!({ "id": id, "topic": topic, "payload": payload }),
                        )
                        .map_err(|e| e.to_string())
                })
                .await
        })
    }
}

/// Start the socket for this launch. Called from `setup` after the features are installed (their
/// commands are part of the registry). The dispatcher is made and managed first, so the app's
/// in-process tools have it whatever happens to the socket. The endpoint work touches the disk, so
/// it runs on the blocking pool; a launch that cannot make the endpoint safe runs without the
/// socket and says why in the log (never a path).
pub fn start(app: &AppHandle) {
    let registry = Registry::new(features::running_ipc_commands(app));
    let host: Arc<dyn Host> = Arc::new(TauriIpcHost::new(app));
    let dispatcher = Arc::new(Dispatcher::new(registry, host));
    app.manage(InAppIpc(Arc::clone(&dispatcher)));
    let Ok(dir) = app.path().app_data_dir() else {
        log::warn!("the CLI socket is off for this launch: no app data directory");
        return;
    };
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let rt = tauri::async_runtime::handle();
        match server::start(rt.inner(), &dir, dispatcher) {
            Ok(handle) => {
                app.manage(IpcServer(Mutex::new(Some(handle))));
                log::info!("the CLI socket is listening");
            }
            Err(e) => log::warn!("the CLI socket is off for this launch: {e}"),
        }
    });
}

/// `RunEvent::Exit`: close the listener and remove the socket and token.
pub fn stop(app: &AppHandle) {
    if let Some(server) = app.try_state::<IpcServer>() {
        if let Some(handle) = server.0.lock().take() {
            handle.stop();
        }
    }
}

/// A window was destroyed: forget its readiness and fail what it still owed.
pub fn window_gone(app: &AppHandle, label: &str) {
    if let Some(bridge) = app.try_state::<WindowBridge>() {
        bridge.forget(label);
    }
}

/// The window's web half is listening for `ipc:request` (its startup has resolved).
#[tauri::command]
pub async fn ipc_ready(
    window: WebviewWindow,
    bridge: tauri::State<'_, WindowBridge>,
) -> Result<(), AppError> {
    bridge.mark_ready(window.label());
    Ok(())
}

/// The window's answer to an `ipc:request`: `result` when it worked, `error` (a short message)
/// when it did not. Only the window that was asked is heard.
#[tauri::command]
pub async fn ipc_reply(
    window: WebviewWindow,
    bridge: tauri::State<'_, WindowBridge>,
    id: String,
    result: Option<Value>,
    error: Option<String>,
) -> Result<(), AppError> {
    let answer = match error {
        Some(message) => Err(IpcError::new(ErrorCode::Internal, message)),
        None => Ok(result.unwrap_or(Value::Null)),
    };
    bridge.reply(window.label(), &id, answer);
    Ok(())
}

/// A chat's live session as the socket sees it ([`crate::ipc::ChatHandle`]).
struct SessionChat(Arc<crate::agent::runner::Session>);

impl crate::ipc::ChatHandle for SessionChat {
    fn id(&self) -> String {
        self.0.chat_id.clone()
    }

    fn project(&self) -> PathBuf {
        self.0.project_dir().to_path_buf()
    }

    fn root(&self) -> PathBuf {
        let root = self.0.root_dir();
        root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
    }

    fn agent_results(&self, home: &std::path::Path) -> Option<PathBuf> {
        self.0.saved_results(home)
    }

    fn temp_root(&self) -> Option<crate::pysandbox::chat_tmp::TempRoot> {
        self.0.temp_root()
    }

    fn approve_run(&self, run: &crate::ipc::RunApproval) -> Result<crate::ipc::Approval, String> {
        self.0.approve_run_as(
            run.route,
            run.names,
            run.folders,
            run.online,
            run.digest,
            run.input.clone(),
            run.tool_call.clone(),
            std::time::Instant::now(),
            run.owner,
            run.info,
        )
    }

    fn ask_secrets(
        &self,
        rows: &[crate::ipc::SecretRow],
    ) -> Result<crate::ipc::CardWaiter, String> {
        self.0.ask_secrets(rows).map(|(_, waiter)| waiter)
    }

    fn wait_card(
        &self,
        card: &str,
        command: &str,
        tool_call: Option<String>,
    ) -> crate::ipc::CardWaiter {
        self.0.wait_card(card, command, tool_call)
    }

    fn note_run_lost(&self) {
        // only a note: it rides with the user's next message or the end of a turn, never starts
        // one (a Stop must stay stopped), and no send runs in a Drop on an async worker
        self.0.note_lost_run();
    }

    fn expire_run_card(&self, request_id: &str) {
        self.0.expire_run_card(request_id);
    }

    fn note_vault_writes(&self, rels: &[String]) -> Vec<String> {
        self.0.note_vault_writes(rels)
    }

    fn note_late(&self, text: String) {
        self.0.note_late(text);
    }

    fn begin_run(&self) -> Result<Option<crate::ipc::RunLease>, String> {
        self.0.begin_run().map(Some)
    }

    fn count_secret_prompt(&self) -> Result<(), String> {
        self.0.take_entry_prompt()
    }

    fn skill_chat_allowance(&self, key: &str) -> Option<crate::plugin_secrets::SkillRun> {
        self.0.skill_chat_allowance(key)
    }

    fn route_of_key(&self, key: &str) -> Option<crate::ipc::ToolRoute> {
        self.0.tool_route(key)
    }

    fn shell_route_open(&self) -> bool {
        self.0.shell_route_open()
    }

    fn backend_pid(&self) -> Option<u32> {
        self.0.backend_pid()
    }

    fn agent_levels(&self) -> usize {
        self.0.agent_levels()
    }

    fn serve_plugin_call(
        &self,
        session: &str,
        call: &str,
        tool: &str,
        digest: &str,
    ) -> Option<String> {
        self.0.serve_plugin_call(session, call, tool, digest)
    }

    fn plugin_call_ready<'a>(
        &'a self,
        session: &'a str,
        call: &'a str,
        presented: Option<(&'a str, &'a str)>,
    ) -> crate::ipc::BoxFuture<'a, ()> {
        self.0.plugin_call_ready(session, call, presented)
    }

    fn tools_starting(&self) -> bool {
        self.0.tools_starting()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::ports::{AppLinkPort, InAppCall};
    use crate::ipc::client::ClientError;

    struct OneVault;

    impl Host for OneVault {
        fn app_version(&self) -> String {
            "1.2.3".into()
        }
        fn open_vaults(&self) -> Vec<std::path::PathBuf> {
            Vec::new()
        }
        fn feature_live(&self, _: &str) -> bool {
            true
        }
        fn command_panicked(&self, _: Option<&'static str>) {}
        fn open_vault_window<'a>(
            &'a self,
            _: &'a Path,
            _: bool,
        ) -> BoxFuture<'a, Result<(), IpcError>> {
            Box::pin(async { Ok(()) })
        }
        fn ask_window<'a>(
            &'a self,
            _: &'a Path,
            _: &'a str,
            _: Value,
        ) -> BoxFuture<'a, Result<Value, IpcError>> {
            Box::pin(async { Err(IpcError::new(ErrorCode::Internal, "no window")) })
        }
        fn chat(&self, _: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
            None
        }
        fn chat_for_session(&self, _: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
            None
        }
    }

    /// Review F7: a core command that panics (no feature) fails no feature.
    #[test]
    fn a_core_command_that_panics_fails_no_feature() {
        let mut failed = Vec::new();
        report_panic(None, |id| failed.push(id));
        assert!(failed.is_empty());
        report_panic(Some("git"), |id| failed.push(id));
        assert_eq!(failed, ["git"]);
    }

    /// The IPC host reads the app's state directly, so it answers the same whether features are
    /// installed (and their runtime managed) or not; only `points` appears once installed.
    #[test]
    fn the_ipc_host_answers_the_same_with_and_without_features_installed() {
        let app = tauri::test::mock_app();
        let version = app_version_of(app.handle());
        let data_dir = data_dir_of(app.handle());
        let secrets_none = secrets_of(app.handle()).is_none();
        assert!(points_of(app.handle()).is_none());

        let features = Arc::new(crate::features::Features::new(
            crate::features::Boot::none(),
            vec![],
            crate::features::HostKind::Desktop,
        ));
        app.manage(Arc::clone(&features));
        assert_eq!(app_version_of(app.handle()), version);
        assert_eq!(data_dir_of(app.handle()), data_dir);
        assert_eq!(secrets_of(app.handle()).is_none(), secrets_none);
        assert!(points_of(app.handle()).is_some());
    }

    fn call() -> InAppCall {
        InAppCall {
            chat: "5328964b-5fe4-4e06-8843-5cf92bdc9e7c".into(),
            tool_call: None,
            alive: Arc::new(|| true),
        }
    }

    /// ADR 2026-12-15: the agent's link in the app is the launch's dispatcher once it is managed
    /// (`status` answers from the app), and says the app is not answering before.
    #[test]
    fn the_apps_link_runs_through_its_dispatcher_and_is_not_running_without_one() {
        let app = tauri::test::mock_app();
        let port = AppDispatch(app.handle().clone());
        let env = crate::cli::Env::system();
        let empty = crate::ipc::protocol::to_wire(&serde_json::json!({})).unwrap();
        let before = port.link(call()).call(
            &env,
            "status",
            None,
            crate::ipc::protocol::Routing::default(),
            empty.clone(),
        );
        assert!(matches!(before, Err(ClientError::NotRunning)), "{before:?}");
        let dispatcher = Arc::new(Dispatcher::new(Registry::new([]), Arc::new(OneVault)));
        app.manage(InAppIpc(dispatcher));
        let v = port
            .link(call())
            .call(
                &env,
                "status",
                None,
                crate::ipc::protocol::Routing::default(),
                empty,
            )
            .unwrap();
        let v = crate::cli::cmd_app::wire_to_json(v);
        assert_eq!(v["version"], "1.2.3");
    }
}
