//! The agent seam the gateway core drives (SPECs/server-mode-spec.md §6.1, §6.6–§6.8): a narrow
//! synchronous port over the agent core's `AgentSessions`. The real implementation lives in the
//! feature glue; tests use a fake. The core never holds a second session state machine.

use crate::agent::backend::AgentModel;
use crate::agent::chat_store::handoff_in_progress_message;
use crate::agent::events::{
    AgentEvent, PermissionDecision, Question, QuestionAnswer, SecretOutcome, TurnChangesSummary,
    TurnFinishReason,
};
use crate::agent::session::{AGENT_UNAVAILABLE, OTHER_PROJECT};
use crate::control::protocol::OwnershipRefusal;
use crate::features::gateway::core::render::ChangeEntry;
use std::path::Path;
use std::sync::Arc;

/// One registered chat launch: where the chat lives and which backend/project it uses. Called on
/// `/new` and `/open`; the real port starts no process until the first message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentOpen {
    pub root: std::path::PathBuf,
    pub label: String,
    pub chat_id: String,
    pub project_path: Option<String>,
    pub backend: Option<String>,
    pub model: Option<String>,
}

/// Events the agent sends the gateway for one chat (the final text only, never streaming deltas).
#[derive(Debug, Clone, PartialEq)]
pub enum AgentNotification {
    /// One final assistant text block (`AgentEvent::Text`).
    Text {
        text: String,
    },
    /// The turn ended (`AgentEvent::TurnFinished`). The engine waits for the following
    /// `TurnChanges` or its flush tick before sending the turn's final message.
    TurnFinished {
        reason: TurnFinishReason,
        is_error: bool,
        errors: Vec<String>,
        result: Option<String>,
        /// The turn's change-record id, pairing it with its following `TurnChanges`.
        turn_id: Option<String>,
    },
    /// The turn's changed paths (`AgentEvent::TurnChanges`).
    TurnChanges {
        turn_id: String,
        files: Vec<ChangeEntry>,
    },
    PermissionRequest {
        request_id: String,
        tool: String,
        input: serde_json::Value,
        description: Option<String>,
        shell: bool,
    },
    PermissionResolved {
        request_id: String,
        allowed: bool,
    },
    QuestionRequest {
        request_id: String,
        questions: Vec<Question>,
    },
    QuestionResolved {
        request_id: String,
        answered: bool,
    },
    SecretRequest {
        request_id: String,
        names: Vec<String>,
    },
    SecretResolved {
        request_id: String,
    },
    Error {
        message: String,
    },
    /// The chat's text cannot be written to its note (`problem`), or it can again (`None`). A
    /// notice, not the turn's result: the agent goes on answering.
    Saving {
        problem: Option<String>,
    },
    /// The agent took up a message: its turn runs from here, also when it waited for another one.
    Received,
    /// A message that waited for a turn will never be run (the turn was ended for a take-over, or
    /// the agent is gone).
    GivenBack,
    /// The off-pump answer to a `/take` ownership request (the thread that ran
    /// [`AgentPort::request_ownership`] posts it back through the engine's notification queue).
    OwnershipAnswered {
        room_id: String,
        owner_device_id: String,
        result: OwnershipRequestResult,
    },
    /// The off-pump answer to [`AgentPort::fetch_models`].
    ModelsListed {
        ask: ModelAsk,
        models: Result<Vec<AgentModel>, String>,
    },
}

pub type AgentSink = Arc<dyn Fn(AgentNotification) + Send + Sync>;

/// Map one agent event to a gateway notification. `is_shell` comes from the chat's backend tool
/// table (the one shared table, never a hardcoded name). Streaming deltas, tool rows and usage
/// are dropped.
pub fn notification_from_event(
    ev: &AgentEvent,
    is_shell: &dyn Fn(&str) -> bool,
) -> Option<AgentNotification> {
    match ev {
        AgentEvent::Text { text, .. } => Some(AgentNotification::Text { text: text.clone() }),
        AgentEvent::TurnFinished {
            reason,
            is_error,
            errors,
            result,
            turn_id,
            ..
        } => Some(AgentNotification::TurnFinished {
            reason: *reason,
            is_error: *is_error,
            errors: errors.clone(),
            result: result.clone(),
            turn_id: turn_id.clone(),
        }),
        AgentEvent::TurnChanges(summary) => Some(AgentNotification::TurnChanges {
            turn_id: summary.turn_id.clone(),
            files: change_entries(summary),
        }),
        AgentEvent::PermissionRequest {
            request_id,
            tool,
            input,
            description,
            ..
        } => Some(AgentNotification::PermissionRequest {
            request_id: request_id.clone(),
            tool: tool.clone(),
            input: input.clone(),
            description: description.clone(),
            shell: is_shell(tool),
        }),
        AgentEvent::PermissionResolved {
            request_id,
            resolution,
        } => Some(AgentNotification::PermissionResolved {
            request_id: request_id.clone(),
            allowed: *resolution == crate::agent::events::PermissionResolution::Allowed,
        }),
        AgentEvent::QuestionRequest {
            request_id,
            questions,
            ..
        } => Some(AgentNotification::QuestionRequest {
            request_id: request_id.clone(),
            questions: questions.clone(),
        }),
        AgentEvent::QuestionResolved {
            request_id,
            resolution,
            ..
        } => Some(AgentNotification::QuestionResolved {
            request_id: request_id.clone(),
            answered: *resolution == crate::agent::events::QuestionResolution::Answered,
        }),
        AgentEvent::SecretRequest {
            request_id,
            secrets,
            ..
        } => Some(AgentNotification::SecretRequest {
            request_id: request_id.clone(),
            names: secrets.iter().map(|s| s.name.clone()).collect(),
        }),
        AgentEvent::SecretResolved { request_id, .. } => Some(AgentNotification::SecretResolved {
            request_id: request_id.clone(),
        }),
        AgentEvent::Error { message, .. } => Some(AgentNotification::Error {
            message: message.clone(),
        }),
        AgentEvent::SteerUndelivered { .. } => Some(AgentNotification::GivenBack),
        AgentEvent::MessageReceived { .. } => Some(AgentNotification::Received),
        _ => None,
    }
}

pub fn change_entries(summary: &TurnChangesSummary) -> Vec<ChangeEntry> {
    summary
        .files
        .iter()
        .map(|f| ChangeEntry {
            path: f.path.clone(),
            added: f.added,
            removed: f.removed,
        })
        .collect()
}

/// What a named project resolves to for `/new` (`path` is vault-relative, forward slashes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectChoice {
    pub name: String,
    pub path: Option<String>,
    /// The project's `writer-project-agent`, when it names a registered backend.
    pub agent: Option<String>,
    /// The project declared a `writer-project-agent` that names no registered backend.
    pub unknown_agent: bool,
}

/// What [`AgentPort::send`] answers when the backend dropped the message.
pub const NOT_ACCEPTED: &str = "the agent did not accept the message";

/// Why the agent took no message, as far as the room can use it. The agent's own error text may
/// hold a path, so it is never shown or logged: only the fixed line and the class are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    Moving,
    AgentOff,
    NotAccepted,
    Project,
    Other,
}

impl SendFailure {
    pub fn of(error: &str) -> Self {
        if error.contains(handoff_in_progress_message()) {
            Self::Moving
        } else if error.contains(AGENT_UNAVAILABLE) {
            Self::AgentOff
        } else if error.contains(NOT_ACCEPTED) {
            Self::NotAccepted
        } else if error.contains("is not a folder") || error.contains(OTHER_PROJECT) {
            Self::Project
        } else {
            Self::Other
        }
    }

    pub fn class(self) -> &'static str {
        match self {
            Self::Moving => "handoff",
            Self::AgentOff => "agent_off",
            Self::NotAccepted => "not_accepted",
            Self::Project => "project",
            Self::Other => "other",
        }
    }

    pub fn line(self) -> &'static str {
        match self {
            Self::Moving => {
                "This chat is moving to another device. Send your message again after that."
            }
            Self::AgentOff => "This chat's agent is turned off on the host.",
            Self::NotAccepted => "The agent did not take the message. Send it again.",
            Self::Project => "This chat's project folder was not found.",
            Self::Other => "Could not send the message.",
        }
    }
}

/// Resolve a project by name or path, case-insensitive, from the vault's project library.
pub fn resolve_project(root: &Path, name: &str) -> Result<ProjectChoice, String> {
    let needle = name.trim().to_lowercase();
    if needle.is_empty() {
        return Err("project name is blank".into());
    }
    let projects = crate::agent::project::list(root, false)
        .map_err(|_| "the project list could not be read".to_string())?;
    projects
        .into_iter()
        .find(|p| p.info.name.to_lowercase() == needle || p.info.path.to_lowercase() == needle)
        .map(|p| ProjectChoice {
            name: p.info.name,
            path: Some(p.info.path),
            agent: p.project_agent,
            unknown_agent: p
                .warnings
                .iter()
                .any(|w| w == crate::agent::project::PROJECT_AGENT_WARNING),
        })
        .ok_or_else(|| format!("No such project: {}", name.trim()))
}

pub fn list_projects(root: &Path) -> Vec<String> {
    crate::agent::project::list(root, false)
        .map(|list| list.into_iter().map(|p| p.info.name).collect())
        .unwrap_or_default()
}

/// The answer of one host→desktop `ownership.request` Ask (`/take`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum OwnershipRequestResult {
    Accepted {
        markdown: String,
        epoch: u32,
    },
    /// The desktop said no, with the reason when it is one the gateway has a line for.
    Refused(Option<OwnershipRefusal>),
    #[default]
    Offline,
    /// The device is there and did not answer within [`OWNERSHIP_ASK_TIMEOUT`].
    TimedOut,
    Failed,
}

/// How long the owner has to answer a `/take`: it writes a summary of the chat first.
pub const OWNERSHIP_ASK_TIMEOUT: std::time::Duration =
    crate::control::commands::OWNERSHIP_TAKE_TIMEOUT;

/// One `/model` waiting for a backend's model list: where to answer, and what for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelAsk {
    pub room_id: String,
    /// Who asked: a choice counts only while they are on the allowlist.
    pub user: String,
    pub backend: String,
    /// The chat whose model is asked about; `None` is the default for new chats.
    pub chat_id: Option<String>,
    /// The model to set; `None` lists them.
    pub choose: Option<String>,
    /// The choice's place among the room's choices: a later one replaces it.
    pub turn: u64,
}

/// What a chat's agent is doing now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TurnState {
    pub running: bool,
    /// A message is waiting for the running turn: it is lost when the chat closes now.
    pub waiting: bool,
    /// The last message waited for a turn that was ended for it, and was given back.
    pub unsent: bool,
}

/// The agent operations the gateway uses. Implemented by the feature glue over
/// `AgentSessions` and by the fake in the tests.
pub trait AgentPort: Send + Sync {
    /// Record a chat's launch parameters and its event sink; no process starts yet.
    fn open(&self, request: AgentOpen, sink: AgentSink);

    /// Is `chat_id` still open on this port? The engine caches its open chats (`opened`), and
    /// when the port closed one behind its back (a desktop take-over through the neutral
    /// `close_host_chat` seam) the next message re-opens it here.
    fn is_open(&self, _chat_id: &str) -> bool {
        true
    }

    /// What the chat's agent is doing (the default has no session: nothing runs).
    fn turn_state(&self, _chat_id: &str) -> TurnState {
        TurnState::default()
    }

    /// The room was told that its last message was not run ([`TurnState::unsent`]).
    fn told_unsent(&self, _chat_id: &str) {}

    /// Ask the paired desktop `owner_device_id` to hand the chat to this host
    /// (`ownership.request`, SPECs/server-mode-spec.md §4.5). The default has no control path
    /// (offline).
    fn request_ownership(
        &self,
        _chat_id: &str,
        _host_device_id: &str,
        _owner_device_id: &str,
        _cancel: &crate::features::scope::CancelToken,
    ) -> OwnershipRequestResult {
        OwnershipRequestResult::Offline
    }

    /// The chat was archived or deleted: flush and drop its note writer slot (the default does
    /// nothing for a port without one).
    fn close_chat(&self, _chat_id: &str) {}

    /// Send a user message (queued during a running turn, never an implicit steer). Starting the
    /// session lazily on the first message is the port's job.
    fn send(&self, chat_id: &str, text: &str) -> Result<(), String>;

    /// Cancel the running turn; whether there was one to stop.
    fn cancel(&self, chat_id: &str) -> Result<bool, String>;

    /// Answer a permission request with Allow once or Deny.
    fn permission(
        &self,
        chat_id: &str,
        request_id: &str,
        decision: PermissionDecision,
    ) -> Result<(), String>;

    /// Answer an open question card (`None` declines/skips it).
    fn answer_question(
        &self,
        chat_id: &str,
        request_id: &str,
        answers: Option<Vec<QuestionAnswer>>,
    ) -> Result<(), String>;

    /// One row of an open secret request was stored or granted in the host secret store: the
    /// same agent-core path the desktop's secret card answers through.
    fn finish_secret_row(
        &self,
        _chat_id: &str,
        _request_id: &str,
        _name: &str,
        _outcome: SecretOutcome,
    ) -> Result<(), String> {
        Ok(())
    }

    /// Set or clear (`None`) the chat's model.
    fn set_model(&self, chat_id: &str, model: Option<&str>) -> Result<(), String>;

    /// The host's permission mode in force (`agent.permission-mode`, for `/mode`).
    fn permission_mode(&self) -> String {
        String::new()
    }

    /// The host's permission mode changed: chats with a live session run with it from now on.
    fn apply_permission_mode(&self) {}

    /// The diff lines of one turn's Changes card (`+`/`-` prefixed), or `None`; the engine shows
    /// the first ones and counts the rest.
    fn changes_excerpt(&self, chat_id: &str, turn_id: &str) -> Option<Vec<String>>;

    /// The default agent backend id (`claude` unless a deployment says otherwise).
    fn default_agent(&self) -> String;

    /// Known backend ids (for `/agent`).
    fn list_agents(&self) -> Vec<String>;

    /// The models a backend is known to have (for `/model`); empty when none are known yet. Reads
    /// what is kept: no process starts.
    fn list_models(&self, _backend: Option<&str>) -> Vec<AgentModel> {
        Vec::new()
    }

    /// Ask the backend's program for its models and keep them (it starts the program, so it runs
    /// off the pump, when `/model` has nothing known or names a model that is not in the list).
    fn fetch_models(&self, _backend: &str) -> Result<Vec<AgentModel>, String> {
        Err("the model list is not available".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::events::*;

    #[test]
    fn a_missing_project_folder_is_recognised_from_the_agent_core_error() {
        let vault = tempfile::tempdir().unwrap();
        let root = vault.path().canonicalize().unwrap();
        let error = crate::agent::project::resolve_cwd(&root, Some("Gone"))
            .unwrap_err()
            .to_string();
        assert_eq!(SendFailure::of(&error), SendFailure::Project, "{error}");
    }

    #[test]
    fn maps_final_text_turn_end_changes_cards_and_secrets_only() {
        let is_shell = |t: &str| t == "Bash";
        assert_eq!(
            notification_from_event(
                &AgentEvent::Text {
                    message_id: "m".into(),
                    block_index: 0,
                    text: "hello".into()
                },
                &is_shell
            ),
            Some(AgentNotification::Text {
                text: "hello".into()
            })
        );
        let changes = TurnChangesSummary {
            turn_id: "t1".into(),
            files: vec![FileChangeSummary {
                path: "a.md".into(),
                status: ChangeStatus::Modified,
                added: 2,
                removed: 1,
                old_path: None,
                no_diff: false,
                before_known: false,
                origin: ChangeOrigin::Edit,
                by: None,
                by_call: None,
            }],
            bash: false,
        };
        assert_eq!(
            notification_from_event(&AgentEvent::TurnChanges(changes), &is_shell),
            Some(AgentNotification::TurnChanges {
                turn_id: "t1".into(),
                files: vec![ChangeEntry {
                    path: "a.md".into(),
                    added: 2,
                    removed: 1
                }]
            })
        );
        let perm = AgentEvent::PermissionRequest {
            request_id: "r1".into(),
            tool_call_id: None,
            tool: "Bash".into(),
            display_name: None,
            input: serde_json::json!({"command": "ls"}),
            description: None,
            decision_reason: None,
            suggestions: vec![],
            by: None,
            foreign: false,
        };
        match notification_from_event(&perm, &is_shell) {
            Some(AgentNotification::PermissionRequest { shell, tool, .. }) => {
                assert!(shell);
                assert_eq!(tool, "Bash");
            }
            other => panic!("expected permission request: {other:?}"),
        }
        // streaming deltas and tool rows are dropped
        assert_eq!(
            notification_from_event(
                &AgentEvent::TextDelta {
                    message_id: "m".into(),
                    block_index: 0,
                    text: "x".into()
                },
                &is_shell
            ),
            None
        );
        let secret = AgentEvent::SecretRequest {
            request_id: "s1".into(),
            secrets: vec![SecretRow {
                name: "github-token".into(),
                reason: String::new(),
                hint: None,
                exists: false,
                update: false,
            }],
        };
        assert_eq!(
            notification_from_event(&secret, &is_shell),
            Some(AgentNotification::SecretRequest {
                request_id: "s1".into(),
                names: vec!["github-token".into()]
            })
        );
    }
}
