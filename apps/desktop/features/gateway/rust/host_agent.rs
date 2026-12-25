//! The gateway's agent seam over the agent core on the headless host
//! (`SPECs/server-mode-spec.md` §6.1, §6.6–§6.8, §2.3): a narrow `AgentPort` over one
//! `AgentSessions` built from host ports. The agent core stays the only owner of chats,
//! permissions, the Changes store and processes; the gateway only drives it. Nothing here
//! names Tauri and no process starts until the first message of a chat.

use super::core::agent::{notification_from_event, AgentOpen, AgentPort, AgentSink};
use crate::agent::backend::AgentModel;
use crate::agent::events::{
    AgentMemory, AgentPermissionMode, AgentSettings, Effort, PermissionDecision, QuestionAnswer,
    StartSessionRequest,
};
use crate::agent::ports::{
    ApprovalsPort, CredentialsPort, DesktopChats, GuidancePort, InjectAgentsMd, SettingsPort,
};
use crate::agent::project_context::ProjectLibrary;
use crate::agent::session::{AgentSessions, SessionOrigin, Timing};
use crate::agent::shell_gate::{GateData, GateSource, NoGateData};
use crate::agent::start_assembly::{assemble_start, StartInput};
use crate::features::host::Host;
use crate::features::points::Points;
use crate::features::scope::Spawner;
use crate::text_diff::DiffRowKind;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

/// The gateway's real agent port for the headless host. `sessions` is built lazily on the first
/// chat operation, so an idle/unconfigured gateway starts no agent threads or processes.
pub struct HostAgent {
    host: Arc<dyn Host>,
    spawner: Spawner,
    points: Points,
    sessions: Mutex<Option<Arc<AgentSessions>>>,
    opens: Mutex<HashMap<String, AgentOpen>>,
    sinks: Mutex<HashMap<String, AgentSink>>,
}

impl HostAgent {
    pub fn new(host: Arc<dyn Host>, spawner: Spawner, points: Points) -> Self {
        Self {
            host,
            spawner,
            points,
            sessions: Mutex::new(None),
            opens: Mutex::new(HashMap::new()),
            sinks: Mutex::new(HashMap::new()),
        }
    }

    fn sessions(&self) -> Result<Arc<AgentSessions>, String> {
        if let Some(s) = self.sessions.lock().clone() {
            return Ok(s);
        }
        let sessions = Arc::new(AgentSessions::with_spawner(
            Timing::default(),
            self.spawner.clone(),
            self.points.clone(),
        )?);
        let ports = sessions.ports();
        ports.set_project(Arc::new(ProjectLibrary));
        ports.set_settings(Arc::new(HostSettingsPort {
            host: Arc::clone(&self.host),
        }));
        ports.set_guidance(Arc::new(HostGuidance {
            host: Arc::clone(&self.host),
        }));
        ports.set_approvals(Arc::new(HostApprovals {
            host: Arc::clone(&self.host),
        }));
        ports.set_shell_gate(Arc::new(HostGateSource {
            host: Arc::clone(&self.host),
        }));
        let host_state = Arc::clone(&self.host);
        let state_for = Arc::new(move |label: &str| host_state.ensure_workspace_state(label));
        let data_dir = self.host.app_data_dir();
        let device = Arc::new(move || {
            let dir = data_dir.as_ref()?;
            crate::device::existing_id(dir).or_else(|| crate::device::id(dir).ok())
        });
        ports.set_chats(Arc::new(DesktopChats::new(state_for, device)));
        *self.sessions.lock() = Some(Arc::clone(&sessions));
        Ok(sessions)
    }

    fn label(&self, chat_id: &str) -> String {
        self.opens
            .lock()
            .get(chat_id)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| crate::serve::SERVE_LABEL.to_string())
    }

    /// Stop every chat's process and the agent threads (feature stop / exit).
    pub fn shutdown(&self) {
        if let Some(sessions) = self.sessions.lock().take() {
            sessions.kill_all();
            sessions.stop();
        }
        self.opens.lock().clear();
        self.sinks.lock().clear();
    }

    /// The window or vault closed: kill its chats' processes.
    pub fn kill_window(&self, label: &str) {
        if let Some(sessions) = self.sessions.lock().clone() {
            sessions.kill_window(label);
        }
    }

    fn start_chat(&self, sessions: &Arc<AgentSessions>, open: &AgentOpen) -> Result<(), String> {
        let sink = self
            .sinks
            .lock()
            .get(&open.chat_id)
            .cloned()
            .ok_or_else(|| "the chat has no gateway sink".to_string())?;
        let sessions_for_sink = Arc::clone(sessions);
        let chat_for_sink = open.chat_id.clone();
        let mapped = Arc::clone(&sink);
        let event_sink: crate::agent::session::Sink = Arc::new(move |env| {
            let is_shell = |tool: &str| {
                sessions_for_sink
                    .by_chat(&chat_for_sink)
                    .is_some_and(|s| s.backend().tools().is_shell(tool))
            };
            if let Some(n) = notification_from_event(&env.event, &is_shell) {
                mapped(n);
            }
        });
        let mut settings = host_agent_settings(&*self.host);
        if let Some(model) = open.model.as_deref().filter(|m| !m.trim().is_empty()) {
            settings.model = Some(model.to_string());
        }
        let request = StartSessionRequest {
            chat_id: open.chat_id.clone(),
            project_path: open.project_path.clone(),
            resume_session_id: None,
            settings,
            append_system_prompt: None,
            backend: open.backend.clone(),
        };
        let skills_bundle = self
            .host
            .skills_bundle_home()
            .and_then(|home| crate::managed_skills::Bundle::open(&home));
        let cli_dir = self
            .host
            .spawn_identity()
            .map(|identity| identity.bin_dir.clone())
            .or_else(|| {
                self.host
                    .app_data_dir()
                    .and_then(|dir| crate::agent::cli_launcher::shared_dir(&dir))
            });
        let inject_agents_md =
            InjectAgentsMd::parse(host_string(&*self.host, "agent.inject-agents-md").as_deref());
        let host_state = Arc::clone(&self.host);
        let state_for = Arc::new(move |label: &str| host_state.ensure_workspace_state(label));
        let data_dir = self.host.app_data_dir();
        let device = Arc::new(move || {
            let dir = data_dir.as_ref()?;
            crate::device::existing_id(dir).or_else(|| crate::device::id(dir).ok())
        });
        let chats = Arc::new(DesktopChats::new(state_for, device));
        let params = assemble_start(
            sessions.ports(),
            chats,
            StartInput {
                label: open.label.clone(),
                root: open.root.clone(),
                request,
                inject_agents_md,
                cli_dir,
                skills_bundle,
                user_skills: None,
                denied_skills: Vec::new(),
                sources: None,
                sink: event_sink,
                origin: SessionOrigin::HostGateway,
                credentials: Arc::new(HostCredentialsPort {
                    host: Arc::clone(&self.host),
                }),
            },
        );
        sessions.start(params).map_err(|e| e.0)?;
        if let Some(model) = open.model.as_deref().filter(|m| !m.trim().is_empty()) {
            if let Ok(session) = sessions.get(&open.label, &open.chat_id) {
                if let Err(e) =
                    sessions.set_model(&open.label, &open.chat_id, Some(model.to_string()), None)
                {
                    let _ = session;
                    let _ = e;
                    log::warn!(target: "gateway", "gateway: model could not be set");
                }
            }
        }
        Ok(())
    }
}

impl AgentPort for HostAgent {
    fn open(&self, request: AgentOpen, sink: AgentSink) {
        self.sinks.lock().insert(request.chat_id.clone(), sink);
        self.opens.lock().insert(request.chat_id.clone(), request);
    }

    fn send(&self, chat_id: &str, text: &str) -> Result<(), String> {
        let sessions = self.sessions()?;
        let open = self
            .opens
            .lock()
            .get(chat_id)
            .cloned()
            .ok_or_else(|| "chat is not open".to_string())?;
        if sessions.by_chat(chat_id).is_none() {
            self.start_chat(&sessions, &open)?;
        }
        let message_id = uuid::Uuid::new_v4().to_string();
        sessions
            .send(&open.label, chat_id, &message_id, text.to_string(), &[])
            .map_err(|e| e.0)?;
        Ok(())
    }

    fn cancel(&self, chat_id: &str) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions.cancel(&label, chat_id).map_err(|e| e.0)?;
        Ok(())
    }

    fn permission(
        &self,
        chat_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions
            .permission(&label, chat_id, request_id, decision, None, None, None)
            .map_err(|e| e.0)
    }

    fn answer_question(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), String> {
        let sessions = self.sessions()?;
        let label = self.label(chat_id);
        sessions
            .answer_question(&label, chat_id, request_id, answers)
            .map_err(|e| e.0)
    }

    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String> {
        if let Some(open) = self.opens.lock().get_mut(chat_id) {
            open.model = model.map(str::to_string);
        }
        let Some(sessions) = self.sessions.lock().clone() else {
            return Ok(());
        };
        if sessions.by_chat(chat_id).is_none() {
            return Ok(());
        }
        let label = self.label(chat_id);
        sessions
            .set_model(&label, chat_id, model.map(str::to_string), None)
            .map_err(|e| e.0)
    }

    fn changes_excerpt(&self, chat_id: &str, turn_id: &str) -> Option<Vec<String>> {
        let sessions = self.sessions.lock().clone()?;
        let open = self.opens.lock().get(chat_id).cloned()?;
        let detail = sessions.changes().detail(chat_id, turn_id, &open.root)?;
        let mut lines = Vec::new();
        for file in detail.files {
            for row in file.rows {
                let prefix = match row.kind {
                    DiffRowKind::Add => "+",
                    DiffRowKind::Del => "-",
                    DiffRowKind::Context => " ",
                };
                lines.push(format!("{prefix}{}", row.text));
                if lines.len() >= 24 {
                    return Some(lines);
                }
            }
        }
        Some(lines)
    }

    fn default_agent(&self) -> String {
        host_string(&*self.host, "agent.default-backend")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "claude".to_string())
    }

    fn list_agents(&self) -> Vec<String> {
        let mut out = vec!["claude".to_string()];
        let Some(points) = self.host.points() else {
            return out;
        };
        for f in crate::features::registry() {
            let Ok(m) = f.manifest() else { continue };
            if !m.extends.iter().any(|p| p == "agent.backends") {
                continue;
            }
            if !crate::features::is_live_host(&*self.host, &m.id) {
                continue;
            }
            if points.ask(&crate::agent::api::BACKENDS, &m.id).is_some() && !out.contains(&m.id) {
                out.push(m.id.clone());
            }
        }
        out
    }

    fn list_models(&self, backend: Option<&str>) -> Vec<String> {
        let Some(dir) = self.host.app_data_dir() else {
            return Vec::new();
        };
        let backend = backend
            .map(str::to_string)
            .unwrap_or_else(|| self.default_agent());
        crate::agent::model_cache::read(&dir, &backend)
            .map(|models: Vec<AgentModel>| models.into_iter().map(|m| m.id).collect())
            .unwrap_or_default()
    }
}

fn host_string(host: &dyn Host, key: &str) -> Option<String> {
    host.global_setting(key)
        .and_then(|v| v.as_str().map(str::to_string))
}

fn host_list(host: &dyn Host, key: &str) -> Vec<String> {
    match host.global_setting(key) {
        Some(crate::config::ConfigValue::List(list)) => list,
        _ => Vec::new(),
    }
}

fn host_bool(host: &dyn Host, key: &str, default: bool) -> bool {
    host.global_setting(key)
        .and_then(|v| v.as_bool())
        .unwrap_or(default)
}

/// The host's `agent.*` settings as the agent core's `AgentSettings` (the same keys the desktop
/// pane sends in `agent_start`). The gateway never overrides the host's permission mode.
pub fn host_agent_settings(host: &dyn Host) -> AgentSettings {
    let effort = host_string(host, "agent.effort").and_then(|s| match s.trim() {
        "low" => Some(Effort::Low),
        "medium" => Some(Effort::Medium),
        "high" => Some(Effort::High),
        "xhigh" => Some(Effort::Xhigh),
        "max" => Some(Effort::Max),
        _ => None,
    });
    let permission_mode = match host_string(host, "agent.permission-mode").as_deref() {
        Some("acceptEdits") => AgentPermissionMode::AcceptEdits,
        Some("plan") => AgentPermissionMode::Plan,
        Some("auto") => AgentPermissionMode::Auto,
        Some("dontAsk") => AgentPermissionMode::DontAsk,
        _ => AgentPermissionMode::Manual,
    };
    let memory = match host_string(host, "agent.memory").as_deref() {
        Some("vault") => AgentMemory::Vault,
        Some("off") => AgentMemory::Off,
        _ => AgentMemory::Default,
    };
    AgentSettings {
        binary_path: host_string(host, "agent.binary-path")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        model: host_string(host, "agent.model")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty()),
        effort,
        permission_mode,
        allowed_tools: host_list(host, "agent.allowed-tools"),
        disallowed_tools: host_list(host, "agent.disallowed-tools"),
        orchestrate: host_bool(host, "agent.orchestrate", true),
        show_thinking: host_bool(host, "agent.show-thinking", true),
        auto_reload: host_bool(host, "agent.auto-reload", true),
        memory,
        tier_models: Default::default(),
    }
}

struct HostSettingsPort {
    host: Arc<dyn Host>,
}

impl SettingsPort for HostSettingsPort {
    fn list(&self, _label: &str, key: &str) -> Vec<String> {
        host_list(&*self.host, key)
    }

    fn number(&self, _label: &str, key: &str) -> Option<f64> {
        self.host.global_setting(key).and_then(|v| v.as_f64())
    }
}

struct HostGuidance {
    host: Arc<dyn Host>,
}

impl GuidancePort for HostGuidance {
    fn guidance(&self) -> crate::features::guidance::Guidance {
        crate::features::agent_guidance_host(&*self.host)
    }
}

struct HostApprovals {
    host: Arc<dyn Host>,
}

impl ApprovalsPort for HostApprovals {
    fn approved(&self, project: &Path, names: &[String]) -> bool {
        let project = project.to_string_lossy();
        self.host
            .secrets()
            .and_then(|s| s.approved(&project, names).ok())
            .unwrap_or(false)
    }

    fn approve(&self, _project: &Path, _names: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn shell_rules(&self, project: &Path) -> Vec<String> {
        let project = project.to_string_lossy();
        self.host
            .secrets()
            .and_then(|s| s.shell_rules(&project).ok())
            .unwrap_or_default()
    }

    fn confirm_shell_chat(&self, _rules: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn allow_shell(&self, _project: &Path, _rules: &[String]) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.host
            .secrets()
            .and_then(|s| s.folder_choices().ok())
            .unwrap_or_default()
    }

    fn approve_for_chat(
        &self,
        _names: &[String],
        _folders: &[crate::pysandbox::grants::Folder],
        _online: bool,
    ) -> Result<(), String> {
        Err("Always allow is only available on the desktop".into())
    }
}

struct HostGateSource {
    host: Arc<dyn Host>,
}

impl GateSource for HostGateSource {
    fn data(&self, root: &Path) -> GateData {
        let inner: Arc<dyn GateSource> = match self.host.spawn_identity() {
            Some(identity) => Arc::new(crate::agent::gate_source::DiskGateSource::for_host(
                identity,
            )),
            None => match self.host.app_data_dir() {
                Some(dir) => Arc::new(crate::agent::gate_source::DiskGateSource::for_bare_host(
                    dir,
                )),
                None => Arc::new(NoGateData),
            },
        };
        inner.data(root)
    }
}

struct HostCredentialsPort {
    host: Arc<dyn Host>,
}

impl CredentialsPort for HostCredentialsPort {
    fn injected_env_for(&self, backend: &str) -> Vec<(String, String)> {
        crate::serve::agents::injected_env_for(self.host.secrets(), backend)
    }
}
