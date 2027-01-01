//! The gateway's agent seam over the host's one agent (`SPECs/server-mode-spec.md` §6.1, §6.6–§6.8,
//! §2.3): a narrow `AgentPort` over the `agent` feature's `HostChats`. The agent stays the only
//! owner of the session store, the notes, permissions, the Changes store and processes; the gateway
//! keeps which chats have a room and what each room hears. The agent is looked up at every use:
//! switched off it is not there, and switched on again it is another one.

use super::core::agent::{
    notification_from_event, AgentNotification, AgentOpen, AgentPort, AgentSink, NotAnswered,
    TurnState, WaitingCard,
};
use super::core::cards::CardKey;
use crate::agent::backend::AgentModel;
use crate::agent::cards::{CardPlace, CardReply, ALREADY_ANSWERED};
use crate::agent::events::{AgentEvent, ContextRef};
use crate::agent::files::{FileKind, FileRefused};
use crate::agent::host_chats::{ChatNews, ChatSink, HostChats, HostMessage, SendRefused};
use crate::agent::host_settings::host_permission_mode;
use crate::agent::session::{SessionOrigin, AGENT_UNAVAILABLE};
use crate::features::host::Host;
use crate::features::points::Points;
use crate::serve::SERVE_LABEL;
use crate::text_diff::DiffRowKind;
use parking_lot::Mutex;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

#[derive(Default)]
struct Opens {
    chats: HashMap<String, (AgentOpen, AgentSink)>,
    /// The gateway stopped: no chat is opened any more.
    stopped: bool,
}

/// The chats with a room, each with what its room hears.
pub struct HostAgent {
    host: Arc<dyn Host>,
    points: Points,
    opens: Mutex<Opens>,
    #[cfg(test)]
    pub(crate) shutdowns: std::sync::atomic::AtomicUsize,
}

impl HostAgent {
    pub fn new(host: Arc<dyn Host>, points: Points) -> Self {
        Self {
            host,
            points,
            opens: Mutex::default(),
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
        self.opens
            .lock()
            .chats
            .get(chat_id)
            .map(|(open, _)| open.clone())
    }

    fn label(&self, chat_id: &str) -> String {
        self.opened(chat_id)
            .map_or_else(|| SERVE_LABEL.to_string(), |o| o.label)
    }

    /// The gateway stops: the chats with a room end, their notes whole; every other chat of the host
    /// goes on.
    pub fn shutdown(&self) {
        #[cfg(test)]
        self.shutdowns
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // taken out first: a send that is on its way sees that its room is gone (`Self::send`)
        let opens = {
            let mut opens = self.opens.lock();
            opens.stopped = true;
            std::mem::take(&mut opens.chats)
        };
        self.end(opens.into_values().map(|(open, _)| open));
    }

    /// The room is gone, as [`Self::shutdown`] leaves it for a send its end did not see.
    #[cfg(test)]
    pub(crate) fn forget_room(&self, chat_id: &str) {
        self.opens.lock().chats.remove(chat_id);
    }

    /// The window or vault closed: its chats with a room end. The rooms stay.
    pub fn end_window(&self, label: &str) {
        let opens: Vec<AgentOpen> = self
            .opens
            .lock()
            .chats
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

/// What the room of a chat hears of it from `agent`. Its cards come from the session, as every other
/// place that shows them has them.
fn room_sink(agent: &HostChats, open: &AgentOpen, sink: AgentSink) -> ChatSink {
    let sessions = Arc::downgrade(agent.sessions());
    let (label, chat) = (open.label.clone(), open.chat_id.clone());
    Arc::new(move |news| {
        let event = match news {
            ChatNews::Event { event } => event,
            ChatNews::Saving(failed) => {
                sink(AgentNotification::Saving {
                    problem: failed.map(|e| e.save_reason().to_string()),
                });
                return;
            }
            ChatNews::Sent {
                origin,
                text,
                files,
                ..
            } => {
                match origin {
                    // the room has its own messages already
                    SessionOrigin::HostGateway => {}
                    SessionOrigin::HostControl | SessionOrigin::Desktop => {
                        sink(AgentNotification::FromDesktop {
                            text: text.to_string(),
                            files: files.to_vec(),
                        });
                    }
                }
                return;
            }
        };
        if let Some(n) = notification_from_event(event) {
            sink(n);
            return;
        }
        let Some(sessions) = sessions.upgrade() else {
            return;
        };
        if let AgentEvent::SecretRowStored { request_id, .. } = event {
            // the card shows only what is still wanted: the room has it again
            let open = sessions.open_cards(&label, &chat);
            if let Some((_, card)) = open.into_iter().find(|(_, c)| c.id == *request_id) {
                sink(AgentNotification::CardOpened(card));
            }
        } else if let Some(card) = sessions.card_opened(&chat, event) {
            sink(AgentNotification::CardOpened(card));
        } else if let Some(closed) = sessions.card_closed(&chat, event) {
            sink(AgentNotification::CardClosed(closed));
        }
    })
}

impl AgentPort for HostAgent {
    fn open(&self, request: AgentOpen, sink: AgentSink) {
        let kept = (request.clone(), Arc::clone(&sink));
        {
            let mut opens = self.opens.lock();
            if opens.stopped {
                return;
            }
            opens.chats.insert(request.chat_id.clone(), kept);
        }
        let Some(agent) = self.running() else {
            return;
        };
        // whether the chat runs or not: a desktop may be the one who starts it
        let hears = room_sink(&agent, &request, Arc::clone(&sink));
        agent.set_sink(&request.chat_id, hears);
        if self.opened(&request.chat_id).is_none() {
            // the gateway stopped or the chat was closed before the agent knew of this listener
            agent.drop_sink(&request.chat_id);
            return;
        }
        // one that runs already may have cards that wait
        let open = agent
            .sessions()
            .open_cards(&request.label, &request.chat_id);
        for (_, card) in open {
            sink(AgentNotification::CardOpened(card));
        }
    }

    fn is_open(&self, chat_id: &str) -> bool {
        // an agent that was switched off and on is another one, which nobody hears yet
        let heard = || self.running().is_none_or(|a| a.is_heard(chat_id));
        self.opened(chat_id).is_some() && heard()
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

    fn takes_files(&self, chat_id: &str, kinds: &[FileKind]) -> Result<(), FileRefused> {
        match (self.running(), self.opened(chat_id)) {
            (Some(agent), Some(open)) => agent.takes_files(&open, kinds),
            // the send says what is wrong
            _ => Ok(()),
        }
    }

    fn send(&self, chat_id: &str, message: HostMessage) -> Result<Vec<ContextRef>, SendRefused> {
        let closed = || SendRefused::Failed("chat is not open".to_string());
        let agent = self.agent().map_err(SendRefused::Failed)?;
        let (open, sink) = self
            .opens
            .lock()
            .chats
            .get(chat_id)
            .cloned()
            .ok_or_else(closed)?;
        let saved = agent.send_saving(
            &open,
            SessionOrigin::HostGateway,
            Some(room_sink(&agent, &open, sink)),
            message,
        )?;
        if self.opened(chat_id).is_none() {
            // the gateway stopped or the chat was closed before the agent knew of this message
            agent.close(&open.label, chat_id);
            return Err(closed());
        }
        Ok(saved)
    }

    fn close_chat(&self, chat_id: &str) {
        let label = self.label(chat_id);
        self.opens.lock().chats.remove(chat_id);
        if let Some(agent) = self.running() {
            agent.close(&label, chat_id);
        }
    }

    fn cancel(&self, chat_id: &str) -> Result<bool, String> {
        self.agent()?.stop_turn(&self.label(chat_id), chat_id)
    }

    fn answer_card(
        &self,
        chat_id: &str,
        card_id: &str,
        reply: &CardReply,
    ) -> Result<(), NotAnswered> {
        let agent = self.agent().map_err(|_| NotAnswered::Closed)?;
        let sessions = agent.sessions();
        if sessions.by_chat(chat_id).is_none() {
            return Err(NotAnswered::Closed);
        }
        sessions
            .answer_card(
                &self.label(chat_id),
                chat_id,
                card_id,
                reply,
                CardPlace::Room,
            )
            .map(drop)
            .map_err(|e| {
                if e.0 == ALREADY_ANSWERED {
                    // the one who took the card first may still fail
                    return match sessions.card_view(&self.label(chat_id), chat_id, card_id) {
                        Some(_) => NotAnswered::Busy,
                        None => NotAnswered::Closed,
                    };
                }
                log::warn!(target: "gateway", "gateway: a card's answer could not be carried out");
                NotAnswered::Waits
            })
    }

    fn waiting_cards(&self, shown: &BTreeSet<CardKey>) -> Vec<WaitingCard> {
        let Some(agent) = self.running() else {
            return Vec::new();
        };
        let sessions = agent.sessions();
        let hub = sessions.follow_hub();
        sessions
            .waiting_cards(shown)
            .into_iter()
            .map(|(chat_id, card_id)| WaitingCard {
                followed: hub.subscriber_count(&chat_id) > 0,
                chat_id,
                card_id,
            })
            .collect()
    }

    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String> {
        if let Some(m) = model.filter(|m| !m.is_empty()) {
            if !crate::agent::session::valid_model_name(m) {
                return Err("invalid model name".into());
            }
        }
        // switched off, nothing can keep the choice in the chat's note: it is not made
        let agent = self.agent()?;
        let open = self.opens.lock().chats.get_mut(chat_id).map(|(open, _)| {
            open.model = model.map(str::to_string);
            open.clone()
        });
        open.map_or(Ok(()), |open| agent.set_model(&open))
    }

    fn permission_mode(&self) -> String {
        host_permission_mode(&*self.host).as_cli_arg().to_string()
    }

    fn apply_permission_mode(&self) {
        let Some(agent) = self.running() else {
            return;
        };
        let sessions = agent.sessions();
        let mode = host_permission_mode(&*self.host);
        let opens: Vec<AgentOpen> = {
            let opens = self.opens.lock();
            opens.chats.values().map(|(open, _)| open.clone()).collect()
        };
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
        let backend = backend.map_or_else(|| self.default_agent(), str::to_string);
        self.running()
            .map(|agent| agent.kept_models(&backend))
            .unwrap_or_default()
    }

    fn fetch_models(&self, backend: &str) -> Result<Vec<AgentModel>, String> {
        self.agent()?.fetch_models(backend)
    }
}
