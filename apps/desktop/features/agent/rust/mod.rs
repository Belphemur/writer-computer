//! Pilot 3 of the built-in features (SPECs/builtin-plugins-spec.md): the agent pane's Rust half.
//!
//! The pure agent code (`crate::agent`: stream mapper, runner, chat store, project library) is
//! Tauri-free and stays where the `writer` CLI and the integration tests reach it; this folder is
//! the glue that owns the Tauri-facing parts: the managed [`AgentSessions`] state, the hooks that
//! stop the CLI processes of a closed window and at exit, and the `plugin:agent|<command>`
//! handlers (`commands/`, listed once in `bindings.rs` for the invoke handler and the TypeScript
//! bindings). The event `agent:event` carries every chat event to its window.
//!
//! With `features.agent.enabled` off the runner never calls [`Feature::start`], so no state exists
//! and no hook runs; switched on later, `start` runs live and the commands work at once. The
//! feature contributes no bundled skills: the managed skills (`writer-cli`, `writer-search`,
//! `writer-bases`) are for any agent working in a vault, not for this pane.
//!
//! Ownership (ADR 2026-11-20): everything the agent runs lives in the feature's scope. The
//! [`AgentSessions`] state is `scope.manage`d (commands reach it through [`sessions`]); every
//! thread (the idle reaper, the config worker, each chat's stdin writer and event pump, the
//! watchdogs) and the `mcp list` child start on the scope's `Spawner`; the watcher observer is
//! `scope.observe`d; the chats' `claude` processes are held by the sessions' `ProcManager`,
//! which the scope counts and which `AgentSessions::stop` kills. Stopping the feature kills
//! every chat's process group and ends every thread; the busy reason is the number of chats in
//! the middle of a turn.
//! Spec: `SPECs/native-agent-spec.md`.

mod bindings;
mod cli;
mod commands;
mod host_ports;
mod temp;

use crate::agent::chat_store::ChatStoreError;
use crate::agent::host_chats::HostChats;
use crate::agent::ports::{ApprovalsPort, DesktopChats};
use crate::agent::project_context::ProjectLibrary;
use crate::agent::session::{AgentSessions, Timing};
use crate::cli::registry::CommandSpec;
use crate::commands::confirm::ConfirmPort;
use crate::error::AppError;
use crate::features::scope::{FeatureScope, Kind};
use crate::features::{self, Feature, Host, HostKind, InvokeHandler, TauriFeature};
use crate::plugin_secrets::PluginSecrets;
use host_ports::{project_key, Allowed};
use std::path::Path;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

pub struct Agent;

/// [`ApprovalsPort`] over the secrets store: the user's "Always allow" for a call that uses
/// secrets, per secret and per project, kept in the Keychain document and nowhere else. A store
/// that cannot be read means "not approved" (the call asks); one that cannot be written fails the
/// approval and nothing is kept.
struct KeychainApprovals<R: Runtime>(AppHandle<R>);

impl<R: Runtime> KeychainApprovals<R> {
    fn store(&self) -> Option<&PluginSecrets> {
        self.0.try_state::<PluginSecrets>().map(|s| s.inner())
    }

    fn store_or_refuse(&self) -> Result<&PluginSecrets, String> {
        self.store()
            .ok_or_else(|| crate::secret_confirm::UNAVAILABLE.to_string())
    }

    /// The native dialog an "Always allow" is confirmed in first: a plugin can reach the commands
    /// that ask for one, and cannot press it.
    fn dialog(&self) -> Result<&ConfirmPort, String> {
        self.0
            .try_state::<ConfirmPort>()
            .map(|c| c.inner())
            .ok_or_else(|| crate::secret_confirm::UNAVAILABLE.to_string())
    }
}

/// Each choice is confirmed in the native dialog, naming what it allows; a store, or a dialog, that
/// is not there refuses.
impl<R: Runtime> ApprovalsPort for KeychainApprovals<R> {
    fn approved(&self, project: &Path, names: &[String]) -> bool {
        Allowed(self.store()).approved(project, names)
    }

    fn approve(&self, project: &Path, names: &[String]) -> Result<(), String> {
        let store = self.store_or_refuse()?;
        let dialog = &*self.dialog()?.0;
        crate::secret_confirm::approve_always(store, dialog, &project_key(project), names)
    }

    fn grant_secret(&self, project: &Path, name: &str) -> Result<(), String> {
        let consumers = crate::features::live_secret_consumers(&self.0);
        let consumer = consumers
            .iter()
            .find(|c| c.id == crate::secret_consumers::AGENT)
            .ok_or("the agent cannot use secrets right now")?;
        let store = self.store_or_refuse()?;
        host_ports::grant_stored(store, &*self.dialog()?.0, consumer, project, name)
    }

    fn shell_rules(&self, project: &Path) -> Vec<String> {
        Allowed(self.store()).shell_rules(project)
    }

    fn allow_shell(&self, project: &Path, rules: &[String]) -> Result<(), String> {
        let store = self.store_or_refuse()?;
        let dialog = &*self.dialog()?.0;
        crate::secret_confirm::approve_shell_always(store, dialog, &project_key(project), rules)
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        Allowed(self.store()).folder_choices()
    }

    fn confirm_shell_chat(&self, rules: &[String]) -> Result<(), String> {
        crate::secret_confirm::approve_shell_for_chat(&*self.dialog()?.0, rules)
    }

    fn approve_for_chat(
        &self,
        names: &[String],
        folders: &[crate::pysandbox::grants::Folder],
        online: bool,
    ) -> Result<(), String> {
        crate::secret_confirm::approve_for_chat(&*self.dialog()?.0, names, folders, online)
    }
}

/// The sessions of the started agent, `None` while the feature is off.
pub(crate) fn sessions_if_started<R: Runtime>(app: &AppHandle<R>) -> Option<Arc<AgentSessions>> {
    features::state_of::<R, AgentSessions>(app, "agent")
}

/// The sessions, or `FeatureUnavailable` when the feature is off or stopping (a command that was
/// already past the gate when the feature stopped).
pub(crate) fn sessions<R: Runtime>(app: &AppHandle<R>) -> Result<Arc<AgentSessions>, AppError> {
    sessions_if_started(app).ok_or_else(|| AppError::FeatureUnavailable("agent".into()))
}

fn host_sessions(host: &dyn Host) -> Option<Arc<AgentSessions>> {
    features::agent_sessions(&*host.features()?)
}

impl Feature for Agent {
    fn manifest_source(&self) -> &'static str {
        include_str!("../feature.json")
    }

    fn settings_source(&self) -> Option<&'static str> {
        Some(include_str!("../settings.schema.json"))
    }

    /// The secrets the open cards of a host's chats need: a paired desktop is asked for them.
    fn pending_secret_names(&self, host: &dyn Host) -> Vec<String> {
        host_sessions(host).map_or_else(Vec::new, |s| {
            s.wanted_secrets().into_iter().map(|w| w.name).collect()
        })
    }

    fn pending_secret_targets(
        &self,
        host: &dyn Host,
        name: &str,
    ) -> Vec<(String, String, Option<String>)> {
        host_sessions(host).map_or_else(Vec::new, |s| {
            s.wanted_secrets()
                .into_iter()
                .filter(|w| w.name == name)
                .map(|w| (w.chat_id, w.card_id, Some(w.project)))
                .collect()
        })
    }

    fn answer_secret(&self, host: &dyn Host, name: &str) -> bool {
        host_sessions(host).is_some_and(|s| s.secret_entered(name))
    }

    /// `project:archive` and `project:unarchive`, and the chat's temp storage tools (`temp.rs`).
    fn cli_commands(&self) -> &'static [CommandSpec] {
        cli::COMMANDS
    }

    /// `agent:temp`, the app's side of the three temp storage tools.
    fn ipc_commands(&self) -> &'static [crate::ipc::IpcCommand] {
        temp::IPC
    }

    /// The one assembly of the sessions, on both hosts; then what only this kind of host has: the
    /// desktop's dialogs and dispatcher, or the headless host's own chats and their note writer.
    fn start(&self, host: &dyn Host, scope: &FeatureScope) -> Result<(), String> {
        let kind = host.features().map_or(HostKind::Desktop, |f| f.host_kind);
        let sessions = start_sessions(host, kind, scope)?;
        match kind {
            HostKind::Host => {
                start_host_chats(host, sessions, scope);
                Ok(())
            }
            HostKind::Desktop => crate::features::with_tauri_app!(
                start,
                host,
                "agent",
                app => {
                    install_desktop_ports(app, &sessions);
                    Ok(())
                }
            ),
        }
    }

    /// The window closed or left its vault: its chats' CLI processes go with it.
    fn on_workspace_close(&self, host: &dyn Host, label: &str) {
        let Some(features) = host.features() else {
            return;
        };
        if let Some(chats) = features::host_chats(&features) {
            chats.close_vault(label);
        } else if let Some(s) = features::agent_sessions(&features) {
            s.kill_window(label);
        }
    }

    /// Switched off: a host's own chats end while their processes and the note writer still run, so
    /// what a turn had said is in its note. (The feature is no longer started here: its state comes
    /// from the scope, and `on_workspace_close` found none.)
    fn stop(&self, _host: &dyn Host, scope: &FeatureScope) {
        if let Some(chats) = scope.state::<HostChats>() {
            chats.shutdown();
        }
    }

    /// `RunEvent::Exit`: no CLI process outlives the app.
    fn on_exit(&self, host: &dyn Host) {
        let Some(features) = host.features() else {
            return;
        };
        if let Some(chats) = features::host_chats(&features) {
            chats.shutdown();
        } else if let Some(s) = features::agent_sessions(&features) {
            s.kill_all();
        }
    }

    fn control_chat_sessions(&self, host: &dyn Host) -> Option<Arc<AgentSessions>> {
        // a store with no note writer beside it could move no chat here: its turns would be lost
        host.features()
            .and_then(|f| features::host_chats(&f))
            .map(|c| Arc::clone(c.sessions()))
    }

    fn close_host_chat(&self, host: &dyn Host, chat_id: &str) {
        if let Some(chats) = host.features().and_then(|f| features::host_chats(&f)) {
            chats.close(crate::serve::SERVE_LABEL, chat_id);
        }
    }

    fn flush_host_chat(&self, host: &dyn Host, chat_id: &str) -> Result<(), ChatStoreError> {
        host.features()
            .and_then(|f| features::host_chats(&f))
            .map_or(Ok(()), |chats| chats.flush(chat_id))
    }
}

/// The desktop chat port for this app: the window's own-write `WorkspaceState` and the device id
/// from the app data folder (resolved through `device::desktop_id`: minted once, rotated once on
/// a host-name change). Tauri glue; `DesktopChats` itself is free of Tauri types.
pub(crate) fn desktop_chats<R: Runtime>(app: &AppHandle<R>) -> DesktopChats {
    let app_state = app.clone();
    let app_data = app.path().app_data_dir().ok();
    DesktopChats::for_app_data(
        Arc::new(move |label| {
            app_state
                .try_state::<crate::state::AppState>()
                .map(|s| s.get_or_create(label))
        }),
        app_data,
    )
}

/// The session store with every port that is the same wherever Writer runs.
fn start_sessions(
    host: &dyn Host,
    kind: HostKind,
    scope: &FeatureScope,
) -> Result<Arc<AgentSessions>, String> {
    let points = host
        .points()
        .ok_or_else(|| "points are not installed".to_string())?;
    let state = AgentSessions::with_spawner(Timing::default(), scope.spawner(), points)?;
    let host = host.clone_host();
    let ports = state.ports();
    // the runner resolves cwd and the appended system prompt through the project library
    ports.set_project(Arc::new(ProjectLibrary));
    // the chat store port is installed by the shared launch assembly (`assemble_start`) at every
    // start, not here; the MCP servers switched off are read from the settings at each spawn
    ports.set_settings(Arc::new(host_ports::Settings(Arc::clone(&host))));
    // what the features on tell every agent about their tools, read at each session start
    ports.set_guidance(Arc::new(host_ports::Guidance {
        host: Arc::clone(&host),
        kind,
    }));
    ports.set_approvals(Arc::new(host_ports::Approvals(Arc::clone(&host))));
    // the shell gate's facts (ADR 2026-12-02), read at each shell call
    ports.set_shell_gate(Arc::new(host_ports::Gate {
        host: Arc::clone(&host),
        kind,
    }));
    // the tools Writer serves a chat in-process reach the running Writer through its dispatcher
    // (ADR 2026-12-15); the desktop's is installed with its other ports
    if let Some(link) = host.app_link_port() {
        ports.set_app_link(link);
    }
    let sessions = scope.manage(state);
    // What the scope counts, stops and reports, without keeping the state alive past its stop.
    let weak = Arc::downgrade(&sessions);
    scope.adopt(Kind::Process, {
        let w = weak.clone();
        move || w.upgrade().map_or(0, |s| s.process_count())
    });
    scope.on_stop({
        let w = weak.clone();
        move || {
            if let Some(s) = w.upgrade() {
                s.stop();
            }
        }
    });
    scope.busy_probe({
        let w = weak.clone();
        move || {
            let n = w.upgrade()?.working_total();
            (n > 0).then(|| format!("{n} running chat{}", if n == 1 { "" } else { "s" }))
        }
    });
    // Config files the running CLIs read at start (skills, `.mcp.json`, settings, CLAUDE.md):
    // the app's one file watcher reports them, `agent::config_sync` decides what is stale.
    scope
        .observe(Box::new(move |label, root, paths, own| {
            if let Some(s) = weak.upgrade() {
                s.paths_changed(label, root, paths, own);
            }
        }))
        .map_err(|e| e.to_string())?;
    Ok(sessions)
}

fn install_desktop_ports<R: Runtime>(app: &AppHandle<R>, sessions: &AgentSessions) {
    let ports = sessions.ports();
    ports.set_approvals(Arc::new(KeychainApprovals(app.clone())));
    ports.set_app_link(Arc::new(crate::commands::ipc::AppDispatch(app.clone())));
}

/// The chats a headless host runs itself, with the writer of their notes (`agent::host_chats`).
fn start_host_chats(host: &dyn Host, sessions: Arc<AgentSessions>, scope: &FeatureScope) {
    let ports = sessions.ports();
    // before any chat: a model list or a hand-over's summary runs the agent's program too
    ports.set_credentials(Arc::new(host_ports::Credentials(host.clone_host())));
    ports.set_mcp_servers(Arc::new(host_ports::McpServers(host.clone_host())));
    let chats = scope.manage(HostChats::new(
        host.clone_host(),
        crate::serve::SERVE_LABEL,
        sessions,
        scope.spawner(),
    ));
    // made as the server starts, not by its first chat: one that cannot be made is in the log then,
    // and the image's check (`verify-container.sh`), which starts no chat, sees the real one
    chats.launcher();
    let weak = Arc::downgrade(&chats);
    scope.on_stop(move || {
        if let Some(chats) = weak.upgrade() {
            chats.shutdown();
        }
    });
}

impl<R: Runtime> TauriFeature<R> for Agent {
    /// The `plugin:agent|agent_*` commands; the list is `bindings::builder`.
    fn invoke_handler(&self) -> Option<InvokeHandler<R>> {
        Some(Box::new(bindings::builder::<R>().invoke_handler()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ConfigValue, Settings};
    use crate::features::ipc_tests::{app_with, request};
    use crate::features::{
        busy, exit, install_features, is_started, plan, settings_written, start_feature,
        stop_feature, workspace_close, Manifest,
    };
    use crate::state::AppState;
    use serde_json::json;
    use tauri::test::{get_ipc_response, mock_app, MockRuntime};
    use tauri::{Manager, WebviewWindowBuilder};

    fn settings(on: Option<bool>) -> (tempfile::TempDir, Settings) {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Settings::new(dir.path().to_path_buf()).unwrap();
        if let Some(on) = on {
            s.set_global("features.agent.enabled", ConfigValue::Bool(on))
                .unwrap();
        }
        (dir, s)
    }

    fn agent() -> Vec<&'static dyn Feature> {
        vec![&Agent]
    }

    #[test]
    fn the_manifest_names_the_hooks_the_feature_implements() {
        let m: Manifest = serde_json::from_str(include_str!("../feature.json")).unwrap();
        assert_eq!(m.id, "agent");
        assert_eq!(
            m.rust.hooks,
            ["start", "stop", "onWorkspaceClose", "onExit"]
        );
        let raw: serde_json::Value = serde_json::from_str(include_str!("../feature.json")).unwrap();
        let cli: Vec<_> = cli::COMMANDS.iter().map(|c| c.name).collect();
        assert_eq!(raw["rust"]["cliCommands"], serde_json::json!(cli));
        assert!(cli::COMMANDS.iter().all(|c| c.feature == Some("agent")));
        assert!(m.has_rust());
    }

    #[test]
    fn enabled_it_manages_the_sessions_and_the_hooks_run_without_a_session() {
        let (_dir, s) = settings(None);
        let app = mock_app();
        install_features(app.handle(), agent(), &s);
        let sessions = sessions_if_started(app.handle()).expect("state is in the scope");
        assert_eq!(sessions.live_count("main"), 0);
        workspace_close(app.handle(), "main");
        exit(app.handle());
        assert_eq!(sessions.live_count("main"), 0);
    }

    #[test]
    fn switched_off_there_is_no_state_and_no_hook() {
        let (_dir, s) = settings(Some(false));
        assert!(plan(&agent(), &s, crate::features::HostKind::Desktop).is_empty());
        let app = mock_app();
        install_features(app.handle(), agent(), &s);
        assert!(sessions_if_started(app.handle()).is_none());
        assert!(!is_started(app.handle(), "agent"));
        // the hooks of a disabled feature are never reached, and the core paths that name the
        // state read it through the scope
        workspace_close(app.handle(), "main");
        exit(app.handle());
    }

    #[test]
    fn a_second_start_keeps_the_one_state() {
        let (_dir, s) = settings(None);
        let app = mock_app();
        install_features(app.handle(), agent(), &s);
        let first = sessions_if_started(app.handle()).unwrap();
        start_feature(app.handle(), &Agent).unwrap();
        assert!(Arc::ptr_eq(
            &first,
            &sessions_if_started(app.handle()).unwrap()
        ));
    }

    /// A call from `label` to `plugin:agent|<cmd>` under the REAL ACL (build-time permissions and
    /// `capabilities/features/agent.json`): `Err(text)` is the refusal or the command's own error.
    fn call(
        app: &tauri::App<MockRuntime>,
        label: &str,
        cmd: &str,
    ) -> Result<serde_json::Value, String> {
        call_with(app, label, cmd, json!({}))
    }

    fn call_with(
        app: &tauri::App<MockRuntime>,
        label: &str,
        cmd: &str,
        args: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        if app.get_webview_window(label).is_none() {
            WebviewWindowBuilder::new(app, label, Default::default())
                .build()
                .unwrap();
        }
        let w = app.get_webview_window(label).unwrap();
        get_ipc_response(&w, request(&format!("plugin:agent|{cmd}"), args))
            .map(|b| b.deserialize().unwrap())
            .map_err(|e| e.to_string())
    }

    #[test]
    fn every_command_is_allowed_from_main_and_workspace_windows_and_nowhere_else() {
        let app = app_with(agent());
        app.manage(AppState::new());
        let manifest: Manifest = serde_json::from_str(include_str!("../feature.json")).unwrap();
        for cmd in &manifest.rust.commands {
            for label in ["main", "w-1"] {
                // Allowed: whatever the command answers, it is not the ACL refusing it. (Without
                // a workspace the commands that need one answer "No workspace"; the rest may
                // answer with their own input errors.)
                let r = call(&app, label, cmd);
                assert!(
                    !r.as_ref().err().is_some_and(|e| e.contains("not allowed")),
                    "{cmd} from {label}: {r:?}"
                );
            }
            let err = call(&app, "stranger", cmd).unwrap_err();
            assert!(err.contains("not allowed"), "{cmd} from stranger: {err}");
        }
    }

    /// The Changes card must load in a vault that never went through the Obsidian community-plugin
    /// trust gate (no trust file at all): the agent feature being on is its approval.
    #[test]
    fn turn_changes_and_undo_work_in_a_vault_that_is_not_plugin_trusted() {
        let app = app_with(agent());
        app.manage(AppState::new());
        let vault = tempfile::tempdir().unwrap();
        app.state::<AppState>()
            .get_or_create("main")
            .replace_workspace_root(vault.path().to_path_buf());
        let chat = "3f1c4ee0-a111-4d52-8c36-6a2f41a29b7c";
        // `null` is the documented answer for a snapshot that is gone; before the fix this was the
        // restricted-mode refusal
        let r = call_with(
            &app,
            "main",
            "agent_turn_changes",
            json!({ "chatId": chat, "turnId": "t1" }),
        );
        assert_eq!(r, Ok(serde_json::Value::Null));
        let r = call_with(
            &app,
            "main",
            "agent_revert_changes",
            json!({ "chatId": chat, "turnId": "t1", "paths": [] }),
        );
        assert_eq!(r, Ok(serde_json::Value::Null));
    }

    /// The memory commands on a fixture vault: list, delete and forget-all act on the memory
    /// folders only and a path is refused as a name. The import is tested in `agent/memory_tests.rs`
    /// against a fake home; no test here calls it, so the real home is never read.
    #[test]
    fn the_memory_commands_work_on_a_fixture_vault_and_stay_in_the_memory_folders() {
        let app = app_with(agent());
        app.manage(AppState::new());
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let mem = root.join(".writer/memory");
        std::fs::create_dir_all(&mem).unwrap();
        std::fs::write(mem.join("MEMORY.md"), "i").unwrap();
        std::fs::write(mem.join("user-cat.md"), "Miso").unwrap();
        std::fs::write(root.join("note.md"), "keep").unwrap();
        app.state::<AppState>()
            .get_or_create("main")
            .replace_workspace_root(root.clone());

        let listed = call_with(
            &app,
            "main",
            "agent_memory_list",
            json!({ "projectPath": null }),
        )
        .unwrap();
        let names: Vec<_> = listed["vault"]["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(names, ["MEMORY.md", "user-cat.md"]);
        assert_eq!(listed["project"], serde_json::Value::Null);

        let del = |name: &str| {
            call_with(
                &app,
                "main",
                "agent_memory_delete",
                json!({ "scope": "vault", "projectPath": null, "name": name }),
            )
        };
        assert!(del("../note.md").is_err());
        assert!(root.join("note.md").exists());
        del("user-cat.md").unwrap();
        assert!(!mem.join("user-cat.md").exists());

        // a project path outside the vault is refused
        assert!(call_with(
            &app,
            "main",
            "agent_memory_forget_all",
            json!({ "scope": "project", "projectPath": "../x" }),
        )
        .is_err());
        let n = call_with(
            &app,
            "main",
            "agent_memory_forget_all",
            json!({ "scope": "vault", "projectPath": null }),
        )
        .unwrap();
        assert_eq!(n, 1);
        assert!(mem.is_dir() && std::fs::read_dir(&mem).unwrap().count() == 0);
        assert_eq!(
            std::fs::read_to_string(root.join("note.md")).unwrap(),
            "keep"
        );
    }

    #[test]
    fn a_command_needing_a_vault_says_so_instead_of_panicking() {
        let app = app_with(agent());
        app.manage(AppState::new());
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(err.contains("No workspace"), "{err}");
    }

    #[test]
    fn switched_off_the_commands_answer_feature_unavailable() {
        let (_dir, s) = settings(Some(false));
        let mut app = tauri::test::mock_builder()
            .setup(move |app| {
                install_features(app.handle(), agent(), &s);
                Ok(())
            })
            .build(crate::features::ipc_tests::test_context())
            .unwrap();
        #[allow(deprecated)]
        app.run_iteration(|_, _| {});
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(err.contains("Feature unavailable: agent"), "{err}");
        assert!(sessions_if_started(app.handle()).is_none());
    }

    /// An app with the agent switched `on` in the settings of its main window, to toggle live.
    fn toggle_app(on: bool, dir: &std::path::Path) -> tauri::App<MockRuntime> {
        let s = crate::features::tests::settings_with(dir, &[("features.agent.enabled", on)]);
        let mut app = tauri::test::mock_builder()
            .manage(AppState::new())
            .setup(move |app| {
                install_features(app.handle(), agent(), &s);
                Ok(())
            })
            .build(crate::features::ipc_tests::test_context())
            .unwrap();
        #[allow(deprecated)]
        app.run_iteration(|_, _| {});
        let state = app
            .state::<AppState>()
            .get_or_create(crate::MAIN_WINDOW_LABEL);
        *state.settings.write() = Some(crate::features::tests::settings_with(
            dir,
            &[("features.agent.enabled", on)],
        ));
        app
    }

    fn set_switch(app: &tauri::App<MockRuntime>, dir: &std::path::Path, on: bool) {
        let state = app
            .state::<AppState>()
            .get_or_create(crate::MAIN_WINDOW_LABEL);
        *state.settings.write() = Some(crate::features::tests::settings_with(
            dir,
            &[("features.agent.enabled", on)],
        ));
        settings_written(app.handle(), "features.agent.enabled");
    }

    #[test]
    fn switched_on_at_runtime_the_commands_work_without_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let app = toggle_app(false, dir.path());
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(err.contains("Feature unavailable: agent"), "{err}");

        set_switch(&app, dir.path(), true);
        assert!(is_started(app.handle(), "agent"));
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(
            err.contains("No workspace"),
            "the command ran (it needs a vault): {err}"
        );

        // and off again: the commands stop answering, nothing is left behind
        set_switch(&app, dir.path(), false);
        assert!(!is_started(app.handle(), "agent"));
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(err.contains("Feature unavailable: agent"), "{err}");
    }

    /// A fake CLI that only stays alive (the protocol is not needed to count chats and processes);
    /// it records its pid so the test can see the process die.
    fn sleepy_cli(dir: &std::path::Path) -> std::path::PathBuf {
        let script = dir.join("claude");
        crate::test_script::write_program(&script, &format!(
                "#!/bin/sh\ncase \"$1\" in --version|auth) echo \"2.1.0 (Claude Code)\"; exit 0;; esac\necho $$ >> \"{}/pids.log\"\nsleep 300 &\nwait\n",
                dir.display()
            ));
        script
    }

    fn start_chat(
        sessions: &AgentSessions,
        root: &std::path::Path,
        cli: &std::path::Path,
        chat: &str,
    ) {
        use crate::agent::events::*;
        use crate::agent::ports::InjectAgentsMd;
        use crate::agent::session::StartParams;
        let sink: crate::agent::session::Sink = Arc::new(|_| {});
        let params = StartParams {
            label: "main".into(),
            root: root.to_path_buf(),
            request: StartSessionRequest {
                chat_id: chat.into(),
                project_path: None,
                resume_session_id: None,
                settings: AgentSettings {
                    binary_path: Some(cli.to_string_lossy().into_owned()),
                    model: None,
                    effort: None,
                    permission_mode: AgentPermissionMode::Manual,
                    allowed_tools: vec![],
                    disallowed_tools: vec![],
                    orchestrate: false,
                    show_thinking: false,
                    auto_reload: false,
                    memory: AgentMemory::Default,
                    tier_models: Default::default(),
                },
                append_system_prompt: None,
                backend: None,
            },
            inject_agents_md: InjectAgentsMd::Auto,
            cli_dir: None,
            skills_bundle: None,
            user_skills: None,
            denied_skills: Vec::new(),
            sources: None,
            sink,
            origin: crate::agent::session::SessionOrigin::Desktop,
            note_exists: None,
        };
        sessions.start(params).unwrap();
    }

    fn alive(pid: i32) -> bool {
        // SAFETY: signal 0 only checks that the process exists
        unsafe { libc::kill(pid, 0) == 0 }
    }

    #[test]
    fn switched_off_at_runtime_with_two_chats_kills_both_processes_and_every_thread() {
        let dir = tempfile::tempdir().unwrap();
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let cli = sleepy_cli(dir.path());
        let app = toggle_app(true, dir.path());
        let sessions = sessions_if_started(app.handle()).unwrap();
        for chat in [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        ] {
            start_chat(&sessions, &root, &cli, chat);
        }
        let log = dir.path().join("pids.log");
        let start = std::time::Instant::now();
        while std::fs::read_to_string(&log).map_or(0, |t| t.lines().count()) < 2 {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "no processes"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let pids: Vec<i32> = std::fs::read_to_string(&log)
            .unwrap()
            .lines()
            .map(|l| l.parse().unwrap())
            .collect();
        assert!(pids.iter().all(|p| alive(*p)), "{pids:?}");
        assert_eq!(sessions.live_count("main"), 2);
        // a message starts a turn (the fake never answers): both chats are in the middle of one
        for chat in [
            "11111111-1111-4111-8111-111111111111",
            "22222222-2222-4222-8222-222222222222",
        ] {
            sessions
                .send("main", chat, "m", "hello".into(), &[])
                .unwrap();
        }
        let reason = busy(app.handle());
        assert_eq!(reason.len(), 1);
        assert_eq!(reason[0].id, "agent");
        assert_eq!(reason[0].reason, "2 running chats");

        set_switch(&app, dir.path(), false);
        assert!(!is_started(app.handle(), "agent"));
        let start = std::time::Instant::now();
        while pids.iter().any(|p| alive(*p)) {
            assert!(
                start.elapsed() < std::time::Duration::from_secs(10),
                "a process survived"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(sessions.live_count("main"), 0);
        assert_eq!(sessions.process_count(), 0);
        assert!(busy(app.handle()).is_empty());
        // a late call after the stop cannot start a chat
        let err = call(&app, "main", "agent_list_chats").unwrap_err();
        assert!(err.contains("Feature unavailable: agent"), "{err}");

        // turned back on, it works again
        set_switch(&app, dir.path(), true);
        assert!(is_started(app.handle(), "agent"));
        stop_feature(app.handle(), "agent", true);
    }
}
