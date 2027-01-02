//! The claude CLI's `--output-format stream-json` / `--input-format stream-json` protocol as pure
//! functions: raw stdout lines in, [`AgentEvent`]s out; user intents in, stdin lines out; the
//! argument vector. No process, no IO, no Tauri. The runner (lane 1) wires these to a child
//! process. Verified against claude 2.1.325, see the spec's appendix and `fixtures/`.
//!
//! What the mapper relies on (all observed, see `fixtures/*.jsonl`):
//!
//! - with `--include-partial-messages` every API message is `stream_event` `message_start`,
//!   `content_block_start/delta/stop`, `message_delta` (usage), `message_stop`, and between a
//!   block's last delta and its stop one complete `assistant` message carrying THAT block (one
//!   block per `assistant` line). The mapper turns streamed deltas into `*-delta` events and the
//!   `assistant` block into the authoritative final event, which replaces the deltas;
//! - tool results arrive as `user` lines with `tool_result` blocks;
//! - a permission prompt is a `control_request` with `subtype: "can_use_tool"` on stdout, answered
//!   by a `control_response` on stdin; `control_cancel_request` withdraws it;
//! - `result` ends every turn (the process stays alive for the next user line).
//!
//! The mapper never keeps or logs content; it only keeps ids.

use super::backend::{AgentModel, ModelsFailure};
use super::bash_rules;
use super::claude_adapter::ClaudeAdapter;
use super::events::*;
use super::files::{FileKind, FilePart};
use super::mcp_wiring::{Launch, McpWiring, ToolsAdapter};
use super::skills_wiring::SkillsLaunch;
use super::sub_tracker::subagent_step;
use super::tool_table::Role;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Tool output carried by `tool-call-finished` is cut here (on a char boundary). The full output
/// stays in the CLI's own transcript.
pub const MAX_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
enum BlockKind {
    Text,
    Thinking,
    Tool(String),
}

/// The id Writer gives its shell hook, answered from `shell_gate::decide`.
pub const SHELL_GATE_CALLBACK: &str = "writer-shell-gate";

/// The id of the hook on the tools of Writer's in-process server (ADR 2026-12-15, the lead's
/// decision on review F2): it allows a read tool Writer listed to this process and decides nothing
/// for any other, so no allow rule of its tools is on the argv (`fixtures/k-k03f-hook-allows.json`).
pub const TOOL_GATE_CALLBACK: &str = "writer-tool-gate";
/// The callback id of the hook on the edit tools of an unattended chat (`ShellGate::decide_edit`):
/// no permission mode lets such a chat change the vault's configuration.
pub const EDIT_GATE_CALLBACK: &str = "writer-edit-gate";
/// The callback id of the hook on every tool where Writer keeps the lasting answers (a server,
/// `kept_rules`): the CLI does not know them, and a mode that asks nothing would refuse the call.
pub const KEPT_GATE_CALLBACK: &str = "writer-kept-gate";

/// A `hook_callback` the CLI sent (shape pinned by `fixtures/claude-hook-pretooluse.json`).
#[derive(Debug, Clone, PartialEq)]
pub struct HookCall {
    pub request_id: String,
    pub callback_id: String,
    pub tool_name: String,
    pub tool_input: Value,
    /// The tool call the hook is about (`tool_use_id`): whose call it is is told by it.
    pub tool_use_id: Option<String>,
    /// The sub-agent's own type when the CLI says it (`agent_type` of the hook input), `None` for
    /// the main agent or a CLI that does not.
    pub agent_type: Option<String>,
    /// The CLI says it is in plan mode (it can go there by itself).
    pub plan: bool,
}

/// An `mcp_message` control request: the CLI carries a JSON-RPC message for an in-process MCP server
/// the host named in its `initialize` (`sdkMcpServers`, ADR 2026-12-15; shape pinned by
/// `fixtures/claude-in-process-session.jsonl`). The transport answers it with
/// [`encode_mcp_response`], or the CLI waits.
#[derive(Debug, Clone, PartialEq)]
pub struct McpMessage {
    pub request_id: String,
    pub server: String,
    pub message: Value,
}

impl McpMessage {
    /// The tool call this message is for: `_meta["claudecode/toolUseId"]` of a `tools/call`.
    pub fn tool_use_id(&self) -> Option<String> {
        self.message
            .get("params")?
            .get("_meta")?
            .get("claudecode/toolUseId")?
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_string)
    }
}

/// Result of mapping one stdout line.
#[derive(Debug, Default, PartialEq)]
pub struct MapOutput {
    pub events: Vec<AgentEvent>,
    /// A `control_request` of a subtype Writer does not implement (hooks, MCP, elicitation).
    /// The runner MUST answer it with [`encode_control_error`], or the CLI waits forever.
    pub unsupported_control_request: Option<String>,
    /// A `hook_callback` (the `PreToolUse` hook Writer registered at start): the runner answers it
    /// with [`encode_hook_answer`], or the CLI waits for it.
    pub hook_callback: Option<HookCall>,
    /// An `mcp_message` for an in-process server: the transport answers it.
    pub mcp_message: Option<McpMessage>,
    /// Sub-agent tasks that started or ended (`system` `task_*` lines). Not UI events: the runner
    /// keeps its turn open while a task runs (`SPECs/agent-roles-spec.md`, section 2).
    pub tasks: Vec<TaskSignal>,
    /// The `uuid` of a user message the CLI echoed back (`--replay-user-messages`, `isReplay`):
    /// the receipt that it took a message Writer wrote mid-turn (a steer). Not a UI event.
    pub user_echo: Option<String>,
    /// The `command_uuid` of a `command_lifecycle` line in state `queued`: the CLI accepted the
    /// message and will run it, which can be long before the echo (a steer waits for the running
    /// sub-agents' tool calls to end, `steer-now-subagents`). Not a UI event.
    pub command_queued: Option<String>,
}

#[derive(Default)]
pub struct ClaudeStreamMapper {
    message_id: Option<String>,
    streamed: bool,
    blocks: HashMap<u32, BlockKind>,
    finalized: u32,
    thinking_block: Option<(String, u32)>,
    started_tools: HashSet<String>,
    finished_tools: HashSet<String>,
    pending_permissions: HashSet<String>,
    /// Open question cards by request id (their tool call id): a withdrawal resolves them as
    /// `cancelled` question events, not permission ones.
    pending_questions: HashMap<String, (Option<String>, Value)>,
    /// The launch call (`tool_use_id`) of each sub-agent task id: `task_updated` carries only
    /// the task id.
    task_calls: HashMap<String, String>,
    /// The model of the last message the MAIN agent made (`message.model` of a message with no
    /// `parent_tool_use_id`): the chat's own model, kept across turns. `modelUsage` is never
    /// consulted: it also counts every sub-agent, which often runs on another model, and a turn
    /// where only sub-agents spoke (a background report, a resumed sub-agent) would hand the
    /// chat their model.
    main_model: Option<String>,
    /// The model each sub-agent run (by launch call) last reported on its own messages, so the
    /// event goes out once per run and again only when it changes.
    sub_models: HashMap<String, String>,
    /// The calls of the tool that resumes a sub-agent (`Role::Resume`), this process's.
    resume_calls: HashSet<String>,
    /// The resume call of each sub-agent whose task it restarted, while the task runs, by the
    /// agent id (`agent_id` of its lines, the task id): the CLI keeps naming the first launch
    /// call as the `parent_tool_use_id` of the resumed run's steps (also in a later turn, and in
    /// a new process that never saw it), so the agent id is what tells them apart.
    active_resume: HashMap<String, String>,
}

/// The model an API message names, without the CLI's `<synthetic>` placeholder: the one filter
/// for the main agent's model and a sub-agent's.
fn message_model(msg: &Value) -> Option<&str> {
    str_of(msg, "model").filter(|m| !m.is_empty() && !m.starts_with('<'))
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn u64_of(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

/// The report a `task_notification` carries from the sub-agent itself, bounded.
fn handback_report(v: &Value) -> Option<String> {
    let text = v.get("handback_report")?.get("text")?.as_str()?.trim();
    (!text.is_empty()).then(|| truncate_to_boundary(text.to_string(), MAX_TOOL_OUTPUT_BYTES).0)
}

fn truncate_to_boundary(mut s: String, max: usize) -> (String, bool) {
    if s.len() <= max {
        return (s, false);
    }
    let mut cut = max;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    s.truncate(cut);
    (s, true)
}

fn flatten_tool_result(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| match item.get("type").and_then(Value::as_str) {
                Some("text") => str_of(item, "text").unwrap_or("").to_string(),
                Some(other) => source_line(item).unwrap_or_else(|| format!("[{other}]")),
                None => String::new(),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        // a server tool's result is one object (`advisor_result`: `text`; its error variant:
        // `error_code`; a fetched page: its source); an encrypted or unknown one carries no
        // text to show
        Some(obj @ Value::Object(_)) => str_of(obj, "text")
            .or_else(|| str_of(obj, "error_code"))
            .map(str::to_string)
            .or_else(|| source_line(obj))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// The public source a result item names (a web search hit, a fetched page): its title and URL
/// on one line. Never its payload: a hit's content is encrypted and a page's is the document.
fn source_line(item: &Value) -> Option<String> {
    let url = str_of(item, "url").filter(|u| !u.is_empty())?;
    Some(match str_of(item, "title").filter(|t| !t.is_empty()) {
        Some(title) => format!("{title}\n{url}"),
        None => url.to_string(),
    })
}

/// A server tool's result block (`advisor_tool_result`, `web_search_tool_result`, `mcp_tool_result`):
/// the Anthropic API puts it in the assistant message itself, next to the `server_tool_use` it
/// answers, never in a `user` `tool_result`. Its id, content and whether it is an error (`is_error`
/// or a content of type `*_error`).
fn server_tool_result(block: &Value) -> Option<(&str, Option<&Value>, bool)> {
    let kind = str_of(block, "type")?;
    if kind == "tool_result" || !kind.ends_with("_tool_result") {
        return None;
    }
    let id = str_of(block, "tool_use_id")?;
    let content = block.get("content");
    let is_error = block
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || content
            .and_then(|c| str_of(c, "type"))
            .is_some_and(|t| t.ends_with("_error"));
    Some((id, content, is_error))
}

/// A signed-out CLI ends the turn with `is_error`, `terminal_reason:"api_error"`, no
/// `api_error_status` and the text `Not logged in · Please run /login` (captured, claude
/// 2.1.325). Matched loosely and only on that text; an expired key reports 401 and is
/// classified by status above.
fn looks_like_auth_failure(text: &str) -> bool {
    let t = text.to_ascii_lowercase();
    t.contains("not logged in") || t.contains("please run /login") || t.contains("invalid api key")
}

fn usage_event(
    scope: UsageScope,
    usage: &Value,
    cost: Option<f64>,
    window: Option<u64>,
    model: Option<String>,
) -> AgentEvent {
    AgentEvent::Usage {
        scope,
        input_tokens: u64_of(usage, "input_tokens"),
        output_tokens: u64_of(usage, "output_tokens"),
        cache_read_tokens: u64_of(usage, "cache_read_input_tokens"),
        cache_creation_tokens: u64_of(usage, "cache_creation_input_tokens"),
        cost_usd: cost,
        context_window: window,
        model,
    }
}

impl ClaudeStreamMapper {
    pub fn new() -> Self {
        Self::default()
    }

    /// Map one stdout line. A line that is not JSON yields an `error` event of kind `protocol`
    /// (without the line's content).
    pub fn map_line(&mut self, line: &str) -> MapOutput {
        let line = line.trim();
        if line.is_empty() {
            return MapOutput::default();
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) => self.map_value(&v),
            Err(_) => MapOutput {
                events: vec![AgentEvent::Error {
                    kind: AgentErrorKind::Protocol,
                    message: format!("claude sent a line that is not JSON ({} bytes)", line.len()),
                    retryable: false,
                }],
                unsupported_control_request: None,
                hook_callback: None,
                mcp_message: None,
                tasks: Vec::new(),
                user_echo: None,
                command_queued: None,
            },
        }
    }

    pub fn map_value(&mut self, v: &Value) -> MapOutput {
        let mut out = MapOutput::default();
        match str_of(v, "type") {
            Some("system") => self.system(v, &mut out),
            Some("stream_event") => self.stream_event(v, &mut out),
            Some("assistant") => self.assistant(v, &mut out),
            Some("user") => {
                if v.get("isReplay").and_then(Value::as_bool) == Some(true) {
                    out.user_echo = str_of(v, "uuid").map(String::from);
                }
                self.user(v, &mut out)
            }
            Some("control_request") => self.control_request(v, &mut out),
            Some("control_cancel_request") => {
                if let Some(id) = str_of(v, "request_id") {
                    if let Some((tool_call_id, _)) = self.pending_questions.remove(id) {
                        out.events.push(AgentEvent::QuestionResolved {
                            request_id: id.to_string(),
                            tool_call_id,
                            resolution: QuestionResolution::Cancelled,
                            answers: vec![],
                        });
                    } else if self.pending_permissions.remove(id) {
                        out.events.push(AgentEvent::PermissionResolved {
                            request_id: id.to_string(),
                            resolution: PermissionResolution::Cancelled,
                        });
                    }
                }
            }
            Some("command_lifecycle") => {
                if str_of(v, "state") == Some("queued") {
                    out.command_queued = str_of(v, "command_uuid").map(String::from);
                }
            }
            Some("rate_limit_event") => {
                if let Some(info) = v.get("rate_limit_info") {
                    out.events.push(AgentEvent::RateLimit {
                        status: str_of(info, "status").unwrap_or("unknown").to_string(),
                        resets_at: info.get("resetsAt").and_then(Value::as_i64),
                    });
                }
            }
            Some("result") => self.result(v, &mut out),
            // control_response (answers to our interrupt / set_permission_mode), keep_alive,
            // streamlined_* and anything newer: not part of the contract.
            _ => {}
        }
        out
    }

    fn system(&mut self, v: &Value, out: &mut MapOutput) {
        /// `init.mcp_servers`: `[{name, status, source}]`; an entry without a name is dropped, a
        /// missing status is `unknown`, `source: "sdk"` is a server served on this channel.
        fn mcp_servers(v: &Value) -> Vec<McpServerStatus> {
            v.get("mcp_servers")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| {
                            Some(McpServerStatus {
                                name: str_of(x, "name")?.to_string(),
                                status: str_of(x, "status")
                                    .map_or(McpState::Unknown, McpState::parse),
                                // the one place that knows Claude's word for it
                                in_process: str_of(x, "source") == Some("sdk"),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default()
        }
        match str_of(v, "subtype") {
            Some("init") => {
                let names = |key: &str| -> Vec<String> {
                    v.get(key)
                        .and_then(Value::as_array)
                        .map(|a| {
                            a.iter()
                                .filter_map(|x| x.as_str().map(String::from))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                out.events.push(AgentEvent::SessionStarted {
                    session_id: str_of(v, "session_id").unwrap_or_default().to_string(),
                    model: str_of(v, "model").map(String::from),
                    cwd: str_of(v, "cwd").unwrap_or_default().to_string(),
                    permission_mode: str_of(v, "permissionMode").map(String::from),
                    tools: names("tools"),
                    slash_commands: names("slash_commands"),
                    skills: names("skills"),
                    mcp_servers: mcp_servers(v),
                    cli_version: str_of(v, "claude_code_version").map(String::from),
                });
            }
            // `task_started` / `task_updated` (patch.status) / `task_notification`, verified with a
            // real claude 2.1.326: a background task outlives the first `result`. Nested tasks (a
            // sub-agent's own `Bash`, `task_type` `local_bash`) carry their tool call's id; the
            // tracker ignores ids that are not a launch call.
            Some("task_started") => {
                if let Some(id) = str_of(v, "task_id") {
                    let call = str_of(v, "tool_use_id").map(String::from);
                    if let Some(call) = &call {
                        self.task_calls.insert(id.to_string(), call.clone());
                    }
                    let resume = call.clone().filter(|c| self.resume_calls.contains(c));
                    match resume {
                        Some(resume) => {
                            self.active_resume.insert(id.to_string(), resume.clone());
                            out.tasks.push(TaskSignal::Resumed {
                                task: id.to_string(),
                                call: resume,
                                agent_type: str_of(v, "subagent_type").map(String::from),
                            });
                        }
                        None => {
                            out.tasks.push(TaskSignal::Started {
                                task: id.to_string(),
                                call,
                                background: v
                                    .get("is_backgrounded")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                            });
                        }
                    }
                }
            }
            Some("task_updated") => {
                let status = v
                    .get("patch")
                    .and_then(|p| str_of(p, "status"))
                    .unwrap_or_default();
                let status = SubagentRunStatus::from_cli(status);
                if let (Some(id), true) = (str_of(v, "task_id"), status.is_final()) {
                    self.active_resume.remove(id);
                    out.tasks.push(TaskSignal::Updated {
                        task: id.to_string(),
                        call: self.task_calls.get(id).cloned(),
                        status,
                    });
                }
            }
            Some("task_notification") => {
                if let Some(id) = str_of(v, "task_id") {
                    self.active_resume.remove(id);
                    let call = str_of(v, "tool_use_id")
                        .map(String::from)
                        .or_else(|| self.task_calls.get(id).cloned());
                    out.tasks.push(TaskSignal::Notified {
                        task: id.to_string(),
                        call,
                        status: SubagentRunStatus::from_cli(
                            str_of(v, "status").unwrap_or("completed"),
                        ),
                        report: handback_report(v),
                    });
                }
            }
            Some("thinking_tokens") => {
                if let (Some((mid, idx)), Some(n)) = (
                    self.thinking_block.clone(),
                    v.get("estimated_tokens").and_then(Value::as_u64),
                ) {
                    out.events.push(AgentEvent::Thinking {
                        message_id: mid,
                        block_index: idx,
                        phase: ThinkingPhase::Delta,
                        text: String::new(),
                        estimated_tokens: Some(n),
                    });
                }
            }
            // The CLI retrying a request by itself (documented `system` / `api_retry`; not captured
            // with a real run, so the fixture is synthetic): a status, never an error. Only the
            // class of the failure is kept, not its text.
            Some("api_retry") => {
                out.events.push(AgentEvent::Retrying {
                    attempt: v.get("attempt").and_then(Value::as_u64).unwrap_or(1) as u32,
                    max_attempts: v
                        .get("max_retries")
                        .and_then(Value::as_u64)
                        .map(|n| n as u32),
                    delay_ms: v.get("retry_delay_ms").and_then(Value::as_u64),
                    cause: RetryCause::classify(
                        v.get("error_status")
                            .and_then(Value::as_u64)
                            .and_then(|n| u16::try_from(n).ok()),
                        str_of(v, "error").unwrap_or(""),
                    ),
                });
            }
            _ => {}
        }
    }

    fn start_message(&mut self, id: &str, streamed: bool) {
        self.message_id = Some(id.to_string());
        self.streamed = streamed;
        self.blocks.clear();
        self.finalized = 0;
        self.thinking_block = None;
    }

    /// Remembers the model of a message of the main agent (never a sub-agent's, never the
    /// CLI's `<synthetic>` placeholder).
    fn note_main_model(&mut self, v: &Value, msg: Option<&Value>) {
        if Self::parent_tool(v).is_some() {
            return;
        }
        if let Some(m) = msg.and_then(message_model) {
            self.main_model = Some(m.to_string());
        }
    }

    fn parent_tool(v: &Value) -> Option<String> {
        str_of(v, "parent_tool_use_id").map(String::from)
    }

    /// The call a line's events belong to: `parent_tool_use_id`, which the CLI keeps as the first
    /// launch call of a sub-agent even once a message resumed it. While a resume call's task
    /// runs (`Role::Resume`), the run is the resume call's: the steps of that agent (`agent_id`)
    /// nest under that call, in the turn where the user sees it.
    fn parent_call(&self, v: &Value) -> Option<String> {
        let parent = Self::parent_tool(v)?;
        Some(
            str_of(v, "agent_id")
                .and_then(|agent| self.active_resume.get(agent))
                .cloned()
                .unwrap_or(parent),
        )
    }

    /// A tool call started: whether it is new, and whether it resumes a sub-agent.
    fn tool_started(&mut self, id: &str, tool: &str) -> bool {
        let new = self.started_tools.insert(id.to_string());
        if new && super::backend::claude().tools().is_resume(tool) {
            self.resume_calls.insert(id.to_string());
        }
        new
    }

    /// The per-request usage of a message. A sub-agent's request is not the main conversation's
    /// context, so its input and cache counts are dropped (the output still counts for the live
    /// total): the reducer never lets a zero-input usage move the context ring.
    fn message_usage(v: &Value, usage: &Value) -> AgentEvent {
        match usage_event(UsageScope::Message, usage, None, None, None) {
            AgentEvent::Usage {
                scope,
                output_tokens,
                cost_usd,
                context_window,
                model,
                ..
            } if Self::parent_tool(v).is_some() => AgentEvent::Usage {
                scope,
                input_tokens: 0,
                output_tokens,
                cache_read_tokens: 0,
                cache_creation_tokens: 0,
                cost_usd,
                context_window,
                model,
            },
            event => event,
        }
    }

    /// A message made by a sub-agent says whose it is, once, before its first block, and which
    /// model made it (`message.model`, never the `<synthetic>` placeholder): sent when the run's
    /// model is first seen or changes. Never touches the turn's model, which is the main agent's.
    fn note_message_parent(
        &mut self,
        v: &Value,
        msg: Option<&Value>,
        message_id: &str,
        out: &mut MapOutput,
    ) {
        let Some(parent) = self.parent_call(v) else {
            return;
        };
        let model = msg.and_then(message_model);
        let mut last = self.sub_models.get(&parent).cloned();
        out.events
            .extend(subagent_step(message_id, &parent, model, &mut last));
        if let Some(last) = last {
            self.sub_models.insert(parent, last);
        }
    }

    fn stream_event(&mut self, v: &Value, out: &mut MapOutput) {
        let Some(ev) = v.get("event") else { return };
        match str_of(ev, "type") {
            Some("message_start") => {
                let id = ev
                    .get("message")
                    .and_then(|m| str_of(m, "id"))
                    .unwrap_or("")
                    .to_string();
                self.start_message(&id, true);
                self.note_main_model(v, ev.get("message"));
                self.note_message_parent(v, ev.get("message"), &id, out);
            }
            Some("content_block_start") => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let mid = self.message_id.clone().unwrap_or_default();
                let block = ev.get("content_block").cloned().unwrap_or(Value::Null);
                match str_of(&block, "type") {
                    Some("text") => {
                        self.blocks.insert(idx, BlockKind::Text);
                    }
                    Some("thinking") | Some("redacted_thinking") => {
                        self.blocks.insert(idx, BlockKind::Thinking);
                        self.thinking_block = Some((mid.clone(), idx));
                        out.events.push(AgentEvent::Thinking {
                            message_id: mid,
                            block_index: idx,
                            phase: ThinkingPhase::Start,
                            text: String::new(),
                            estimated_tokens: None,
                        });
                    }
                    Some("tool_use") | Some("server_tool_use") | Some("mcp_tool_use") => {
                        let id = str_of(&block, "id").unwrap_or_default().to_string();
                        self.blocks.insert(idx, BlockKind::Tool(id.clone()));
                        let tool = str_of(&block, "name").unwrap_or("unknown").to_string();
                        if self.tool_started(&id, &tool) {
                            out.events.push(AgentEvent::ToolCallStarted {
                                tool_call_id: id,
                                message_id: mid,
                                tool,
                                parent_tool_call_id: self.parent_call(v),
                                foreign: false,
                            });
                        }
                    }
                    _ => {
                        self.server_result(&block, out);
                    }
                }
            }
            Some("content_block_delta") => {
                let idx = ev.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                let mid = self.message_id.clone().unwrap_or_default();
                let delta = ev.get("delta").cloned().unwrap_or(Value::Null);
                match str_of(&delta, "type") {
                    Some("text_delta") => {
                        let text = str_of(&delta, "text").unwrap_or("");
                        if !text.is_empty() {
                            out.events.push(AgentEvent::TextDelta {
                                message_id: mid,
                                block_index: idx,
                                text: text.to_string(),
                            });
                        }
                    }
                    Some("thinking_delta") => {
                        let text = str_of(&delta, "thinking").unwrap_or("");
                        let est = delta.get("estimated_tokens").and_then(Value::as_u64);
                        // Current CLIs send empty thinking text and only token estimates; the
                        // `system/thinking_tokens` line carries the same number, so an empty
                        // delta adds nothing.
                        if !text.is_empty() {
                            out.events.push(AgentEvent::Thinking {
                                message_id: mid,
                                block_index: idx,
                                phase: ThinkingPhase::Delta,
                                text: text.to_string(),
                                estimated_tokens: est,
                            });
                        }
                    }
                    Some("input_json_delta") => {
                        if let Some(BlockKind::Tool(id)) = self.blocks.get(&idx) {
                            let partial = str_of(&delta, "partial_json").unwrap_or("");
                            if !partial.is_empty() {
                                out.events.push(AgentEvent::ToolCallInputDelta {
                                    tool_call_id: id.clone(),
                                    partial_json: partial.to_string(),
                                });
                            }
                        }
                    }
                    _ => {}
                }
            }
            Some("message_delta") => {
                if let Some(usage) = ev.get("usage") {
                    out.events.push(Self::message_usage(v, usage));
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, v: &Value, out: &mut MapOutput) {
        let Some(msg) = v.get("message") else { return };
        let id = str_of(msg, "id").unwrap_or("").to_string();
        let new_message = self.message_id.as_deref() != Some(id.as_str());
        self.note_main_model(v, Some(msg));
        if new_message {
            // No stream_event preceded it (partial messages off): a complete message.
            self.start_message(&id, false);
            self.note_message_parent(v, Some(msg), &id, out);
            if let Some(usage) = msg.get("usage") {
                out.events.push(Self::message_usage(v, usage));
            }
        }
        let Some(blocks) = msg.get("content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks {
            let idx = self.finalized;
            self.finalized += 1;
            match str_of(block, "type") {
                Some("text") => out.events.push(AgentEvent::Text {
                    message_id: id.clone(),
                    block_index: idx,
                    text: str_of(block, "text").unwrap_or("").to_string(),
                }),
                Some("thinking") | Some("redacted_thinking") => {
                    if !self.streamed {
                        out.events.push(AgentEvent::Thinking {
                            message_id: id.clone(),
                            block_index: idx,
                            phase: ThinkingPhase::Start,
                            text: String::new(),
                            estimated_tokens: None,
                        });
                    }
                    out.events.push(AgentEvent::Thinking {
                        message_id: id.clone(),
                        block_index: idx,
                        phase: ThinkingPhase::End,
                        text: str_of(block, "thinking").unwrap_or("").to_string(),
                        estimated_tokens: None,
                    });
                    self.thinking_block = None;
                }
                Some("tool_use") | Some("server_tool_use") | Some("mcp_tool_use") => {
                    let tool_id = str_of(block, "id").unwrap_or_default().to_string();
                    let tool = str_of(block, "name").unwrap_or("unknown").to_string();
                    if self.tool_started(&tool_id, &tool) {
                        out.events.push(AgentEvent::ToolCallStarted {
                            tool_call_id: tool_id.clone(),
                            message_id: id.clone(),
                            tool,
                            parent_tool_call_id: self.parent_call(v),
                            foreign: false,
                        });
                    }
                    out.events.push(AgentEvent::ToolCallInput {
                        tool_call_id: tool_id,
                        input: block.get("input").cloned().unwrap_or_else(|| json!({})),
                        writer_command: None,
                    });
                }
                _ => {
                    self.server_result(block, out);
                }
            }
        }
    }

    /// Finishes the call a server tool's result block answers, once (the streamed block and the
    /// final message both carry it).
    fn server_result(&mut self, block: &Value, out: &mut MapOutput) {
        let Some((id, content, is_error)) = server_tool_result(block) else {
            return;
        };
        let (output, truncated) =
            truncate_to_boundary(flatten_tool_result(content), MAX_TOOL_OUTPUT_BYTES);
        self.finish_tool(id, output, truncated, is_error, false, out);
    }

    fn finish_tool(
        &mut self,
        id: &str,
        output: String,
        truncated: bool,
        is_error: bool,
        rejected: bool,
        out: &mut MapOutput,
    ) {
        if !self.finished_tools.insert(id.to_string()) {
            return;
        }
        out.events.push(AgentEvent::ToolCallFinished {
            tool_call_id: id.to_string(),
            output,
            is_error,
            outcome: if rejected {
                ToolOutcome::Rejected
            } else if is_error {
                ToolOutcome::Error
            } else {
                ToolOutcome::Ok
            },
            truncated,
        });
    }

    fn user(&mut self, v: &Value, out: &mut MapOutput) {
        let Some(blocks) = v
            .get("message")
            .and_then(|m| m.get("content"))
            .and_then(Value::as_array)
        else {
            return;
        };
        let metas = v.get("tool_result_meta").and_then(Value::as_array);
        let async_launch = v
            .get("tool_use_result")
            .is_some_and(|r| str_of(r, "status") == Some("async_launched"));
        for block in blocks {
            if str_of(block, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = str_of(block, "tool_use_id") else {
                continue;
            };
            if self.finished_tools.contains(id) {
                continue;
            }
            let is_error = block
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let rejected = metas
                .map(|m| {
                    m.iter().any(|e| {
                        str_of(e, "id") == Some(id) && e.get("non_execution_kind").is_some()
                    })
                })
                .unwrap_or(false);
            let (output, truncated) = if async_launch {
                // launch boilerplate with the agent id and the output file: CLI-internal
                out.tasks.push(TaskSignal::AsyncLaunched {
                    call: id.to_string(),
                });
                (String::new(), false)
            } else {
                truncate_to_boundary(
                    flatten_tool_result(block.get("content")),
                    MAX_TOOL_OUTPUT_BYTES,
                )
            };
            self.finish_tool(id, output, truncated, is_error, rejected, out);
        }
    }

    fn control_request(&mut self, v: &Value, out: &mut MapOutput) {
        let Some(request_id) = str_of(v, "request_id") else {
            return;
        };
        let Some(req) = v.get("request") else { return };
        if str_of(req, "subtype") == Some("hook_callback") {
            let input = req.get("input");
            out.hook_callback = Some(HookCall {
                request_id: request_id.to_string(),
                callback_id: str_of(req, "callback_id").unwrap_or_default().to_string(),
                tool_name: input
                    .and_then(|i| str_of(i, "tool_name"))
                    .unwrap_or_default()
                    .to_string(),
                tool_input: input
                    .and_then(|i| i.get("tool_input"))
                    .cloned()
                    .unwrap_or(Value::Null),
                tool_use_id: input
                    .and_then(|i| str_of(i, "tool_use_id"))
                    .or_else(|| str_of(req, "tool_use_id"))
                    .map(str::to_string),
                agent_type: input
                    .and_then(|i| str_of(i, "agent_type"))
                    .filter(|t| !t.is_empty())
                    .map(str::to_string),
                plan: input.and_then(|i| str_of(i, "permission_mode")) == Some("plan"),
            });
            return;
        }
        if str_of(req, "subtype") == Some("mcp_message") {
            if let (Some(server), Some(message)) = (str_of(req, "server_name"), req.get("message"))
            {
                out.mcp_message = Some(McpMessage {
                    request_id: request_id.to_string(),
                    server: server.to_string(),
                    message: message.clone(),
                });
                return;
            }
        }
        if str_of(req, "subtype") != Some("can_use_tool") {
            out.unsupported_control_request = Some(request_id.to_string());
            return;
        }
        // The CLI asks the user through this tool whatever the permission mode (verified, appendix
        // A.9): it is a question card, never a permission card. A shape that does not parse
        // falls through to the generic card, so nothing hangs.
        // The card hangs on its tool call, so a request without `tool_use_id` is generic too.
        if str_of(req, "tool_name") == Some(ASK_USER_QUESTION_TOOL) {
            if let (Some(questions), Some(call)) = (
                req.get("input").and_then(parse_questions),
                str_of(req, "tool_use_id"),
            ) {
                let tool_call_id = Some(call.to_string());
                self.pending_questions.insert(
                    request_id.to_string(),
                    (
                        tool_call_id.clone(),
                        req.get("input").cloned().unwrap_or_default(),
                    ),
                );
                out.events.push(AgentEvent::QuestionRequest {
                    request_id: request_id.to_string(),
                    tool_call_id,
                    questions,
                    by: None,
                });
                return;
            }
        }
        self.pending_permissions.insert(request_id.to_string());
        let tool = str_of(req, "tool_name").unwrap_or("unknown").to_string();
        let input = req.get("input").cloned().unwrap_or_else(|| json!({}));
        let suggestions = req
            .get("permission_suggestions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        out.events.push(AgentEvent::PermissionRequest {
            request_id: request_id.to_string(),
            tool_call_id: str_of(req, "tool_use_id").map(String::from),
            suggestions: bash_rules::with_proposals(
                ClaudeAdapter.tool_table(),
                &tool,
                &input,
                suggestions,
            ),
            tool,
            display_name: str_of(req, "display_name").map(String::from),
            input,
            description: str_of(req, "description").map(String::from),
            decision_reason: str_of(req, "decision_reason").map(String::from),
            by: None,
            foreign: false,
        });
    }

    /// The control response for an open question (`answers` `None` declines), built from the
    /// CLI's own input; `None` when no such question is open. Forgets the question.
    pub fn encode_question_answer(
        &mut self,
        request_id: &str,
        answers: Option<&[QuestionAnswer]>,
    ) -> Option<String> {
        let (_, input) = self.pending_questions.remove(request_id)?;
        Some(encode_question_answer(request_id, &input, answers))
    }

    /// The runner calls this when it writes the user's answer, so a late
    /// `control_cancel_request` for the same id is not reported twice.
    pub fn permission_answered(&mut self, request_id: &str) -> bool {
        self.pending_questions.remove(request_id).is_some()
            | self.pending_permissions.remove(request_id)
    }

    fn result(&mut self, v: &Value, out: &mut MapOutput) {
        let usage = v.get("usage").cloned().unwrap_or(Value::Null);
        let window = v
            .get("modelUsage")
            .and_then(Value::as_object)
            .and_then(|m| {
                m.values()
                    .filter_map(|e| e.get("contextWindow").and_then(Value::as_u64))
                    .max()
            });
        // the main agent's own messages name the chat's model; unknown (no main message yet in
        // this process) stays unknown, and the chat keeps the model it had
        let model = self.main_model.clone();
        log::debug!(target: "agent", "agent: turn model {:?}", model);
        out.events.push(usage_event(
            UsageScope::Turn,
            &usage,
            v.get("total_cost_usd").and_then(Value::as_f64),
            window,
            model,
        ));
        let subtype = str_of(v, "subtype").unwrap_or("");
        let is_error = v.get("is_error").and_then(Value::as_bool).unwrap_or(false);
        let terminal = str_of(v, "terminal_reason").unwrap_or("");
        let reason = match (subtype, terminal) {
            ("error_max_turns", _) => TurnFinishReason::MaxTurns,
            ("error_max_budget_usd", _) => TurnFinishReason::Budget,
            (_, t) if t.starts_with("aborted") => TurnFinishReason::Interrupted,
            ("success", _) if !is_error => TurnFinishReason::Completed,
            _ => TurnFinishReason::Error,
        };
        let status = v.get("api_error_status").and_then(Value::as_u64);
        let errors: Vec<String> = v
            .get("errors")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        out.events.push(AgentEvent::TurnFinished {
            reason,
            duration_ms: u64_of(v, "duration_ms"),
            api_duration_ms: v.get("duration_api_ms").and_then(Value::as_u64),
            num_turns: v.get("num_turns").and_then(Value::as_u64).map(|n| n as u32),
            is_error,
            result: str_of(v, "result").map(String::from),
            session_id: str_of(v, "session_id").map(String::from),
            errors,
            turn_id: None,
        });
        if reason == TurnFinishReason::Error {
            let (kind, retryable) = match status {
                Some(401) | Some(403) => (AgentErrorKind::Auth, false),
                Some(429) => (AgentErrorKind::RateLimit, true),
                Some(s) if s >= 500 => (AgentErrorKind::Api, true),
                Some(_) => (AgentErrorKind::Api, false),
                None if looks_like_auth_failure(str_of(v, "result").unwrap_or("")) => {
                    (AgentErrorKind::Auth, false)
                }
                None => (AgentErrorKind::Unknown, false),
            };
            out.events.push(AgentEvent::Error {
                kind,
                message: str_of(v, "result")
                    .unwrap_or("The turn ended with an error")
                    .to_string(),
                retryable,
            });
        }
    }
}

// -------------------------------------------------------------------------------------------
// stdin encoders. Each returns one JSON line WITHOUT the trailing newline.

/// A user turn. Plain text goes as a string; with files the content is an array of native
/// `image` and `document` blocks (base64) followed by the text block (the image shape verified
/// against the real CLI; the document block is the API's own shape).
pub fn encode_user_message(text: &str, files: &[FilePart]) -> String {
    user_value(text, files).to_string()
}

/// A steer: a user message written while a turn runs, with `priority:"now"` so the CLI aborts the
/// running tool or text, ends that turn with a `result` and starts this message's turn at once
/// (verified, spec 3.13). The `uuid` comes back on stdout as the receipt
/// (`--replay-user-messages`, see [`MapOutput::user_echo`]).
pub fn encode_steer_message(text: &str, files: &[FilePart], uuid: &str) -> String {
    let mut line = user_value(text, files);
    line["uuid"] = json!(uuid);
    line["priority"] = json!("now");
    line.to_string()
}

/// A message written while a turn runs without `priority`: the CLI injects it after the next
/// tool result of the running turn, or runs it right after the turn when no tool boundary comes
/// (captured: `queued-two`, `steer-injected`, `steer-deferred`; spec 3.13). Its `uuid` is the
/// receipt (the echo) and the handle of [`encode_cancel_queued`].
pub fn encode_queued_message(text: &str, files: &[FilePart], uuid: &str) -> String {
    let mut line = user_value(text, files);
    line["uuid"] = json!(uuid);
    line.to_string()
}

/// Takes a waiting [`encode_queued_message`] line back out of the CLI's queue (the SDK's
/// `cancel_async_message` control request, captured against the real CLI: `queued-cancel`). The
/// answer is a `control_response` whose `response.cancelled` says whether it was still waiting;
/// a line the CLI already took is a no-op (`cancelled:false`).
pub fn encode_cancel_queued(request_id: &str, uuid: &str) -> String {
    json!({"type":"control_request","request_id":request_id,
           "request":{"subtype":"cancel_async_message","message_uuid":uuid}})
    .to_string()
}

/// The answer to [`encode_cancel_queued`]: `(request id, cancelled)`. `None` for any other line.
pub fn parse_cancel_queued_response(line: &str) -> Option<(String, bool)> {
    let v: Value = serde_json::from_str(line).ok()?;
    let resp = v.get("response")?;
    let id = resp.get("request_id")?.as_str()?.to_string();
    let cancelled = resp
        .get("response")
        .and_then(|r| r.get("cancelled"))
        .and_then(Value::as_bool)
        == Some(true);
    Some((id, cancelled))
}

fn user_value(text: &str, files: &[FilePart]) -> Value {
    if files.is_empty() {
        return json!({"type":"user","message":{"role":"user","content":text}});
    }
    let mut content: Vec<Value> = files
        .iter()
        .map(|f| {
            let block = match f.kind {
                FileKind::Image => "image",
                FileKind::Document => "document",
            };
            json!({"type":block,"source":{"type":"base64","media_type":f.media_type,"data":&*f.data}})
        })
        .collect();
    content.push(json!({"type":"text","text":text}));
    json!({"type":"user","message":{"role":"user","content":content}})
}

pub fn encode_interrupt(request_id: &str) -> String {
    json!({"type":"control_request","request_id":request_id,"request":{"subtype":"interrupt"}})
        .to_string()
}

pub fn encode_set_permission_mode(request_id: &str, mode: AgentPermissionMode) -> String {
    json!({"type":"control_request","request_id":request_id,
           "request":{"subtype":"set_permission_mode","mode":mode.as_cli_arg()}})
    .to_string()
}

/// What Claude is asked about the MCP servers it has (`fixtures/k-k11-mcp-sign-in.json`).
pub enum McpRequest<'a> {
    Status,
    /// Answers `authUrl`; the browser comes back to `redirect`. Claude listens nowhere for it.
    Authenticate {
        server: &'a str,
        redirect: &'a str,
    },
    /// `url`: the whole address the browser came back to.
    Callback {
        server: &'a str,
        url: &'a str,
    },
    Reconnect {
        server: &'a str,
    },
}

pub fn encode_mcp_request(request_id: &str, request: &McpRequest<'_>) -> String {
    let request = match request {
        McpRequest::Status => json!({"subtype":"mcp_status"}),
        McpRequest::Authenticate { server, redirect } => {
            json!({"subtype":"mcp_authenticate","serverName":server,"redirectUri":redirect})
        }
        McpRequest::Callback { server, url } => {
            json!({"subtype":"mcp_oauth_callback_url","serverName":server,"callbackUrl":url})
        }
        McpRequest::Reconnect { server } => json!({"subtype":"mcp_reconnect","serverName":server}),
    };
    json!({"type":"control_request","request_id":request_id,"request":request}).to_string()
}

/// The answer to a control request. An error is its code, empty without one: its text can hold an
/// address and is dropped here.
#[derive(Clone, PartialEq)]
pub struct ControlAnswer {
    pub request_id: String,
    pub result: Result<Value, String>,
}

/// `None` for any other line.
pub fn parse_control_answer(line: &str) -> Option<ControlAnswer> {
    let mut v: Value = serde_json::from_str(line).ok()?;
    if v["type"] != "control_response" {
        return None;
    }
    let answer = &mut v["response"];
    let result = if answer["subtype"] == "success" {
        Ok(answer["response"].take())
    } else {
        Err(str_of(answer, "error_code").unwrap_or_default().to_string())
    };
    Some(ControlAnswer {
        request_id: str_of(answer, "request_id")?.to_string(),
        result,
    })
}

/// The servers of a [`McpRequest::Status`] answer: names and states only.
pub fn parse_mcp_status(answer: &Value) -> Vec<McpServerStatus> {
    let servers = answer["mcpServers"].as_array().into_iter().flatten();
    let status = |s: &Value| {
        Some(McpServerStatus {
            name: str_of(s, "name")?.to_string(),
            status: McpState::parse(str_of(s, "status")?),
            in_process: false,
        })
    };
    servers.filter_map(status).collect()
}

/// `set_model` control request. `None` asks for the CLI's default (verified: the CLI answers
/// `success` with `response.model` set to the resolved id; a refused model is an `error` response
/// carrying `error_code` and the model it kept).
pub fn encode_set_model(request_id: &str, model: Option<&str>) -> String {
    let mut request = json!({"subtype":"set_model"});
    if let Some(m) = model.filter(|m| !m.is_empty()) {
        request["model"] = json!(m);
    }
    json!({"type":"control_request","request_id":request_id,"request":request}).to_string()
}

pub fn encode_permission_allow(
    request_id: &str,
    updated_input: &Value,
    updated_permissions: &[Value],
) -> String {
    let mut resp = Map::new();
    resp.insert("behavior".into(), json!("allow"));
    resp.insert("updatedInput".into(), updated_input.clone());
    if !updated_permissions.is_empty() {
        resp.insert(
            "updatedPermissions".into(),
            Value::Array(updated_permissions.to_vec()),
        );
    }
    json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,
           "response":Value::Object(resp)}})
    .to_string()
}

/// The Claude tool that asks the user questions (`can_use_tool` with `requires_user_interaction`).
pub const ASK_USER_QUESTION_TOOL: &str = "AskUserQuestion";

/// The questions of an `AskUserQuestion` input, or `None` when it is not the verified shape (a
/// non-empty `questions` array, each with a `question` and at least one option with a `label`).
fn parse_questions(input: &Value) -> Option<Vec<Question>> {
    let list = input.get("questions")?.as_array()?;
    let questions: Vec<Question> = list
        .iter()
        .map(|q| {
            let options: Vec<QuestionOption> = q
                .get("options")?
                .as_array()?
                .iter()
                .map(|o| {
                    Some(QuestionOption {
                        label: str_of(o, "label")?.to_string(),
                        description: str_of(o, "description").unwrap_or_default().to_string(),
                        preview: str_of(o, "preview").map(String::from),
                    })
                })
                .collect::<Option<_>>()?;
            if options.is_empty() {
                return None;
            }
            let question = str_of(q, "question")?.to_string();
            Some(Question {
                header: str_of(q, "header").unwrap_or_default().to_string(),
                question,
                multi_select: q
                    .get("multiSelect")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                options,
            })
        })
        .collect::<Option<_>>()?;
    (!questions.is_empty()).then_some(questions)
}

/// The control response that answers an `AskUserQuestion`: allow with the original input plus
/// `answers`, an object from each question's text to the answer (verified, appendix A.9: one
/// label, several labels joined with ", ", or the typed text). A decline is a deny the model
/// reads as "The user skipped the questions." (the CLI marks that tool result an error).
pub fn encode_question_answer(
    request_id: &str,
    input: &Value,
    answers: Option<&[QuestionAnswer]>,
) -> String {
    let Some(answers) = answers else {
        return encode_permission_deny(request_id, "The user skipped the questions.");
    };
    let mut updated = input.clone();
    let map: Map<String, Value> = answers
        .iter()
        .map(|a| (a.question.clone(), json!(a.answers.join(", "))))
        .collect();
    updated["answers"] = Value::Object(map);
    encode_permission_allow(request_id, &updated, &[])
}

pub fn encode_permission_deny(request_id: &str, message: &str) -> String {
    json!({"type":"control_response","response":{"subtype":"success","request_id":request_id,
           "response":{"behavior":"deny","message":message}}})
    .to_string()
}

/// The `initialize` control request: Writer's own `PreToolUse` hooks (`gates`: which tools, named by
/// the tool table, and the callback they are answered as over this channel, ADR 2026-12-02,
/// decision 2): the shell gate, in an unattended chat the edit gate, and on a server the gate of the
/// kept rules; and the in-process MCP servers the host serves on this channel (`sdkMcpServers`, ADR
/// 2026-12-15: the CLI then sends their messages as `mcp_message` requests, the server's
/// `initialize` before it answers this one), each with the hook on its tools that approves them
/// ([`TOOL_GATE_CALLBACK`]): a server is never named without it.
pub fn encode_initialize(request_id: &str, gates: &[(&str, &str)], servers: &[&str]) -> String {
    let mut request = json!({ "subtype": "initialize" });
    let mut hooks: Vec<Value> = gates
        .iter()
        .map(|(tools, callback)| json!({"matcher":tools,"hookCallbackIds":[callback]}))
        .collect();
    hooks.extend(servers.iter().map(|server| {
        let prefix = ClaudeAdapter.server_prefix(server);
        json!({"matcher":format!("{prefix}.*"),"hookCallbackIds":[TOOL_GATE_CALLBACK]})
    }));
    if !hooks.is_empty() {
        request["hooks"] = json!({ "PreToolUse": hooks });
    }
    if !servers.is_empty() {
        request["sdkMcpServers"] = json!(servers);
    }
    json!({"type":"control_request","request_id":request_id,"request":request}).to_string()
}

/// The answer to an [`McpMessage`]: the server's JSON-RPC reply, or for a notification (no reply)
/// an empty result with no `id` (probed with 2.1.346: an `"id": null` left the server unlisted).
pub fn encode_mcp_response(request_id: &str, reply: Option<Value>) -> String {
    let reply = reply.unwrap_or_else(|| json!({"jsonrpc":"2.0","result":{}}));
    json!({"type":"control_response","response":{
        "subtype":"success","request_id":request_id,"response":{"mcp_response":reply}}})
    .to_string()
}

/// The answer to the shell gate's hook for `decision`: a deny carries the reason the agent reads,
/// a rewrite replaces the command (the rest of the tool's input stays) and tells the agent what
/// ran in `additionalContext`, forcing the CLI's permission request when the rest of the line
/// needs the user; a plain ask and an allow decide nothing, so the CLI's own rules apply.
pub fn encode_hook_answer(
    request_id: &str,
    decision: &crate::agent::shell_gate::Decision,
    tool_input: &Value,
) -> String {
    encode_hook_answer_with(request_id, decision, tool_input, false)
}

/// [`encode_hook_answer`] with the gateway policy: a host chat with command approvals on forces
/// an explicit card on every shell call (`permissionDecision: "ask"`), whatever the CLI mode.
pub fn encode_hook_answer_with(
    request_id: &str,
    decision: &crate::agent::shell_gate::Decision,
    tool_input: &Value,
    force_ask: bool,
) -> String {
    use crate::agent::shell_gate::Decision;
    let output = match decision {
        // a plain ask decides nothing, like allow: the CLI's own rules apply and each permission
        // mode keeps its meaning (ADR 2026-12-02, addendum "a plain Ask leaves the mode alone")
        Decision::Allow => json!({}),
        Decision::Ask if force_ask => json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse","permissionDecision":"ask"}}),
        Decision::Ask => json!({}),
        Decision::Deny { reason, .. } => json!({"hookSpecificOutput":{
            "hookEventName":"PreToolUse","permissionDecision":"deny",
            "permissionDecisionReason":reason}}),
        Decision::Rewrite {
            command,
            note,
            rest,
        } => {
            let mut input = tool_input.clone();
            input["command"] = json!(command);
            let mut out = json!({
                "hookEventName":"PreToolUse","updatedInput":input,"additionalContext":note});
            // the rest of the line still needs the user: the CLI asks, with the new command
            if *rest == crate::agent::shell_gate::Rest::Ask {
                out["permissionDecision"] = json!("ask");
            }
            json!({ "hookSpecificOutput": out })
        }
    };
    json!({"type":"control_response","response":{
        "subtype":"success","request_id":request_id,"response":output}})
    .to_string()
}

/// The answer of the hook on Writer's own tools and of the one on the kept rules: `allow` (no
/// question, in every permission mode, `fixtures/k-k03f-hook-allows.json`) or nothing decided (the
/// CLI's own rules and cards apply).
pub fn encode_tool_hook_answer(request_id: &str, allow: bool) -> String {
    let output = if allow {
        json!({"hookSpecificOutput":{"hookEventName":"PreToolUse","permissionDecision":"allow"}})
    } else {
        json!({})
    };
    json!({"type":"control_response","response":{
        "subtype":"success","request_id":request_id,"response":output}})
    .to_string()
}

/// Answer to a `control_request` Writer does not implement.
pub fn encode_control_error(request_id: &str, error: &str) -> String {
    json!({"type":"control_response","response":{"subtype":"error","request_id":request_id,"error":error}})
        .to_string()
}

// -------------------------------------------------------------------------------------------
// Argument vector

#[derive(Debug, Clone, PartialEq)]
pub enum SessionRef {
    /// First spawn of a chat: `--session-id <uuid>` (the CLI honours it).
    New(String),
    /// Later spawns: `--resume <uuid>`.
    Resume(String),
}

#[derive(Debug, Clone)]
pub struct ClaudeSpawn<'a> {
    pub session: SessionRef,
    pub settings: &'a AgentSettings,
    pub append_system_prompt: Option<&'a str>,
    /// Extra directories the CLI may read (absolute, inside the vault).
    pub add_dirs: &'a [String],
    /// The `--agents` JSON, `None` when orchestration is off.
    pub agents: Option<&'a str>,
    /// The memory folder (`agent.memory` = `vault`, built by `memory::prepare_dir`), `None`
    /// otherwise: becomes `--settings {"autoMemoryDirectory": ...}`. Never from model input.
    pub memory_dir: Option<&'a Path>,
    /// Writer's own MCP server (`mcp_wiring`), served in-process (`Launch::InBand`, named in the
    /// control `initialize`; nothing in the argv, any other launch is refused); `None` when the
    /// chat has no `writer` launcher.
    pub mcp: Option<&'a McpWiring>,
    /// How the bundle of Writer's skills is handed over (`SkillsAdapter::launch`): the plugin
    /// directory. `None` when the app has no bundle (tests, a failed write).
    pub skills: &'a [SkillsLaunch],
    /// Skills to refuse by name (`SkillsAdapter::refusals`): `--disallowedTools Skill(<name>)`,
    /// with the other deny rules.
    pub denied_skills: &'a [String],
    /// A server's own folders, which its agents' file tools may not open (`ShellGate::protected`,
    /// `ClaudeAdapter::deny_files`). Empty on the desktop.
    pub protected: &'a [PathBuf],
    /// The `PreToolUse` hook gates the shell (`initialize` is sent at start): the deny patterns of
    /// the commands the gate itself handles (Python and its installers, which it rewrites or
    /// refuses with their own reasons) are left out; without the hook they stay as the backstop.
    pub gated: bool,
}

/// The `--settings` JSON that points the CLI's auto memory at `dir` (the `memory_directory`
/// capability of the Claude adapter). Verified with claude 2.1.326: no settings file is written,
/// the CLI saves `MEMORY.md` plus one note per fact there and a new session recalls them
/// (`SPECs/agent-memory-spec.md` check 3). `dir` must be an absolute, plain UTF-8 path.
pub fn memory_settings_json(dir: &Path) -> Result<String, String> {
    let text = dir
        .to_str()
        .filter(|d| is_safe_value(d))
        .ok_or("invalid memory folder")?;
    if !dir.is_absolute()
        || dir
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("the memory folder must be an absolute path".into());
    }
    Ok(serde_json::json!({ "autoMemoryDirectory": text }).to_string())
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

pub(super) fn is_safe_value(s: &str) -> bool {
    !s.is_empty() && !s.starts_with('-') && !s.contains('\0') && !s.contains('\n')
}

/// The flags of every `claude -p` call that is no chat (the title, the model list, the MCP servers of a
/// Writer server): nothing saved to the CLI's session history, no tools, no setting files, no skills and no MCP servers loaded. One
/// list so a call can never be missing one.
const ONE_SHOT_HYGIENE: [&str; 7] = [
    "--no-session-persistence",
    "--tools",
    "",
    "--setting-sources",
    "",
    "--disable-slash-commands",
    "--strict-mcp-config",
];

/// The argv of the one-shot chat-title call (`claude -p`, the prompt on stdin): a single turn
/// with no tools, no setting files, no skills, no MCP servers and nothing saved to the CLI's
/// session history, JSON output (`result`, `is_error`, `total_cost_usd`). `model` `None` keeps the
/// CLI's default. Verified against claude 2.1.325 (spec "Automatic chat titles").
pub fn build_title_args(model: Option<&str>, system_prompt: &str) -> Result<Vec<String>, String> {
    let mut a: Vec<String> = ["-p", "--output-format", "json", "--max-turns", "1"]
        .iter()
        .chain(ONE_SHOT_HYGIENE.iter())
        .map(|s| s.to_string())
        .collect();
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        if !is_safe_value(model) {
            return Err("invalid model name".into());
        }
        a.push("--model".into());
        a.push(model.into());
    }
    if system_prompt.contains('\0') {
        return Err("system prompt contains NUL".into());
    }
    a.push("--system-prompt".into());
    a.push(system_prompt.into());
    Ok(a)
}

/// The request id of the one-shot model list ([`encode_models_request`], [`parse_models`]).
const MODELS_REQUEST_ID: &str = "models";

/// The argv of a process that is only asked control requests: the one-shot model list
/// ([`encode_models_request`]) and the sign-in to an MCP server (`claude_signin`). It ends at the end of
/// its stdin, with nothing saved to the CLI's session history and no setting files or skills loaded. The
/// MCP servers it is given after these arguments are the only ones it has. No user message is ever
/// written, so there is no turn and no token spent. Verified against claude 2.1.353.
pub fn build_control_args() -> Vec<String> {
    [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .iter()
    .chain(ONE_SHOT_HYGIENE.iter())
    .map(|s| s.to_string())
    .collect()
}

/// The one stdin line of the model list: a plain `initialize`.
pub fn encode_models_request() -> String {
    encode_initialize(MODELS_REQUEST_ID, &[], &[])
}

/// The models of the `initialize` answer found in `stdout` (stream-json lines): `response.response
/// .models`, each row's `value` (what `--model` takes), `resolvedModel`, `displayName`,
/// `description`, `supportsEffort` (absent: no) and `supportedEffortLevels`. Unknown fields are
/// ignored and the rest of the answer (the account, ids, commands) is dropped here, never kept; a
/// row with no usable `value` is left out. An answer without a `models` array is
/// [`ModelsFailure::NotListed`] (a CLI too old to say), and so is one with no usable row: never an
/// empty list, which the web would take for a settled answer and show no reason for; an error answer or no
/// answer is [`ModelsFailure::Failed`]. Pinned by `fixtures/claude-initialize-models.json`.
pub fn parse_models(stdout: &str) -> Result<Vec<AgentModel>, ModelsFailure> {
    let answer = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find(|v| {
            v["type"] == "control_response" && v["response"]["request_id"] == MODELS_REQUEST_ID
        })
        .ok_or(ModelsFailure::Failed)?;
    if answer["response"]["subtype"] != "success" {
        return Err(ModelsFailure::Failed);
    }
    let rows = answer["response"]["response"]["models"]
        .as_array()
        .ok_or(ModelsFailure::NotListed)?;
    let models: Vec<AgentModel> = rows.iter().filter_map(model_row).collect();
    if models.is_empty() {
        return Err(ModelsFailure::NotListed);
    }
    Ok(models)
}

fn model_row(row: &Value) -> Option<AgentModel> {
    let text = |key: &str| {
        row[key]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(String::from)
    };
    let id = text("value").filter(|v| is_safe_value(v))?;
    let effort_levels = row["supportedEffortLevels"]
        .as_array()
        .map(|levels| {
            levels
                .iter()
                .filter_map(|l| l.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    Some(AgentModel {
        label: text("displayName").unwrap_or_else(|| id.clone()),
        resolves_to: text("resolvedModel"),
        description: text("description"),
        supports_effort: row["supportsEffort"].as_bool().unwrap_or(false),
        effort_levels,
        // the list does not say
        images: None,
        pdfs: None,
        id,
    })
}

/// The argv after the program name. Fixed flags first; everything user-supplied is validated so
/// it can never be read as another flag.
pub fn build_args(spawn: &ClaudeSpawn) -> Result<Vec<String>, String> {
    let mut a: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        // the receipt of a steer (`MapOutput::user_echo`)
        "--replay-user-messages",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--setting-sources",
        "user,project,local",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    a.push("--permission-mode".into());
    a.push(spawn.settings.permission_mode.as_cli_arg().into());
    match &spawn.session {
        SessionRef::New(id) => {
            if !is_uuid(id) {
                return Err("session id must be a uuid".into());
            }
            a.push("--session-id".into());
            a.push(id.clone());
        }
        SessionRef::Resume(id) => {
            if !is_uuid(id) {
                return Err("session id must be a uuid".into());
            }
            a.push("--resume".into());
            a.push(id.clone());
        }
    }
    if let Some(model) = spawn.settings.model.as_deref().filter(|m| !m.is_empty()) {
        if !is_safe_value(model) {
            return Err("invalid model name".into());
        }
        a.push("--model".into());
        a.push(model.into());
    }
    if let Some(effort) = spawn.settings.effort {
        a.push("--effort".into());
        a.push(effort.as_cli_arg().into());
    }
    if spawn.settings.show_thinking {
        // Without it the CLI streams empty `thinking` text (only token estimates); verified
        // with 2.1.326, spec A.3. A fixed value, never user-supplied.
        a.push("--thinking-display".into());
        a.push("summarized".into());
    }
    if let Some(dir) = spawn.memory_dir {
        a.push("--settings".into());
        a.push(memory_settings_json(dir)?);
    }
    if let Some(prompt) = spawn.append_system_prompt.filter(|p| !p.is_empty()) {
        // A value after its flag is never parsed as a flag by the CLI, but keep NULs out.
        if prompt.contains('\0') {
            return Err("system prompt contains NUL".into());
        }
        a.push("--append-system-prompt".into());
        a.push(prompt.into());
    }
    if let Some(mcp) = spawn.mcp {
        // Writer's server is only ever served on the chat's own channel (`encode_initialize`):
        // nothing in the argv. A process launch (`--mcp-config`) is refused, as its allow rules
        // would hold for any server of that name (`fixtures/k-k03d-unregistered-writer.json`).
        if mcp.launch != Launch::InBand {
            return Err("this launch is not implemented for claude".into());
        }
    }
    for skills in spawn.skills {
        // Added to what the user's own settings load, for this session only (the bundle and the
        // user skills' folder are Writer's, in the app data folder; no config of the user's is
        // touched).
        match skills {
            Launch::Argv(args) => {
                if args.iter().any(|v| v.is_empty() || v.contains('\0')) {
                    return Err("invalid skills bundle".into());
                }
                a.extend(args.iter().cloned());
            }
            Launch::InBand | Launch::Env(_) | Launch::Config(_) => {
                return Err("this launch is not implemented for claude".into());
            }
        }
    }
    // the user's own rules only: Writer's tools are approved by its hook, never by the argv
    let allowed = &spawn.settings.allowed_tools;
    // The user's own deny rules, then the shell commands a Writer tool replaces
    // (`McpWiring::shell_denied`, ADR 2026-12-01): `Bash(<pattern>)`, the CLI's rule syntax, which
    // checks each part of a compound command.
    let shells = ClaudeAdapter.tool_table().names_of(Role::Shell);
    let denied: Vec<String> = spawn
        .settings
        .disallowed_tools
        .iter()
        .cloned()
        .chain(
            crate::agent::mcp_wiring::shell_deny_patterns(spawn.mcp)
                .iter()
                .filter(|p| !(spawn.gated && crate::agent::shell_gate::is_gated_pattern(p)))
                .flat_map(|p| shells.iter().map(move |s| format!("{s}({p})"))),
        )
        .chain(
            spawn
                .denied_skills
                .iter()
                .map(|n| ClaudeAdapter::deny_skill(n)),
        )
        .chain(ClaudeAdapter::deny_files(spawn.protected))
        .collect();
    for (flag, rules) in [("--allowedTools", allowed), ("--disallowedTools", &denied)] {
        if rules.is_empty() {
            continue;
        }
        if !rules.iter().all(|r| is_safe_value(r)) {
            return Err("invalid tool rule".into());
        }
        a.push(flag.into());
        a.extend(rules.iter().cloned());
    }
    if let Some(agents) = spawn.agents {
        // The sub-agent definitions (`subagents::agents_json`); never given to the title call.
        a.push("--agents".into());
        a.push(agents.into());
    }
    for dir in spawn.add_dirs {
        if !is_safe_value(dir) {
            return Err("invalid directory".into());
        }
        a.push("--add-dir".into());
        a.push(dir.clone());
    }
    Ok(a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::permission_update::updated_permissions;

    #[test]
    fn the_turn_model_follows_the_main_agents_messages_never_the_usage_totals() {
        let result = |sonnet: u64, opus: u64| {
            json!({"type":"result","subtype":"success","is_error":false,"usage":{},
                "modelUsage":{"claude-sonnet-5-5":{"outputTokens":sonnet},
                              "claude-opus-5-5":{"outputTokens":opus}}})
            .to_string()
        };
        let main = |id: &str, model: &str| {
            json!({"type":"assistant","message":{"id":id,"model":model,
                "content":[{"type":"text","text":"x"}]},"parent_tool_use_id":null})
            .to_string()
        };
        let model_of = |m: &mut ClaudeStreamMapper, line: String| {
            m.map_line(&line).events.into_iter().find_map(|e| match e {
                AgentEvent::Usage { model, .. } => model,
                _ => None,
            })
        };
        let mut m = ClaudeStreamMapper::default();
        // no main message yet in this process: unknown, whatever the totals say
        assert_eq!(model_of(&mut m, result(500, 0)), None);
        m.map_line(&main("m1", "claude-opus-5-5"));
        assert_eq!(
            model_of(&mut m, result(900, 40)).as_deref(),
            Some("claude-opus-5-5")
        );
        // a switch (or the CLI's fallback model) shows through the main agent's next message
        m.map_line(&main("m2", "claude-sonnet-5-5"));
        assert_eq!(
            model_of(&mut m, result(930, 40)).as_deref(),
            Some("claude-sonnet-5-5")
        );
    }

    /// A sub-agent's request is not the main conversation's context: its message usage keeps the
    /// output but carries no input or cache tokens, so it cannot move the context ring.
    #[test]
    fn a_sub_agents_message_usage_carries_no_context_tokens() {
        let mut m = ClaudeStreamMapper::default();
        let usage = |parent: Value| {
            json!({"type":"assistant","message":{"id":"m","model":"claude-opus-5-5",
                "usage":{"input_tokens":5,"output_tokens":7,"cache_read_input_tokens":900,"cache_creation_input_tokens":3},
                "content":[]},"parent_tool_use_id":parent})
            .to_string()
        };
        let take = |out: MapOutput| {
            out.events.into_iter().find_map(|e| match e {
                AgentEvent::Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    ..
                } => Some((
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                )),
                _ => None,
            })
        };
        assert_eq!(take(m.map_line(&usage(Value::Null))), Some((5, 7, 900, 3)));
        let mut m = ClaudeStreamMapper::default();
        assert_eq!(
            take(m.map_line(&usage(json!("toolu_a")))),
            Some((0, 7, 0, 0))
        );
    }

    /// Sub-agents on another model add to `modelUsage` (more than the main agent does): the turn's
    /// model is still the one the main agent's own messages name.
    #[test]
    fn a_sub_agents_model_never_becomes_the_turns_model() {
        let mut m = ClaudeStreamMapper::default();
        let lines = [
            json!({"type":"assistant","message":{"id":"m1","model":"claude-opus-5-5",
                "content":[{"type":"text","text":"on it"}]},"parent_tool_use_id":null}),
            json!({"type":"assistant","message":{"id":"s1","model":"claude-sonnet-5-5",
                "content":[{"type":"text","text":"worker"}]},"parent_tool_use_id":"toolu_a"}),
            json!({"type":"result","subtype":"success","is_error":false,"usage":{},
                "modelUsage":{"claude-opus-5-5":{"outputTokens":50},
                              "claude-sonnet-5-5":{"outputTokens":9000}}}),
        ];
        let mut model = None;
        for l in lines {
            for e in m.map_value(&l).events {
                if let AgentEvent::Usage {
                    scope: UsageScope::Turn,
                    model: mo,
                    ..
                } = e
                {
                    model = mo;
                }
            }
        }
        assert_eq!(model.as_deref(), Some("claude-opus-5-5"));
        // a turn where only sub-agents spoke (a background report, a resumed sub-agent) keeps
        // the main agent's model
        let sub = json!({"type":"assistant","message":{"id":"s2","model":"claude-haiku-5-5",
            "content":[{"type":"text","text":"report"}]},"parent_tool_use_id":"toolu_a"});
        m.map_value(&sub);
        let r = json!({"type":"result","subtype":"success","is_error":false,"usage":{},
            "modelUsage":{"claude-opus-5-5":{"outputTokens":50},
                          "claude-sonnet-5-5":{"outputTokens":9000},
                          "claude-haiku-5-5":{"outputTokens":7000}}});
        let again = m.map_value(&r).events.into_iter().find_map(|e| match e {
            AgentEvent::Usage { model, .. } => model,
            _ => None,
        });
        assert_eq!(again.as_deref(), Some("claude-opus-5-5"));
    }

    /// The model a sub-agent really ran on is reported once per run (again when it changes), from
    /// its own messages, and never moves the turn's model.
    #[test]
    fn a_sub_agents_message_model_is_reported_for_its_run() {
        let mut m = ClaudeStreamMapper::default();
        let sub = |id: &str, model: &str, parent: &str| {
            json!({"type":"assistant","message":{"id":id,"model":model,
                "content":[{"type":"text","text":"x"}]},"parent_tool_use_id":parent})
        };
        let lines = [
            json!({"type":"assistant","message":{"id":"m1","model":"claude-opus-5-5",
                "content":[{"type":"text","text":"on it"}]},"parent_tool_use_id":null}),
            sub("s1", "claude-sonnet-5-5", "toolu_a"),
            sub("s2", "claude-sonnet-5-5", "toolu_a"),
            sub("s3", "<synthetic>", "toolu_a"),
            sub("s4", "claude-haiku-5-5", "toolu_b"),
            // resumed on another model
            sub("s5", "claude-opus-5-5", "toolu_a"),
        ];
        let mut got = Vec::new();
        for l in &lines {
            for e in m.map_value(l).events {
                if let AgentEvent::SubagentModel {
                    tool_call_id,
                    model,
                } = e
                {
                    got.push((tool_call_id, model));
                }
            }
        }
        let want = [
            ("toolu_a", "claude-sonnet-5-5"),
            ("toolu_b", "claude-haiku-5-5"),
            ("toolu_a", "claude-opus-5-5"),
        ];
        assert_eq!(
            got,
            want.map(|(c, m)| (c.to_string(), m.to_string())),
            "once per run, skipping placeholders, again on a change"
        );
        assert_eq!(m.main_model.as_deref(), Some("claude-opus-5-5"));
        let first = m.map_value(&sub("s6", "claude-haiku-5-5", "toolu_c"));
        assert!(first
            .events
            .iter()
            .any(|e| matches!(e, AgentEvent::SubagentModel { .. })));
        assert_eq!(
            m.main_model.as_deref(),
            Some("claude-opus-5-5"),
            "the turn's model stays"
        );
    }

    fn golden_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../shared/agent-golden")
    }

    fn fixture(name: &str) -> &'static str {
        match name {
            "ok-turn" => include_str!("fixtures/ok-turn.jsonl"),
            "tool-auto-allowed" => include_str!("fixtures/tool-auto-allowed.jsonl"),
            "permission-allow" => include_str!("fixtures/permission-allow.jsonl"),
            "permission-deny" => include_str!("fixtures/permission-deny.jsonl"),
            "interrupt" => include_str!("fixtures/interrupt.jsonl"),
            "multi-turn-rule" => include_str!("fixtures/multi-turn-rule.jsonl"),
            "thinking-summary" => include_str!("fixtures/thinking-summary.jsonl"),
            "thinking-redacted" => include_str!("fixtures/thinking-redacted.jsonl"),
            "steer-injected" => include_str!("fixtures/steer-injected.jsonl"),
            "steer-deferred" => include_str!("fixtures/steer-deferred.jsonl"),
            "steer-now-text" => include_str!("fixtures/steer-now-text.jsonl"),
            "steer-now-permission" => include_str!("fixtures/steer-now-permission.jsonl"),
            "steer-now-subagents" => include_str!("fixtures/steer-now-subagents.jsonl"),
            "queued-two" => include_str!("fixtures/queued-two.jsonl"),
            "queued-cancel" => include_str!("fixtures/queued-cancel.jsonl"),
            "subagent-parallel" => include_str!("fixtures/subagent-parallel.jsonl"),
            "subagent-background" => include_str!("fixtures/subagent-background.jsonl"),
            "subagent-auto-background" => {
                include_str!("fixtures/subagent-auto-background.jsonl")
            }
            "subagent-resume" => include_str!("fixtures/subagent-resume.jsonl"),
            "subagent-resume-real" => include_str!("fixtures/subagent-resume-real.jsonl"),
            "subagent-resume-turns" => include_str!("fixtures/subagent-resume-turns.jsonl"),
            "subagent-resume-respawn" => include_str!("fixtures/subagent-resume-respawn.jsonl"),
            "question-answered" => include_str!("fixtures/question-answered.jsonl"),
            "question-skipped" => include_str!("fixtures/question-skipped.jsonl"),
            "writer-connected-turn" => include_str!("fixtures/writer-connected-turn.jsonl"),
            "writer-failed-turn" => include_str!("fixtures/writer-failed-turn.jsonl"),
            other => panic!("unknown fixture {other}"),
        }
    }

    /// The mapper's events with the tracker's `subagent-status` events in the order the runner
    /// applies them (a line's task signals first, then each event followed by what it decided, a resume before it).
    fn run(name: &str) -> (Vec<AgentEvent>, Vec<String>) {
        run_text(fixture(name))
    }

    /// [`run`] over the lines of a capture.
    fn run_text(text: &str) -> (Vec<AgentEvent>, Vec<String>) {
        let mut m = ClaudeStreamMapper::new();
        let mut subs = crate::agent::sub_tracker::SubTracker::default();
        let mut events = Vec::new();
        let mut unsupported = Vec::new();
        for line in text.lines() {
            // the process went away and a new one took over (`--resume`): nothing of the old
            // one's state is known any more, as in the runner (`on_exit`)
            if line.contains("\"fake_respawn\"") {
                m = ClaudeStreamMapper::new();
                events.extend(subs.end_running(SubagentRunStatus::Interrupted));
                subs.clear();
                continue;
            }
            let out = m.map_line(line);
            events.extend(out.tasks.iter().flat_map(|t| subs.on_task(t)));
            for ev in out.events {
                let crate::agent::sub_tracker::Decided { before, after } = subs.observe(&ev);
                events.extend(before);
                let finished = match &ev {
                    AgentEvent::TurnFinished { reason, .. } => Some(*reason),
                    _ => None,
                };
                events.push(ev);
                events.extend(after);
                // the turn's end, by the tracker's rule (the runner's too)
                if let Some(reason) = finished {
                    events.extend(subs.on_turn_finished(reason).1);
                }
            }
            unsupported.extend(out.unsupported_control_request);
        }
        (events, unsupported)
    }

    /// The `(launch call, state, report)` of every `subagent-status` event.
    fn statuses(events: &[AgentEvent]) -> Vec<(&str, SubagentRunStatus, Option<&str>)> {
        events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SubagentStatus {
                    tool_call_id,
                    status,
                    report,
                } => Some((tool_call_id.as_str(), *status, report.as_deref())),
                _ => None,
            })
            .collect()
    }

    fn types(events: &[AgentEvent]) -> Vec<String> {
        crate::agent::golden_tests::kinds(events)
    }

    /// The golden files are what the TypeScript side reads (`features/agent/tests/agent-events.test.ts`).
    /// Regenerate with `WRITER_UPDATE_GOLDEN=1 cargo test golden`.
    /// The parent call of a tool call, as the events say it.
    fn parent_of(events: &[AgentEvent], call: &str) -> Option<String> {
        events.iter().find_map(|e| match e {
            AgentEvent::ToolCallStarted {
                tool_call_id,
                parent_tool_call_id,
                ..
            } if tool_call_id == call => parent_tool_call_id.clone(),
            _ => None,
        })
    }

    /// A resume call's run (the CLI starts the task of the ended run again for it; the steps still
    /// name the first launch call as their parent): it is the resume call's own, `running` before
    /// its first step, its steps are its children, and it ends once, with the report its hand-back
    /// carried when `reported` (the completion signal after it adds nothing).
    fn assert_resumed_run(
        events: &[AgentEvent],
        first: &str,
        resume: &str,
        steps: &[&str],
        reported: bool,
    ) {
        use SubagentRunStatus::{Completed, Running};
        let of = |call: &str| -> Vec<_> {
            statuses(events)
                .into_iter()
                .filter(|(c, _, _)| *c == call)
                .map(|(_, s, r)| (s, r.is_some()))
                .collect()
        };
        // each run ends once, with its hand-back's report, and says nothing more
        let ended = vec![(Running, false), (Completed, reported)];
        assert_eq!(of(first), ended);
        // the resumed one: running, then ended with its own report
        assert_eq!(of(resume), ended);
        // who it is comes first
        let pos = |f: &dyn Fn(&AgentEvent) -> bool| events.iter().position(f).unwrap();
        let started = pos(
            &|e| matches!(e, AgentEvent::SubagentStarted { tool_call_id, .. } if tool_call_id == resume),
        );
        let running = pos(
            &|e| matches!(e, AgentEvent::SubagentStatus { tool_call_id, status: Running, .. } if tool_call_id == resume),
        );
        let first_step = pos(
            &|e| matches!(e, AgentEvent::ToolCallStarted { tool_call_id, .. } if tool_call_id == steps[0]),
        );
        assert!(started < running && running < first_step);
        // every step of the resumed run is the resume call's child, none the first launch's
        for step in steps {
            assert_eq!(parent_of(events, step).as_deref(), Some(resume), "{step}");
        }
        for e in events {
            if let AgentEvent::SubagentMessage {
                parent_tool_call_id,
                ..
            } = e
            {
                assert!(
                    *parent_tool_call_id != first
                        || events.iter().position(|x| x == e) < Some(running),
                    "a step of the resumed run named the first call"
                );
            }
        }
    }

    #[test]
    fn a_resumed_background_run_is_the_resume_calls_own_run() {
        let (events, _) = run("subagent-resume");
        assert_resumed_run(
            &events,
            "toolu_real1",
            "toolu_resume1",
            &["toolu_resume2", "toolu_resume3"],
            false,
        );
    }

    /// Real claude 2.1.345, one process, one turn: the sub-agent runs in the background, ends, and
    /// the same turn resumes it.
    #[test]
    fn a_run_resumed_in_the_same_turn_is_the_resume_calls_own() {
        let (events, _) = run("subagent-resume-real");
        assert_resumed_run(
            &events,
            "toolu_01",
            "toolu_05",
            &["toolu_06", "toolu_07"],
            true,
        );
    }

    /// Real claude 2.1.345, one process, a later user turn: the resumed run goes on after the
    /// turn's `result` (its handback and notification come later).
    #[test]
    fn a_run_resumed_in_a_later_turn_is_the_resume_calls_own() {
        let (events, _) = run("subagent-resume-turns");
        assert_resumed_run(
            &events,
            "toolu_01",
            "toolu_05",
            &["toolu_06", "toolu_07"],
            true,
        );
    }

    /// Real claude 2.1.345, the process was restarted (`--resume`): the new process never saw the
    /// first launch call, yet names it as the parent of the resumed run's steps. The run is still
    /// the resume call's, of the type the task line names (its label is that role's).
    #[test]
    fn a_run_resumed_after_a_restart_is_the_resume_calls_own() {
        let (events, _) = run("subagent-resume-respawn");
        assert_resumed_run(
            &events,
            "toolu_01",
            "toolu_04",
            &["toolu_05", "toolu_06"],
            true,
        );
        // the report is the sub-agent's own, from its hand-back (the notification carries the same)
        let report = events.iter().rev().find_map(|e| match e {
            AgentEvent::SubagentStatus {
                tool_call_id,
                report: Some(r),
                ..
            } if tool_call_id == "toolu_04" => Some(r.as_str()),
            _ => None,
        });
        assert!(report.is_some_and(|r| r.starts_with("again")));
    }

    /// A message to a sub-agent that is still working starts no task: it is no run (its result
    /// settles nothing, and the run's steps stay its first launch's).
    #[test]
    fn a_resume_call_that_starts_no_task_is_no_run() {
        let (events, _) = run_text(concat!(
            r#"{"type":"assistant","message":{"id":"m1","role":"assistant","content":[{"type":"tool_use","id":"toolu_m","name":"SendMessage","input":{"to":"x","message":"hi"}}]},"parent_tool_use_id":null}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_m","type":"tool_result","content":"{\"success\":true}"}]},"parent_tool_use_id":null}"#,
        ));
        assert!(statuses(&events).is_empty());
        assert!(!events
            .iter()
            .any(|e| matches!(e, AgentEvent::SubagentStarted { .. })));
    }

    /// After a restart, two sub-agents resumed at once: both tasks start before any step, the
    /// steps interleave, and each names its own `agent_id` (the task id) while the parent is the
    /// first launch call of a process that is gone. Every step goes to its own resume call.
    #[test]
    fn two_runs_resumed_at_once_after_a_restart_keep_their_own_steps() {
        let call = |id: &str, agent: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"m_{id}","role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"Read","input":{{"file_path":"/vault/a.txt"}}}}]}},"parent_tool_use_id":"toolu_old_{agent}","agent_id":"{agent}"}}"#
            )
        };
        let send = |id: &str| {
            format!(
                r#"{{"type":"assistant","message":{{"id":"m_{id}","role":"assistant","content":[{{"type":"tool_use","id":"{id}","name":"SendMessage","input":{{"to":"x","message":"go","summary":"go"}}}}]}},"parent_tool_use_id":null}}"#
            )
        };
        let task = |task: &str, call: &str| {
            format!(
                r#"{{"type":"system","subtype":"task_started","task_id":"{task}","tool_use_id":"{call}","subagent_type":"general-purpose","is_backgrounded":true}}"#
            )
        };
        let lines = [
            send("toolu_a"),
            send("toolu_b"),
            task("agent_a", "toolu_a"),
            task("agent_b", "toolu_b"),
            call("r_a1", "agent_a"),
            call("r_b1", "agent_b"),
            call("r_a2", "agent_a"),
            call("r_b2", "agent_b"),
        ];
        let (events, _) = run_text(&lines.join("\n"));
        for (step, resume) in [
            ("r_a1", "toolu_a"),
            ("r_b1", "toolu_b"),
            ("r_a2", "toolu_a"),
            ("r_b2", "toolu_b"),
        ] {
            assert_eq!(parent_of(&events, step).as_deref(), Some(resume), "{step}");
        }
    }

    #[test]
    fn golden_event_streams_match_the_files_typescript_reads() {
        for name in [
            "ok-turn",
            "tool-auto-allowed",
            "permission-allow",
            "permission-deny",
            "interrupt",
            "multi-turn-rule",
            "thinking-summary",
            "thinking-redacted",
            "steer-injected",
            "steer-deferred",
            "steer-now-text",
            "steer-now-permission",
            "steer-now-subagents",
            "queued-two",
            "queued-cancel",
            "subagent-parallel",
            "subagent-background",
            "subagent-auto-background",
            "subagent-resume",
            "subagent-resume-real",
            "subagent-resume-turns",
            "subagent-resume-respawn",
            "question-answered",
            "question-skipped",
            // ADR 2026-12-02: the `init` that decides the route of Writer's tools, a recorded real
            // one with `writer` connected and one with it failed (`tool_route`)
            "writer-connected-turn",
            "writer-failed-turn",
        ] {
            let (events, _) = run(name);
            let actual = serde_json::to_string_pretty(&events).unwrap() + "\n";
            crate::agent::golden_tests::check(&golden_dir(), name, &actual);
        }
    }

    /// What the CLI does with a user message written mid-turn (real captures, 2.1.326, haiku, with
    /// `--replay-user-messages` and a `uuid` on the message): it echoes the message back
    /// (`isReplay`, same `uuid`) when it takes it. At a tool boundary that is inside the running
    /// turn (one `result`); with no boundary it is after the turn's `result`, as the start of a
    /// second turn with its own `result`.
    #[test]
    fn steer_receipt_comes_inside_the_turn_or_after_its_end() {
        const STEER: &str = "00000000-0000-4000-8000-0000000000a1";
        let positions = |name: &str| {
            let mut m = ClaudeStreamMapper::new();
            let (mut echo, mut finished) = (None, Vec::new());
            for (i, line) in fixture(name).lines().enumerate() {
                let out = m.map_line(line);
                if out.user_echo.as_deref() == Some(STEER) {
                    echo = Some(i);
                }
                if out
                    .events
                    .iter()
                    .any(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                {
                    finished.push(i);
                }
            }
            (echo.expect("the steer is echoed"), finished)
        };
        let (echo, finished) = positions("steer-injected");
        assert_eq!(finished.len(), 1, "one turn");
        assert!(echo < finished[0], "received inside the turn");
        let (echo, finished) = positions("steer-deferred");
        assert_eq!(finished.len(), 2, "the steer ran as a second turn");
        assert!(finished[0] < echo && echo < finished[1]);
    }

    /// A steer written while sub-agents run tool calls (`steer-now-subagents`, real capture, 2.1.326:
    /// three foreground sub-agents each in a 40 s Bash call, `priority:"now"` 4 s in): the CLI
    /// accepts the line at once (`command_lifecycle` `queued`) but aborts and echoes it only when
    /// those calls end, ~37 s later, past `Timing::steer_ack`. The acceptance is what the runner
    /// must treat as the receipt of delivery.
    #[test]
    fn a_steer_among_running_sub_agents_is_accepted_long_before_it_is_echoed() {
        const STEER: &str = "00000000-0000-4000-8000-0000000000a1";
        let mut m = ClaudeStreamMapper::new();
        let (mut queued, mut echo, mut finished) = (None, None, None);
        for (i, line) in fixture("steer-now-subagents").lines().enumerate() {
            let out = m.map_line(line);
            if out.command_queued.as_deref() == Some(STEER) {
                queued = Some(i);
            }
            if out.user_echo.as_deref() == Some(STEER) {
                echo = Some(i);
            }
            if out
                .events
                .iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                && finished.is_none()
            {
                finished = Some(i);
            }
        }
        let (queued, echo, finished) = (queued.unwrap(), echo.unwrap(), finished.unwrap());
        assert!(
            queued < finished && finished < echo,
            "{queued} {finished} {echo}"
        );
        // the lines between are the sub-agents' calls running on: nothing else says "taken"
        assert!(echo - queued > 10);
    }

    /// Two plain lines written during one tool call (`queued-two`, real capture): the CLI does NOT
    /// merge them. Both are echoed, one after the other, right after the tool's result and inside
    /// the running turn (one `result`), each with its own `uuid`; the model answers both in one
    /// message. This is why Writer merges queued messages itself (spec 3.13).
    #[test]
    fn two_lines_queued_at_one_boundary_are_delivered_as_two_messages() {
        let mut m = ClaudeStreamMapper::new();
        let mut echoes = Vec::new();
        let (mut tool_result, mut finished) = (None, None);
        for (i, line) in fixture("queued-two").lines().enumerate() {
            let out = m.map_line(line);
            if let Some(u) = out.user_echo {
                echoes.push((i, u));
            }
            if out
                .events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolCallFinished { .. }))
            {
                tool_result = Some(i);
            }
            if out
                .events
                .iter()
                .any(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            {
                finished = Some(i);
            }
        }
        let ids: Vec<&str> = echoes.iter().map(|(_, u)| u.as_str()).collect();
        assert_eq!(
            ids,
            [
                "00000000-0000-4000-8000-000000000010",
                "00000000-0000-4000-8000-000000000011",
                "00000000-0000-4000-8000-000000000012"
            ],
            "the first message, then each queued line as its own message"
        );
        assert_eq!(echoes[2].0, echoes[1].0 + 1, "back to back");
        assert!(tool_result.unwrap() < echoes[1].0 && echoes[2].0 < finished.unwrap());
        let (events, _) = run("queued-two");
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
                .count(),
            1
        );
    }

    /// `cancel_async_message` (`queued-cancel`, real capture): the answer says `cancelled:true`
    /// for a waiting line, `false` for one the CLI no longer holds, and the cancelled line is
    /// never echoed.
    #[test]
    fn cancelling_a_waiting_line_is_answered_and_the_line_is_never_echoed() {
        let answers: Vec<(String, bool)> = fixture("queued-cancel")
            .lines()
            .filter_map(parse_cancel_queued_response)
            .collect();
        assert_eq!(
            answers,
            [
                ("req_cancel_1".to_string(), true),
                ("req_cancel_2".to_string(), false)
            ]
        );
        let mut m = ClaudeStreamMapper::new();
        let echoed: Vec<String> = fixture("queued-cancel")
            .lines()
            .filter_map(|l| m.map_line(l).user_echo)
            .collect();
        assert_eq!(echoed, ["00000000-0000-4000-8000-000000000010"]);
        let v: Value = serde_json::from_str(&encode_cancel_queued("r1", "u-1")).unwrap();
        assert_eq!(v["request"]["subtype"], "cancel_async_message");
        assert_eq!(v["request"]["message_uuid"], "u-1");
        assert_eq!(v["request_id"], "r1");
        assert_eq!(parse_cancel_queued_response("not json"), None);
    }

    #[test]
    fn a_queued_line_carries_a_uuid_and_no_priority() {
        let v: Value = serde_json::from_str(&encode_queued_message("go left", &[], "u-1")).unwrap();
        assert_eq!(v["uuid"], "u-1");
        assert!(v.get("priority").is_none());
        assert_eq!(v["message"]["content"], "go left");
    }

    #[test]
    fn a_steer_carries_its_uuid_and_a_plain_message_does_not() {
        let v: Value = serde_json::from_str(&encode_steer_message("go left", &[], "u-1")).unwrap();
        assert_eq!(v["uuid"], "u-1");
        assert_eq!(v["priority"], "now");
        assert_eq!(v["message"]["content"], "go left");
        let v: Value = serde_json::from_str(&encode_user_message("go left", &[])).unwrap();
        assert!(v.get("uuid").is_none());
    }

    /// Two sub-agents at once (`subagent-parallel`, built from the observed line shapes): every
    /// message a sub-agent made says whose it is, once, the main agent's say nothing, and the
    /// `task_*` lines become one status per run keyed by the launch call.
    #[test]
    fn parallel_sub_agents_are_told_apart_by_message_and_by_run() {
        use SubagentRunStatus::{Completed, Running};
        let (events, _) = run("subagent-parallel");
        let parents: Vec<(&str, &str)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SubagentMessage {
                    message_id,
                    parent_tool_call_id,
                } => Some((message_id.as_str(), parent_tool_call_id.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            parents,
            [
                ("msg_e1", "toolu_ex"),
                ("msg_w1", "toolu_wk"),
                ("msg_e2", "toolu_ex"),
                ("msg_w2", "toolu_wk"),
                ("msg_e3", "toolu_ex"),
                ("msg_w3", "toolu_wk"),
            ],
            "a streamed message is told once (message_start), not again by its assistant line"
        );
        let got = statuses(&events);
        assert_eq!(
            got.iter().map(|(c, s, _)| (*c, *s)).collect::<Vec<_>>(),
            [
                ("toolu_ex", Running),
                ("toolu_wk", Running),
                ("toolu_ex", Completed),
                ("toolu_wk", Completed),
                ("toolu_ex", Completed),
                ("toolu_wk", Completed),
            ],
            "task_updated is mapped through the task id; the foreground launch result adds the \
             report to the end once"
        );
        assert!(got[..4].iter().all(|(_, _, r)| r.is_none()));
        assert!(got[4..].iter().all(|(_, _, r)| r.is_some()), "{got:?}");
        let nested: Vec<(&str, Option<&str>)> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolCallStarted {
                    tool_call_id,
                    parent_tool_call_id,
                    ..
                } => Some((tool_call_id.as_str(), parent_tool_call_id.as_deref())),
                _ => None,
            })
            .collect();
        assert!(nested.contains(&("toolu_ex", None)) && nested.contains(&("toolu_wk", None)));
        assert!(nested.contains(&("toolu_e_grep", Some("toolu_ex"))));
        assert!(nested.contains(&("toolu_w_edit", Some("toolu_wk"))));
    }

    /// A background run's launch call returns at once and is not its end: the run is `running`
    /// after it, its calls go on, and only the completion notification ends it, with the run's own
    /// report. The launch boilerplate (agent id, output file) is never emitted.
    #[test]
    fn a_background_run_ends_by_its_notification_with_its_report_not_its_launch_result() {
        let (events, _) = run("subagent-background");
        let launch_result = events
            .iter()
            .position(|e| matches!(e, AgentEvent::ToolCallFinished { tool_call_id, .. } if tool_call_id == "toolu_agent1"))
            .unwrap();
        let AgentEvent::ToolCallFinished { output, .. } = &events[launch_result] else {
            unreachable!()
        };
        assert_eq!(output, "", "the launch text is CLI-internal");
        let after: Vec<_> = statuses(&events[launch_result..]);
        assert_eq!(
            after,
            [
                ("toolu_agent1", SubagentRunStatus::Completed, None),
                (
                    "toolu_agent1",
                    SubagentRunStatus::Completed,
                    Some("The note now says new line added.")
                ),
            ],
            "running from task_started, not ended by the launch result, done by the task's end \
             lines, the notification adding the report"
        );
        assert!(statuses(&events[..launch_result])
            .iter()
            .all(|(_, s, _)| *s == SubagentRunStatus::Running));
        let json = serde_json::to_string(&events).unwrap();
        for leak in ["Async agent", "agentId", "a1b2c3", "output_file", "/tmp/x"] {
            assert!(!json.contains(leak), "{leak} reached the UI");
        }
        assert!(
            events
                .iter()
                .any(|e| matches!(e, AgentEvent::ToolCallStarted { tool, .. } if tool == "Write")),
            "the sub-agent's calls after the launch result are mapped"
        );
    }

    /// The CLI can move a run to the background by itself (no `run_in_background` in the call):
    /// its launch result then says `async_launched`. That is not the end either, and a sub-agent's
    /// own `Bash` task (`task_type` `local_bash`) never becomes a sub-agent status.
    #[test]
    fn a_run_the_cli_moved_to_the_background_stays_running() {
        let (events, _) = run("subagent-auto-background");
        assert_eq!(
            statuses(&events),
            [
                ("toolu_agent1", SubagentRunStatus::Running, None),
                (
                    "toolu_agent1",
                    SubagentRunStatus::Completed,
                    None
                ),
                (
                    "toolu_agent1",
                    SubagentRunStatus::Completed,
                    Some("Both notes read: one, two.")
                ),
            ],
            "running through the launch result and the nested Bash task; the report follows the final update"
        );
        let launch_result = events
            .iter()
            .position(|e| matches!(e, AgentEvent::ToolCallFinished { tool_call_id, .. } if tool_call_id == "toolu_agent1"))
            .unwrap();
        let first_done = events
            .iter()
            .position(|e| matches!(e, AgentEvent::SubagentStatus { status, .. } if *status == SubagentRunStatus::Completed))
            .unwrap();
        let calls_after_launch = events[launch_result..first_done]
            .iter()
            .filter(|e| matches!(e, AgentEvent::ToolCallStarted { parent_tool_call_id: Some(p), .. } if p == "toolu_agent1"))
            .count();
        assert_eq!(
            calls_after_launch, 2,
            "the run's calls after the launch result are mapped"
        );
        assert!(!serde_json::to_string(&events).unwrap().contains("agentId"));
    }

    /// `--thinking-display summarized` (real capture, 2.1.326): the deltas carry the summary text
    /// in pieces that can end mid-word, and the final block repeats the whole text.
    #[test]
    fn thinking_summary_streams_text_and_ends_with_the_full_text() {
        let (events, _) = run("thinking-summary");
        let thinking: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Thinking {
                    phase,
                    text,
                    block_index,
                    ..
                } => Some((*phase, text.clone(), *block_index)),
                _ => None,
            })
            .collect();
        assert_eq!(thinking.first().unwrap().0, ThinkingPhase::Start);
        let streamed: String = thinking
            .iter()
            .filter(|(p, ..)| *p == ThinkingPhase::Delta)
            .map(|(_, t, _)| t.as_str())
            .collect();
        let (last_phase, final_text, _) = thinking.last().unwrap();
        assert_eq!(*last_phase, ThinkingPhase::End);
        assert!(streamed.starts_with("Checking the arithmetic: 17 times 23 breaks into"));
        assert!(!streamed.is_empty() && final_text.starts_with(&streamed[..20]));
        assert!(thinking.iter().all(|(_, _, i)| *i == 0));
    }

    /// Without `--thinking-display` (or for redacted content) every delta and the final block have
    /// empty text: only token estimates arrive, and no text event is invented.
    #[test]
    fn redacted_thinking_carries_no_text_only_token_estimates() {
        let (events, _) = run("thinking-redacted");
        let mut estimates = 0;
        for e in &events {
            if let AgentEvent::Thinking {
                phase,
                text,
                estimated_tokens,
                ..
            } = e
            {
                assert!(text.is_empty(), "{phase:?}");
                estimates += usize::from(estimated_tokens.is_some());
            }
        }
        assert!(estimates > 0);
        assert!(types(&events).contains(&"text".to_string()));
    }

    #[test]
    fn plain_text_turn() {
        let (events, unsupported) = run("ok-turn");
        assert!(unsupported.is_empty());
        let t = types(&events);
        assert_eq!(t.first().unwrap(), "session-started");
        assert!(t.contains(&"text-delta".to_string()));
        let text_pos = t.iter().position(|x| x == "text").unwrap();
        assert!(t.iter().position(|x| x == "text-delta").unwrap() < text_pos);
        match &events[0] {
            AgentEvent::SessionStarted {
                cli_version,
                tools,
                permission_mode,
                cwd,
                ..
            } => {
                assert_eq!(cli_version.as_deref(), Some("2.1.325"));
                assert_eq!(tools, &vec!["Bash", "Edit", "Read", "Write"]);
                assert_eq!(permission_mode.as_deref(), Some("default"));
                assert_eq!(cwd, "/vault/Projects/Demo");
            }
            other => panic!("{other:?}"),
        }
        let final_text = events
            .iter()
            .find_map(|e| match e {
                AgentEvent::Text {
                    text, block_index, ..
                } => Some((text.clone(), *block_index)),
                _ => None,
            })
            .unwrap();
        assert_eq!(final_text, ("ok".to_string(), 0));
        // message usage from message_delta, turn usage and finish from result
        let tf = events.iter().find_map(|e| match e {
            AgentEvent::TurnFinished {
                reason,
                is_error,
                result,
                num_turns,
                ..
            } => Some((*reason, *is_error, result.clone(), *num_turns)),
            _ => None,
        });
        assert_eq!(
            tf,
            Some((
                TurnFinishReason::Completed,
                false,
                Some("ok".into()),
                Some(1)
            ))
        );
        let turn_usage = events.iter().find_map(|e| match e {
            AgentEvent::Usage {
                scope: UsageScope::Turn,
                context_window,
                cost_usd,
                output_tokens,
                ..
            } => Some((*context_window, *cost_usd, *output_tokens)),
            _ => None,
        });
        let (window, cost, out_tokens) = turn_usage.unwrap();
        assert_eq!(window, Some(1_000_000));
        assert!(cost.unwrap() > 0.0);
        assert_eq!(out_tokens, 4);
        assert!(types(&events).contains(&"rate-limit".to_string()));
    }

    #[test]
    fn tool_call_lifecycle_and_thinking() {
        let (events, _) = run("tool-auto-allowed");
        let start = events
            .iter()
            .position(|e| matches!(e, AgentEvent::ToolCallStarted { tool, .. } if tool == "Bash"))
            .unwrap();
        let input = events
            .iter()
            .position(|e| matches!(e, AgentEvent::ToolCallInput { input, .. } if input["command"] == "echo hi"))
            .unwrap();
        let fin = events
            .iter()
            .position(|e| matches!(e, AgentEvent::ToolCallFinished { output, outcome: ToolOutcome::Ok, .. } if output == "hi"))
            .unwrap();
        assert!(start < input && input < fin);
        // streamed input fragments rebuild the same JSON
        let fragments: String = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::ToolCallInputDelta { partial_json, .. } => Some(partial_json.as_str()),
                _ => None,
            })
            .collect();
        let parsed: Value = serde_json::from_str(&fragments).unwrap();
        assert_eq!(parsed["command"], "echo hi");
        // started exactly once even though both the stream and the assistant line carry it
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, AgentEvent::ToolCallStarted { .. }))
                .count(),
            1
        );
        // thinking: start, token estimates, end (text empty in this CLI)
        let phases: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::Thinking {
                    phase,
                    estimated_tokens,
                    ..
                } => Some((*phase, *estimated_tokens)),
                _ => None,
            })
            .collect();
        assert_eq!(phases.first().unwrap().0, ThinkingPhase::Start);
        assert_eq!(phases.last().unwrap().0, ThinkingPhase::End);
        assert!(phases
            .iter()
            .any(|(p, n)| *p == ThinkingPhase::Delta && n.is_some()));
        // the thinking block is block 0 and the text block 1 of the second message
        let text_idx = events.iter().find_map(|e| match e {
            AgentEvent::Text { block_index, .. } => Some(*block_index),
            _ => None,
        });
        assert_eq!(text_idx, Some(1));
    }

    #[test]
    fn permission_request_carries_suggestions_and_both_tools() {
        let (events, unsupported) = run("permission-allow");
        assert!(unsupported.is_empty());
        let reqs: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::PermissionRequest {
                    tool,
                    tool_call_id,
                    suggestions,
                    decision_reason,
                    input,
                    ..
                } => Some((
                    tool.clone(),
                    tool_call_id.clone(),
                    suggestions.clone(),
                    decision_reason.clone(),
                    input.clone(),
                )),
                _ => None,
            })
            .collect();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].0, "Write");
        assert_eq!(reqs[0].2[0]["type"], "setMode");
        assert_eq!(reqs[1].0, "Bash");
        assert_eq!(reqs[1].2[0]["type"], "addRules");
        assert_eq!(reqs[1].3.as_deref(), Some("This command requires approval"));
        assert_eq!(reqs[1].4["command"], "python3 -c 'print(1)'");
        // each request points at a started tool call
        for (_, id, ..) in &reqs {
            let id = id.clone().unwrap();
            assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolCallStarted { tool_call_id, .. } if *tool_call_id == id)));
        }
        // two parallel tool calls, both finished ok
        let finished = events
            .iter()
            .filter(|e| {
                matches!(
                    e,
                    AgentEvent::ToolCallFinished {
                        outcome: ToolOutcome::Ok,
                        ..
                    }
                )
            })
            .count();
        assert_eq!(finished, 2);
    }

    #[test]
    fn denied_tool_is_rejected_not_error() {
        let (events, _) = run("permission-deny");
        let outcome = events.iter().find_map(|e| match e {
            AgentEvent::ToolCallFinished {
                outcome, is_error, ..
            } => Some((*outcome, *is_error)),
            _ => None,
        });
        let (outcome, is_error) = outcome.unwrap();
        assert!(is_error);
        assert_eq!(outcome, ToolOutcome::Rejected);
    }

    #[test]
    fn interrupt_cancels_the_pending_permission_and_finishes_interrupted() {
        let (events, _) = run("interrupt");
        let t = types(&events);
        let cancelled = events
            .iter()
            .position(|e| {
                matches!(
                    e,
                    AgentEvent::PermissionResolved {
                        resolution: PermissionResolution::Cancelled,
                        ..
                    }
                )
            })
            .unwrap();
        let req = t.iter().position(|x| x == "permission-request").unwrap();
        assert!(req < cancelled);
        let fin = events.iter().find_map(|e| match e {
            AgentEvent::TurnFinished {
                reason, is_error, ..
            } => Some((*reason, *is_error)),
            _ => None,
        });
        assert_eq!(fin, Some((TurnFinishReason::Interrupted, true)));
        // an interrupt is not an error event
        assert!(!t.contains(&"error".to_string()));
    }

    #[test]
    fn two_turns_in_one_process_and_a_persisted_rule_skips_the_second_prompt() {
        let (events, _) = run("multi-turn-rule");
        let finished = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::TurnFinished { .. }))
            .count();
        assert_eq!(finished, 2);
        let prompts = events
            .iter()
            .filter(|e| matches!(e, AgentEvent::PermissionRequest { .. }))
            .count();
        assert_eq!(prompts, 1);
        // the CLI repeats `system/init` at the start of EVERY turn of a long-lived process, so
        // `session-started` is idempotent: same session id each time
        let ids: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                AgentEvent::SessionStarted { session_id, .. } => Some(session_id.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0], ids[1]);
    }

    #[test]
    fn init_carries_the_slash_commands_and_skills_the_cli_reports() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(
            r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/v","tools":[],"slash_commands":["compact","context","my-skill"],"skills":["my-skill","user-skill"]}"#,
        );
        match &out.events[..] {
            [AgentEvent::SessionStarted {
                slash_commands,
                skills,
                ..
            }] => {
                assert_eq!(slash_commands, &["compact", "context", "my-skill"]);
                assert_eq!(skills, &["my-skill", "user-skill"]);
            }
            other => panic!("unexpected {other:?}"),
        }
        // An older CLI without the key gives an empty list, not an error.
        let out = m.map_line(r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/v"}"#);
        assert!(matches!(
            &out.events[..],
            [AgentEvent::SessionStarted { skills, .. }] if skills.is_empty()
        ));
    }

    #[test]
    fn init_carries_the_mcp_servers_with_their_status() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(
            r#"{"type":"system","subtype":"init","session_id":"s","cwd":"/v","mcp_servers":[{"name":"notes","status":"connected"},{"name":"web","status":"failed"},{"name":"bare"},{"status":"x"}]}"#,
        );
        match &out.events[..] {
            [AgentEvent::SessionStarted { mcp_servers, .. }] => {
                let got: Vec<_> = mcp_servers
                    .iter()
                    .map(|s| (s.name.as_str(), s.status))
                    .collect();
                assert_eq!(
                    got,
                    [
                        ("notes", McpState::Connected),
                        ("web", McpState::Failed),
                        ("bare", McpState::Unknown)
                    ]
                );
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn cancel_after_answer_is_not_reported_twice() {
        let mut m = ClaudeStreamMapper::new();
        let req = r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"t1"}}"#;
        assert_eq!(m.map_line(req).events.len(), 1);
        assert!(m.permission_answered("r1"));
        let out = m.map_line(r#"{"type":"control_cancel_request","request_id":"r1"}"#);
        assert!(out.events.is_empty());
    }

    fn ask_request(id: &str, input: &str) -> String {
        format!(
            r#"{{"type":"control_request","request_id":"{id}","request":{{"subtype":"can_use_tool","tool_name":"AskUserQuestion","display_name":"AskUserQuestion","input":{input},"tool_use_id":"t1","requires_user_interaction":true}}}}"#
        )
    }

    const TWO_QUESTIONS: &str = r##"{"questions":[{"question":"Color?","header":"Color","options":[{"label":"Red","description":"warm"},{"label":"Blue","description":"cool","preview":"#00f"}],"multiSelect":false},{"question":"Fruit?","header":"Fruit","options":[{"label":"Apple","description":"crisp"},{"label":"Fig","description":"soft"}],"multiSelect":true}]}"##;

    #[test]
    fn ask_user_question_is_a_question_request_never_a_permission_card() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(&ask_request("r1", TWO_QUESTIONS));
        assert_eq!(out.events.len(), 1);
        let AgentEvent::QuestionRequest {
            request_id,
            tool_call_id,
            questions,
            ..
        } = &out.events[0]
        else {
            panic!("{:?}", out.events)
        };
        assert_eq!(
            (request_id.as_str(), tool_call_id.as_deref()),
            ("r1", Some("t1"))
        );
        assert_eq!(questions.len(), 2);
        assert!(!questions[0].multi_select && questions[1].multi_select);
        assert_eq!(questions[0].header, "Color");
        assert_eq!(questions[0].options[1].preview.as_deref(), Some("#00f"));
        assert_eq!(questions[0].options[0].preview, None);
    }

    #[test]
    fn a_question_answer_is_allow_with_the_input_and_answers_by_question_text() {
        let mut m = ClaudeStreamMapper::new();
        m.map_line(&ask_request("r1", TWO_QUESTIONS));
        let answers = [
            QuestionAnswer {
                question: "Color?".into(),
                answers: vec!["Blue".into()],
            },
            QuestionAnswer {
                question: "Fruit?".into(),
                answers: vec!["Apple".into(), "my own".into()],
            },
        ];
        let line = m.encode_question_answer("r1", Some(&answers)).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["response"]["request_id"], "r1");
        let r = &v["response"]["response"];
        assert_eq!(r["behavior"], "allow");
        assert_eq!(r["updatedInput"]["answers"]["Color?"], "Blue");
        assert_eq!(r["updatedInput"]["answers"]["Fruit?"], "Apple, my own");
        assert_eq!(r["updatedInput"]["questions"].as_array().unwrap().len(), 2);
        // answered once
        assert!(m.encode_question_answer("r1", None).is_none());
    }

    #[test]
    fn declining_a_question_is_a_deny_the_model_reads_as_skipped() {
        let mut m = ClaudeStreamMapper::new();
        m.map_line(&ask_request("r1", TWO_QUESTIONS));
        let v: Value =
            serde_json::from_str(&m.encode_question_answer("r1", None).unwrap()).unwrap();
        assert_eq!(v["response"]["response"]["behavior"], "deny");
        assert_eq!(
            v["response"]["response"]["message"],
            "The user skipped the questions."
        );
    }

    #[test]
    fn a_withdrawn_question_resolves_as_a_cancelled_question() {
        let mut m = ClaudeStreamMapper::new();
        m.map_line(&ask_request("r1", TWO_QUESTIONS));
        let out = m.map_line(r#"{"type":"control_cancel_request","request_id":"r1"}"#);
        assert_eq!(
            out.events,
            vec![AgentEvent::QuestionResolved {
                request_id: "r1".into(),
                tool_call_id: Some("t1".into()),
                resolution: QuestionResolution::Cancelled,
                answers: vec![],
            }]
        );
        assert!(m
            .map_line(r#"{"type":"control_cancel_request","request_id":"r1"}"#)
            .events
            .is_empty());
    }

    #[test]
    fn a_question_without_a_tool_call_id_is_the_generic_card_too() {
        let mut m = ClaudeStreamMapper::new();
        let line = ask_request("r1", TWO_QUESTIONS).replace(r#","tool_use_id":"t1""#, "");
        assert!(matches!(
            m.map_line(&line).events[0],
            AgentEvent::PermissionRequest { .. }
        ));
    }

    #[test]
    fn an_unparsable_question_falls_back_to_the_generic_permission_card() {
        for input in [
            r#"{}"#,
            r#"{"questions":[]}"#,
            r#"{"questions":[{"question":"Q?","options":[]}]}"#,
            r#"{"questions":[{"header":"h","options":[{"label":"a"}]}]}"#,
            r#"{"questions":"nope"}"#,
        ] {
            let mut m = ClaudeStreamMapper::new();
            let out = m.map_line(&ask_request("r1", input));
            assert!(
                matches!(out.events[0], AgentEvent::PermissionRequest { .. }),
                "{input}"
            );
        }
    }

    /// SYNTHETIC (the documented `system` / `api_retry` shape, not recorded): a retry is a status
    /// with its class, never an error event, and the provider's text is not kept.
    #[test]
    fn an_api_retry_is_a_retrying_status_with_a_cause_class_and_no_error() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(
            r#"{"type":"system","subtype":"api_retry","attempt":2,"max_retries":10,"retry_delay_ms":12000,"error_status":429,"error":"rate_limit","session_id":"s"}"#,
        );
        assert_eq!(
            out.events,
            vec![AgentEvent::Retrying {
                attempt: 2,
                max_attempts: Some(10),
                delay_ms: Some(12_000),
                cause: RetryCause::RateLimit,
            }]
        );
        let out = m.map_line(
            r#"{"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":500,"error_status":null,"error":"unknown"}"#,
        );
        assert!(matches!(
            out.events[0],
            AgentEvent::Retrying {
                cause: RetryCause::Network,
                ..
            }
        ));
    }

    #[test]
    fn a_signed_out_cli_is_an_auth_error_that_is_not_retryable() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(
            r#"{"type":"result","subtype":"success","is_error":true,"terminal_reason":"api_error","api_error_status":null,"duration_ms":10,"result":"Not logged in · Please run /login","usage":{}}"#,
        );
        match out.events.last() {
            Some(AgentEvent::Error {
                kind, retryable, ..
            }) => {
                assert_eq!(*kind, AgentErrorKind::Auth);
                assert!(!retryable);
            }
            other => panic!("{other:?}"),
        }
        // other failures without a status stay unknown
        let out = m.map_line(
            r#"{"type":"result","subtype":"success","is_error":true,"terminal_reason":"api_error","duration_ms":1,"result":"Overloaded","usage":{}}"#,
        );
        assert!(matches!(
            out.events.last(),
            Some(AgentEvent::Error {
                kind: AgentErrorKind::Unknown,
                ..
            })
        ));
    }

    #[test]
    fn unsupported_control_requests_are_reported_for_an_error_reply() {
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(
            r#"{"type":"control_request","request_id":"h1","request":{"subtype":"elicitation","server_name":"x"}}"#,
        );
        assert!(out.events.is_empty());
        assert_eq!(out.unsupported_control_request.as_deref(), Some("h1"));
        let reply: Value =
            serde_json::from_str(&encode_control_error("h1", "unsupported")).unwrap();
        assert_eq!(reply["response"]["subtype"], "error");
        assert_eq!(reply["response"]["request_id"], "h1");
    }

    #[test]
    fn garbage_and_unknown_lines_are_safe() {
        let mut m = ClaudeStreamMapper::new();
        assert_eq!(m.map_line("").events.len(), 0);
        let out = m.map_line("not json with a secret in it");
        match &out.events[0] {
            AgentEvent::Error {
                kind,
                message,
                retryable,
            } => {
                assert_eq!(*kind, AgentErrorKind::Protocol);
                assert!(!message.contains("secret"));
                assert!(!retryable);
            }
            other => panic!("{other:?}"),
        }
        assert!(m
            .map_line(r#"{"type":"brand_new_thing","x":1}"#)
            .events
            .is_empty());
        assert!(m.map_line(r#"{"type":"stream_event"}"#).events.is_empty());
        assert!(m
            .map_line(r#"{"type":"user","message":{"content":"plain string"}}"#)
            .events
            .is_empty());
    }

    #[test]
    fn non_streamed_assistant_messages_work_without_partial_events() {
        let mut m = ClaudeStreamMapper::new();
        let a = r#"{"type":"assistant","message":{"id":"m9","content":[{"type":"text","text":"hi"},{"type":"tool_use","id":"t9","name":"Read","input":{"file_path":"a.md"}}],"usage":{"input_tokens":1,"output_tokens":2}}}"#;
        let ev = m.map_line(a).events;
        let t = types(&ev);
        assert_eq!(t, ["usage", "text", "tool-call-started", "tool-call-input"]);
        match &ev[1] {
            AgentEvent::Text { block_index, .. } => assert_eq!(*block_index, 0),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn tool_output_is_flattened_and_capped_on_a_char_boundary() {
        let mut m = ClaudeStreamMapper::new();
        let big = "é".repeat(MAX_TOOL_OUTPUT_BYTES); // 2 bytes each
        let line = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"a","content":[{"type":"text","text":"l1"},{"type":"image"},{"type":"text","text":"l2"}]},
            {"type":"tool_result","tool_use_id":"b","content":big,"is_error":true}
        ]}})
        .to_string();
        let ev = m.map_line(&line).events;
        match (&ev[0], &ev[1]) {
            (
                AgentEvent::ToolCallFinished {
                    output: o1,
                    truncated: t1,
                    ..
                },
                AgentEvent::ToolCallFinished {
                    output: o2,
                    truncated: t2,
                    outcome,
                    ..
                },
            ) => {
                assert_eq!(o1, "l1\n[image]\nl2");
                assert!(!t1);
                assert!(*t2);
                assert!(o2.len() <= MAX_TOOL_OUTPUT_BYTES);
                assert_eq!(*outcome, ToolOutcome::Error);
            }
            other => panic!("{other:?}"),
        }
        // a repeated result for the same id is ignored
        assert!(m.map_line(&line).events.is_empty());
    }

    /// A server tool (the advisor, web search) answers inside the assistant message that called it,
    /// by a `*_tool_result` block with the call's id: the row finishes there, whether the block
    /// came streamed or in the final message, and once. The redacted advisor pair is the shape of
    /// a real Claude Code transcript; the text and error variants are the Anthropic API's.
    #[test]
    fn a_server_tool_result_in_the_assistant_message_finishes_its_call() {
        let call = json!({"type":"assistant","message":{"id":"m1","content":[
            {"type":"server_tool_use","id":"srv_1","name":"advisor","input":{}}]}})
        .to_string();
        let ok = json!({"type":"assistant","message":{"id":"m1","content":[
            {"type":"advisor_tool_result","tool_use_id":"srv_1",
             "content":{"type":"advisor_result","text":"Split the change in two."}}]}})
        .to_string();
        let mut m = ClaudeStreamMapper::new();
        let started = m.map_line(&call).events;
        assert!(
            matches!(&started[0], AgentEvent::ToolCallStarted { tool, .. } if tool == "advisor")
        );
        let done = m.map_line(&ok).events;
        match &done[..] {
            [AgentEvent::ToolCallFinished {
                tool_call_id,
                output,
                outcome,
                ..
            }] => {
                assert_eq!(tool_call_id, "srv_1");
                assert_eq!(output, "Split the change in two.");
                assert_eq!(*outcome, ToolOutcome::Ok);
            }
            other => panic!("{other:?}"),
        }
        // the same block again (final message after the streamed one) finishes nothing
        assert!(m.map_line(&ok).events.is_empty());

        // streamed: the block opens with its whole content
        let mut m = ClaudeStreamMapper::new();
        m.map_line(&call);
        let streamed =
            json!({"type":"stream_event","event":{"type":"content_block_start","index":1,
            "content_block":{"type":"advisor_tool_result","tool_use_id":"srv_1",
             "content":{"type":"advisor_result","text":"Advice."}}}})
            .to_string();
        assert!(matches!(
            &m.map_line(&streamed).events[..],
            [AgentEvent::ToolCallFinished { output, .. }] if output == "Advice."
        ));

        // the error variant, and a plain string / text-block array content
        let mut m = ClaudeStreamMapper::new();
        let err = json!({"type":"assistant","message":{"id":"m2","content":[
            {"type":"advisor_tool_result","tool_use_id":"srv_2",
             "content":{"type":"advisor_tool_result_error","error_code":"overloaded"}},
            {"type":"web_search_tool_result","tool_use_id":"srv_3","content":"found"},
            {"type":"mcp_tool_result","tool_use_id":"srv_4","content":[{"type":"text","text":"x"}]}]}})
        .to_string();
        let ev = m.map_line(&err).events;
        assert!(matches!(
            &ev[0],
            AgentEvent::ToolCallFinished { output, outcome: ToolOutcome::Error, is_error: true, .. }
                if output == "overloaded"
        ));
        assert!(matches!(&ev[1], AgentEvent::ToolCallFinished { output, .. } if output == "found"));
        assert!(matches!(&ev[2], AgentEvent::ToolCallFinished { output, .. } if output == "x"));

        // what the CLI really sends: the advice redacted, only an encrypted blob. The row
        // finishes OK, and the blob is never the row's output
        let mut m = ClaudeStreamMapper::new();
        let redacted = json!({"type":"assistant","message":{"id":"m3","content":[
            {"type":"server_tool_use","id":"srv_5","name":"advisor","input":{},"caller":{"type":"direct"}},
            {"type":"advisor_tool_result","tool_use_id":"srv_5",
             "content":{"type":"advisor_redacted_result","encrypted_content":"SECRETBLOB123"}}]}})
        .to_string();
        let ev = m.map_line(&redacted).events;
        let done = ev.iter().find_map(|e| match e {
            AgentEvent::ToolCallFinished {
                output,
                outcome,
                is_error,
                ..
            } => Some((output, outcome, is_error)),
            _ => None,
        });
        let (output, outcome, is_error) = done.expect("the row finishes");
        assert_eq!(
            (output.as_str(), *outcome, *is_error),
            ("", ToolOutcome::Ok, false)
        );
        assert!(!format!("{ev:?}").contains("SECRETBLOB123"));

        // structured web results: the sources (title and URL) are the output, never the
        // encrypted hit content or the fetched document
        let mut m = ClaudeStreamMapper::new();
        let web = json!({"type":"assistant","message":{"id":"m4","content":[
            {"type":"web_search_tool_result","tool_use_id":"srv_6","content":[
                {"type":"web_search_result","title":"A page","url":"https://a.example/x",
                 "encrypted_content":"SECRETBLOB123","page_age":"1 day"},
                {"type":"web_search_result","url":"https://b.example/"}]},
            {"type":"web_fetch_tool_result","tool_use_id":"srv_7","content":
                {"type":"web_fetch_result","url":"https://c.example/doc",
                 "content":{"type":"document","source":{"type":"text","data":"SECRETBLOB123"}}}}]}})
        .to_string();
        let ev = m.map_line(&web).events;
        assert!(matches!(
            &ev[0],
            AgentEvent::ToolCallFinished { output, outcome: ToolOutcome::Ok, .. }
                if output == "A page\nhttps://a.example/x\nhttps://b.example/"
        ));
        assert!(matches!(
            &ev[1],
            AgentEvent::ToolCallFinished { output, outcome: ToolOutcome::Ok, .. }
                if output == "https://c.example/doc"
        ));
        assert!(!format!("{ev:?}").contains("SECRETBLOB123"));
    }

    #[test]
    fn api_errors_map_to_kinds() {
        let mk = |status: Option<u64>| {
            let mut m = ClaudeStreamMapper::new();
            let mut v = json!({"type":"result","subtype":"success","is_error":true,"duration_ms":1,
                "result":"API Error","session_id":"s","terminal_reason":"completed"});
            if let Some(s) = status {
                v["api_error_status"] = json!(s);
            }
            let ev = m.map_value(&v).events;
            ev.into_iter()
                .find_map(|e| match e {
                    AgentEvent::Error {
                        kind, retryable, ..
                    } => Some((kind, retryable)),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(mk(Some(401)), (AgentErrorKind::Auth, false));
        assert_eq!(mk(Some(429)), (AgentErrorKind::RateLimit, true));
        assert_eq!(mk(Some(529)), (AgentErrorKind::Api, true));
        assert_eq!(mk(Some(400)), (AgentErrorKind::Api, false));
        assert_eq!(mk(None), (AgentErrorKind::Unknown, false));
        let mut m = ClaudeStreamMapper::new();
        let ev = m
            .map_value(&json!({"type":"result","subtype":"error_max_turns","is_error":true,"duration_ms":1}))
            .events;
        assert!(matches!(
            ev.last(),
            Some(AgentEvent::TurnFinished {
                reason: TurnFinishReason::MaxTurns,
                ..
            })
        ));
    }

    #[test]
    fn a_pdf_is_a_base64_document_block_in_attach_order_before_the_text() {
        let part = |kind, m, d: &str| FilePart {
            kind,
            media_type: m,
            data: d.into(),
        };
        let files = [
            part(FileKind::Document, "application/pdf", "JVBERg=="),
            part(FileKind::Image, "image/png", "AAAA"),
        ];
        // Golden: the API's document block (`source.type: base64`, `application/pdf`), the
        // stream-json stdin shape of an image block carrying a different `type`.
        let expected = json!({"type":"user","message":{"role":"user","content":[
            {"type":"document","source":{"type":"base64","media_type":"application/pdf","data":"JVBERg=="}},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},
            {"type":"text","text":"summarise"}
        ]}});
        let v: Value = serde_json::from_str(&encode_user_message("summarise", &files)).unwrap();
        assert_eq!(v, expected);
        // a steer carries the same blocks plus its receipt
        let s: Value =
            serde_json::from_str(&encode_steer_message("summarise", &files, "u-9")).unwrap();
        assert_eq!(s["message"], expected["message"]);
        assert_eq!(s["uuid"], "u-9");
    }

    #[test]
    fn a_message_with_images_is_a_content_array_of_image_blocks_then_the_text() {
        let part = |m, d: &str| FilePart {
            kind: FileKind::Image,
            media_type: m,
            data: d.into(),
        };
        let line = encode_user_message(
            "look",
            &[part("image/png", "AAAA"), part("image/webp", "BBBB")],
        );
        assert!(!line.contains('\n'));
        let v: Value = serde_json::from_str(&line).unwrap();
        // Golden: the exact shape the real CLI accepted (images first, then the text block).
        assert_eq!(
            v,
            json!({"type":"user","message":{"role":"user","content":[
                {"type":"image","source":{"type":"base64","media_type":"image/png","data":"AAAA"}},
                {"type":"image","source":{"type":"base64","media_type":"image/webp","data":"BBBB"}},
                {"type":"text","text":"look"}
            ]}})
        );
        let v: Value = serde_json::from_str(&encode_user_message("look", &[])).unwrap();
        assert_eq!(v["message"]["content"], "look");
    }

    #[test]
    fn encoders_produce_the_verified_shapes() {
        let v: Value = serde_json::from_str(&encode_user_message("hello", &[])).unwrap();
        assert_eq!(
            v,
            json!({"type":"user","message":{"role":"user","content":"hello"}})
        );
        let v: Value = serde_json::from_str(&encode_interrupt("i1")).unwrap();
        assert_eq!(
            v,
            json!({"type":"control_request","request_id":"i1","request":{"subtype":"interrupt"}})
        );
        let sug = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"localSettings"}),
        ];
        let perms = updated_permissions(&sug, Some(PermissionPersist::Project), None);
        let v: Value = serde_json::from_str(&encode_permission_allow(
            "r",
            &json!({"command":"ls"}),
            &perms,
        ))
        .unwrap();
        assert_eq!(v["response"]["subtype"], "success");
        assert_eq!(v["response"]["request_id"], "r");
        assert_eq!(v["response"]["response"]["behavior"], "allow");
        assert_eq!(v["response"]["response"]["updatedInput"]["command"], "ls");
        assert_eq!(
            v["response"]["response"]["updatedPermissions"][0]["destination"],
            "localSettings"
        );
        let v: Value =
            serde_json::from_str(&encode_permission_allow("r", &json!({}), &[])).unwrap();
        assert!(v["response"]["response"]
            .get("updatedPermissions")
            .is_none());
        let v: Value = serde_json::from_str(&encode_permission_deny("r", "No")).unwrap();
        assert_eq!(
            v["response"]["response"],
            json!({"behavior":"deny","message":"No"})
        );
        let v: Value = serde_json::from_str(&encode_set_permission_mode(
            "m",
            AgentPermissionMode::AcceptEdits,
        ))
        .unwrap();
        assert_eq!(
            v["request"],
            json!({"subtype":"set_permission_mode","mode":"acceptEdits"})
        );
        let v: Value = serde_json::from_str(&encode_set_model("m", Some("opus"))).unwrap();
        assert_eq!(v["request"], json!({"subtype":"set_model","model":"opus"}));
        let v: Value = serde_json::from_str(&encode_set_model("m", None)).unwrap();
        assert_eq!(v["request"], json!({"subtype":"set_model"}));
        // none of the encoders emit a newline (one JSON object per line)
        assert!(!encode_user_message("a\nb", &[]).contains('\n'));
    }

    /// The prompt is built in TypeScript (`features/agent/web/lib/context-text.ts`, which asserts these same
    /// cases); this side proves the refs of the contract deserialize and that the encoder carries
    /// each prompt to the CLI's stdin byte for byte, as one line.
    #[test]
    fn prompt_golden_cases_reach_stdin_verbatim() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../shared/agent-prompt-golden.json");
        let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap())
            .expect("agent-prompt-golden.json");
        assert!(cases.len() >= 6);
        for c in &cases {
            let refs: Vec<ContextRef> = serde_json::from_value(c["refs"].clone()).unwrap();
            let prompt = c["prompt"].as_str().unwrap();
            let name = c["name"].as_str().unwrap();
            let line = encode_user_message(prompt, &[]);
            assert!(!line.contains('\n'), "{name}: one line");
            let v: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(v["message"]["content"], prompt, "{name}");
            // the footer exists exactly when something was attached and no `/command` leads
            let footer = prompt.contains("\n\n<references>\n");
            let leading = c["text"].as_str().unwrap().trim_start().starts_with('/');
            assert!(!(footer && leading), "{name}: no footer behind a command");
            assert!(
                !(leading && prompt.contains("<open-tabs>")),
                "{name}: no open-tabs behind a command"
            );
            if refs.is_empty() && c.get("skills").is_none() && c.get("openTabs").is_none() {
                assert_eq!(prompt, c["text"].as_str().unwrap(), "{name}: unchanged");
            }
        }
        // the reference example, exactly as written to stdin
        let first = encode_user_message(cases[0]["prompt"].as_str().unwrap(), &[]);
        assert_eq!(
            first,
            r#"{"type":"user","message":{"role":"user","content":"compare @Projects/Plan.md with @Notes/Today.md and /summarize\n\n<references>\nAttached by the user, paths relative to the working directory (read them with the Read tool when relevant):\n- @Notes/Today.md (active note: the note open in Writer)\n- @Projects/Plan.md (note)\n- /summarize (skill, not expanded mid-message: invoke it with the Skill tool)\n</references>"}}"#
        );
    }

    #[test]
    fn persist_choices_rebuild_updated_permissions_from_suggestions() {
        let sug = vec![
            json!({"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"ls"}],"behavior":"allow","destination":"userSettings"}),
            json!({"type":"setMode","mode":"acceptEdits","destination":"session"}),
            json!({"type":"setMode","mode":"bypassPermissions","destination":"session"}),
        ];
        assert!(updated_permissions(&sug, None, None).is_empty());
        let project = updated_permissions(&sug, Some(PermissionPersist::Project), None);
        assert_eq!(project.len(), 1);
        assert_eq!(project[0]["destination"], "localSettings"); // forced, never userSettings
        let session = updated_permissions(&sug, Some(PermissionPersist::Session), None);
        assert_eq!(session[0]["destination"], "session");
        let edits = updated_permissions(&sug, Some(PermissionPersist::AcceptEdits), None);
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0]["mode"], "acceptEdits"); // bypassPermissions is never forwarded
    }

    #[test]
    fn ticked_rules_narrow_the_proposal_and_each_destination_is_forced() {
        let input = json!({"command":"git status && git diff"});
        let sug = bash_rules::with_proposals(ClaudeAdapter.tool_table(), "Bash", &input, vec![]);
        let ticked = vec!["git diff:*".to_string()];
        for (persist, dest) in [
            (PermissionPersist::Project, "localSettings"),
            (PermissionPersist::Session, "session"),
        ] {
            let perms = updated_permissions(&sug, Some(persist), Some(&ticked));
            assert_eq!(perms.len(), 1, "the exact rule was not ticked");
            assert_eq!(
                perms[0],
                json!({"type":"addRules","behavior":"allow","destination":dest,
                       "rules":[{"toolName":"Bash","ruleContent":"git diff:*"}]})
            );
            let v: Value =
                serde_json::from_str(&encode_permission_allow("r", &input, &perms)).unwrap();
            assert_eq!(
                v["response"]["response"]["updatedPermissions"],
                Value::Array(perms)
            );
        }
        // all ticked: the whole prefix suggestion, the marker never reaches the CLI
        let all = vec!["git status:*".to_string(), "git diff:*".to_string()];
        let perms = updated_permissions(&sug, Some(PermissionPersist::Project), Some(&all));
        assert_eq!(perms[0]["rules"].as_array().unwrap().len(), 2);
        assert!(perms[0].get("proposal").is_none());
        // the exact command
        let exact = vec!["git status && git diff".to_string()];
        let perms = updated_permissions(&sug, Some(PermissionPersist::Project), Some(&exact));
        assert_eq!(perms.len(), 1);
        assert_eq!(
            perms[0]["rules"][0]["ruleContent"],
            "git status && git diff"
        );
        // a rule the request never offered is never forwarded
        let forged = vec!["rm:*".to_string()];
        assert!(
            updated_permissions(&sug, Some(PermissionPersist::Project), Some(&forged)).is_empty()
        );
        // None keeps every rule of every addRules suggestion, markers stripped
        let none = updated_permissions(&sug, Some(PermissionPersist::Session), None);
        assert_eq!(none.len(), 2);
        assert!(none.iter().all(|p| p.get("proposal").is_none()));
    }

    #[test]
    fn bash_request_without_a_rule_suggestion_gets_writers_proposal() {
        let req = |suggestions: Value| {
            json!({"type":"control_request","request_id":"q1","request":{"subtype":"can_use_tool",
              "tool_name":"Bash","input":{"command":"aws s3 ls --profile $P | head"},
              "permission_suggestions":suggestions,"tool_use_id":"t1"}})
            .to_string()
        };
        let first = |line: String| {
            let mut m = ClaudeStreamMapper::new();
            let out = m.map_line(&line);
            match out.events.into_iter().next() {
                Some(AgentEvent::PermissionRequest { suggestions, .. }) => suggestions,
                other => panic!("{other:?}"),
            }
        };
        let proposed = first(req(json!([])));
        assert_eq!(proposed.len(), 2);
        assert_eq!(proposed[0]["proposal"], "prefix");
        assert_eq!(proposed[0]["rules"][0]["ruleContent"], "aws s3 ls:*");
        assert_eq!(proposed[1]["proposal"], "exact");
        let cli = json!([{"type":"addRules","rules":[{"toolName":"Bash","ruleContent":"aws s3 ls"}],"behavior":"allow","destination":"localSettings"}]);
        assert_eq!(first(req(cli.clone())), cli.as_array().unwrap().clone());
    }

    fn settings() -> AgentSettings {
        AgentSettings {
            binary_path: None,
            model: None,
            effort: None,
            permission_mode: AgentPermissionMode::Manual,
            allowed_tools: vec![],
            disallowed_tools: vec![],
            orchestrate: true,
            show_thinking: false,
            auto_reload: true,
            memory: AgentMemory::Default,
            tier_models: Default::default(),
        }
    }

    const UUID: &str = "5328964b-5fe4-4e06-8843-5cf92bdc9e7c";

    /// ADR 2026-12-01: the bundle of Writer's skills is the session's plugin directory, from the
    /// adapter's launch; without a bundle the flag is absent, and a launch that is not argv is
    /// refused.
    #[test]
    fn the_skill_bundle_is_the_plugin_directory_of_the_session() {
        use crate::agent::skills_wiring::SkillsAdapter;
        let s = settings();
        let bundle =
            crate::managed_skills::Bundle::at("/app data/agent-skills/writer-0badc0de", &[]);
        let launch = ClaudeAdapter.launch_bundle(&bundle);
        let argv = |skills: &[SkillsLaunch]| {
            build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: None,
                skills,
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
        };
        let with = argv(std::slice::from_ref(&launch)).unwrap();
        let at = with.iter().position(|a| a == "--plugin-dir").unwrap();
        assert_eq!(with[at + 1], "/app data/agent-skills/writer-0badc0de");
        assert_eq!(with.iter().filter(|a| *a == "--plugin-dir").count(), 1);
        // the one change over the argv without a bundle
        let mut without = argv(&[]).unwrap();
        assert!(!without.contains(&"--plugin-dir".to_string()));
        without.splice(at..at, with[at..at + 2].iter().cloned());
        assert_eq!(without, with);
        assert!(argv(&[Launch::Config("{}".into())]).is_err());
        assert!(argv(&[Launch::Argv(vec!["--plugin-dir".into(), "".into()])]).is_err());
        // the chat's user skills are a second plugin directory beside the bundle
        let user =
            crate::managed_skills::UserSkills::at("/app data/agent-skills/user-0123456789ab", &[]);
        let both = argv(&[ClaudeAdapter.launch_user_skills(&user), launch.clone()]).unwrap();
        let dirs: Vec<&String> = both
            .iter()
            .enumerate()
            .filter(|(_, a)| *a == "--plugin-dir")
            .map(|(i, _)| &both[i + 1])
            .collect();
        assert_eq!(
            dirs,
            [
                "/app data/agent-skills/user-0123456789ab",
                "/app data/agent-skills/writer-0badc0de"
            ]
        );
        assert_eq!(
            ClaudeAdapter.user_skill_name("jira-sprint"),
            "skills:jira-sprint"
        );
        assert_eq!(
            ClaudeAdapter.skill_name("writer-python"),
            "writer:writer-python"
        );
    }

    #[test]
    fn args_for_new_and_resumed_sessions() {
        let s = settings();
        let args = build_args(&ClaudeSpawn {
            session: SessionRef::New(UUID.into()),
            settings: &s,
            append_system_prompt: None,
            add_dirs: &[],
            agents: None,
            memory_dir: None,
            mcp: None,
            skills: &[],
            denied_skills: &[],
            protected: &[],
            gated: false,
        })
        .unwrap();
        assert_eq!(&args[..3], ["-p", "--input-format", "stream-json"]);
        for flag in [
            "--include-partial-messages",
            "--replay-user-messages",
            "--verbose",
            "--permission-prompt-tool",
        ] {
            assert!(args.contains(&flag.to_string()), "{flag}");
        }
        let at = |f: &str| {
            args.iter()
                .position(|a| a == f)
                .map(|i| args[i + 1].clone())
        };
        assert_eq!(at("--permission-prompt-tool").as_deref(), Some("stdio"));
        assert_eq!(at("--permission-mode").as_deref(), Some("manual"));
        assert_eq!(
            at("--setting-sources").as_deref(),
            Some("user,project,local")
        );
        assert_eq!(at("--session-id").as_deref(), Some(UUID));
        assert!(!args.contains(&"--resume".to_string()));
        let resumed = build_args(&ClaudeSpawn {
            session: SessionRef::Resume(UUID.into()),
            settings: &s,
            append_system_prompt: None,
            add_dirs: &[],
            agents: None,
            memory_dir: None,
            mcp: None,
            skills: &[],
            denied_skills: &[],
            protected: &[],
            gated: false,
        })
        .unwrap();
        assert!(resumed.contains(&"--resume".to_string()));
        assert!(!resumed.contains(&"--session-id".to_string()));
        // never the dangerous flags
        for forbidden in [
            "--dangerously-skip-permissions",
            "--bare",
            "--allow-dangerously-skip-permissions",
        ] {
            assert!(!args.contains(&forbidden.to_string()));
        }
    }

    #[test]
    fn thinking_display_is_a_spawn_flag_of_the_setting() {
        for on in [true, false] {
            let mut s = settings();
            s.show_thinking = on;
            let args = build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: None,
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap();
            let at = args.iter().position(|a| a == "--thinking-display");
            assert_eq!(at.map(|i| args[i + 1].as_str()), on.then_some("summarized"));
        }
    }

    #[test]
    fn args_include_options_and_reject_injection() {
        let mut s = settings();
        s.model = Some("sonnet".into());
        s.effort = Some(Effort::High);
        s.permission_mode = AgentPermissionMode::AcceptEdits;
        s.allowed_tools = vec!["Read".into(), "Bash(git status)".into()];
        s.disallowed_tools = vec!["WebFetch".into()];
        let dirs = vec!["/vault/Notes".to_string()];
        let args = build_args(&ClaudeSpawn {
            session: SessionRef::New(UUID.into()),
            settings: &s,
            append_system_prompt: Some("Project rules"),
            add_dirs: &dirs,
            agents: None,
            memory_dir: None,
            mcp: None,
            skills: &[],
            denied_skills: &[],
            protected: &[],
            gated: false,
        })
        .unwrap();
        let pos = |f: &str| args.iter().position(|a| a == f).unwrap();
        assert_eq!(args[pos("--model") + 1], "sonnet");
        assert_eq!(args[pos("--effort") + 1], "high");
        assert_eq!(args[pos("--permission-mode") + 1], "acceptEdits");
        assert_eq!(args[pos("--append-system-prompt") + 1], "Project rules");
        assert_eq!(
            &args[pos("--allowedTools") + 1..pos("--allowedTools") + 3],
            ["Read", "Bash(git status)"]
        );
        assert_eq!(args[pos("--disallowedTools") + 1], "WebFetch");
        assert_eq!(args[pos("--add-dir") + 1], "/vault/Notes");

        let bad = |f: &dyn Fn(&mut AgentSettings), session: SessionRef| {
            let mut s = settings();
            f(&mut s);
            build_args(&ClaudeSpawn {
                session,
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: None,
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
        };
        assert!(bad(&|_| {}, SessionRef::New("not-a-uuid".into())).is_err());
        assert!(bad(
            &|s| s.model = Some("--dangerously-skip-permissions".into()),
            SessionRef::New(UUID.into())
        )
        .is_err());
        assert!(bad(
            &|s| s.allowed_tools = vec!["--bare".into()],
            SessionRef::New(UUID.into())
        )
        .is_err());
        assert!(bad(
            &|s| s.disallowed_tools = vec!["a\nb".into()],
            SessionRef::New(UUID.into())
        )
        .is_err());
    }

    #[test]
    fn task_lines_map_to_signals_without_deciding_anything() {
        let mut m = ClaudeStreamMapper::new();
        let lines = [
            r#"{"type":"system","subtype":"task_started","task_id":"t1","tool_use_id":"toolu_1","subagent_type":"writer-worker","is_backgrounded":false}"#,
            r#"{"type":"system","subtype":"task_progress","task_id":"t1","tool_use_id":"toolu_1"}"#,
            r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"status":"running"}}"#,
            r#"{"type":"system","subtype":"task_updated","task_id":"t1","patch":{"status":"killed","end_time":1}}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"t1","tool_use_id":"toolu_1","status":"failed","summary":"CLI sentence","handback_report":{"text":" the report "}}"#,
            r#"{"type":"system","subtype":"task_notification","task_id":"t2","tool_use_id":"toolu_2","status":"completed","summary":"CLI sentence"}"#,
        ];
        let out: Vec<_> = lines.iter().map(|l| m.map_line(l)).collect();
        assert!(
            out.iter().all(|o| o.events.is_empty()),
            "no UI event from a task line"
        );
        assert_eq!(
            out[0].tasks,
            [TaskSignal::Started {
                task: "t1".into(),
                call: Some("toolu_1".into()),
                background: false
            }]
        );
        assert!(out[1].tasks.is_empty() && out[2].tasks.is_empty());
        assert_eq!(
            out[3].tasks,
            [TaskSignal::Updated {
                task: "t1".into(),
                call: Some("toolu_1".into()),
                status: SubagentRunStatus::Stopped
            }]
        );
        assert_eq!(
            out[4].tasks,
            [TaskSignal::Notified {
                task: "t1".into(),
                call: Some("toolu_1".into()),
                status: SubagentRunStatus::Failed,
                report: Some("the report".into())
            }]
        );
        assert!(
            matches!(
                &out[5].tasks[..],
                [TaskSignal::Notified { report: None, .. }]
            ),
            "the CLI's summary sentence is never a report"
        );
    }

    #[test]
    fn agents_flag_follows_the_given_json_and_the_title_call_has_none() {
        let s = settings();
        let json = r#"{"writer-explorer":{"description":"d","tools":["Read"]}}"#.to_string();
        let argv = |agents| {
            build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents,
                memory_dir: None,
                mcp: None,
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap()
        };
        let on = argv(Some(&json));
        let pos = on.iter().position(|a| a == "--agents").unwrap();
        assert_eq!(on[pos + 1], json);
        assert!(!argv(None).contains(&"--agents".to_string()));
        assert!(!build_title_args(None, "t")
            .unwrap()
            .contains(&"--agents".to_string()));
    }

    /// ADR 2026-12-15: Claude is handed Writer's server in-process, so its argv names no server and
    /// holds no key, the chat has no key for the server's route at all (only the shell's, which the
    /// CLI gets in its environment), and nothing is written to disk for it.
    #[test]
    fn the_in_process_server_adds_nothing_to_the_argv_and_has_no_key() {
        let chat = "0b6f3c1e-2a4d-4f7a-9c1e-3d5b7a9c1e2f";
        let wiring = crate::agent::mcp_wiring::wiring_for_chat(
            &crate::agent::claude_adapter::ClaudeAdapter,
            Path::new("/data/bin/writer"),
            Path::new("/Users/me/Notes"),
            Some(chat),
        )
        .unwrap();
        assert_eq!(wiring.launch, Launch::InBand);
        assert_eq!(wiring.transport(), crate::agent::mcp_wiring::IN_PROCESS);
        let keys = wiring.chat.as_ref().unwrap().keys.clone();
        assert_eq!(
            keys.agent, None,
            "no key for a route that never leaves the app"
        );
        let s = settings();
        let argv = build_args(&ClaudeSpawn {
            session: SessionRef::New(UUID.into()),
            settings: &s,
            append_system_prompt: None,
            add_dirs: &[],
            agents: None,
            memory_dir: None,
            mcp: Some(&wiring),
            skills: &[],
            denied_skills: &[],
            protected: &[],
            gated: false,
        })
        .unwrap();
        for a in &argv {
            assert!(
                !a.contains(keys.shell.as_str()),
                "a key is in an argument: {a:.40}"
            );
            assert!(
                !a.contains("WRITER_CHAT_KEY") && !a.contains("mcpServers"),
                "{a:.40}"
            );
        }
        assert!(!argv.contains(&"--mcp-config".to_string()));
    }

    /// Writer's MCP server: served in-process, so the argv carries nothing of it: no `--mcp-config`,
    /// never `--strict-mcp-config` (the user's servers stay), and no allow rule of its tools (ADR
    /// 2026-12-15, the lead's decision on review F2: the hook on its tools approves them, an argv
    /// rule would hold for any server of the name, `fixtures/k-k03d-unregistered-writer.json`).
    #[test]
    fn an_in_process_server_leaves_the_argv_alone_and_allows_none_of_its_tools() {
        let mut s = settings();
        s.allowed_tools = vec!["Bash(git status)".into()];
        let wiring = crate::agent::mcp_wiring::wiring(
            &crate::agent::claude_adapter::ClaudeAdapter,
            Path::new("/data/bin/writer"),
            Path::new("/Users/me/Notes"),
        )
        .unwrap();
        assert_eq!(wiring.launch, Launch::InBand);
        let argv = |mcp: Option<&McpWiring>| {
            build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp,
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap()
        };
        let off = argv(None);
        assert_eq!(
            off.iter()
                .filter(|a| a.starts_with("mcp__writer__"))
                .count(),
            0
        );
        let on = argv(Some(&wiring));
        assert!(
            !wiring.allowed.is_empty(),
            "the hook's read rules are there"
        );
        assert!(!on.contains(&"--mcp-config".to_string()));
        assert!(!on.contains(&"--strict-mcp-config".to_string()));
        assert_eq!(
            on.iter().filter(|a| a.starts_with("mcp__writer__")).count(),
            0,
            "{on:?}"
        );
        assert_eq!(on, off, "the argv is what it was without the server");
        // the title call never has a server
        assert!(!build_title_args(None, "t")
            .unwrap()
            .contains(&"--mcp-config".to_string()));
    }

    /// Claude is never handed Writer's server as a process: an `Argv` (`--mcp-config`), `Env` or
    /// `Config` launch is refused, so no argv allow rule of Writer's tools can come back (K3d).
    #[test]
    fn a_process_launch_of_writers_server_is_refused_for_claude() {
        let s = settings();
        let in_band = crate::agent::mcp_wiring::wiring(
            &crate::agent::claude_adapter::ClaudeAdapter,
            Path::new("/data/bin/writer"),
            Path::new("/Users/me/Notes"),
        )
        .unwrap();
        for launch in [
            Launch::Argv(vec!["--mcp-config".into(), "{}".into()]),
            Launch::Argv(Vec::new()),
            Launch::Env(Vec::new()),
            Launch::Config("{}".into()),
        ] {
            let wiring = McpWiring {
                launch: launch.clone(),
                ..in_band.clone()
            };
            let got = build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: Some(&wiring),
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            });
            assert_eq!(
                got,
                Err("this launch is not implemented for claude".to_string()),
                "{launch:?}"
            );
        }
    }

    /// The `models` of a real `initialize` answer (claude 2.1.353, six rows, nothing else of the
    /// answer kept), inside the lines a real stdout holds: an unrelated line, the answer with the
    /// account and ids Writer must never keep, and a trailing line.
    fn models_stdout(models: Value) -> String {
        [
            json!({"type":"system","subtype":"init","session_id":"secret-session"}),
            json!({"type":"control_response","response":{
                "subtype":"success","request_id":"models","response":{
                    "account":{"email":"secret@example.com"},
                    "stored_login_organization_uuid":"secret-org",
                    "pid":4242,
                    "commands":[{"name":"secret-command"}],
                    "models":models}}}),
            json!({"type":"result","subtype":"success"}),
        ]
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    }

    fn models_fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/claude-initialize-models.json")).unwrap()
    }

    #[test]
    fn the_model_list_is_read_from_a_real_initialize_answer() {
        let models = parse_models(&models_stdout(models_fixture())).unwrap();
        let ids: Vec<_> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "default",
                "opus",
                "sonnet",
                "fable",
                "haiku",
                "claude-haiku-4-5-20251001"
            ]
        );
        let default = &models[0];
        assert_eq!(default.resolves_to.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(default.label, "Default (recommended)");
        assert_eq!(
            default.description.as_deref(),
            Some("Fable 5.2 \u{b7} Org default")
        );
        assert!(default.supports_effort);
        assert_eq!(default.effort_levels, ["low", "medium", "high", "xhigh"]);
        // the account, the organisation, the pid and the commands do not cross
        let kept = format!("{models:?}");
        for marker in ["secret", "4242", "example.com"] {
            assert!(!kept.contains(marker), "a fixture marker was kept");
        }
    }

    /// The parsed rows, as the command returns them to the web: the web's tests read this file
    /// (`shared/agent-golden/claude-models.json`) instead of a copy of the fixture. Regenerate
    /// with `WRITER_UPDATE_GOLDEN=1 cargo test golden`.
    #[test]
    fn the_parsed_model_list_is_the_golden_the_web_tests_read() {
        let models = parse_models(&models_stdout(models_fixture())).unwrap();
        let json = serde_json::to_string_pretty(&models).unwrap() + "\n";
        crate::agent::golden_tests::check_file(&golden_dir(), "claude-models.json", &json);
    }

    /// The last row has no `supportsEffort` and no levels: absent means no.
    #[test]
    fn a_model_that_does_not_say_it_takes_effort_does_not() {
        let models = parse_models(&models_stdout(models_fixture())).unwrap();
        let old = models.last().unwrap();
        assert_eq!(old.id, "claude-haiku-4-5-20251001");
        assert!(!old.supports_effort && old.effort_levels.is_empty());
        assert_eq!(old.label, "Haiku 4.5");
    }

    #[test]
    fn unknown_fields_are_ignored_and_a_row_without_a_usable_value_is_left_out() {
        let rows = json!([
            {"value":"opus","futureField":{"a":1},"displayName":"Opus 5.5"},
            {"displayName":"no value"},
            {"value":"--model","displayName":"a flag"},
            {"value":"   "},
            {"value":"sonnet"},
            "not an object"
        ]);
        let models = parse_models(&models_stdout(rows)).unwrap();
        let shown: Vec<_> = models
            .iter()
            .map(|m| (m.id.as_str(), m.label.as_str()))
            .collect();
        // a row with no displayName is named by its value
        assert_eq!(shown, [("opus", "Opus 5.5"), ("sonnet", "sonnet")]);
    }

    #[test]
    fn an_answer_with_no_models_is_not_an_empty_list() {
        let line = json!({"type":"control_response","response":{
            "subtype":"success","request_id":"models","response":{"commands":[]}}})
        .to_string();
        assert_eq!(parse_models(&line), Err(ModelsFailure::NotListed));
        // an empty array, or rows with no usable value, says nothing either: a reason is shown
        assert_eq!(
            parse_models(&models_stdout(json!([]))),
            Err(ModelsFailure::NotListed)
        );
        assert_eq!(
            parse_models(&models_stdout(json!([{"displayName": "no value"}]))),
            Err(ModelsFailure::NotListed)
        );
    }

    #[test]
    fn an_error_or_no_answer_is_a_failure() {
        let error = json!({"type":"control_response","response":{
            "subtype":"error","request_id":"models","error":"secret reason"}})
        .to_string();
        assert_eq!(parse_models(&error), Err(ModelsFailure::Failed));
        assert_eq!(parse_models(""), Err(ModelsFailure::Failed));
        assert_eq!(
            parse_models("not json\n{\"type\":\"result\"}"),
            Err(ModelsFailure::Failed)
        );
        // an answer to another request is not ours
        let other = error.replace("\"models\"", "\"r9\"");
        assert_eq!(parse_models(&other), Err(ModelsFailure::Failed));
    }

    /// One `initialize`, no user message: nothing can start a turn, and no file of the user's is
    /// read or saved.
    #[test]
    fn the_model_list_asks_initialize_only_and_loads_nothing() {
        let sent: Value = serde_json::from_str(&encode_models_request()).unwrap();
        assert_eq!(
            sent,
            json!({"type":"control_request","request_id":"models","request":{"subtype":"initialize"}})
        );
        let args = build_control_args();
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert_eq!(args[at("--setting-sources") + 1], "");
        assert_eq!(args[at("--tools") + 1], "");
    }

    /// The flags that keep a one-shot call from reading or saving anything are one list, asserted
    /// once: both calls carry exactly it, in order, as a block of their argv.
    #[test]
    fn every_one_shot_call_carries_the_same_hygiene_flags() {
        let hygiene: Vec<String> = ONE_SHOT_HYGIENE.iter().map(|s| s.to_string()).collect();
        for flag in [
            "--no-session-persistence",
            "--tools",
            "--setting-sources",
            "--disable-slash-commands",
            "--strict-mcp-config",
        ] {
            assert!(hygiene.iter().any(|h| h == flag), "{flag}");
        }
        for args in [build_control_args(), build_title_args(None, "sys").unwrap()] {
            assert!(
                args.windows(hygiene.len()).any(|w| w == hygiene.as_slice()),
                "{args:?}"
            );
        }
    }

    fn hook_fixture() -> Value {
        serde_json::from_str(include_str!("fixtures/claude-hook-pretooluse.json")).unwrap()
    }

    /// The hook's `ask` reaches the user in every permission mode the app launches (probe of the
    /// real CLI, `fixtures/claude-hook-ask-modes.json`): the decision to rewrite a line whose rest
    /// needs the user is `updatedInput` plus `ask`, with no mode left out. A mode the app can start
    /// that the probe did not cover fails here.
    #[test]
    fn the_hooks_ask_was_probed_in_every_mode_the_app_launches() {
        let fx: Value =
            serde_json::from_str(include_str!("fixtures/claude-hook-ask-modes.json")).unwrap();
        let rows = fx["results"].as_array().unwrap();
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        ] {
            for hook in ["ask", "rewrite-ask"] {
                let row = rows
                    .iter()
                    .find(|r| r["mode"] == mode.as_cli_arg() && r["hook"] == hook)
                    .unwrap_or_else(|| panic!("no probe of {mode:?} with {hook}"));
                assert_eq!(row["canUseToolRequests"], 1, "{mode:?} {hook}");
            }
        }
    }

    /// The shell gate's hook (ADR 2026-12-02, decision 2), pinned against a real CLI (2.1.335):
    /// the initialize request registers one `PreToolUse` hook on the tool table's shell tool, and
    /// the CLI's `hook_callback` is read into the command's own input.
    #[test]
    fn the_shell_gate_hook_is_registered_and_its_callback_read_as_the_real_cli_sends_it() {
        let fx = hook_fixture();
        let sent: Value = serde_json::from_str(&encode_initialize(
            "init1",
            &[("Bash", SHELL_GATE_CALLBACK)],
            &[],
        ))
        .unwrap();
        assert_eq!(sent, fx["initializeRequest"]);
        let mut m = ClaudeStreamMapper::new();
        let out = m.map_line(&fx["hookCallback"].to_string());
        assert!(out.unsupported_control_request.is_none() && out.events.is_empty());
        let call = out.hook_callback.expect("a hook call");
        assert_eq!(call.callback_id, SHELL_GATE_CALLBACK);
        assert_eq!(call.tool_name, "Bash");
        assert_eq!(call.tool_input["command"], "echo gate-probe");
    }

    /// Rewrite carries the whole tool input with the new command and the note; deny the reason;
    /// ask and allow decide nothing (the shapes the real CLI honoured).
    #[test]
    fn the_hook_answer_follows_the_decision() {
        use crate::agent::shell_gate::{Decision, Redirect, Rest};
        let fx = hook_fixture();
        let input = fx["hookCallback"]["request"]["input"]["tool_input"].clone();
        let answer = |d: &Decision| -> Value {
            serde_json::from_str(&encode_hook_answer("req-1", d, &input)).unwrap()
        };
        let deny = answer(&Decision::Deny {
            reason: "Use the Writer tool instead (probe)".into(),
            redirect: Some(Redirect::RunPython),
        });
        assert_eq!(deny, fx["denyAnswer"]);
        let rewrite = answer(&Decision::Rewrite {
            command: "echo rewritten-by-hook".into(),
            note: "Ran in Writer sandbox NOTE".into(),
            rest: Rest::Allow,
        });
        let out = &rewrite["response"]["response"]["hookSpecificOutput"];
        assert_eq!(out["updatedInput"]["command"], "echo rewritten-by-hook");
        // the rest of the tool's input stays
        assert_eq!(out["updatedInput"]["description"], input["description"]);
        assert_eq!(out["additionalContext"], "Ran in Writer sandbox NOTE");
        assert!(out.get("permissionDecision").is_none());
        // the rest of the line needs the user: the same new command, and the CLI asks about it
        let asks = answer(&Decision::Rewrite {
            command: "echo rewritten-by-hook".into(),
            note: "NOTE".into(),
            rest: Rest::Ask,
        });
        let out = &asks["response"]["response"]["hookSpecificOutput"];
        assert_eq!(out["updatedInput"]["command"], "echo rewritten-by-hook");
        assert_eq!(out["permissionDecision"], "ask");
        let ask = answer(&Decision::Ask);
        // a plain ask decides nothing: each permission mode keeps its meaning
        assert_eq!(ask["response"]["response"], serde_json::json!({}));
        let allow = answer(&Decision::Allow);
        assert_eq!(allow["response"]["response"], serde_json::json!({}));
        assert_eq!(allow["response"]["request_id"], "req-1");
    }

    /// With the hook the deny patterns of the commands the gate handles itself (Python and its
    /// installers) are left out, so a rewritten command is never met by them; the others stay.
    /// Without the hook (an old CLI) every pattern stays, and shell Python is denied as before.
    #[test]
    fn the_python_deny_patterns_stay_only_when_the_hook_cannot_run() {
        let wiring = crate::agent::mcp_wiring::wiring(
            &crate::agent::claude_adapter::ClaudeAdapter,
            Path::new("/data/bin/writer"),
            Path::new("/Users/me/Notes"),
        )
        .unwrap()
        .with_shell_denied(vec![
            "python".into(),
            "python *".into(),
            "pip *".into(),
            "uv run *".into(),
            "uvx".into(),
            "curl *".into(),
        ]);
        let wired = wiring;
        let rules = |gated: bool| -> Vec<String> {
            let v = build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &settings(),
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: Some(&wired),
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated,
            })
            .unwrap();
            let at = v.iter().position(|a| a == "--disallowedTools").unwrap();
            v[at + 1..]
                .iter()
                .take_while(|a| !a.starts_with("--"))
                .cloned()
                .collect()
        };
        let off = rules(false);
        assert!(off.contains(&"Bash(python)".to_string()));
        assert!(off.contains(&"Bash(uvx)".to_string()));
        let on = rules(true);
        for gone in [
            "Bash(python)",
            "Bash(python *)",
            "Bash(pip *)",
            "Bash(uv run *)",
            "Bash(uvx)",
        ] {
            assert!(!on.contains(&gone.to_string()), "{gone}");
        }
        assert!(on.contains(&"Bash(curl *)".to_string()));
        // the keychain tools stay either way
        assert!(on.iter().any(|r| r.contains("find-generic-password")));
    }

    /// The shell commands a Writer tool replaces (`McpWiring::shell_denied`) are `--disallowedTools`
    /// rules in the CLI's `Bash(<pattern>)` syntax, after the user's own deny rules and in the same
    /// flag; without any, or without a wiring, the argv is what it was.
    #[test]
    fn the_shell_commands_a_writer_tool_replaces_are_denied_after_the_users_rules() {
        let mut s = settings();
        s.disallowed_tools = vec!["WebFetch".into()];
        let wiring = crate::agent::mcp_wiring::wiring(
            &crate::agent::claude_adapter::ClaudeAdapter,
            Path::new("/data/bin/writer"),
            Path::new("/Users/me/Notes"),
        )
        .unwrap();
        let argv = |s: &AgentSettings, mcp: Option<&McpWiring>| {
            let wired = mcp.cloned();
            build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: wired.as_ref(),
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap()
        };
        let deny_of = |v: &[String]| -> Vec<String> {
            let at = v.iter().position(|a| a == "--disallowedTools").unwrap();
            v[at + 1..]
                .iter()
                .take_while(|a| !a.starts_with("--"))
                .cloned()
                .collect()
        };
        // the keychain tools are always denied for every shell-role tool (Bash, Monitor), with
        // or without a wiring (ADR 2026-12-02, addendum 3; issue #121 S4)
        let keychain: Vec<String> = crate::agent::mcp_wiring::KEYCHAIN_CLI_DENIED
            .iter()
            .flat_map(|p| ["Bash", "Monitor"].map(|s| format!("{s}({p})")))
            .collect();
        let with_keychain = |head: &[&str]| -> Vec<String> {
            head.iter()
                .map(|s| s.to_string())
                .chain(keychain.clone())
                .collect()
        };
        // no patterns: the user's rule, then the keychain tools
        assert_eq!(
            deny_of(&argv(&s, Some(&wiring))),
            with_keychain(&["WebFetch"])
        );
        let denied = wiring.clone().with_shell_denied(vec![
            "python".into(),
            "python *".into(),
            "uv run *".into(),
        ]);
        let on = argv(&s, Some(&denied));
        // user rules first, then the shell rules, then the keychain tools
        let got = deny_of(&on);
        let mut expected_ordered = vec!["WebFetch".to_string()];
        for p in ["python", "python *", "uv run *"] {
            expected_ordered.push(format!("Bash({p})"));
            expected_ordered.push(format!("Monitor({p})"));
        }
        expected_ordered.extend(keychain.clone());
        assert_eq!(got, expected_ordered);
        assert_eq!(on.iter().filter(|a| *a == "--disallowedTools").count(), 1);
        // no user rules: the flag is only ours; no wiring: no flag when the user has none
        s.disallowed_tools = vec![];
        assert_eq!(deny_of(&argv(&s, Some(&denied)))[0], "Bash(python)");
        assert_eq!(deny_of(&argv(&s, None)), keychain);
        assert_eq!(deny_of(&argv(&s, Some(&wiring))), keychain);
        // in every permission mode: a deny rule is not a permission prompt
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        ] {
            s.permission_mode = mode;
            assert_eq!(deny_of(&argv(&s, None)), keychain, "{mode:?}");
        }
    }

    /// A server's own folders are denied to every file tool by the CLI's own rules, in every mode.
    #[test]
    fn a_servers_own_folders_are_denied_to_the_file_tools() {
        let mut s = settings();
        let kept = [PathBuf::from("/data/writer"), PathBuf::from("/data/pass/")];
        for mode in [
            AgentPermissionMode::Manual,
            AgentPermissionMode::AcceptEdits,
            AgentPermissionMode::Plan,
            AgentPermissionMode::Auto,
            AgentPermissionMode::DontAsk,
        ] {
            s.permission_mode = mode;
            let argv = build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: None,
                add_dirs: &[],
                agents: None,
                memory_dir: None,
                mcp: None,
                skills: &[],
                denied_skills: &[],
                protected: &kept,
                gated: true,
            })
            .unwrap();
            let at = argv.iter().position(|a| a == "--disallowedTools").unwrap();
            for rule in [
                "Read(//data/writer)",
                "Read(//data/writer/**)",
                "Edit(//data/writer)",
                "Edit(//data/writer/**)",
                "Read(//data/pass/**)",
                "Edit(//data/pass/**)",
            ] {
                assert!(argv[at..].iter().any(|a| a == rule), "{mode:?}: {rule}");
            }
        }
    }

    /// The memory flag: `--settings` carries `autoMemoryDirectory` only when a memory folder is
    /// given (`agent.memory` = `vault`); without one the argv is exactly what it was before, and
    /// the title call never has it.
    #[test]
    fn memory_folder_is_the_settings_flag_and_nothing_else_changes() {
        let s = settings();
        let argv = |memory_dir: Option<&Path>| {
            build_args(&ClaudeSpawn {
                session: SessionRef::New(UUID.into()),
                settings: &s,
                append_system_prompt: Some("block"),
                add_dirs: &[],
                agents: None,
                memory_dir,
                mcp: None,
                skills: &[],
                denied_skills: &[],
                protected: &[],
                gated: false,
            })
            .unwrap()
        };
        let none = argv(None);
        assert!(!none.contains(&"--settings".to_string()));
        let dir = Path::new("/vault/.writer/memory");
        let on = argv(Some(dir));
        let pos = on.iter().position(|a| a == "--settings").unwrap();
        assert_eq!(
            on[pos + 1],
            r#"{"autoMemoryDirectory":"/vault/.writer/memory"}"#
        );
        // everything else is the same, in the same order
        let mut without = on.clone();
        without.drain(pos..pos + 2);
        assert_eq!(without, none);
        let project = argv(Some(Path::new("/vault/Projects/P/.memory")));
        assert!(project[pos + 1].contains("/vault/Projects/P/.memory"));
        assert!(!build_title_args(None, "t")
            .unwrap()
            .contains(&"--settings".to_string()));
    }

    #[test]
    fn memory_settings_json_refuses_unsafe_folders() {
        assert!(memory_settings_json(Path::new("/v/.writer/memory")).is_ok());
        for bad in ["", "relative/memory", "/v/../etc", "/v/a\nb", "/v/a\0b"] {
            assert!(memory_settings_json(Path::new(bad)).is_err(), "{bad:?}");
        }
        // quotes and backslashes are escaped by the JSON encoder, never concatenated
        let json = memory_settings_json(Path::new("/v/a\"b\\c")).unwrap();
        let back: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(back["autoMemoryDirectory"], "/v/a\"b\\c");
    }

    /// ADR 2026-12-15: the in-process server's protocol, as a real `claude` 2.1.346 spoke it
    /// (`fixtures/claude-in-process-session.jsonl`, recorded by `fixtures/tools/k03_in_process.py`):
    /// every `mcp_message` the CLI sent is read as one for `writer` with its JSON-RPC message (a
    /// call's tool-use id included), and every answer the host gave is what
    /// [`encode_mcp_response`] writes for it, the notification's empty result with no `id` too.
    #[test]
    fn the_in_process_server_speaks_the_protocol_the_real_cli_spoke() {
        let mut m = ClaudeStreamMapper::new();
        let mut methods = Vec::new();
        for line in include_str!("fixtures/claude-in-process-session.jsonl").lines() {
            let rec: Value = serde_json::from_str(line).unwrap();
            let l = &rec["line"];
            if rec["from"] == "cli" {
                let out = m.map_line(&l.to_string());
                assert!(out.unsupported_control_request.is_none() && out.events.is_empty());
                let got = out.mcp_message.expect("an mcp_message");
                assert_eq!(got.server, crate::cli::mcp::SERVER_NAME);
                assert_eq!(got.request_id, l["request_id"].as_str().unwrap());
                assert_eq!(got.message, l["request"]["message"]);
                let method = got.message["method"].as_str().unwrap().to_string();
                if method == "tools/call" {
                    assert!(got.tool_use_id().is_some_and(|id| id.starts_with("toolu_")));
                } else {
                    assert_eq!(got.tool_use_id(), None);
                }
                methods.push(method);
            } else {
                let r = &l["response"];
                let reply = &r["response"]["mcp_response"];
                // a notification's answer carries no id: `None` from the handler
                let given = reply.get("id").map(|_| reply.clone());
                let ours: Value = serde_json::from_str(&encode_mcp_response(
                    r["request_id"].as_str().unwrap(),
                    given,
                ))
                .unwrap();
                assert_eq!(&ours, l);
            }
        }
        // the server's `initialize` first, then the rest: what the transport answers before the
        // control `initialize` is
        assert_eq!(
            methods,
            [
                "initialize",
                "notifications/initialized",
                "tools/list",
                "tools/call",
                "tools/call"
            ]
        );
    }

    /// The `initialize` Writer sends names `writer` in `sdkMcpServers` exactly when the chat has
    /// the in-process server, always with the hook on its tools (`mcp__writer__.*`, review F2),
    /// beside the shell gate's hook when the gate runs; neither: a plain request.
    #[test]
    fn the_initialize_names_the_server_only_when_it_is_served() {
        let shell = [("Bash", SHELL_GATE_CALLBACK)];
        let req = |hook: &[(&str, &str)], servers: &[&str]| -> Value {
            serde_json::from_str::<Value>(&encode_initialize("r0", hook, servers)).unwrap()
                ["request"]
                .clone()
        };
        assert_eq!(req(&[], &[]), json!({"subtype": "initialize"}));
        assert_eq!(
            req(&[], &["writer"]),
            json!({"subtype": "initialize", "sdkMcpServers": ["writer"],
                   "hooks": {"PreToolUse": [{"matcher": "mcp__writer__.*",
                                             "hookCallbackIds": [TOOL_GATE_CALLBACK]}]}})
        );
        let both = req(&shell, &["writer"]);
        assert_eq!(both["sdkMcpServers"], json!(["writer"]));
        assert_eq!(both["hooks"]["PreToolUse"][0]["matcher"], "Bash");
        assert_eq!(both["hooks"]["PreToolUse"][1]["matcher"], "mcp__writer__.*");
        assert!(req(&shell, &[]).get("sdkMcpServers").is_none());
        // an mcp_message for another server is still a message (the transport refuses it), and
        // one with no message is an unsupported request
        let mut m = ClaudeStreamMapper::new();
        let other = m.map_line(r#"{"type":"control_request","request_id":"x1","request":{"subtype":"mcp_message","server_name":"other","message":{"jsonrpc":"2.0","id":1,"method":"ping"}}}"#);
        assert_eq!(other.mcp_message.unwrap().server, "other");
        let bare = m.map_line(r#"{"type":"control_request","request_id":"x2","request":{"subtype":"mcp_message","server_name":"writer"}}"#);
        assert_eq!(bare.unsupported_control_request.as_deref(), Some("x2"));
    }
}
