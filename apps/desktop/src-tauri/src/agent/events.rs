//! The typed event contract of the agent pane, Rust side. The TypeScript types are
//! generated from it (`features/agent/web/bindings.ts`, re-exported by `features/agent/web/lib/events.ts`); spec: `SPECs/native-agent-spec.md`.
//!
//! JSON shape rules (pinned by the tests below and the golden files in
//! `shared/agent-golden/`): a kebab-case `type` discriminant, camelCase field names, enums as
//! kebab-case strings. Nothing here is claude-specific; `claude_stream.rs` maps the claude CLI
//! to these types.

use crate::config::ConfigValue;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

/// One default from the agent feature's settings schema (`features/agent/settings.schema.json`):
/// the one source for hosts that read agent settings without a settings layer (the gateway's
/// host agent).
pub fn agent_schema_default(key: &str) -> Option<ConfigValue> {
    static DEFAULTS: std::sync::LazyLock<std::collections::HashMap<String, ConfigValue>> =
        std::sync::LazyLock::new(|| {
            let raw: Value =
                serde_json::from_str(include_str!("../../../features/agent/settings.schema.json"))
                    .unwrap_or(Value::Null);
            let mut map = std::collections::HashMap::new();
            if let Some(settings) = raw.get("settings").and_then(|s| s.as_array()) {
                for setting in settings {
                    let (Some(key), Some(default)) = (
                        setting.get("key").and_then(|k| k.as_str()),
                        setting.get("default"),
                    ) else {
                        continue;
                    };
                    let Some(value) = json_config_value(default) else {
                        continue;
                    };
                    map.insert(key.to_string(), value);
                }
            }
            map
        });
    DEFAULTS.get(key).cloned()
}

fn json_config_value(value: &Value) -> Option<ConfigValue> {
    match value {
        Value::Bool(b) => Some(ConfigValue::Bool(*b)),
        Value::Number(n) => n.as_f64().map(ConfigValue::Number),
        Value::String(s) => Some(ConfigValue::String(s.clone())),
        Value::Array(items) => items
            .iter()
            .map(|item| item.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()
            .map(ConfigValue::List),
        _ => None,
    }
}

pub type ChatId = String;
pub type MessageId = String;
pub type ToolCallId = String;
pub type PermissionRequestId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum TurnFinishReason {
    Completed,
    Interrupted,
    Error,
    MaxTurns,
    Budget,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum ToolOutcome {
    Ok,
    Error,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionResolution {
    Allowed,
    Denied,
    Cancelled,
}

/// How a question card ended: `Skipped` is the user's decline, `Cancelled` the chat's (stop,
/// steer, process end, the CLI withdrawing the request).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum QuestionResolution {
    Answered,
    Skipped,
    Cancelled,
}

/// The user's answer to Writer's approval of an online run. A run that uses a secret is allowed
/// once at a time, and only a skill's script, bound to its hash, is allowed for good (ADR
/// 2026-12-02, addendum 3); a run that names no secret may also be allowed for the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SecretRunAnswer {
    /// This call only: a one-shot ticket.
    Once,
    /// A run that names no secret, from the agent's own route (never the shell's): every later
    /// such run of this project, remembered in the secrets store. Refused for any other run.
    Always,
    /// A run that names secrets, on either route (ADR 2026-12-02, addendum D7): this exact set of
    /// names, for any code, in this chat only, held in the session's memory until the chat ends
    /// or the user stops it. Refused for a run that names no secret.
    ForChat,
    Deny,
}

/// One "Allow for this chat" of a run's secrets, as the chat line shows it: the sorted names, and
/// the id its Stop revokes by. Never a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatAllowance {
    pub id: String,
    /// The secrets of a run allowed for this chat (empty for a shell rule).
    pub secrets: Vec<String>,
    /// The shell rule allowed for this chat, when it is one.
    #[serde(default)]
    pub shell: Option<String>,
    /// The skill whose script runs are allowed for this chat, when it is one (ADR 2026-12-09): its
    /// name; the secrets and folders are the skill's.
    #[serde(default)]
    pub skill: Option<String>,
    /// The folders of the home folder the allowance covers: the real folder and its mode.
    pub folders: Vec<crate::pysandbox::grants::Folder>,
}

pub use crate::ipc::SecretRow;

/// A call that waits on a card now: what a resync says again, so the pane keeps the card pinned
/// and marked even after the ring dropped the event that announced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CardWaitRow {
    pub card_id: String,
    pub command: Option<String>,
    pub tool_call_id: Option<String>,
}

/// How a secret request ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SecretOutcome {
    /// Stored and granted to the agent.
    Saved,
    /// An existing secret was granted to the agent.
    Granted,
    /// An existing secret got a new value and was granted.
    Replaced,
    /// "Not now", or a newer request replaced this one.
    Declined,
    /// The user allowed one online run that uses secrets (a one-shot ticket).
    Approved,
    /// The user denied the run's secrets.
    Denied,
}

/// One choice of a [`Question`]; `preview` is optional monospace content shown while the option
/// is focused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// A question the agent asks the user (backend-neutral: the Claude `AskUserQuestion` tool is one
/// source of it, see `claude_stream.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub question: String,
    /// The short chip label.
    pub header: String,
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

/// The user's answer to one question: the labels of the chosen options and, for "Other", the
/// typed text, each as one entry (several in a multi-select).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct QuestionAnswer {
    pub question: String,
    pub answers: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum UsageScope {
    Message,
    Turn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum ThinkingPhase {
    Start,
    Delta,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum AgentErrorKind {
    BinaryNotFound,
    SpawnDenied,
    SpawnFailed,
    Auth,
    RateLimit,
    Api,
    Protocol,
    ProcessExited,
    Timeout,
    Unknown,
}

/// Why the backend is retrying a request, as a class (never the provider's own text).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum RetryCause {
    RateLimit,
    Overloaded,
    Network,
    Provider,
}

impl RetryCause {
    /// The class of a failure from its HTTP status (when it had one) and the backend's own error
    /// name (`rate_limit`, `overloaded_error`, `ECONNRESET`...), matched loosely and never kept.
    pub fn classify(status: Option<u16>, name: &str) -> Self {
        let name = name.to_ascii_lowercase();
        match status {
            Some(429) => Self::RateLimit,
            Some(503 | 529) => Self::Overloaded,
            Some(_) => Self::Provider,
            None if name.contains("rate") => Self::RateLimit,
            None if name.contains("overload") => Self::Overloaded,
            None if name.contains("provider") || name.contains("api") => Self::Provider,
            None => Self::Network,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SessionEndReason {
    Exit,
    Killed,
    Closed,
    VaultSwitched,
}

/// The CLI's `--permission-mode` choices minus `bypassPermissions`, which Writer never offers.
/// (Wire names are the CLI's own camelCase, not kebab-case.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub enum AgentPermissionMode {
    #[serde(rename = "manual")]
    Manual,
    #[serde(rename = "acceptEdits")]
    AcceptEdits,
    #[serde(rename = "plan")]
    Plan,
    #[serde(rename = "auto")]
    Auto,
    #[serde(rename = "dontAsk")]
    DontAsk,
}

impl AgentPermissionMode {
    pub fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::AcceptEdits => "acceptEdits",
            Self::Plan => "plan",
            Self::Auto => "auto",
            Self::DontAsk => "dontAsk",
        }
    }
}

/// `agent.memory`: where the CLI keeps what it remembers across chats (ADR "Keep agent memory in
/// the vault ..."). `Vault` redirects it into the vault (`memory.rs`), `Default` leaves the CLI's
/// own home location (argv and env untouched), `Off` turns it off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum AgentMemory {
    Vault,
    Default,
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionPersist {
    Session,
    Project,
    AcceptEdits,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}

/// Backend -> UI. One JSON object per event, `type` is the discriminant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum AgentEvent {
    SessionStarted {
        session_id: String,
        model: Option<String>,
        cwd: String,
        permission_mode: Option<String>,
        tools: Vec<String>,
        slash_commands: Vec<String>,
        /// Skills the CLI loaded (project, user and plugin), by name.
        skills: Vec<String>,
        /// The MCP servers the CLI reports with their connection state (`init.mcp_servers`).
        mcp_servers: Vec<McpServerStatus>,
        cli_version: Option<String>,
    },
    TextDelta {
        message_id: MessageId,
        block_index: u32,
        text: String,
    },
    Text {
        message_id: MessageId,
        block_index: u32,
        text: String,
    },
    Thinking {
        message_id: MessageId,
        block_index: u32,
        phase: ThinkingPhase,
        text: String,
        estimated_tokens: Option<u64>,
    },
    ToolCallStarted {
        tool_call_id: ToolCallId,
        message_id: MessageId,
        tool: String,
        parent_tool_call_id: Option<ToolCallId>,
        /// Named like a tool of Writer's server but not one of the tools Writer listed to this
        /// process: another server's (ADR 2026-12-15, "Decided with the maintainer"). Set by the
        /// session; the pane then shows it as any MCP tool, never as Writer's.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        foreign: bool,
    },
    ToolCallInputDelta {
        tool_call_id: ToolCallId,
        partial_json: String,
    },
    ToolCallInput {
        tool_call_id: ToolCallId,
        #[specta(type = specta_typescript::Unknown)]
        input: Value,
        /// The Writer command a shell call runs when it is a bare `writer <command> ...` call (ADR
        /// 2026-12-02, D3): set by the session, which reads the command text once; the mappers
        /// leave it out and the web side only renders it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        writer_command: Option<super::shell_writer::WriterShellCall>,
    },
    ToolCallFinished {
        tool_call_id: ToolCallId,
        output: String,
        is_error: bool,
        outcome: ToolOutcome,
        truncated: bool,
    },
    PermissionRequest {
        request_id: PermissionRequestId,
        tool_call_id: Option<ToolCallId>,
        tool: String,
        display_name: Option<String>,
        #[specta(type = specta_typescript::Unknown)]
        input: Value,
        description: Option<String>,
        decision_reason: Option<String>,
        #[specta(type = Vec<specta_typescript::Unknown>)]
        suggestions: Vec<Value>,
        /// The sub-agent role asking (`worker`), set by the runner from the call's parent; absent:
        /// the main agent. The card says who asks.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
        /// Named like a tool of Writer's server but not one of the tools Writer listed to this
        /// process: another server's (ADR 2026-12-15, "Decided with the maintainer"). Set by the
        /// session; the pane then shows it as any MCP tool, never as Writer's.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        foreign: bool,
    },
    PermissionResolved {
        request_id: PermissionRequestId,
        resolution: PermissionResolution,
    },
    /// The agent asks the user a question and waits (never a permission card, whatever the
    /// permission mode). Answered by `agent_answer_question`.
    QuestionRequest {
        request_id: PermissionRequestId,
        tool_call_id: Option<ToolCallId>,
        questions: Vec<Question>,
        /// The sub-agent role asking; absent: the main agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
    },
    QuestionResolved {
        request_id: PermissionRequestId,
        tool_call_id: Option<ToolCallId>,
        resolution: QuestionResolution,
        /// What the user answered; empty unless `answered`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        answers: Vec<QuestionAnswer>,
    },
    /// The agent asked the user to store secrets (`ask_user_for_secret`, ADR 2026-12-02 and its
    /// addendum of 2026-12-03): one card, one row per secret, each naming it with the agent's reason
    /// and hint, labelled as the agent's words. It carries no value, now or later: the value goes
    /// from the card's entry window to the secrets store, never through this stream. Answered by
    /// `agent_answer_secret`; each row stored is [`AgentEvent::SecretRowStored`], the card's end is
    /// [`AgentEvent::SecretResolved`].
    SecretRequest {
        request_id: String,
        secrets: Vec<SecretRow>,
    },
    /// One row of the open request is stored (or an existing secret granted): the card shows it as
    /// stored while the others are open.
    SecretRowStored { request_id: String, name: String },
    /// Writer asks the user to approve the secrets an online run uses (ADR 2026-12-02): decided in
    /// the app, whatever the backend's permission mode. The run waits: its call returned at once and
    /// the agent calls again after the answer. Answered by `agent_answer_secret_run`; closed by
    /// [`AgentEvent::SecretResolved`].
    SecretRunRequest {
        request_id: String,
        secrets: Vec<String>,
        /// The folders of the home folder the run reads (ADR 2026-12-04): the real folder, the
        /// name it was asked for when that was a link, and the mode; sorted, one row each on the card.
        folders: Vec<crate::pysandbox::grants::Folder>,
        /// The run has the network. False: a run of folders alone.
        online: bool,
        /// The call as the app observed it (`code`, `dependencies`, `files`, `timeout`,
        /// `secrets`, in the tool's own shape): what the card shows, never taken from the client.
        #[specta(type = specta_typescript::Unknown)]
        input: Value,
        /// The call came by the agent's shell (the `writer` command), not its own tool: "Always
        /// allow" is not offered and is refused (ADR 2026-12-02, D4/D5).
        via_shell: bool,
    },
    SecretResolved {
        request_id: String,
        outcome: SecretOutcome,
    },
    /// A call of the agent waits for the answer to the card `card_id` (ADR 2026-12-02, addendum
    /// D8), or no longer does (`waiting: false`: it gave up after its bound, was stopped, or the
    /// card closed). The card says "The agent is waiting for your answer" while one does. For a
    /// card a feature raised (a skill's review) the pane also reads the card from this, so it is
    /// pinned while the call has no result yet: `tool_call_id` names the call when the route knows
    /// it (OpenCode's plugin call).
    CardWaiting {
        card_id: String,
        waiting: bool,
        /// A feature's card: the command of Writer's server the waiting call is (`skill_update`),
        /// what the pane finds the card's contribution by.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
    },
    /// Every "Allow for this chat" the chat holds now (addendum D7), in the order they were given:
    /// the whole list each time, so the latest event is the state (an empty list: none left).
    ChatSecretAllowances { allowances: Vec<ChatAllowance> },
    /// How many runs of the chat are in flight now (a Python run, a skill's script), the whole
    /// count each time, so the latest event is the state. A run goes on after its call and after
    /// the turn (a late run), so the pane shows Stop while this is above zero.
    RunsInFlight { count: u32 },
    /// A run that names `secrets` went ahead under one of those allowances, with no card: the
    /// compact row under its tool call, so no use is silent.
    SecretRunCovered {
        secrets: Vec<String>,
        /// The tool call it covers, when the route knows it (OpenCode's plugin call id): the row
        /// goes under that call. Absent, the pane shows a line of its own.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_call_id: Option<String>,
    },
    Usage {
        scope: UsageScope,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
        cache_creation_tokens: u64,
        cost_usd: Option<f64>,
        context_window: Option<u64>,
        /// Turn scope: the model that did the work, the `modelUsage` key with the most output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
    },
    /// The CLI refused a model switch (`restricted_by_org`) and kept `using`. Writer drops the
    /// refused model for the chat instead of passing it again.
    ModelRefused {
        requested: Option<String>,
        using: Option<String>,
    },
    RateLimit {
        status: String,
        resets_at: Option<i64>,
    },
    TurnFinished {
        reason: TurnFinishReason,
        duration_ms: u64,
        api_duration_ms: Option<u64>,
        num_turns: Option<u32>,
        is_error: bool,
        result: Option<String>,
        session_id: Option<String>,
        errors: Vec<String>,
    },
    Error {
        kind: AgentErrorKind,
        message: String,
        retryable: bool,
    },
    /// Runner-originated, right after `turn-finished`: the vault files the agent changed during
    /// the turn (compact, no contents). Only sent when something changed. See `changes.rs`.
    TurnChanges(TurnChangesSummary),
    /// Runner-originated: every note this chat has changed so far (the row above the composer),
    /// sent when an edit's tool call ends and at the end of a turn (only when the list changed). Never
    /// stored in the transcript; the chat note keeps the list (paths and counts). See `changes.rs`.
    SessionChanges(SessionChangesSummary),
    SessionEnded {
        reason: SessionEndReason,
        exit_code: Option<i32>,
        signal: Option<String>,
    },
    /// Runner-originated: the process was replaced (the user's `agent_reload`, or Writer after a
    /// config change, `config_sync.rs`) so it re-reads skills, MCP servers, settings and
    /// instruction files. Never stored in the chat
    /// note; the UI shows a transient notice and forgets the old session lists.
    SessionReloaded {
        /// What made Writer restart the process ("skill writer-graph changed", "MCP server
        /// github connected"); `None` for the user's own "Reload session".
        reason: Option<String>,
    },
    /// The backend is retrying a request after a failure it expects to get past. Transient: shown
    /// as a small status line with a countdown, never as an error card, and never stored in the
    /// chat note; the next event of the turn clears it, and if the retries run out the turn's
    /// own `error` is the one card.
    Retrying {
        attempt: u32,
        /// The most tries, when the backend says.
        max_attempts: Option<u32>,
        /// Milliseconds until the next try, when the backend says.
        delay_ms: Option<u64>,
        cause: RetryCause,
    },
    /// A backend's word on what a start is doing ("Loading your OpenCode config…"). Never stored
    /// in the chat note. `lasting: false` is a banner the next activity clears; `true` stays as the
    /// chat's notice (a start that went another way than the user set up).
    Notice { text: String, lasting: bool },
    /// Runner-originated: the CLI never acknowledged a steer within `Timing::steer_ack` (its
    /// `message_id` is the one `agent_steer` was given), or a message written with `agent_queue`
    /// is gone from the CLI's queue (never echoed, its turn failed, the user stopped), or a
    /// message Writer still held was dropped with no command to answer (the backend failed to
    /// start or kept exiting, `HandOff`). The message was not delivered.
    SteerUndelivered { message_id: String },
    /// Runner-originated: the CLI took a message written with `agent_queue` (its echo, same
    /// `message_id`): injected after a tool result of the running turn, or run as the next turn.
    /// Where the card goes depends on whether a turn is running when this arrives.
    MessageReceived { message_id: String },
    /// An API message made by a sub-agent, not by the main agent: its `text`, `thinking` and tool
    /// events (the message ids it names) belong to the sub-agent run started by the `Agent`/`Task`
    /// call `parent_tool_call_id`. Sent once, before the message's first block; never for the main
    /// agent's own messages. Tool calls carry their own `parent_tool_call_id`.
    SubagentMessage {
        message_id: MessageId,
        parent_tool_call_id: ToolCallId,
    },
    /// Runner-originated, when the `Agent`/`Task` call's input is complete: who the sub-agent is
    /// and the model it runs, resolved from the role's tier through the backend adapter's tier
    /// setting as it was when the process started (`subagents::resolve_launch`). The UI never
    /// recomputes either.
    SubagentStarted {
        tool_call_id: ToolCallId,
        /// The registry role id (`explorer`, `worker`); `None` for a sub-agent type Writer does
        /// not define (a user's own agent).
        role: Option<String>,
        /// The sub-agent type as the call named it (`writer-worker`).
        name: String,
        /// The model the sub-agent runs; a tier that inherits shows the chat's model.
        model: Option<String>,
    },
    /// The model a sub-agent run really runs on: `message.model` of its own messages, as the CLI
    /// reports it (the launch's tier in `SubagentStarted` is only what was asked for, and a type
    /// Writer does not define has none). Mapper-originated, sent when the run's model is first
    /// seen and whenever it changes (a resumed run on another model); never the turn's model.
    SubagentModel {
        tool_call_id: ToolCallId,
        model: String,
    },
    /// A sub-agent run changed state. Decided in one place, `sub_tracker.rs`: `running` from the
    /// launch; a foreground run ends with its launch call's result; a background run (its launch
    /// result comes back at once and says nothing about the outcome) ends only with the CLI's
    /// `task_notification`. `report` is the sub-agent's own final report, when there is one (a
    /// final status can be repeated once to add it); the launch boilerplate is never a report.
    SubagentStatus {
        tool_call_id: ToolCallId,
        status: SubagentRunStatus,
        report: Option<String>,
    },
}

/// The state of a sub-agent run as the CLI reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SubagentRunStatus {
    Running,
    Completed,
    Failed,
    /// Killed, cancelled or stopped.
    Stopped,
    /// Never reported its end and cannot any more (its process went away, or the chat was
    /// restored from its note): neither done nor failed.
    Interrupted,
}

impl SubagentRunStatus {
    /// A CLI status word (`completed`, `failed`, `killed`, ...) to a state; anything not final is
    /// `Running`.
    pub fn from_cli(word: &str) -> Self {
        match word {
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            "killed" | "cancelled" | "stopped" => Self::Stopped,
            _ => Self::Running,
        }
    }

    pub fn is_final(self) -> bool {
        self != Self::Running
    }
}

/// The connection state of an MCP server, one vocabulary for every backend (the status words of
/// Claude's `init.mcp_servers` and `claude mcp list`, and of OpenCode's `GET /api/mcp`, both
/// mapped by [`McpState::parse`]). Kebab-case on the wire (`needs-auth`); a state this build does
/// not know is `Unknown`, never an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum McpState {
    Connected,
    Pending,
    Failed,
    NeedsAuth,
    Disconnected,
    /// Switched off by the harness's own config (OpenCode's `disabled`).
    Disabled,
    #[default]
    #[serde(other)]
    Unknown,
}

impl McpState {
    /// The server's process is up or coming up, so its tools can be offered: `connected` or
    /// `pending`. `needs_auth`, `failed`, `disabled`, `disconnected` and `unknown` expose none.
    pub fn is_running(self) -> bool {
        matches!(self, Self::Connected | Self::Pending)
    }

    /// The state a backend's status word or line names. Case-insensitive and by substring, so one
    /// rule reads Claude's `init` words (`needs-auth`), the lines of `claude mcp list` (`✗ Failed
    /// to connect`, `⚠ Needs authentication`, `⏸ Pending approval`) and OpenCode's (`needs_auth`).
    pub fn parse(word: &str) -> Self {
        let s = word.to_ascii_lowercase();
        if s.contains("fail") {
            Self::Failed
        } else if s.contains("needs") && s.contains("auth") {
            Self::NeedsAuth
        } else if s.contains("pending") {
            Self::Pending
        } else if s.contains("disabled") {
            Self::Disabled
        } else if s.contains("disconnect") {
            Self::Disconnected
        } else if s.contains("connected") {
            Self::Connected
        } else {
            Self::Unknown
        }
    }
}

/// One entry of `init.mcp_servers` (or of a backend's own list): the server name and its state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
pub struct McpServerStatus {
    pub name: String,
    pub status: McpState,
    /// The backend says the server is served on its own channel by the host (Claude's `init`:
    /// `source: "sdk"`, mapped in `claude_stream`). Writer reads it only to tell its own in-process
    /// server from another server of the same name (ADR 2026-12-15, "Decided with the maintainer").
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub in_process: bool,
}

/// What `agent_reload` did: `Started` (the process is being replaced, or there was none to
/// replace) or `Busy` (a turn or a permission card is open: nothing was touched).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum ReloadOutcome {
    Started,
    Busy,
}

// -------------------------------------------------------------------------------------------
// Turn changes (the "Changes" card; Tauri-free logic in `changes.rs`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

/// How a changed file got on the card, i.e. how far its "before" can be trusted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum ChangeOrigin {
    /// An `Edit`/`MultiEdit`/`Write`/`NotebookEdit` call: a trusted pre-image, a diff, Undo.
    #[default]
    Edit,
    /// Changed while a `Bash` call of the chat was running (seen by the file watcher): listed
    /// only (`no_diff`), unless the Git history vouches for the file's text from before the turn
    /// (`agent.turn-baseline`): then a diff, counts and Undo as for an edit, the mark staying.
    Command,
    /// An edit call wrote the file, but the "before" could not be established (the tool ran
    /// before its pre-image was read and the edit cannot be undone exactly): no diff, no Undo.
    BeforeUnknown,
}

impl ChangeOrigin {
    pub fn is_edit(&self) -> bool {
        matches!(self, ChangeOrigin::Edit)
    }
}

/// One changed file, as sent in `turn-changes` and stored in the chat note (paths and counts only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FileChangeSummary {
    /// Vault-relative, forward slashes. For a rename, the new path.
    pub path: String,
    pub status: ChangeStatus,
    pub added: u32,
    pub removed: u32,
    /// Renames only: where the file came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    /// Not shown as a diff: binary, too large, or not safely readable. Counts are 0.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_diff: bool,
    /// A `command` file whose text from before the turn is known (the Git history vouched for
    /// it): its counts and diff are real and Undo exists, `origin` stays `command`. Absent
    /// otherwise.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub before_known: bool,
    /// Absent: a normal edit. `before-unknown` files have no diff and no Undo, nor a `command`
    /// file with no vouched "before" (`no_diff` is set with them).
    #[serde(default, skip_serializing_if = "ChangeOrigin::is_edit")]
    pub origin: ChangeOrigin,
    /// The sub-agent role that made the edit (`worker`; another sub-agent type as it is named),
    /// shown as a small label on the card. Absent: the main agent. The first edit of the file in
    /// the turn decides (the card's first-snapshot-wins rule).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    /// The `Agent`/`Task` call of that sub-agent run (the id of its card in the transcript), so the
    /// card can link to it. Absent with `by`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by_call: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TurnChangesSummary {
    /// Opaque; unique per app run, so a stored summary never matches a later snapshot by accident.
    pub turn_id: String,
    pub files: Vec<FileChangeSummary>,
    /// A shell command ran in the turn: its side effects are not tracked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bash: bool,
}

/// The whole chat's changed notes against their first-touch versions, in first-touch order.
/// Paths and counts only; the entries are [`FileChangeSummary`] (`by` is the first author).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionChangesSummary {
    pub files: Vec<FileChangeSummary>,
}

pub use crate::text_diff::{DiffRow, DiffRowKind};

/// Whether "Undo" can run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum UndoState {
    Available,
    /// The file differs from how the turn left it: Undo would clobber newer edits.
    ChangedSince,
    /// No pre-turn copy (too large, binary, outside the vault, a link).
    Unavailable,
    Reverted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FileChange {
    #[serde(flatten)]
    pub summary: FileChangeSummary,
    pub rows: Vec<DiffRow>,
    /// `rows` stops early (very large diff).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    /// The note view of a Markdown file (spec "Diff"): the shared diff component's rendered mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<crate::text_diff::note::NoteDiff>,
    pub undo: UndoState,
}

/// One note of the session diff: its summary and the diff against the first-touch version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionFileChange {
    #[serde(flatten)]
    pub summary: FileChangeSummary,
    pub rows: Vec<DiffRow>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rendered: Option<crate::text_diff::note::NoteDiff>,
}

/// Reply of `agent_session_changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SessionChanges {
    pub files: Vec<SessionFileChange>,
}

/// Reply of `agent_turn_changes`: the summary plus every diff.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct TurnChanges {
    pub turn_id: String,
    pub files: Vec<FileChange>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bash: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum RevertResult {
    Reverted,
    ChangedSince,
    Unavailable,
    Failed,
}

/// Reply item of `agent_revert_changes`, one per requested path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RevertOutcome {
    pub path: String,
    pub result: RevertResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Payload of the Tauri event `agent:event`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentEventEnvelope {
    pub chat_id: ChatId,
    pub seq: u64,
    pub event: AgentEvent,
}

pub const AGENT_EVENT_CHANNEL: &str = "agent:event";

// -------------------------------------------------------------------------------------------
// Context references

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ProjectSource {
    Folder {
        path: String,
        raw: String,
    },
    Note {
        path: String,
        raw: String,
    },
    Tag {
        tag: String,
        raw: String,
    },
    Property {
        name: String,
        value: Option<String>,
        raw: String,
    },
    Url {
        url: String,
        raw: String,
    },
}

/// Data types (`ContextRef`, `ProjectSource`) use `kind` as their discriminant; events and
/// commands use `type`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum ContextRef {
    ActiveNote {
        path: String,
        inline: bool,
    },
    Selection {
        path: String,
        text: String,
        from_line: u32,
        to_line: u32,
    },
    Note {
        path: String,
    },
    Folder {
        path: String,
    },
    Tag {
        tag: String,
    },
    Property {
        name: String,
        value: Option<String>,
    },
    ProjectInstructions {
        path: String,
    },
    ProjectSource {
        source: ProjectSource,
    },
    /// An image attached to the message (vault-relative path): sent to the model as a native
    /// image block and listed in the references footer. Pasted images live in the chat's hidden
    /// `assets/` folder (`files.rs`), an image from the sidebar is referenced where it is.
    Image {
        path: String,
    },
    /// A PDF attached to the message (vault-relative path): sent to the model as a native
    /// `document` block and listed in the references footer, stored like an image.
    Document {
        path: String,
    },
    /// The summary a branched chat starts from (ADR 2026-12-01): the parent's agent's summary,
    /// or the capped replay of its note (`replay`) when the agent could not write one. Sent in
    /// the references footer as quoted text; `chat_id` and `title` name the parent.
    BranchSummary {
        chat_id: ChatId,
        title: String,
        text: String,
        replay: bool,
    },
}

// -------------------------------------------------------------------------------------------
// Commands (UI -> backend)

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(
    tag = "type",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum AgentCommand {
    SendMessage {
        message_id: MessageId,
        text: String,
        context: Vec<ContextRef>,
    },
    Cancel,
    PermissionDecision {
        request_id: PermissionRequestId,
        decision: PermissionDecision,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        persist: Option<PermissionPersist>,
        /// The `ruleContent`s of the offered rules the user kept ticked; absent keeps them all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rules: Option<Vec<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// `answers: None` declines the questions.
    AnswerQuestion {
        request_id: PermissionRequestId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        answers: Option<Vec<QuestionAnswer>>,
    },
    Resume {
        session_id: String,
    },
    SetPermissionMode {
        mode: AgentPermissionMode,
    },
    /// `model` None is the CLI default. `effort` is a spawn flag, so a change restarts.
    SetModel {
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<Effort>,
    },
    Close,
}

// -------------------------------------------------------------------------------------------
// Sessions, chats, projects

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum AgentSessionState {
    Idle,
    Starting,
    Running,
    AwaitingPermission,
    Cancelling,
    Reconnecting,
    Error,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn as_cli_arg(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct AgentSettings {
    pub binary_path: Option<String>,
    pub model: Option<String>,
    pub effort: Option<Effort>,
    pub permission_mode: AgentPermissionMode,
    pub allowed_tools: Vec<String>,
    pub disallowed_tools: Vec<String>,
    /// `agent.orchestrate`: the Writer block's orchestration paragraph and `--agents`.
    pub orchestrate: bool,
    /// `agent.show-thinking`: spawn with `--thinking-display summarized` so the CLI sends the
    /// reasoning summary text (without it every thinking block is empty, spec A.3).
    pub show_thinking: bool,
    /// `agent.memory`.
    pub memory: AgentMemory,
    /// `agent.auto-reload`: restart the chat's process under the hood when a file it read at start
    /// changes (read live by the runner, applied even to a running chat).
    pub auto_reload: bool,
    /// The `agent.claude.model-<tier>` settings by tier id, as stored (the tiers are the ones of
    /// `shared/agent-roles.json`); Rust resolves them in `subagents::tier_model`.
    #[serde(default)]
    pub tier_models: BTreeMap<String, Option<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct StartSessionRequest {
    pub chat_id: ChatId,
    pub project_path: Option<String>,
    pub resume_session_id: Option<String>,
    pub settings: AgentSettings,
    pub append_system_prompt: Option<String>,
    /// The backend a new chat runs on (the id of `writer-chat-backend`); `None`: Claude. A chat
    /// that already has a session keeps the one it has.
    #[serde(default)]
    pub backend: Option<String>,
}

/// Who chose a chat's title: nobody yet (the first message, cut), the automatic titler, or the
/// user (a rename always wins and is never overwritten).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum TitleSource {
    #[default]
    None,
    Auto,
    User,
}

/// What the backend took and what it dropped: the answer of `send`, `steer`, `queue`, `cancel` and
/// `close`. A message Writer handed to the backend, or still holds to hand over, is taken; `dropped`
/// names the ones Writer held and will never write (`close` also the written ones the backend never
/// acknowledged), so the pane marks exactly those "not sent". A drop that happens with no command to
/// answer is told as `steer-undelivered`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HandOff {
    /// `cancel` only: it found a turn to stop (the pane hears it with events).
    pub stopped: bool,
    /// The `message_id`s of the messages Writer will never write.
    pub dropped: Vec<MessageId>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ChatSummary {
    pub chat_id: ChatId,
    pub path: String,
    pub title: String,
    pub project_path: Option<String>,
    pub session_id: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub turn_count: u32,
    pub archived: bool,
    pub pinned: bool,
    /// First user message, one line, for the history list and its search.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default)]
    pub title_source: TitleSource,
    /// The agent the chat runs on (`writer-chat-backend`); `None`: Claude, the core's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// The chat this one branched from (`writer-chat-parent`), the message it branched after
    /// (`writer-chat-branch-message`, `None`: the end) and when (`writer-chat-branched-at`). The
    /// child stores the link; a parent's children are the summaries that name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<ChatId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched_at: Option<i64>,
    /// Ownership keys of the chat note (spec `SPECs/server-mode-spec.md` 3.1); absent on legacy
    /// notes and on notes the pane has not claimed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub path: String,
    pub id: String,
    pub name: String,
    pub description: String,
    pub created_at: Option<i64>,
    pub last_used_at: Option<i64>,
    pub archived_at: Option<i64>,
    pub inclusions: Vec<ProjectSource>,
    pub exclusions: Vec<ProjectSource>,
    pub has_agents_md: bool,
    pub has_claude_md: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct NewProjectRequest {
    pub name: String,
    pub parent: Option<String>,
    pub description: String,
    pub inclusions: Vec<String>,
    pub instructions: String,
}

/// A fact about a sub-agent task, backend-neutral: a backend's mapper turns what its protocol says
/// (Claude: the `system` `task_*` lines of its stream, by the CLI's task id) into these, and what
/// they mean for a sub-agent's life is decided in one place, `sub_tracker.rs`; no mapper emits a
/// `Subagent*` event itself. `call` is the launch call the task belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskSignal {
    /// `task_started`; `background` is the CLI's `is_backgrounded`.
    Started {
        task: String,
        call: Option<String>,
        background: bool,
    },
    /// `task_started` of a task that continues a sub-agent which ended: the call is the resume
    /// call's (`Role::Resume`), not a launch's. The run is the call's own (its card, its state,
    /// its report), and it is of the same kind as the run it continues, which `agent_type` names
    /// when the tracker does not know that run (the process was restarted since).
    Resumed {
        task: String,
        call: String,
        agent_type: Option<String>,
    },
    /// `task_updated` with a final `patch.status`.
    Updated {
        task: String,
        call: Option<String>,
        status: SubagentRunStatus,
    },
    /// `task_notification`: the completion signal. `report` is the sub-agent's own final report
    /// when the CLI carries it (`handback_report.text`); its `summary` sentence is CLI text and
    /// never a report.
    Notified {
        task: String,
        call: Option<String>,
        status: SubagentRunStatus,
        report: Option<String>,
    },
    /// The launch call's result says the run went to the background (`tool_use_result.status`
    /// `async_launched`, which the CLI also answers for a run it moved to the background by
    /// itself). The result's text is CLI-internal and is not emitted.
    AsyncLaunched { call: String },
}

impl TaskSignal {
    /// The task id, for the signals that are about a task (not a launch result).
    pub fn task(&self) -> Option<&str> {
        match self {
            Self::Started { task, .. }
            | Self::Resumed { task, .. }
            | Self::Updated { task, .. }
            | Self::Notified { task, .. } => Some(task),
            Self::AsyncLaunched { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn round_trip<T>(value: &T) -> Value
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + std::fmt::Debug,
    {
        let json = serde_json::to_value(value).unwrap();
        let back: T = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(&back, value);
        json
    }

    #[test]
    fn events_use_kebab_type_and_camel_fields() {
        let ev = AgentEvent::ToolCallStarted {
            tool_call_id: "t1".into(),
            message_id: "m1".into(),
            tool: "Bash".into(),
            parent_tool_call_id: None,
            foreign: false,
        };
        assert_eq!(
            round_trip(&ev),
            json!({"type":"tool-call-started","toolCallId":"t1","messageId":"m1","tool":"Bash","parentToolCallId":null})
        );
        let ev = AgentEvent::PermissionResolved {
            request_id: "r".into(),
            resolution: PermissionResolution::Cancelled,
        };
        assert_eq!(
            round_trip(&ev),
            json!({"type":"permission-resolved","requestId":"r","resolution":"cancelled"})
        );
    }

    #[test]
    fn every_event_variant_round_trips() {
        let events = vec![
            AgentEvent::SessionStarted {
                session_id: "s".into(),
                model: Some("m".into()),
                cwd: "/v".into(),
                permission_mode: Some("default".into()),
                tools: vec!["Bash".into()],
                slash_commands: vec![],
                skills: vec!["s".into()],
                mcp_servers: vec![McpServerStatus {
                    name: "m".into(),
                    status: McpState::Connected,
                    in_process: false,
                }],
                cli_version: Some("2.1.325".into()),
            },
            AgentEvent::TextDelta {
                message_id: "m".into(),
                block_index: 0,
                text: "a".into(),
            },
            AgentEvent::Text {
                message_id: "m".into(),
                block_index: 0,
                text: "ab".into(),
            },
            AgentEvent::Thinking {
                message_id: "m".into(),
                block_index: 0,
                phase: ThinkingPhase::Start,
                text: String::new(),
                estimated_tokens: Some(50),
            },
            AgentEvent::ToolCallInputDelta {
                tool_call_id: "t".into(),
                partial_json: "{\"c".into(),
            },
            AgentEvent::ToolCallInput {
                tool_call_id: "t".into(),
                input: json!({"command":"ls"}),
                writer_command: None,
            },
            AgentEvent::ToolCallFinished {
                tool_call_id: "t".into(),
                output: "x".into(),
                is_error: false,
                outcome: ToolOutcome::Ok,
                truncated: false,
            },
            AgentEvent::PermissionRequest {
                request_id: "r".into(),
                tool_call_id: Some("t".into()),
                tool: "Bash".into(),
                display_name: None,
                input: json!({"command":"ls"}),
                description: None,
                decision_reason: Some("This command requires approval".into()),
                suggestions: vec![
                    json!({"type":"setMode","mode":"acceptEdits","destination":"session"}),
                ],
                by: None,
                foreign: false,
            },
            AgentEvent::QuestionRequest {
                request_id: "q".into(),
                tool_call_id: Some("t".into()),
                questions: vec![Question {
                    question: "Which?".into(),
                    header: "Pick".into(),
                    multi_select: true,
                    options: vec![QuestionOption {
                        label: "A".into(),
                        description: "first".into(),
                        preview: Some("x".into()),
                    }],
                }],
                by: None,
            },
            AgentEvent::QuestionResolved {
                request_id: "q".into(),
                tool_call_id: Some("t".into()),
                resolution: QuestionResolution::Answered,
                answers: vec![QuestionAnswer {
                    question: "Which?".into(),
                    answers: vec!["A".into(), "typed".into()],
                }],
            },
            AgentEvent::SecretRequest {
                request_id: "s".into(),
                secrets: vec![SecretRow {
                    name: "JIRA_TOKEN".into(),
                    reason: "to update the sprint".into(),
                    hint: Some("Account settings".into()),
                    exists: false,
                    update: false,
                }],
            },
            AgentEvent::SecretRowStored {
                request_id: "s".into(),
                name: "JIRA_TOKEN".into(),
            },
            AgentEvent::CardWaiting {
                card_id: "s".into(),
                waiting: true,
                command: Some("skill_update".into()),
                tool_call_id: Some("call-1".into()),
            },
            AgentEvent::SecretResolved {
                request_id: "s".into(),
                outcome: SecretOutcome::Saved,
            },
            AgentEvent::SecretRunRequest {
                request_id: "r".into(),
                secrets: vec!["JIRA_TOKEN".into()],
                folders: vec![
                    crate::pysandbox::grants::Folder::from_key("~/.aws"),
                    crate::pysandbox::grants::Folder::from_key("~/.aws/sso/cache rw"),
                ],
                online: false,
                input: json!({"code":"print(1)","files":"a.csv"}),
                via_shell: true,
            },
            AgentEvent::ChatSecretAllowances {
                allowances: vec![ChatAllowance {
                    id: "a".into(),
                    secrets: vec!["JIRA_TOKEN".into()],
                    shell: None,
                    skill: None,
                    folders: vec![crate::pysandbox::grants::Folder::from_key("~/.aws")],
                }],
            },
            AgentEvent::RunsInFlight { count: 2 },
            AgentEvent::SecretRunCovered {
                secrets: vec!["JIRA_TOKEN".into()],
                tool_call_id: Some("call-1".into()),
            },
            AgentEvent::Usage {
                scope: UsageScope::Turn,
                input_tokens: 1,
                output_tokens: 2,
                cache_read_tokens: 3,
                cache_creation_tokens: 4,
                cost_usd: Some(0.01),
                context_window: Some(1_000_000),
                model: Some("claude-sonnet-5-5".into()),
            },
            AgentEvent::ModelRefused {
                requested: Some("opus".into()),
                using: Some("claude-haiku-5-5".into()),
            },
            AgentEvent::RateLimit {
                status: "allowed".into(),
                resets_at: Some(1),
            },
            AgentEvent::TurnFinished {
                reason: TurnFinishReason::MaxTurns,
                duration_ms: 5,
                api_duration_ms: None,
                num_turns: Some(1),
                is_error: true,
                result: None,
                session_id: None,
                errors: vec!["e".into()],
            },
            AgentEvent::Error {
                kind: AgentErrorKind::BinaryNotFound,
                message: "no claude".into(),
                retryable: false,
            },
            AgentEvent::SubagentMessage {
                message_id: "m".into(),
                parent_tool_call_id: "a".into(),
            },
            AgentEvent::SubagentModel {
                tool_call_id: "a".into(),
                model: "claude-haiku-5-5".into(),
            },
            AgentEvent::SubagentStarted {
                tool_call_id: "a".into(),
                role: Some("worker".into()),
                name: "writer-worker".into(),
                model: Some("sonnet".into()),
            },
            AgentEvent::SubagentStatus {
                tool_call_id: "a".into(),
                status: SubagentRunStatus::Stopped,
                report: None,
            },
            AgentEvent::SteerUndelivered {
                message_id: "m".into(),
            },
            AgentEvent::MessageReceived {
                message_id: "m".into(),
            },
            AgentEvent::Notice {
                text: "Loading".into(),
                lasting: false,
            },
            AgentEvent::Retrying {
                attempt: 2,
                max_attempts: Some(5),
                delay_ms: Some(12_000),
                cause: RetryCause::RateLimit,
            },
            AgentEvent::SessionReloaded { reason: None },
            AgentEvent::SessionReloaded {
                reason: Some("skill x changed".into()),
            },
            AgentEvent::SessionEnded {
                reason: SessionEndReason::VaultSwitched,
                exit_code: None,
                signal: Some("SIGTERM".into()),
            },
            AgentEvent::SessionChanges(SessionChangesSummary { files: vec![] }),
            AgentEvent::TurnChanges(TurnChangesSummary {
                turn_id: "t1".into(),
                files: vec![FileChangeSummary {
                    path: "a.md".into(),
                    status: ChangeStatus::Renamed,
                    added: 0,
                    removed: 0,
                    old_path: Some("b.md".into()),
                    no_diff: false,
                    before_known: false,
                    origin: ChangeOrigin::Edit,
                    by: None,
                    by_call: None,
                }],
                bash: true,
            }),
        ];
        for ev in &events {
            let json = round_trip(ev);
            let t = json["type"].as_str().unwrap();
            assert_eq!(t, t.to_lowercase());
            let obj = json.as_object().unwrap();
            assert!(
                obj.keys().all(|k| !k.contains('_')),
                "snake_case key in {json}"
            );
        }
    }

    #[test]
    fn turn_changes_wire_shape() {
        let ev = AgentEvent::TurnChanges(TurnChangesSummary {
            turn_id: "t1".into(),
            files: vec![FileChangeSummary {
                path: "a.md".into(),
                status: ChangeStatus::Modified,
                added: 3,
                removed: 1,
                old_path: None,
                no_diff: false,
                before_known: false,
                origin: ChangeOrigin::Edit,
                by: Some("worker".into()),
                by_call: Some("toolu_1".into()),
            }],
            bash: false,
        });
        assert_eq!(
            round_trip(&ev),
            json!({"type":"turn-changes","turnId":"t1","files":[{"path":"a.md","status":"modified","added":3,"removed":1,"by":"worker","byCall":"toolu_1"}]})
        );
        // the sub-agent events' wire shape
        assert_eq!(
            round_trip(&AgentEvent::SubagentStarted {
                tool_call_id: "a".into(),
                role: Some("worker".into()),
                name: "writer-worker".into(),
                model: None,
            }),
            json!({"type":"subagent-started","toolCallId":"a","role":"worker","name":"writer-worker","model":null})
        );
        assert_eq!(
            round_trip(&AgentEvent::SubagentStatus {
                tool_call_id: "a".into(),
                status: SubagentRunStatus::Completed,
                report: Some("r".into()),
            }),
            json!({"type":"subagent-status","toolCallId":"a","status":"completed","report":"r"})
        );
        assert_eq!(
            round_trip(&AgentEvent::SubagentMessage {
                message_id: "m".into(),
                parent_tool_call_id: "a".into(),
            }),
            json!({"type":"subagent-message","messageId":"m","parentToolCallId":"a"})
        );
        let detail = TurnChanges {
            turn_id: "t1".into(),
            files: vec![FileChange {
                summary: FileChangeSummary {
                    path: "a.md".into(),
                    status: ChangeStatus::Added,
                    added: 1,
                    removed: 0,
                    old_path: None,
                    no_diff: false,
                    before_known: false,
                    origin: ChangeOrigin::Edit,
                    by: None,
                    by_call: None,
                },
                rows: vec![DiffRow {
                    kind: DiffRowKind::Add,
                    old_line: None,
                    new_line: Some(1),
                    text: "x".into(),
                }],
                truncated: false,
                rendered: None,
                undo: UndoState::ChangedSince,
            }],
            bash: true,
        };
        let v = round_trip(&detail);
        assert_eq!(
            v["files"][0]["path"], "a.md",
            "summary fields are flattened"
        );
        assert_eq!(v["files"][0]["undo"], "changed-since");
        assert_eq!(v["files"][0]["rows"][0]["newLine"], 1);
        round_trip(&RevertOutcome {
            path: "a.md".into(),
            result: RevertResult::ChangedSince,
            message: Some("file changed since".into()),
        });
    }

    #[test]
    fn commands_round_trip_and_skip_absent_options() {
        let c = AgentCommand::PermissionDecision {
            request_id: "r".into(),
            decision: PermissionDecision::Allow,
            persist: Some(PermissionPersist::AcceptEdits),
            rules: None,
            message: None,
        };
        assert_eq!(
            round_trip(&c),
            json!({"type":"permission-decision","requestId":"r","decision":"allow","persist":"accept-edits"})
        );
        let from_ui: AgentCommand = serde_json::from_value(
            json!({"type":"permission-decision","requestId":"r","decision":"deny"}),
        )
        .unwrap();
        assert_eq!(
            from_ui,
            AgentCommand::PermissionDecision {
                request_id: "r".into(),
                decision: PermissionDecision::Deny,
                persist: None,
                rules: None,
                message: None
            }
        );
        let skip = AgentCommand::AnswerQuestion {
            request_id: "q".into(),
            answers: None,
        };
        assert_eq!(
            round_trip(&skip),
            json!({"type":"answer-question","requestId":"q"})
        );
        let send = AgentCommand::SendMessage {
            message_id: "m".into(),
            text: "hi".into(),
            context: vec![
                ContextRef::ActiveNote {
                    path: "a.md".into(),
                    inline: false,
                },
                ContextRef::Selection {
                    path: "a.md".into(),
                    text: "t".into(),
                    from_line: 1,
                    to_line: 2,
                },
                ContextRef::Tag {
                    tag: "client".into(),
                },
                ContextRef::Property {
                    name: "status".into(),
                    value: None,
                },
                ContextRef::ProjectSource {
                    source: ProjectSource::Folder {
                        path: "Notes".into(),
                        raw: "Notes".into(),
                    },
                },
            ],
        };
        let v = round_trip(&send);
        assert_eq!(
            v["context"][0],
            json!({"kind":"active-note","path":"a.md","inline":false})
        );
        assert_eq!(v["context"][4]["source"]["kind"], "folder");
        round_trip(&AgentCommand::Cancel);
        round_trip(&AgentCommand::Close);
        round_trip(&AgentCommand::Resume {
            session_id: "s".into(),
        });
        let m = round_trip(&AgentCommand::SetPermissionMode {
            mode: AgentPermissionMode::AcceptEdits,
        });
        assert_eq!(m["mode"], "acceptEdits");
        let m = round_trip(&AgentCommand::SetModel {
            model: Some("opus".into()),
            effort: None,
        });
        assert_eq!(m["model"], "opus");
    }

    #[test]
    fn envelope_session_and_project_types_round_trip() {
        let env = AgentEventEnvelope {
            chat_id: "c".into(),
            seq: 3,
            event: AgentEvent::Text {
                message_id: "m".into(),
                block_index: 1,
                text: "x".into(),
            },
        };
        assert_eq!(
            round_trip(&env),
            json!({"chatId":"c","seq":3,"event":{"type":"text","messageId":"m","blockIndex":1,"text":"x"}})
        );
        round_trip(&StartSessionRequest {
            chat_id: "c".into(),
            project_path: Some("Projects/Demo".into()),
            resume_session_id: None,
            settings: AgentSettings {
                binary_path: None,
                model: None,
                effort: Some(Effort::High),
                permission_mode: AgentPermissionMode::Manual,
                allowed_tools: vec!["Read".into()],
                disallowed_tools: vec![],
                orchestrate: true,
                show_thinking: true,
                auto_reload: true,
                memory: AgentMemory::Vault,
                tier_models: BTreeMap::from([("cheap".to_string(), Some("haiku".to_string()))]),
            },
            append_system_prompt: None,
            backend: None,
        });
        round_trip(&ChatSummary {
            chat_id: "c".into(),
            path: "Projects/Demo/.chats/x.md".into(),
            title: "t".into(),
            project_path: Some("Projects/Demo".into()),
            session_id: Some("s".into()),
            created_at: 1,
            updated_at: 2,
            turn_count: 3,
            archived: false,
            pinned: true,
            preview: Some("hi".into()),
            title_source: TitleSource::Auto,
            backend: Some("other".into()),
            parent_id: Some("p".into()),
            branch_message: Some("m1".into()),
            branched_at: Some(5),
            owner: Some("dev-a".into()),
            owner_epoch: Some(2),
        });
        round_trip(&ProjectInfo {
            path: "Projects/Demo".into(),
            id: "p".into(),
            name: "Demo".into(),
            description: String::new(),
            created_at: Some(1),
            last_used_at: None,
            archived_at: None,
            inclusions: vec![ProjectSource::Tag {
                tag: "x".into(),
                raw: "#x".into(),
            }],
            exclusions: vec![],
            has_agents_md: true,
            has_claude_md: false,
        });
        round_trip(&NewProjectRequest {
            name: "Demo".into(),
            parent: None,
            description: String::new(),
            inclusions: vec!["Notes".into()],
            instructions: String::new(),
        });
        round_trip(&AgentSessionState::AwaitingPermission);
    }
}
