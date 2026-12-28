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
fn app_version_of<R: tauri::Runtime>(_app: &AppHandle<R>) -> String {
    crate::version::build_version().to_string()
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

/// The composed feature runtime managed by the app (None before the features are installed).
fn features_of<R: tauri::Runtime>(app: &AppHandle<R>) -> Option<Arc<features::Features>> {
    app.try_state::<Arc<features::Features>>()
        .map(|f| f.inner().clone())
}

struct TauriIpcHost<R: tauri::Runtime> {
    app: AppHandle<R>,
}

impl<R: tauri::Runtime> TauriIpcHost<R> {
    fn new(app: &AppHandle<R>) -> Self {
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

impl<R: tauri::Runtime> Host for TauriIpcHost<R> {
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
        crate::ipc::chat::python_spawner(features_of(&self.app).as_deref())
    }

    /// A chat with a live agent only: a session that ended is not a chat that can ask.
    fn chat(&self, chat_id: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        crate::ipc::chat::live_chat(features_of(&self.app).as_deref(), chat_id)
    }

    fn chat_for_session(&self, session: &str) -> Option<Arc<dyn crate::ipc::ChatHandle>> {
        crate::ipc::chat::live_chat_for_session(features_of(&self.app).as_deref(), session)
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
pub fn window_gone<R: tauri::Runtime>(app: &AppHandle<R>, label: &str) {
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

    struct FakeAgentFeature;

    impl crate::features::Feature for FakeAgentFeature {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"agent","name":"Agent","version":"0.0.0","description":"test","enabledByDefault":true,"host":true}"#
        }
        fn start(
            &self,
            _host: &dyn crate::features::host::Host,
            scope: &crate::features::scope::FeatureScope,
        ) -> Result<(), String> {
            scope.manage(crate::agent::session::AgentSessions::with_timing(
                Default::default(),
            ));
            Ok(())
        }
    }
    static FAKE_AGENT: FakeAgentFeature = FakeAgentFeature;

    struct FakePythonFeature;

    impl crate::features::Feature for FakePythonFeature {
        fn manifest_source(&self) -> &'static str {
            r#"{"id":"python","name":"Python","version":"0.0.0","description":"test","enabledByDefault":true,"host":true}"#
        }
    }
    static FAKE_PYTHON: FakePythonFeature = FakePythonFeature;

    /// M1: the shared chat/python lookups resolve the feature runtime's state through both
    /// `ipc::Host` implementations (desktop Tauri host and headless `ServeHost`).
    #[test]
    fn the_shared_chat_and_spawner_lookups_resolve_a_state_on_both_hosts() {
        let features = Arc::new(crate::features::Features::new(
            crate::features::Boot::none(),
            vec![&FAKE_AGENT, &FAKE_PYTHON],
            crate::features::HostKind::Host,
        ));
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let settings = crate::config::Settings::new_with_schema(
            data.path().to_path_buf(),
            crate::features::HostKind::Host,
        )
        .unwrap();
        let serve_host =
            crate::serve::ServeHost::new(data.path().to_path_buf(), root, settings).unwrap();
        serve_host.set_features(Arc::clone(&features));
        crate::features::lifecycle::start_feature(&features, &serve_host, &FAKE_AGENT).unwrap();
        crate::features::lifecycle::start_feature(&features, &serve_host, &FAKE_PYTHON).unwrap();
        let expected = crate::features::agent_sessions(&features).expect("fake agent state");

        let app = tauri::test::mock_app();
        app.manage(Arc::clone(&features));
        let tauri_host = TauriIpcHost::new(app.handle());

        // Both hosts feed the shared helper their own feature runtime.
        let serve_features = crate::features::Host::features(&serve_host).unwrap();
        let tauri_features = features_of(app.handle()).unwrap();
        for runtime in [&serve_features, &tauri_features] {
            let resolved = crate::ipc::chat::agent_sessions(Some(runtime)).unwrap();
            assert!(Arc::ptr_eq(&resolved, &expected));
            assert!(crate::ipc::chat::python_spawner(Some(runtime)).is_some());
        }
        assert!(Host::python_spawner(&serve_host).is_some());
        assert!(Host::python_spawner(&tauri_host).is_some());
        assert!(Host::chat(&serve_host, "missing").is_none());
        assert!(Host::chat(&tauri_host, "missing").is_none());
        assert!(Host::chat_for_session(&serve_host, "missing").is_none());
        assert!(Host::chat_for_session(&tauri_host, "missing").is_none());

        crate::features::lifecycle::stop_feature(&features, &serve_host, "agent", false);
        crate::features::lifecycle::stop_feature(&features, &serve_host, "python", false);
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

#[cfg(test)]
mod control_registry_tests {
    use super::*;
    use crate::config::Settings;
    use crate::features::HostKind;
    use crate::ipc::protocol;
    use crate::ipc::registry::{
        Adapted, Call, CommandDescriptor, Ctx, Endpoint, InAppCaller, Origin, Rpc, Vault, VaultRule,
    };
    use serde::{Deserialize, Serialize};
    use std::time::Duration;

    #[derive(Debug, Serialize, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ProbeArgs {
        value: String,
    }

    struct ProbeRpc;

    impl Rpc for ProbeRpc {
        type Args = ProbeArgs;
        type Reply = serde_json::Value;

        fn name(&self) -> &'static str {
            "test:probe"
        }

        fn call(
            &self,
            call: Call,
            args: ProbeArgs,
        ) -> crate::ipc::BoxFuture<'static, Result<Self::Reply, crate::ipc::IpcError>> {
            crate::ipc::boxed(async move {
                let args_nil = call.args == rmpv::Value::Nil;
                let origin = match &call.origin {
                    Origin::Control { device_id } => {
                        serde_json::json!({ "control": device_id })
                    }
                    Origin::InApp(caller) => serde_json::json!({ "inApp": caller.chat }),
                    Origin::Socket(_) => serde_json::json!({ "socket": true }),
                };
                Ok(serde_json::json!({
                    "value": args.value,
                    "argsNil": args_nil,
                    "origin": origin,
                    "routingDefault": call.routing == protocol::Routing::default(),
                    "vault": call.vault.as_ref().map(|v| v.root.to_string_lossy().into_owned()),
                    "command": call.command.name(),
                    "feature": call.command.descriptor().feature,
                }))
            })
        }
    }

    const fn probe_descriptor() -> CommandDescriptor {
        CommandDescriptor {
            vault: VaultRule::Optional,
            timeout: Duration::from_secs(5),
            feature: None,
            tools: &[],
        }
    }

    static PROBE: Adapted<ProbeRpc> = Adapted::new(ProbeRpc, probe_descriptor());

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    }

    fn raw_probe() -> rmpv::Value {
        protocol::to_wire(&serde_json::json!({ "value": "secret-token" })).unwrap()
    }

    #[test]
    fn one_rpc_runs_over_control_and_desktop_hosts_through_adapted() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let settings =
            Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
        let serve = crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings)
            .unwrap();
        let serve_host: Arc<dyn crate::ipc::Host> = Arc::new(serve);

        let ctx = Ctx::for_control(
            serve_host,
            Some(Vault {
                root: root.clone(),
                open: true,
            }),
            &PROBE,
        );
        let reply = rt()
            .block_on(PROBE.call_dyn(
                ctx,
                raw_probe(),
                Origin::Control {
                    device_id: "desk-1".into(),
                },
            ))
            .unwrap();
        let reply = crate::cli::cmd_app::wire_to_json(reply);
        assert_eq!(reply["value"], "secret-token");
        assert_eq!(reply["argsNil"], true);
        assert_eq!(reply["origin"]["control"], "desk-1");
        assert_eq!(reply["routingDefault"], true);
        assert_eq!(reply["vault"], root.to_string_lossy().as_ref());
        assert_eq!(reply["command"], "test:probe");
        assert_eq!(reply["feature"], serde_json::Value::Null);

        let app = tauri::test::mock_app();
        let desktop_host: Arc<dyn crate::ipc::Host> = Arc::new(TauriIpcHost::new(app.handle()));
        let ctx = Ctx {
            host: Arc::clone(&desktop_host),
            vault: Some(Vault {
                root: root.clone(),
                open: true,
            }),
            command: &PROBE,
            routing: protocol::Routing::default(),
            wanted: Default::default(),
        };
        let reply = rt()
            .block_on(PROBE.call_dyn(
                ctx,
                raw_probe(),
                Origin::InApp(InAppCaller {
                    chat: "chat-1".into(),
                    tool_call: None,
                }),
            ))
            .unwrap();
        let reply = crate::cli::cmd_app::wire_to_json(reply);
        assert_eq!(reply["value"], "secret-token");
        assert_eq!(reply["argsNil"], false);
        assert_eq!(reply["origin"]["inApp"], "chat-1");
        assert_eq!(reply["routingDefault"], true);
    }

    #[test]
    fn call_args_is_nil_for_control_and_keeps_the_raw_value_for_socket_and_in_app() {
        let app = tauri::test::mock_app();
        let host: Arc<dyn crate::ipc::Host> = Arc::new(TauriIpcHost::new(app.handle()));
        let raw = raw_probe();

        let control = Call::from_ctx(
            Ctx::for_control(Arc::clone(&host), None, &PROBE),
            raw.clone(),
            Origin::Control {
                device_id: "desk-1".into(),
            },
        );
        assert_eq!(control.args, rmpv::Value::Nil);
        assert!(matches!(
            control.origin,
            Origin::Control { ref device_id } if device_id == "desk-1"
        ));
        // nothing on the call carries what the handler decoded
        let shown = format!("{:?}", control.args);
        assert!(!shown.contains("secret-token"), "{shown}");

        let in_app = Call::from_ctx(
            Ctx::for_control(Arc::clone(&host), None, &PROBE),
            raw.clone(),
            Origin::InApp(InAppCaller {
                chat: "chat-1".into(),
                tool_call: None,
            }),
        );
        assert_eq!(in_app.args, raw);

        let socket = Call::from_ctx(
            Ctx::for_control(Arc::clone(&host), None, &PROBE),
            raw.clone(),
            Origin::Socket(crate::ipc::peer::Peer {
                id: None,
                procs: Arc::new(crate::ipc::peer::SystemProcesses),
                launcher: None,
            }),
        );
        assert_eq!(socket.args, raw);
    }

    #[test]
    fn control_origin_cannot_address_a_chat() {
        let data = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let settings =
            Settings::new_with_schema(data.path().to_path_buf(), HostKind::Host).unwrap();
        let serve = crate::serve::ServeHost::new(data.path().to_path_buf(), root.clone(), settings)
            .unwrap();
        let host: Arc<dyn crate::ipc::Host> = Arc::new(serve);
        let call = Call::from_ctx(
            Ctx::for_control(host, Some(Vault { root, open: true }), &PROBE),
            raw_probe(),
            Origin::Control {
                device_id: "desk-1".into(),
            },
        );
        let err = match call.chat_routed() {
            Ok(_) => panic!("a control call must not route to a chat"),
            Err(err) => err,
        };
        assert_eq!(err.code, protocol::ErrorCode::NotFound);
    }
}
