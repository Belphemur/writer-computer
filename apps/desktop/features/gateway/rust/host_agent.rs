//! The gateway's agent seam over the host's one agent (`SPECs/server-mode-spec.md` §6.1, §6.6–§6.8,
//! §2.3): a narrow `AgentPort` over the `agent` feature's `HostChats`. The agent stays the only
//! owner of the session store, the notes, permissions, the Changes store and processes; the gateway
//! keeps which chats have a room and what each room hears. The agent is looked up at every use:
//! switched off it is not there, and switched on again it is another one.

use super::core::agent::{
    notification_from_event, AgentNotification, AgentOpen, AgentPort, AgentSink, TurnState,
};
use crate::agent::backend::AgentModel;
use crate::agent::events::{PermissionDecision, QuestionAnswer};
use crate::agent::host_chats::{ChatNews, ChatSink, HostChats};
use crate::agent::host_settings::host_agent_settings;
use crate::agent::session::{AgentSessions, SessionOrigin, AGENT_UNAVAILABLE};
use crate::features::host::{host_text, Host};
use crate::features::points::Points;
use crate::serve::SERVE_LABEL;
use crate::text_diff::DiffRowKind;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;

/// The chats with a room, each with what its room hears.
pub struct HostAgent {
    host: Arc<dyn Host>,
    points: Points,
    opens: Mutex<HashMap<String, (AgentOpen, AgentSink)>>,
    #[cfg(test)]
    pub(crate) shutdowns: std::sync::atomic::AtomicUsize,
}

impl HostAgent {
    pub fn new(host: Arc<dyn Host>, points: Points) -> Self {
        Self {
            host,
            points,
            opens: Mutex::new(HashMap::new()),
            #[cfg(test)]
            shutdowns: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// The host's agent, while it is on.
    pub(crate) fn running(&self) -> Option<Arc<HostChats>> {
        crate::features::host_chats(&*self.host.features()?)
    }

    /// Whether this host still holds a session for `chat_id` (removed when its process exits).
    #[cfg(test)]
    pub fn has_session(&self, chat_id: &str) -> bool {
        self.running()
            .is_some_and(|a| a.sessions().by_chat(chat_id).is_some())
    }

    fn agent(&self) -> Result<Arc<HostChats>, String> {
        self.running()
            .ok_or_else(|| format!("the {AGENT_UNAVAILABLE}: it is turned off"))
    }

    fn opened(&self, chat_id: &str) -> Option<AgentOpen> {
        self.opens.lock().get(chat_id).map(|(open, _)| open.clone())
    }

    fn label(&self, chat_id: &str) -> String {
        self.opened(chat_id)
            .map_or_else(|| SERVE_LABEL.to_string(), |o| o.label)
    }

    /// `f` on the store of a chat of this gateway, with the chat's window label.
    fn with_session(
        &self,
        chat_id: &str,
        f: impl FnOnce(&AgentSessions, &str) -> Result<(), crate::agent::session::Rejected>,
    ) -> Result<(), String> {
        f(self.agent()?.sessions(), &self.label(chat_id)).map_err(|e| e.0)
    }

    /// The gateway stops: the chats with a room end, their notes whole; every other chat of the host
    /// goes on.
    pub fn shutdown(&self) {
        #[cfg(test)]
        self.shutdowns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // taken out first: a send that is on its way sees that its room is gone (`Self::send`)
        let opens = std::mem::take(&mut *self.opens.lock());
        self.end(opens.into_values().map(|(open, _)| open));
    }

    /// The room is gone, as [`Self::shutdown`] leaves it for a send its end did not see.
    #[cfg(test)]
    pub(crate) fn forget_room(&self, chat_id: &str) {
        self.opens.lock().remove(chat_id);
    }

    /// The window or vault closed: its chats with a room end. The rooms stay.
    pub fn end_window(&self, label: &str) {
        let opens: Vec<AgentOpen> = self
            .opens
            .lock()
            .values()
            .filter(|(open, _)| open.label == label)
            .map(|(open, _)| open.clone())
            .collect();
        self.end(opens);
    }

    fn end(&self, opens: impl IntoIterator<Item = AgentOpen>) {
        let mut by_label: HashMap<String, Vec<String>> = HashMap::new();
        for open in opens {
            by_label.entry(open.label).or_default().push(open.chat_id);
        }
        let Some(agent) = self.running() else {
            return;
        };
        for (label, chats) in by_label {
            agent.end(&label, &chats);
        }
    }
}

/// What the room of a chat hears of it.
fn room_sink(sink: AgentSink) -> ChatSink {
    Arc::new(move |news| {
        let told = match news {
            ChatNews::Event { event, is_shell } => notification_from_event(event, is_shell),
            ChatNews::Saving(failed) => Some(AgentNotification::Saving {
                problem: failed.map(|e| e.save_reason().to_string()),
            }),
        };
        if let Some(n) = told {
            sink(n);
        }
    })
}

impl AgentPort for HostAgent {
    fn open(&self, request: AgentOpen, sink: AgentSink) {
        self.opens
            .lock()
            .insert(request.chat_id.clone(), (request, sink));
    }

    fn is_open(&self, chat_id: &str) -> bool {
        self.opens.lock().contains_key(chat_id)
    }

    fn turn_state(&self, chat_id: &str) -> TurnState {
        self.running()
            .map(|agent| agent.turn(chat_id))
            .unwrap_or_default()
    }

    fn told_unsent(&self, chat_id: &str) {
        if let Some(agent) = self.running() {
            agent.told_unsent(chat_id);
        }
    }

    fn request_ownership(
        &self,
        chat_id: &str,
        host_device_id: &str,
        owner_device_id: &str,
        cancel: &crate::features::scope::CancelToken,
    ) -> super::core::agent::OwnershipRequestResult {
        use super::core::agent::OwnershipRequestResult;
        let timeout = super::core::agent::OWNERSHIP_ASK_TIMEOUT;
        let deadline_ms =
            crate::features::recovery::now_ms().saturating_add(timeout.as_millis() as u64);
        let args = serde_json::json!({
            "chatId": chat_id,
            "hostDeviceId": host_device_id,
            "requester": "host",
            "deadlineMs": deadline_ms,
        });
        match self
            .host
            .ask_device(owner_device_id, "ownership.request", args, timeout, cancel)
        {
            Ok(value) => {
                if value.get("accepted").and_then(serde_json::Value::as_bool) == Some(true) {
                    let markdown = value
                        .get("markdown")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    match value
                        .get("epoch")
                        .and_then(serde_json::Value::as_u64)
                        .map(|e| e as u32)
                    {
                        Some(epoch) if !markdown.is_empty() => {
                            OwnershipRequestResult::Accepted { markdown, epoch }
                        }
                        _ => OwnershipRequestResult::Failed,
                    }
                } else {
                    // a refusal this host does not know reads as no typed reason
                    OwnershipRequestResult::Refused(
                        value
                            .get("refusal")
                            .and_then(|r| serde_json::from_value(r.clone()).ok()),
                    )
                }
            }
            Err(e) if e == "offline" => OwnershipRequestResult::Offline,
            Err(e) if e == "timeout" => OwnershipRequestResult::TimedOut,
            Err(e) if e.starts_with("refused:") => OwnershipRequestResult::Refused(None),
            Err(_) => OwnershipRequestResult::Failed,
        }
    }

    fn send(&self, chat_id: &str, text: &str) -> Result<(), String> {
        let agent = self.agent()?;
        let (open, sink) = self
            .opens
            .lock()
            .get(chat_id)
            .cloned()
            .ok_or_else(|| "chat is not open".to_string())?;
        agent.send(
            &open,
            SessionOrigin::HostGateway,
            Some(room_sink(sink)),
            text,
        )?;
        if !self.is_open(chat_id) {
            // the gateway stopped or the chat was closed before the agent knew of this message
            agent.close(&open.label, chat_id);
            return Err("chat is not open".into());
        }
        Ok(())
    }

    fn close_chat(&self, chat_id: &str) {
        let label = self.label(chat_id);
        self.opens.lock().remove(chat_id);
        if let Some(agent) = self.running() {
            agent.close(&label, chat_id);
        }
    }

    fn cancel(&self, chat_id: &str) -> Result<bool, String> {
        self.agent()?.stop_turn(&self.label(chat_id), chat_id)
    }

    fn permission(
        &self,
        chat_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), String> {
        self.with_session(chat_id, |s, label| {
            s.permission(label, chat_id, request_id, decision, None, None, None)
        })
    }

    fn answer_question(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), String> {
        self.with_session(chat_id, |s, label| {
            s.answer_question(label, chat_id, request_id, answers)
        })
    }

    fn finish_secret_row(
        &self,
        chat_id: &str,
        request_id: &str,
        name: &str,
        outcome: crate::agent::events::SecretOutcome,
    ) -> Result<(), String> {
        self.with_session(chat_id, |s, label| {
            s.finish_secret_row(label, chat_id, request_id, name, outcome)
        })
    }

    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String> {
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            if !crate::agent::session::valid_model_name(m) {
                return Err("invalid model name".into());
            }
        }
        // switched off, nothing can keep the choice in the chat's note: it is not made
        let agent = self.agent()?;
        let open = self.opens.lock().get_mut(chat_id).map(|(open, _)| {
            open.model = model.map(str::to_string);
            open.clone()
        });
        open.map_or(Ok(()), |open| agent.set_model(&open))
    }

    fn permission_mode(&self) -> String {
        host_agent_settings(&*self.host)
            .permission_mode
            .as_cli_arg()
            .to_string()
    }

    fn apply_permission_mode(&self) {
        let Some(agent) = self.running() else {
            return;
        };
        let sessions = agent.sessions();
        let mode = host_agent_settings(&*self.host).permission_mode;
        let opens: Vec<AgentOpen> = self.opens.lock().values().map(|(o, _)| o.clone()).collect();
        for open in opens {
            // a chat without a session starts with the setting
            let mode = sessions.permission_mode_for(&open.root, open.project_path.as_deref(), mode);
            let _ = sessions.set_permission_mode(&open.label, &open.chat_id, mode);
        }
    }

    fn changes_excerpt(&self, chat_id: &str, turn_id: &str) -> Option<Vec<String>> {
        let agent = self.running()?;
        let sessions = agent.sessions();
        let open = self.opened(chat_id)?;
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
            }
        }
        Some(lines)
    }

    fn default_agent(&self) -> String {
        crate::features::default_agent_backend(&*self.host, Some(&self.points))
    }

    fn list_agents(&self) -> Vec<String> {
        crate::features::live_agent_backends(&*self.host, &self.points)
    }

    fn list_models(&self, backend: Option<&str>) -> Vec<AgentModel> {
        let Some(dir) = self.host.app_data_dir() else {
            return Vec::new();
        };
        let backend = backend
            .map(str::to_string)
            .unwrap_or_else(|| self.default_agent());
        crate::agent::model_cache::read(&dir, &backend).unwrap_or_default()
    }

    fn fetch_models(&self, backend: &str) -> Result<Vec<AgentModel>, String> {
        let agent = self.agent()?;
        let sessions = agent.sessions();
        let backend = sessions.backend_for(Some(backend)).map_err(|e| e.0)?;
        let override_path = host_text(&*self.host, SERVE_LABEL, backend.ops().binary_setting());
        sessions.list_models(
            &backend,
            override_path.as_deref(),
            self.host.app_data_dir().as_deref(),
        )
    }
}
