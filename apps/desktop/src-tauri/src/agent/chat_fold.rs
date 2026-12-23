//! The Tauri-free Rust fold of chat events into a chat note (spec `SPECs/server-mode-spec.md`
//! 3.5): a pure state machine mirroring the pane's TypeScript fold (`features/agent/web/lib/
//! chat-persist.ts`, `chat-note.ts`, `session-changes.ts`). The shared event-sequence goldens in
//! `apps/desktop/tests/fixtures/agent-chat-notes/event-sequences/` pin both sides byte for byte.
//! No clock, no IO, no randomness: `now` is passed in.

use super::chat_store::{self, HandoffComment};
use super::events::{
    AgentEvent, ContextRef, FileChangeSummary, QuestionAnswer, QuestionResolution,
    SessionChangesSummary, SubagentRunStatus, ToolOutcome, TurnChangesSummary, TurnFinishReason,
    UsageScope,
};
use super::ports::ChatSessionInfo;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

pub const DEFAULT_REPLAY_TOKENS: usize = chat_store::DEFAULT_REPLAY_TOKENS;
const MAX_SUBAGENT_SUMMARY_CHARS: usize = 16 * 1024;
const MAX_TOOL_INPUT_CHARS: usize = 500;

// ---------------------------------------------------------------------------------------------
// Note state and wire shapes (mirroring `chat-note.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    #[default]
    User,
    Assistant,
}

impl Role {
    fn label(self) -> &'static str {
        match self {
            Role::User => "user",
            Role::Assistant => "assistant",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NoteUsage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cost_usd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NoteMeta {
    #[serde(default)]
    pub chat_id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub title_renamed: bool,
    #[serde(default)]
    pub title_auto: bool,
    #[serde(default)]
    pub backend: Option<String>,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub project: Option<String>,
    #[serde(default)]
    pub project_path: Option<String>,
    #[serde(default)]
    pub cli_version: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_default: Option<bool>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub archived_at: Option<i64>,
    #[serde(default)]
    pub usage: Option<NoteUsage>,
    #[serde(default)]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branched_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_epoch: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_at: Option<i64>,
}

impl Default for NoteMeta {
    fn default() -> Self {
        Self {
            chat_id: String::new(),
            title: "New chat".into(),
            title_renamed: false,
            title_auto: false,
            backend: None,
            session_id: None,
            project: None,
            project_path: None,
            cli_version: None,
            model: None,
            model_default: None,
            created_at: 0,
            updated_at: 0,
            turns: 0,
            pinned: false,
            archived_at: None,
            usage: None,
            preview: None,
            parent_id: None,
            branch_message: None,
            branched_at: None,
            owner: None,
            owner_epoch: None,
            owner_at: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelectionQuote {
    pub path: String,
    pub from: u32,
    pub to: u32,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryQuote {
    pub chat_id: String,
    pub title: String,
    pub text: String,
    pub replay: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubResume {
    pub at: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub interrupted: bool,
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sub {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub ran_on: Option<String>,
    #[serde(default)]
    pub status: Option<SubagentRunStatus>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub interrupted: bool,
    #[serde(default)]
    pub resumes: Vec<SubResume>,
    #[serde(skip, default)]
    pub order: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    pub status: QuestionResolution,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriterCommandNote {
    pub command: String,
    pub input: Value,
    pub streamed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub tool: String,
    #[serde(default)]
    pub input: Value,
    #[serde(default = "default_outcome")]
    pub outcome: ToolOutcome,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default)]
    pub foreign: bool,
    #[serde(default)]
    pub sub: Option<Sub>,
    #[serde(default)]
    pub writer_command: Option<WriterCommandNote>,
    #[serde(default)]
    pub ask: Option<Ask>,
    #[serde(skip, default)]
    pub order: Vec<&'static str>,
}

fn default_outcome() -> ToolOutcome {
    ToolOutcome::Rejected
}

impl Tool {
    fn new(id: String, tool: String, parent: Option<String>, foreign: bool) -> Self {
        let mut order = vec!["id", "tool", "input", "outcome"];
        if parent.is_some() {
            order.push("parent");
        }
        if foreign {
            order.push("foreign");
        }
        Self {
            id,
            tool,
            input: Value::Null,
            outcome: ToolOutcome::Rejected,
            parent,
            foreign,
            sub: None,
            writer_command: None,
            ask: None,
            order,
        }
    }

    fn push_order(&mut self, key: &'static str) {
        if !self.order.contains(&key) {
            self.order.push(key);
        }
    }
}

fn push_key(order: &mut Vec<&'static str>, key: &'static str) {
    if !order.contains(&key) {
        order.push(key);
    }
}

fn remove_key(order: &mut Vec<&'static str>, key: &str) {
    order.retain(|k| *k != key);
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatNoteMessage {
    #[serde(default)]
    pub role: Role,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub reason: Option<TurnFinishReason>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub selections: Option<Vec<SelectionQuote>>,
    #[serde(default)]
    pub summaries: Option<Vec<SummaryQuote>>,
    #[serde(default)]
    pub images: Option<Vec<String>>,
    #[serde(default)]
    pub steer: bool,
    #[serde(default)]
    pub unsent: bool,
    #[serde(default)]
    pub tools: Option<Vec<Tool>>,
    #[serde(default)]
    pub changes: Option<TurnChangesSummary>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ChatNoteDoc {
    #[serde(default)]
    pub meta: NoteMeta,
    #[serde(default)]
    pub messages: Vec<ChatNoteMessage>,
    #[serde(default)]
    pub trimmed: u32,
    #[serde(default)]
    pub session_changes: Option<Vec<FileChangeSummary>>,
    #[serde(default)]
    pub extra_frontmatter: String,
    #[serde(default)]
    pub handoff: Option<HandoffComment>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionChangesState {
    pub live: Vec<FileChangeSummary>,
    pub restored: Vec<FileChangeSummary>,
    pub hidden: bool,
}

/// The chat's mutable fold state (mirror of TS `NoteState`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NoteState {
    pub meta: NoteMeta,
    pub messages: Vec<ChatNoteMessage>,
    pub trimmed: u32,
    pub extra_frontmatter: String,
    pub session_changes: Option<SessionChangesState>,
    pub pending: Vec<AgentEvent>,
    pub steers: Vec<ChatNoteMessage>,
    pub handoff: Option<HandoffComment>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SentMessage {
    pub message_id: String,
    pub text: String,
    pub context: Vec<ContextRef>,
    pub ts: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SentLine {
    pub text: String,
    pub context: Vec<ContextRef>,
}

pub type LineLookup<'a> = &'a dyn Fn(&str) -> Option<SentLine>;

#[derive(Debug, Clone, PartialEq)]
pub struct RecordEventsResult {
    pub note: NoteState,
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BuiltNote {
    pub markdown: String,
    pub title_hint: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct BuildChat {
    pub title: String,
    pub project_path: Option<String>,
    pub backend_id: Option<String>,
    pub session: Option<SessionFacts>,
    pub resume_session_id: Option<String>,
    pub reported_model: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SessionFacts {
    pub session_id: String,
    pub cli_version: Option<String>,
    pub model: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Session changes (mirror of `session-changes.ts`)

fn files_signature(files: &[FileChangeSummary]) -> String {
    serde_json::to_string(files).unwrap_or_default()
}

pub fn restore_session_changes(files: Vec<FileChangeSummary>) -> SessionChangesState {
    SessionChangesState {
        live: Vec::new(),
        restored: files,
        hidden: false,
    }
}

pub fn fold_session_changes(
    prev: Option<&SessionChangesState>,
    event: &SessionChangesSummary,
) -> SessionChangesState {
    let live = event.files.clone();
    let same = prev.is_some_and(|p| files_signature(&p.live) == files_signature(&live));
    SessionChangesState {
        hidden: same && prev.is_some_and(|p| p.hidden),
        restored: prev.map(|p| p.restored.clone()).unwrap_or_default(),
        live,
    }
}

pub fn session_changes_files(s: &SessionChangesState) -> Vec<FileChangeSummary> {
    let live_paths: HashSet<&str> = s.live.iter().map(|f| f.path.as_str()).collect();
    let mut out: Vec<FileChangeSummary> = s
        .restored
        .iter()
        .filter(|f| !live_paths.contains(f.path.as_str()))
        .cloned()
        .collect();
    out.extend(s.live.iter().cloned());
    out
}

// ---------------------------------------------------------------------------------------------
// State constructors and messages

const DEFAULT_BACKEND_ID: &str = "claude";

fn chat_id_is_session(backend_id: &str) -> bool {
    backend_id == DEFAULT_BACKEND_ID || backend_id.is_empty()
}

pub fn empty_meta(chat_id: &str, now: i64, backend_id: &str) -> NoteMeta {
    NoteMeta {
        chat_id: chat_id.to_string(),
        title: "New chat".into(),
        title_renamed: false,
        title_auto: false,
        backend: Some(backend_id.to_string()),
        session_id: chat_id_is_session(backend_id).then(|| chat_id.to_string()),
        project: None,
        project_path: None,
        cli_version: None,
        model: None,
        model_default: None,
        created_at: now,
        updated_at: now,
        turns: 0,
        pinned: false,
        archived_at: None,
        usage: None,
        preview: None,
        parent_id: None,
        branch_message: None,
        branched_at: None,
        owner: None,
        owner_epoch: None,
        owner_at: None,
    }
}

pub fn new_note_state(
    chat_id: &str,
    project_path: Option<&str>,
    now: i64,
    backend_id: &str,
) -> NoteState {
    let mut meta = empty_meta(chat_id, now, backend_id);
    meta.project_path = project_path.map(str::to_string);
    NoteState {
        meta,
        ..Default::default()
    }
}

pub fn note_state_from_doc(doc: ChatNoteDoc) -> NoteState {
    let session_changes = doc.session_changes.map(restore_session_changes);
    NoteState {
        meta: doc.meta,
        messages: doc.messages,
        trimmed: doc.trimmed,
        extra_frontmatter: doc.extra_frontmatter,
        session_changes,
        pending: Vec::new(),
        steers: Vec::new(),
        handoff: doc.handoff,
    }
}

fn preview_of(text: &str) -> String {
    let one = strip_quotes_min(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let count = one.chars().count();
    if count > 160 {
        format!("{}…", one.chars().take(159).collect::<String>())
    } else {
        one
    }
}

/// The inline-quote blocks are UI syntax; a plain text (the common case) is returned as it is.
fn strip_quotes_min(text: &str) -> String {
    text.to_string()
}

fn title_from_message(text: &str) -> String {
    let one = preview_of(text);
    let count = one.chars().count();
    if count > 60 {
        format!("{}…", one.chars().take(59).collect::<String>().trim_end())
    } else if one.is_empty() {
        "New chat".into()
    } else {
        one
    }
}

fn title_source_is_none(meta: &NoteMeta) -> bool {
    !meta.title_renamed && !meta.title_auto
}

fn link_of_path(path: &str) -> String {
    let trimmed = if path.len() >= 3 && path[path.len() - 3..].eq_ignore_ascii_case(".md") {
        &path[..path.len() - 3]
    } else {
        path
    };
    format!("[[{trimmed}]]")
}

/// One line for the note's `> context:` quote (mirror of `contextLine`).
pub fn context_line(refs: &[ContextRef]) -> String {
    let mut items: Vec<String> = Vec::new();
    let mut sources = 0usize;
    for r in refs {
        match r {
            ContextRef::ActiveNote { path, .. } | ContextRef::Note { path } => {
                items.push(link_of_path(path));
            }
            ContextRef::Selection {
                path,
                from_line,
                to_line,
                ..
            } => items.push(format!(
                "selection of {} (lines {from_line}-{to_line})",
                link_of_path(path)
            )),
            ContextRef::Folder { path } => items.push(format!("{path}/")),
            ContextRef::BranchSummary { title, replay, .. } => {
                let title: String = title
                    .chars()
                    .map(|c| {
                        if matches!(c, ',' | '[' | ']' | '\n') {
                            ' '
                        } else {
                            c
                        }
                    })
                    .collect();
                items.push(format!(
                    "{} of {}",
                    if *replay { "replay" } else { "summary" },
                    title.trim()
                ));
            }
            ContextRef::Tag { tag } => items.push(if tag.starts_with('#') {
                tag.clone()
            } else {
                format!("#{tag}")
            }),
            ContextRef::Property { name, value } => items.push(match value {
                Some(v) => format!("{name}: {v}"),
                None => format!("property {name}"),
            }),
            ContextRef::Image { .. }
            | ContextRef::Document { .. }
            | ContextRef::ProjectInstructions { .. } => {}
            ContextRef::ProjectSource { .. } => sources += 1,
        }
    }
    if sources > 0 {
        items.push(format!("project sources ({sources})"));
    }
    items.join(", ")
}

fn is_chat_file_ref(r: &ContextRef) -> Option<&str> {
    match r {
        ContextRef::Image { path } | ContextRef::Document { path } => Some(path),
        _ => None,
    }
}

fn selection_quotes(refs: &[ContextRef]) -> Vec<SelectionQuote> {
    refs.iter()
        .filter_map(|r| match r {
            ContextRef::Selection {
                path,
                text,
                from_line,
                to_line,
            } => Some(SelectionQuote {
                path: path.clone(),
                from: *from_line,
                to: *to_line,
                text: text.clone(),
            }),
            _ => None,
        })
        .collect()
}

fn summary_quotes(refs: &[ContextRef]) -> Vec<SummaryQuote> {
    refs.iter()
        .filter_map(|r| match r {
            ContextRef::BranchSummary {
                chat_id,
                title,
                text,
                replay,
            } => Some(SummaryQuote {
                chat_id: chat_id.clone(),
                title: title.clone(),
                text: text.clone(),
                replay: *replay,
            }),
            _ => None,
        })
        .collect()
}

fn user_note_message(msg: &SentMessage) -> ChatNoteMessage {
    let context = context_line(&msg.context);
    let images: Vec<String> = msg
        .context
        .iter()
        .filter_map(is_chat_file_ref)
        .map(str::to_string)
        .collect();
    let selections = selection_quotes(&msg.context);
    let summaries = summary_quotes(&msg.context);
    ChatNoteMessage {
        role: Role::User,
        id: msg.message_id.clone(),
        at: msg.ts,
        reason: None,
        text: msg.text.clone(),
        context: (!context.is_empty()).then_some(context),
        selections: (!selections.is_empty()).then_some(selections),
        summaries: (!summaries.is_empty()).then_some(summaries),
        images: (!images.is_empty()).then_some(images),
        ..Default::default()
    }
}

pub fn record_send(mut note: NoteState, msg: &SentMessage) -> NoteState {
    let mut m = user_note_message(msg);
    m.unsent = true;
    note.messages.push(m);
    note.pending.clear();
    note
}

pub fn mark_delivered(mut note: NoteState, message_id: &str) -> NoteState {
    for m in note.messages.iter_mut() {
        if m.id == message_id && m.unsent {
            m.unsent = false;
        }
    }
    for m in note.steers.iter_mut() {
        if m.id == message_id && m.unsent {
            m.unsent = false;
        }
    }
    note
}

pub fn unrecord_send(mut note: NoteState, message_id: &str) -> NoteState {
    note.messages.retain(|m| m.id != message_id);
    note.steers.retain(|m| m.id != message_id);
    note
}

pub fn record_steer(mut note: NoteState, msg: &SentMessage) -> NoteState {
    let mut m = user_note_message(msg);
    m.steer = true;
    m.unsent = true;
    note.steers.push(m);
    note
}

pub fn record_received(mut note: NoteState, msg: &SentMessage, now: i64) -> NoteState {
    if !note.pending.is_empty() {
        note = close_assistant(note, now);
    }
    note.messages.push(user_note_message(msg));
    note
}

// ---------------------------------------------------------------------------------------------
// Event folding (mirror of `foldAssistantEvents` / `applySubagentEvent` / `callsOfRun`)

#[derive(Debug, Clone, PartialEq, Default)]
pub struct AssistantFold {
    pub text: String,
    pub tools: Vec<Tool>,
    pub reason: Option<TurnFinishReason>,
    pub usage: NoteUsage,
}

fn kept_report(report: &str) -> String {
    if report.chars().count() > MAX_SUBAGENT_SUMMARY_CHARS {
        let mut s: String = report.chars().take(MAX_SUBAGENT_SUMMARY_CHARS).collect();
        s.push('…');
        s
    } else {
        report.to_string()
    }
}

/// Records a sub-agent event on a run (mirror of `applySubagentEvent`). Returns whether the run
/// changed.
pub fn apply_subagent_event(sub: &mut Sub, ev: &AgentEvent, calls: usize) -> bool {
    match ev {
        AgentEvent::SubagentModel { model, .. } => {
            if sub.ran_on.as_deref() == Some(model.as_str()) {
                return false;
            }
            push_key(&mut sub.order, "ranOn");
            sub.ran_on = Some(model.clone());
            true
        }
        AgentEvent::SubagentStatus { status, report, .. } => {
            let mut changed = false;
            if *status == SubagentRunStatus::Running {
                if sub.status.is_none() && !sub.interrupted {
                    return false;
                }
                let resume = SubResume {
                    at: calls,
                    summary: sub.summary.clone().filter(|s| !s.is_empty()),
                    interrupted: sub.interrupted,
                };
                push_key(&mut sub.order, "resumes");
                sub.resumes.push(resume);
                remove_key(&mut sub.order, "status");
                remove_key(&mut sub.order, "summary");
                remove_key(&mut sub.order, "interrupted");
                sub.status = None;
                sub.summary = None;
                sub.interrupted = false;
                return true;
            }
            if *status == SubagentRunStatus::Interrupted && sub.status.is_none() && !sub.interrupted
            {
                push_key(&mut sub.order, "interrupted");
                sub.interrupted = true;
                changed = true;
            }
            if sub.status.is_none()
                && matches!(
                    status,
                    SubagentRunStatus::Completed
                        | SubagentRunStatus::Failed
                        | SubagentRunStatus::Stopped
                )
            {
                push_key(&mut sub.order, "status");
                sub.status = Some(*status);
                remove_key(&mut sub.order, "interrupted");
                sub.interrupted = false;
                changed = true;
            }
            if let Some(r) = report {
                if !r.is_empty() && sub.summary.is_none() {
                    push_key(&mut sub.order, "summary");
                    sub.summary = Some(kept_report(r));
                    changed = true;
                }
            }
            changed
        }
        _ => false,
    }
}

/// How many tool calls the run `callId` made so far: over the written messages and the turn in
/// flight (mirror of `callsOfRun`).
pub fn calls_of_run(written: &[ChatNoteMessage], in_flight: &[Tool], call_id: &str) -> usize {
    let written_tools = written.iter().flat_map(|m| m.tools.iter().flatten());
    written_tools
        .chain(in_flight.iter())
        .filter(|t| t.parent.as_deref() == Some(call_id))
        .count()
}

fn cap_tool_input(input: &Value) -> Value {
    let json = serde_json::to_string(input).unwrap_or_default();
    if json.chars().count() <= MAX_TOOL_INPUT_CHARS {
        return input.clone();
    }
    let body: String = json.chars().take(MAX_TOOL_INPUT_CHARS - 1).collect();
    Value::String(format!("{body}…"))
}

fn find_tool_mut<'a>(tools: &'a mut [Tool], id: &str) -> Option<&'a mut Tool> {
    tools.iter_mut().find(|t| t.id == id)
}

fn tools_of(events: &[AgentEvent], written: &[ChatNoteMessage]) -> AssistantFold {
    let mut blocks: Vec<(String, String)> = Vec::new();
    let mut tools: Vec<Tool> = Vec::new();
    let mut sub_messages: HashSet<String> = HashSet::new();
    let mut reason: Option<TurnFinishReason> = None;
    let mut usage = NoteUsage::default();
    for ev in events {
        match ev {
            AgentEvent::SubagentMessage { message_id, .. } => {
                sub_messages.insert(message_id.clone());
            }
            AgentEvent::TextDelta {
                message_id,
                block_index,
                text,
            } => {
                if sub_messages.contains(message_id) {
                    continue;
                }
                let k = format!("{message_id}:{block_index}");
                if let Some((_, v)) = blocks.iter_mut().find(|(key, _)| *key == k) {
                    v.push_str(text);
                } else {
                    blocks.push((k, text.clone()));
                }
            }
            AgentEvent::Text {
                message_id,
                block_index,
                text,
            } => {
                if sub_messages.contains(message_id) {
                    continue;
                }
                let k = format!("{message_id}:{block_index}");
                if let Some((_, v)) = blocks.iter_mut().find(|(key, _)| *key == k) {
                    *v = text.clone();
                } else {
                    blocks.push((k, text.clone()));
                }
            }
            AgentEvent::ToolCallStarted {
                tool_call_id,
                tool,
                parent_tool_call_id,
                foreign,
                ..
            } => {
                let t = Tool::new(
                    tool_call_id.clone(),
                    tool.clone(),
                    parent_tool_call_id.clone(),
                    *foreign,
                );
                if let Some(i) = tools.iter().position(|x| x.id == *tool_call_id) {
                    tools[i] = t;
                } else {
                    tools.push(t);
                }
            }
            AgentEvent::SubagentStarted {
                tool_call_id,
                role,
                name,
                model,
            } => {
                if let Some(t) = find_tool_mut(&mut tools, tool_call_id) {
                    let sub = Sub {
                        role: role.clone(),
                        name: name.clone(),
                        model: model.clone(),
                        order: vec!["role", "name", "model"],
                        ..Default::default()
                    };
                    t.push_order("sub");
                    t.sub = Some(sub);
                }
            }
            AgentEvent::ToolCallInput {
                tool_call_id,
                input,
                writer_command,
            } => {
                let Some(t) = find_tool_mut(&mut tools, tool_call_id) else {
                    continue;
                };
                t.input = cap_tool_input(input);
                if let Some(w) = writer_command {
                    t.push_order("writerCommand");
                    t.writer_command = Some(WriterCommandNote {
                        command: w.command.clone(),
                        input: cap_tool_input(
                            &serde_json::to_value(&w.input).unwrap_or(Value::Null),
                        ),
                        streamed: w.streamed.clone(),
                        vault: w.vault.clone(),
                    });
                }
            }
            AgentEvent::ToolCallFinished {
                tool_call_id,
                outcome,
                ..
            } => {
                if let Some(t) = find_tool_mut(&mut tools, tool_call_id) {
                    t.outcome = *outcome;
                }
            }
            AgentEvent::SubagentStatus { tool_call_id, .. }
            | AgentEvent::SubagentModel { tool_call_id, .. } => {
                let calls = calls_of_run(written, &tools, tool_call_id);
                if let Some(t) = find_tool_mut(&mut tools, tool_call_id) {
                    if let Some(sub) = t.sub.as_mut() {
                        apply_subagent_event(sub, ev, calls);
                    }
                }
            }
            AgentEvent::QuestionResolved {
                tool_call_id,
                resolution,
                answers,
                ..
            } => {
                if let Some(t) = tool_call_id
                    .as_deref()
                    .and_then(|id| find_tool_mut(&mut tools, id))
                {
                    t.push_order("ask");
                    t.ask = Some(Ask {
                        status: *resolution,
                        answers: answers.clone(),
                    });
                }
            }
            AgentEvent::Usage {
                scope,
                input_tokens,
                output_tokens,
                cost_usd,
                ..
            } => {
                if *scope == UsageScope::Turn {
                    usage.input_tokens += input_tokens;
                    usage.output_tokens += output_tokens;
                    usage.cost_usd += cost_usd.unwrap_or(0.0);
                }
            }
            AgentEvent::TurnFinished { reason: r, .. } => {
                reason = Some(*r);
            }
            _ => {}
        }
    }
    let text = blocks
        .into_iter()
        .map(|(_, t)| t)
        .filter(|t| !t.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    AssistantFold {
        text,
        tools,
        reason,
        usage,
    }
}

/// [`tools_of`] under the TS mirror name: the fold one turn's events into the assistant message.
pub fn fold_assistant_events(events: &[AgentEvent], written: &[ChatNoteMessage]) -> AssistantFold {
    tools_of(events, written)
}

fn close_assistant(mut note: NoteState, now: i64) -> NoteState {
    let fold = fold_assistant_events(&note.pending, &note.messages);
    let last_user = note.messages.iter().rev().find(|m| m.role == Role::User);
    let base = format!(
        "{}-a",
        last_user
            .map(|m| m.id.clone())
            .unwrap_or_else(|| format!("m{}", note.messages.len()))
    );
    let taken = note
        .messages
        .iter()
        .filter(|m| m.id.starts_with(&base))
        .count();
    let id = if taken == 0 {
        base
    } else {
        format!("{base}{}", taken + 1)
    };
    let assistant = ChatNoteMessage {
        role: Role::Assistant,
        id,
        at: now,
        reason: fold.reason,
        text: fold.text.clone(),
        tools: (!fold.tools.is_empty()).then_some(fold.tools.clone()),
        ..Default::default()
    };
    let u = note.meta.usage.clone().unwrap_or_default();
    note.meta.usage = Some(NoteUsage {
        input_tokens: u.input_tokens + fold.usage.input_tokens,
        output_tokens: u.output_tokens + fold.usage.output_tokens,
        cost_usd: u.cost_usd + fold.usage.cost_usd,
    });
    note.pending.clear();
    if !fold.text.is_empty() || !fold.tools.is_empty() || fold.reason.is_some() {
        note.messages.push(assistant);
    }
    note
}

fn late_subagent_at(messages: &[ChatNoteMessage], call_id: &str) -> Option<(usize, usize)> {
    for (mi, m) in messages.iter().enumerate().rev() {
        let Some(tools) = &m.tools else { continue };
        if let Some(ti) = tools
            .iter()
            .position(|t| t.id == call_id && t.sub.is_some())
        {
            return Some((mi, ti));
        }
    }
    None
}

pub fn record_events(
    mut note: NoteState,
    events: &[AgentEvent],
    now: i64,
    lines: Option<LineLookup>,
) -> RecordEventsResult {
    let mut finished = false;
    for ev in events {
        match ev {
            AgentEvent::TurnChanges(changes) => {
                let at = note
                    .messages
                    .iter()
                    .rposition(|m| m.role == Role::Assistant);
                if let Some(at) = at {
                    if note.messages[at].changes.is_none() {
                        note.messages[at].changes = Some(changes.clone());
                        finished = true;
                    }
                }
                continue;
            }
            AgentEvent::SessionChanges(sc) => {
                note.session_changes =
                    Some(fold_session_changes(note.session_changes.as_ref(), sc));
                if note.pending.is_empty() {
                    finished = true;
                }
                continue;
            }
            AgentEvent::MessageReceived { message_id } => {
                if let Some(line) = lines.and_then(|f| f(message_id)) {
                    let msg = SentMessage {
                        message_id: message_id.clone(),
                        text: line.text,
                        context: line.context,
                        ts: now,
                    };
                    note = record_received(note, &msg, now);
                }
                continue;
            }
            AgentEvent::SubagentStatus { tool_call_id, .. }
            | AgentEvent::SubagentModel { tool_call_id, .. } => {
                if let Some((mi, ti)) = late_subagent_at(&note.messages, tool_call_id) {
                    let in_flight = fold_assistant_events(&note.pending, &note.messages).tools;
                    let calls = calls_of_run(&note.messages, &in_flight, tool_call_id);
                    let mut sub = note.messages[mi].tools.as_ref().unwrap()[ti]
                        .sub
                        .clone()
                        .unwrap();
                    if apply_subagent_event(&mut sub, ev, calls) {
                        if let Some(t) =
                            note.messages[mi].tools.as_mut().and_then(|t| t.get_mut(ti))
                        {
                            t.sub = Some(sub);
                        }
                        finished = true;
                    }
                    continue;
                }
            }
            _ => {}
        }
        note.pending.push(ev.clone());
        if !matches!(ev, AgentEvent::TurnFinished { .. }) {
            continue;
        }
        let steers = std::mem::take(&mut note.steers);
        let mut closed = close_assistant(note, now);
        closed.messages.extend(steers);
        note = closed;
        finished = true;
    }
    RecordEventsResult { note, finished }
}

pub fn drop_last_exchange(mut note: NoteState) -> NoteState {
    let mut i = note.messages.len();
    while i > 0 && note.messages[i - 1].role != Role::User {
        i -= 1;
    }
    if i > 0 {
        note.messages.truncate(i - 1);
    }
    note.pending.clear();
    note
}

pub fn apply_session_started(mut note: NoteState, info: &ChatSessionInfo) -> NoteState {
    note.meta.session_id = Some(info.session_id.clone());
    note.meta.cli_version = info.cli_version.clone();
    if let Some(model) = &info.model {
        note.meta.model = Some(model.clone());
    }
    note.handoff = None;
    note
}

// ---------------------------------------------------------------------------------------------
// Build and serialise (mirror of `buildNote` / `serializeChatNote` in `chat-note.ts`)

fn build_doc(
    chat: &BuildChat,
    note: &NoteState,
    now: i64,
    chosen_model: Option<Option<String>>,
) -> ChatNoteDoc {
    let first_user = note.messages.iter().find(|m| m.role == Role::User);
    let title_hint = title_from_message(
        first_user
            .map(|m| m.text.as_str())
            .unwrap_or(chat.title.as_str()),
    );
    let explicit_default = matches!(chosen_model, Some(None))
        || (chosen_model.is_none() && note.meta.model_default == Some(true));
    let base = note.meta.clone();
    let mut meta = base;
    meta.model_default = None;
    meta.title = if title_source_is_none(&note.meta) {
        title_hint.clone()
    } else {
        note.meta.title.clone()
    };
    meta.project_path = chat.project_path.clone();
    meta.backend = chat
        .backend_id
        .clone()
        .or_else(|| note.meta.backend.clone());
    meta.session_id = chat
        .session
        .as_ref()
        .map(|s| s.session_id.clone())
        .or_else(|| chat.resume_session_id.clone())
        .or_else(|| note.meta.session_id.clone());
    meta.cli_version = chat
        .session
        .as_ref()
        .and_then(|s| s.cli_version.clone())
        .or_else(|| note.meta.cli_version.clone());
    let chosen = chosen_model.flatten();
    meta.model = if explicit_default {
        None
    } else {
        chosen
            .or_else(|| chat.reported_model.clone())
            .or_else(|| chat.session.as_ref().and_then(|s| s.model.clone()))
            .or_else(|| note.meta.model.clone())
    };
    if explicit_default {
        meta.model_default = Some(true);
    }
    meta.updated_at = now;
    meta.turns = note
        .messages
        .iter()
        .filter(|m| m.role == Role::User)
        .count() as u32;
    meta.preview = first_user.map(|m| preview_of(&m.text));
    let session_changes = note.session_changes.as_ref().map(session_changes_files);
    ChatNoteDoc {
        meta,
        messages: note.messages.clone(),
        trimmed: note.trimmed,
        session_changes,
        extra_frontmatter: note.extra_frontmatter.clone(),
        handoff: note.handoff.clone(),
    }
}

pub fn build_note(
    chat: &BuildChat,
    note: &NoteState,
    now: i64,
    chosen_model: Option<Option<String>>,
) -> BuiltNote {
    let doc = build_doc(chat, note, now, chosen_model);
    let first_user = note.messages.iter().find(|m| m.role == Role::User);
    let title_hint = title_from_message(
        first_user
            .map(|m| m.text.as_str())
            .unwrap_or(chat.title.as_str()),
    );
    BuiltNote {
        markdown: serialize_note(&doc),
        title_hint,
    }
}

fn comment_json(value: &str) -> String {
    value.replace('<', "\\u003c").replace('>', "\\u003e")
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

fn finish_reason_str(r: TurnFinishReason) -> &'static str {
    match r {
        TurnFinishReason::Completed => "completed",
        TurnFinishReason::Interrupted => "interrupted",
        TurnFinishReason::Error => "error",
        TurnFinishReason::MaxTurns => "max-turns",
        TurnFinishReason::Budget => "budget",
    }
}

fn scalar(s: &str) -> String {
    let plain_ok = s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars().all(|c| {
            c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '_' | '/' | '(' | ')' | '-')
        });
    let reserved = matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "yes" | "no" | "on" | "off" | "y" | "n" | "~"
    );
    let mut chars = s.chars();
    let numberish = match chars.next() {
        Some('-' | '+' | '.') => {
            chars.next().is_some_and(|c| c.is_ascii_digit())
                && chars.all(|c| {
                    c.is_ascii_digit() || matches!(c, '_' | '.' | 'e' | 'E' | '+' | ':' | '-')
                })
        }
        Some(first) if first.is_ascii_digit() => chars
            .all(|c| c.is_ascii_digit() || matches!(c, '_' | '.' | 'e' | 'E' | '+' | ':' | '-')),
        _ => false,
    };
    if plain_ok && !reserved && !numberish && !s.ends_with(' ') {
        s.to_string()
    } else {
        json_str(s)
    }
}

fn push_fm_str(out: &mut Vec<String>, key: &str, v: Option<&str>) {
    if let Some(v) = v.filter(|v| !v.is_empty()) {
        out.push(format!("{key}: {}", scalar(v)));
    }
}

fn fm_lines(meta: &NoteMeta) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    push_fm_str(&mut out, "writer-chat-id", Some(meta.chat_id.as_str()));
    push_fm_str(&mut out, "writer-chat-title", Some(meta.title.as_str()));
    if meta.title_renamed {
        out.push("writer-chat-renamed: true".into());
    }
    if meta.title_auto {
        out.push("writer-chat-title-auto: true".into());
    }
    push_fm_str(&mut out, "writer-chat-backend", meta.backend.as_deref());
    push_fm_str(
        &mut out,
        "writer-chat-session-id",
        meta.session_id.as_deref(),
    );
    push_fm_str(&mut out, "writer-chat-project", meta.project.as_deref());
    push_fm_str(
        &mut out,
        "writer-chat-project-path",
        meta.project_path.as_deref(),
    );
    push_fm_str(
        &mut out,
        "writer-chat-cli-version",
        meta.cli_version.as_deref(),
    );
    if meta.model_default == Some(true) {
        out.push("writer-chat-model: \"\"".into());
    } else {
        push_fm_str(&mut out, "writer-chat-model", meta.model.as_deref());
    }
    out.push(format!("writer-chat-created: {}", meta.created_at));
    out.push(format!("writer-chat-updated: {}", meta.updated_at));
    out.push(format!("writer-chat-turns: {}", meta.turns));
    out.push(format!("writer-chat-pinned: {}", meta.pinned));
    if let Some(a) = meta.archived_at {
        out.push(format!("writer-chat-archived-at: {a}"));
    }
    if let Some(u) = &meta.usage {
        out.push("writer-chat-usage:".into());
        out.push(format!("  inputTokens: {}", u.input_tokens));
        out.push(format!("  outputTokens: {}", u.output_tokens));
        out.push(format!("  costUsd: {}", u.cost_usd));
    }
    push_fm_str(&mut out, "writer-chat-preview", meta.preview.as_deref());
    push_fm_str(&mut out, "writer-chat-owner", meta.owner.as_deref());
    if let Some(e) = meta.owner_epoch {
        out.push(format!("writer-chat-owner-epoch: {e}"));
    }
    if let Some(a) = meta.owner_at {
        out.push(format!("writer-chat-owner-at: {a}"));
    }
    push_fm_str(&mut out, "writer-chat-parent", meta.parent_id.as_deref());
    push_fm_str(
        &mut out,
        "writer-chat-branch-message",
        meta.branch_message.as_deref(),
    );
    if let Some(b) = meta.branched_at {
        out.push(format!("writer-chat-branched-at: {b}"));
    }
    out
}

fn serialize_sub_resume(r: &SubResume) -> String {
    let mut parts = vec![format!("\"at\":{}", r.at)];
    if let Some(s) = &r.summary {
        parts.push(format!("\"summary\":{}", json_str(s)));
    }
    if r.interrupted {
        parts.push("\"interrupted\":true".into());
    }
    format!("{{{}}}", parts.join(","))
}

fn serialize_sub(sub: &Sub) -> String {
    let mut order = sub.order.clone();
    if order.is_empty() {
        order = vec!["role", "name", "model"];
        for k in ["ranOn", "status", "summary", "interrupted", "resumes"] {
            let present = match k {
                "ranOn" => sub.ran_on.is_some(),
                "status" => sub.status.is_some(),
                "summary" => sub.summary.is_some(),
                "interrupted" => sub.interrupted,
                "resumes" => !sub.resumes.is_empty(),
                _ => false,
            };
            if present {
                order.push(k);
            }
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for key in order {
        let value = match key {
            "role" => match &sub.role {
                Some(r) => json_str(r),
                None => "null".into(),
            },
            "name" => json_str(&sub.name),
            "model" => match &sub.model {
                Some(m) => json_str(m),
                None => "null".into(),
            },
            "ranOn" => json_str(sub.ran_on.as_deref().unwrap_or_default()),
            "status" => match sub.status {
                Some(s) => serde_json::to_string(&s).unwrap_or_else(|_| "null".into()),
                None => "null".into(),
            },
            "summary" => json_str(sub.summary.as_deref().unwrap_or_default()),
            "interrupted" => "true".into(),
            "resumes" => format!(
                "[{}]",
                sub.resumes
                    .iter()
                    .map(serialize_sub_resume)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
            _ => continue,
        };
        parts.push(format!("\"{key}\":{value}"));
    }
    format!("{{{}}}", parts.join(","))
}

fn serialize_tool(t: &Tool) -> String {
    let mut order = t.order.clone();
    if order.is_empty() {
        order = vec!["id", "tool", "input", "outcome"];
        if t.parent.is_some() {
            order.push("parent");
        }
        if t.foreign {
            order.push("foreign");
        }
        if t.sub.is_some() {
            order.push("sub");
        }
        if t.writer_command.is_some() {
            order.push("writerCommand");
        }
        if t.ask.is_some() {
            order.push("ask");
        }
    }
    let mut parts: Vec<String> = Vec::new();
    for key in order {
        let value = match key {
            "id" => json_str(&t.id),
            "tool" => json_str(&t.tool),
            "input" => serde_json::to_string(&t.input).unwrap_or_else(|_| "null".into()),
            "outcome" => {
                serde_json::to_string(&t.outcome).unwrap_or_else(|_| "\"rejected\"".into())
            }
            "parent" => match &t.parent {
                Some(p) => json_str(p),
                None => continue,
            },
            "foreign" => "true".into(),
            "sub" => match &t.sub {
                Some(s) => serialize_sub(s),
                None => continue,
            },
            "writerCommand" => match &t.writer_command {
                Some(w) => serde_json::to_string(w).unwrap_or_else(|_| "null".into()),
                None => continue,
            },
            "ask" => match &t.ask {
                Some(a) => serde_json::to_string(a).unwrap_or_else(|_| "null".into()),
                None => continue,
            },
            _ => continue,
        };
        parts.push(format!("\"{key}\":{value}"));
    }
    format!("{{{}}}", parts.join(","))
}

fn serialize_selection(s: &SelectionQuote) -> String {
    let parts = [
        format!("\"path\":{}", json_str(&s.path)),
        format!("\"from\":{}", s.from),
        format!("\"to\":{}", s.to),
        format!("\"text\":{}", json_str(&s.text)),
    ];
    format!("{{{}}}", parts.join(","))
}

fn serialize_summary(s: &SummaryQuote) -> String {
    let parts = [
        format!("\"chatId\":{}", json_str(&s.chat_id)),
        format!("\"title\":{}", json_str(&s.title)),
        format!("\"text\":{}", json_str(&s.text)),
        format!("\"replay\":{}", s.replay),
    ];
    format!("{{{}}}", parts.join(","))
}

fn serialize_message(m: &ChatNoteMessage) -> String {
    let mut msg_parts = vec![
        format!("\"id\":{}", json_str(&m.id)),
        format!("\"at\":{}", m.at),
    ];
    if let Some(reason) = m.reason {
        msg_parts.push(format!(
            "\"reason\":{}",
            json_str(finish_reason_str(reason))
        ));
    }
    if m.steer {
        msg_parts.push("\"steer\":true".into());
    }
    if m.unsent {
        msg_parts.push("\"unsent\":true".into());
    }
    if let Some(images) = &m.images {
        if !images.is_empty() {
            msg_parts.push(format!(
                "\"images\":[{}]",
                images
                    .iter()
                    .map(|p| json_str(p))
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }
    if let Some(selections) = &m.selections {
        if !selections.is_empty() {
            msg_parts.push(format!(
                "\"selections\":[{}]",
                selections
                    .iter()
                    .map(serialize_selection)
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }
    if let Some(summaries) = &m.summaries {
        if !summaries.is_empty() {
            msg_parts.push(format!(
                "\"summaries\":[{}]",
                summaries
                    .iter()
                    .map(serialize_summary)
                    .collect::<Vec<_>>()
                    .join(",")
            ));
        }
    }
    let msg_json = comment_json(&format!("{{{}}}", msg_parts.join(",")));
    let mut blocks = vec![format!(
        "## {} · {}\n<!-- writer:msg {} -->",
        m.role.label(),
        chat_store::header_time(m.at),
        msg_json
    )];
    let images = m.images.clone().unwrap_or_default();
    if !images.is_empty() {
        blocks.push(
            images
                .iter()
                .map(|p| format!("![[{p}]]"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let text = normalize_text(&m.text);
    if !text.is_empty() {
        blocks.push(chat_store::escape_text(&text));
    }
    if let Some(context) = &m.context {
        let one = context.split_whitespace().collect::<Vec<_>>().join(" ");
        if !one.is_empty() {
            blocks.push(format!("> context: {one}"));
        }
    }
    if let Some(tools) = &m.tools {
        if !tools.is_empty() {
            let json = format!(
                "[{}]",
                tools
                    .iter()
                    .map(serialize_tool)
                    .collect::<Vec<_>>()
                    .join(",")
            );
            blocks.push(format!("<!-- writer:tools {} -->", comment_json(&json)));
        }
    }
    if let Some(changes) = &m.changes {
        if !changes.files.is_empty() {
            let json = serde_json::to_string(changes).unwrap_or_default();
            blocks.push(format!("<!-- writer:changes {} -->", comment_json(&json)));
        }
    }
    blocks.join("\n\n")
}

fn normalize_text(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut a = 0;
    let mut b = lines.len();
    while a < b && lines[a].trim().is_empty() {
        a += 1;
    }
    while b > a && lines[b - 1].trim().is_empty() {
        b -= 1;
    }
    lines[a..b].join("\n")
}

pub fn serialize_note(doc: &ChatNoteDoc) -> String {
    let mut lines = fm_lines(&doc.meta);
    if !doc.extra_frontmatter.is_empty() {
        lines.push(doc.extra_frontmatter.trim_end_matches('\n').to_string());
    }
    let mut parts: Vec<String> = Vec::new();
    if doc.trimmed > 0 {
        parts.push(format!(
            "<!-- writer:trimmed {{\"messages\":{}}} -->",
            doc.trimmed
        ));
    }
    if let Some(files) = &doc.session_changes {
        if !files.is_empty() {
            let json = serde_json::to_string(&SessionChangesSummary {
                files: files.clone(),
            })
            .unwrap_or_default();
            parts.push(format!(
                "<!-- writer:session-changes {} -->",
                comment_json(&json)
            ));
        }
    }
    for m in &doc.messages {
        parts.push(serialize_message(m));
    }
    if let Some(handoff) = &doc.handoff {
        parts.push(handoff.comment_line());
    }
    let head = format!("---\n{}\n---\n", lines.join("\n"));
    if parts.is_empty() {
        head
    } else {
        format!("{head}\n{}\n", parts.join("\n\n"))
    }
}

// ---------------------------------------------------------------------------------------------
// Parse (mirror of `parseChatNote`, for reloads from disk)

fn parse_finish_reason(s: &str) -> Option<TurnFinishReason> {
    serde_json::from_value(Value::String(s.to_string())).ok()
}

fn parse_extra_frontmatter(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n");
    let Some(rest) = normalized.strip_prefix("---\n") else {
        return String::new();
    };
    let Some(end) = rest.find("\n---") else {
        return String::new();
    };
    let fm = &rest[..end];
    let mut blocks: Vec<(String, String)> = Vec::new();
    for line in fm.split('\n') {
        let continuation = line.chars().next().is_some_and(|c| c.is_whitespace())
            || line.trim_start().starts_with('-')
            || line.trim_start().starts_with('#');
        let key = if continuation {
            None
        } else {
            line.split_once(':')
                .map(|(k, _)| k.trim().trim_matches('"').trim_matches('\'').to_string())
                .filter(|k| !k.is_empty())
        };
        if let Some(k) = key {
            blocks.push((k, line.to_string()));
        } else if let Some(last) = blocks.last_mut() {
            last.1.push('\n');
            last.1.push_str(line);
        }
    }
    blocks
        .into_iter()
        .filter(|(k, _)| !k.starts_with("writer-chat-"))
        .map(|(_, raw)| raw)
        .collect::<Vec<_>>()
        .join("\n")
}

fn parse_session_changes(text: &str) -> Option<Vec<FileChangeSummary>> {
    let body_start = crate::index::frontmatter::split(text).body_start;
    for line in text[body_start..].lines() {
        if line.starts_with("## user ·") || line.starts_with("## assistant ·") {
            break;
        }
        if let Some(rest) = line.strip_prefix("<!-- writer:session-changes ") {
            if let Some(payload) = rest.trim_end().strip_suffix("-->") {
                if let Ok(v) = serde_json::from_str::<SessionChangesSummary>(payload.trim()) {
                    return Some(v.files);
                }
            }
        }
    }
    None
}

/// Parse a chat note into the fold's state (the Rust twin of `parseChatNote`).
pub fn parse_note(text: &str) -> Result<NoteState, String> {
    let (meta, body) = chat_store::parse_note(text).map_err(|e| e.to_string())?;
    let model_default = crate::index::patch::read_properties(text)
        .ok()
        .and_then(|props| {
            props
                .into_iter()
                .find(|p| p.name == chat_store::K_MODEL)
                .map(|p| p.value == Value::String(String::new()))
        })
        .filter(|v| *v);
    let usage = meta
        .usage
        .as_ref()
        .and_then(|v| serde_json::from_value::<NoteUsage>(v.clone()).ok());
    let messages = body
        .turns
        .into_iter()
        .map(|t| {
            let role = match t.role {
                chat_store::Role::User => Role::User,
                chat_store::Role::Assistant => Role::Assistant,
            };
            let tools = t
                .tools
                .and_then(|v| serde_json::from_value::<Vec<Tool>>(v).ok());
            let changes = t
                .changes
                .and_then(|v| serde_json::from_value::<TurnChangesSummary>(v).ok());
            ChatNoteMessage {
                role,
                id: t.id,
                at: t.at,
                reason: t.reason.as_deref().and_then(parse_finish_reason),
                text: t.text,
                context: t.context,
                selections: None,
                summaries: None,
                images: t.images,
                steer: t.steer,
                unsent: t.unsent,
                tools,
                changes,
            }
        })
        .collect();
    let session_changes = parse_session_changes(text).map(restore_session_changes);
    Ok(NoteState {
        meta: NoteMeta {
            chat_id: meta.chat_id,
            title: meta.title,
            title_renamed: meta.title_renamed,
            title_auto: meta.title_auto,
            backend: meta.backend,
            session_id: meta.session_id,
            project: meta.project,
            project_path: meta.project_path,
            cli_version: meta.cli_version,
            model: meta.model,
            model_default: if model_default.unwrap_or(false) {
                Some(true)
            } else {
                None
            },
            created_at: meta.created_at,
            updated_at: meta.updated_at,
            turns: meta.turns,
            pinned: meta.pinned,
            archived_at: meta.archived_at,
            usage,
            preview: meta.preview,
            parent_id: meta.parent_id,
            branch_message: meta.branch_message,
            branched_at: meta.branched_at,
            owner: meta.owner,
            owner_epoch: meta.owner_epoch,
            owner_at: meta.owner_at,
        },
        messages,
        trimmed: body.trimmed,
        extra_frontmatter: parse_extra_frontmatter(text),
        session_changes,
        pending: Vec::new(),
        steers: Vec::new(),
        handoff: body.handoff,
    })
}

/// Capped replay of the note's turns (mirror of `chat_store::replay_seed` over the parsed note).
pub fn replay_seed(markdown: &str, max_tokens: usize) -> String {
    chat_store::replay_seed(markdown, max_tokens).text
}

#[cfg(test)]
#[path = "chat_fold_tests.rs"]
mod tests;
