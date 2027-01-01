//! The Tauri-free Rust fold of chat events into a chat note (spec `SPECs/server-mode-spec.md`
//! 3.5): a pure state machine mirroring the pane's TypeScript fold (`features/agent/web/lib/
//! chat-persist.ts`, `chat-note.ts`, `session-changes.ts`). The shared event-sequence goldens in
//! `apps/desktop/tests/fixtures/agent-chat-notes/event-sequences/` pin both sides byte for byte.
//! No clock, no IO, no randomness: `now` is passed in.

use super::chat_store::{self, HandoffComment, SelectionQuote, SummaryQuote};
use super::events::{
    AgentEvent, ContextRef, FileChangeSummary, QuestionAnswer, QuestionResolution,
    SessionChangesSummary, SubagentRunStatus, ToolOutcome, TurnChangesSummary, TurnFinishReason,
    UsageScope,
};
use super::ports::ChatSessionInfo;
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub const DEFAULT_REPLAY_TOKENS: usize = chat_store::DEFAULT_REPLAY_TOKENS;

/// The sub-agent report cap from `shared/agent-chat-handoff.json` (twin `subagents.ts`).
fn max_subagent_summary_chars() -> usize {
    static CAP: LazyLock<usize> = LazyLock::new(|| {
        #[derive(Deserialize)]
        struct HandoffCaps {
            #[serde(rename = "subagentSummaryChars")]
            subagent_summary_chars: usize,
        }
        let caps: HandoffCaps =
            serde_json::from_str(include_str!("../../../shared/agent-chat-handoff.json"))
                .expect("shared/agent-chat-handoff.json is valid");
        caps.subagent_summary_chars
    });
    *CAP
}

#[derive(Debug, Deserialize)]
struct WriterCommandsFile {
    commands: HashMap<String, WriterCommandEntry>,
    #[serde(rename = "toolInputChars")]
    tool_input_chars: usize,
    #[serde(rename = "writerFieldCaps")]
    writer_field_caps: Vec<usize>,
    #[serde(rename = "linkShows")]
    link_shows: Vec<String>,
    #[serde(rename = "mcpPrefixes")]
    mcp_prefixes: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct WriterCommandEntry {
    #[serde(default)]
    tool: Option<String>,
    #[serde(default)]
    params: Vec<WriterParamEntry>,
}

#[derive(Debug, Deserialize)]
struct WriterParamEntry {
    name: String,
    show: String,
}

/// One Writer command's arguments as the note's folds read them: the keys a row links.
#[derive(Debug)]
struct WriterSpec {
    links: HashSet<String>,
}

struct WriterCommands {
    by_name: HashMap<String, WriterSpec>,
    by_tool: HashMap<String, String>,
    tool_input_chars: usize,
    writer_field_caps: Vec<usize>,
    mcp_prefixes: Vec<String>,
}

impl WriterCommands {
    fn from_file(file: WriterCommandsFile) -> Self {
        let link_shows: HashSet<String> = file.link_shows.into_iter().collect();
        let mut by_name = HashMap::new();
        let mut by_tool = HashMap::new();
        for (name, entry) in file.commands {
            if let Some(tool) = entry.tool {
                by_tool.insert(tool, name.clone());
            }
            let links: HashSet<String> = entry
                .params
                .into_iter()
                .filter(|p| link_shows.contains(&p.show))
                .map(|p| p.name)
                .collect();
            by_name.insert(name, WriterSpec { links });
        }
        // a tool name must resolve to the command's spec even when that command is removed
        by_tool.retain(|_, command| by_name.contains_key(command));
        Self {
            by_name,
            by_tool,
            tool_input_chars: file.tool_input_chars,
            writer_field_caps: file.writer_field_caps,
            mcp_prefixes: file.mcp_prefixes,
        }
    }

    fn load() -> Self {
        let file: WriterCommandsFile = serde_json::from_str(include_str!(
            "../../../shared/agent-tools/writer-commands.json"
        ))
        .expect("shared/agent-tools/writer-commands.json is a valid table");
        Self::from_file(file)
    }
}

fn writer_commands() -> &'static WriterCommands {
    static TABLE: LazyLock<WriterCommands> = LazyLock::new(WriterCommands::load);
    &TABLE
}

/// `writerCommandSpec` for a command name.
fn writer_command_spec(command: &str) -> Option<&'static WriterSpec> {
    writer_commands().by_name.get(command)
}

/// `writerCommandOf`: the Writer command a call's `tool` names, `None` for any other tool or a
/// call marked another server's (`foreign`). The accepted server prefixes and tool names come
/// from `shared/agent-tools/writer-commands.json` in their shared order, so no backend tool name
/// is spelled here.
fn writer_command_of(tool: &str, foreign: bool) -> Option<&'static str> {
    if foreign {
        return None;
    }
    let table = writer_commands();
    table.mcp_prefixes.iter().find_map(|prefix| {
        let rest = tool.strip_prefix(prefix.as_str())?;
        table.by_tool.get(rest).map(String::as_str)
    })
}

/// `overChars` + `truncate` from `tool-kinds.ts`: whole when at most `max` code points (and no
/// longer than `max` UTF-16 units), else the first `max - 1` code points and `…`.
fn truncate_chars(text: &str, max: usize) -> String {
    if utf16_len(text) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > max {
        let mut out: String = chars.iter().take(max - 1).collect();
        out.push('…');
        out
    } else {
        text.to_string()
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The longest prefix of `text` of at most `max_units` UTF-16 units, kept on a character boundary.
fn take_utf16(text: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (i, c) in text.char_indices() {
        let u = c.len_utf16();
        if units + u > max_units {
            return &text[..i];
        }
        units += u;
    }
    text
}

fn json_utf16_len(value: &Value) -> usize {
    utf16_len(&js_json_plain(value))
}

/// `capWriterArgs` (chat-note.ts): a call's arguments for the note, whole when they fit, else each
/// text value capped in place (a linked value never cut), falling back to `capToolInput`.
fn cap_writer_args(input: &Value, spec: Option<&WriterSpec>) -> Value {
    let Some(rec) = input.as_object() else {
        return cap_tool_input(input);
    };
    let table = writer_commands();
    if json_utf16_len(input) <= table.tool_input_chars {
        return input.clone();
    }
    let empty = HashSet::new();
    let links = spec.map(|s| &s.links).unwrap_or(&empty);
    for max in &table.writer_field_caps {
        let mut capped = serde_json::Map::new();
        for (k, v) in rec {
            let value = match v {
                Value::String(s) if !links.contains(k) => Value::String(truncate_chars(s, *max)),
                _ => v.clone(),
            };
            capped.insert(k.clone(), value);
        }
        let value = Value::Object(capped);
        if json_utf16_len(&value) <= table.tool_input_chars {
            return value;
        }
    }
    cap_tool_input(input)
}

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

#[derive(Debug, Clone, PartialEq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct NoteUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
}

/// A usage record from a note: token counts are whole non-negative JSON numbers in the JS-safe
/// range (the TS twin's numbers), `costUsd` a finite JSON number; missing fields default to 0,
/// a wrong-typed present field rejects the whole record (`usage: null` on both sides).
impl<'de> Deserialize<'de> for NoteUsage {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        let obj = v
            .as_object()
            .ok_or_else(|| serde::de::Error::custom("usage must be an object"))?;
        let tokens = |key: &str| -> Result<u64, D::Error> {
            match obj.get(key) {
                None => Ok(0),
                Some(val) => chat_store::whole_u64(val)
                    .filter(|n| *n <= JS_MAX_SAFE_INTEGER as u64)
                    .ok_or_else(|| {
                        serde::de::Error::custom(
                            "usage token count must be a whole non-negative number",
                        )
                    }),
            }
        };
        let input_tokens = tokens("inputTokens")?;
        let output_tokens = tokens("outputTokens")?;
        let cost_usd = match obj.get("costUsd") {
            None => 0.0,
            Some(val) => val
                .as_f64()
                .filter(|f| f.is_finite())
                .ok_or_else(|| serde::de::Error::custom("usage cost must be a number"))?,
        };
        Ok(NoteUsage {
            input_tokens,
            output_tokens,
            cost_usd,
        })
    }
}

/// Validate/normalize a note's `writer-chat-usage` record through [`NoteUsage`] (the shared
/// numeric rules); `None` when a present field has the wrong type.
pub(crate) fn normalize_note_usage(v: &Value) -> Option<Value> {
    let usage = serde_json::from_value::<NoteUsage>(v.clone()).ok()?;
    // integral costs serialize as JSON integers, like the TS number -> JSON (`0`, not `0.0`)
    let cost = if usage.cost_usd.fract() == 0.0
        && usage.cost_usd >= i64::MIN as f64
        && usage.cost_usd < i64::MAX as f64
    {
        serde_json::json!(usage.cost_usd as i64)
    } else {
        serde_json::json!(usage.cost_usd)
    };
    Some(serde_json::json!({
        "inputTokens": usage.input_tokens,
        "outputTokens": usage.output_tokens,
        "costUsd": cost,
    }))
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

/// One resume of a sub-agent run (a `running` status after it ended): the call count then and
/// the report/interruption it had. `order` remembers the keys the note carried, so an explicit
/// `summary: null` or `interrupted: false` survives a round trip.
#[derive(Debug, Clone, PartialEq)]
pub struct SubResume {
    pub at: u32,
    pub summary: Option<String>,
    pub interrupted: bool,
    pub order: Vec<&'static str>,
}

impl<'de> Deserialize<'de> for SubResume {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct SubResumeVisitor;
        impl<'de> Visitor<'de> for SubResumeVisitor {
            type Value = SubResume;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a sub-agent resume")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<SubResume, A::Error> {
                let mut r = SubResume {
                    at: 0,
                    summary: None,
                    interrupted: false,
                    order: Vec::new(),
                };
                let mut has_at = false;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "at" => {
                            let v: Value = map.next_value()?;
                            r.at = chat_store::whole_u64(&v)
                                .and_then(|n| u32::try_from(n).ok())
                                .ok_or_else(|| {
                                    serde::de::Error::custom(
                                        "expected a non-negative 32-bit integer",
                                    )
                                })?;
                            has_at = true;
                            r.order.push("at");
                        }
                        "summary" => {
                            r.summary = map.next_value()?;
                            r.order.push("summary");
                        }
                        "interrupted" => {
                            r.interrupted = map.next_value()?;
                            r.order.push("interrupted");
                        }
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown key {other} in a sub-agent resume"
                            )))
                        }
                    }
                }
                if !has_at {
                    return Err(serde::de::Error::custom("a sub-agent resume needs at"));
                }
                Ok(r)
            }
        }
        d.deserialize_map(SubResumeVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Sub {
    pub role: Option<String>,
    pub name: String,
    pub model: Option<String>,
    pub ran_on: Option<String>,
    pub status: Option<SubagentRunStatus>,
    pub summary: Option<String>,
    pub interrupted: bool,
    pub resumes: Vec<SubResume>,
    pub order: Vec<&'static str>,
}

impl<'de> Deserialize<'de> for Sub {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct SubVisitor;
        impl<'de> Visitor<'de> for SubVisitor {
            type Value = Sub;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a sub-agent note")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Sub, A::Error> {
                let mut s = Sub::default();
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "role" => {
                            s.role = map.next_value()?;
                            s.order.push("role");
                        }
                        "name" => {
                            s.name = map.next_value()?;
                            s.order.push("name");
                        }
                        "model" => {
                            s.model = map.next_value()?;
                            s.order.push("model");
                        }
                        "ranOn" => {
                            s.ran_on = map.next_value()?;
                            s.order.push("ranOn");
                        }
                        "status" => {
                            s.status = map.next_value()?;
                            s.order.push("status");
                        }
                        "summary" => {
                            s.summary = map.next_value()?;
                            s.order.push("summary");
                        }
                        "interrupted" => {
                            s.interrupted = map.next_value()?;
                            s.order.push("interrupted");
                        }
                        "resumes" => {
                            s.resumes = map.next_value()?;
                            s.order.push("resumes");
                        }
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown key {other} in a sub-agent note"
                            )))
                        }
                    }
                }
                Ok(s)
            }
        }
        d.deserialize_map(SubVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Ask {
    pub status: QuestionResolution,
    pub answers: Vec<QuestionAnswer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WriterCommandNote {
    pub command: String,
    #[serde(deserialize_with = "de_js_value")]
    pub input: Value,
    pub streamed: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    pub id: String,
    pub tool: String,
    pub input: Value,
    pub outcome: ToolOutcome,
    pub parent: Option<String>,
    pub foreign: bool,
    pub sub: Option<Sub>,
    pub writer_command: Option<WriterCommandNote>,
    pub ask: Option<Ask>,
    pub order: Vec<&'static str>,
}

impl<'de> Deserialize<'de> for Tool {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct ToolVisitor;
        impl<'de> Visitor<'de> for ToolVisitor {
            type Value = Tool;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a tool note")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Tool, A::Error> {
                let mut t = Tool {
                    id: String::new(),
                    tool: String::new(),
                    input: Value::Null,
                    outcome: ToolOutcome::Rejected,
                    parent: None,
                    foreign: false,
                    sub: None,
                    writer_command: None,
                    ask: None,
                    order: Vec::new(),
                };
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "id" => {
                            t.id = map.next_value()?;
                            t.order.push("id");
                        }
                        "tool" => {
                            t.tool = map.next_value()?;
                            t.order.push("tool");
                        }
                        "input" => {
                            t.input = js_value(map.next_value()?);
                            t.order.push("input");
                        }
                        "outcome" => {
                            t.outcome = map.next_value()?;
                            t.order.push("outcome");
                        }
                        "parent" => {
                            t.parent = map.next_value()?;
                            t.order.push("parent");
                        }
                        "foreign" => {
                            t.foreign = map.next_value()?;
                            t.order.push("foreign");
                        }
                        "sub" => {
                            t.sub = map.next_value()?;
                            t.order.push("sub");
                        }
                        "writerCommand" => {
                            t.writer_command = map.next_value()?;
                            t.order.push("writerCommand");
                        }
                        "ask" => {
                            t.ask = map.next_value()?;
                            t.order.push("ask");
                        }
                        other => {
                            return Err(serde::de::Error::custom(format!(
                                "unknown key {other} in a tool note"
                            )))
                        }
                    }
                }
                Ok(t)
            }
        }
        d.deserialize_map(ToolVisitor)
    }
}

/// Keep only the entries a `Tool` deserializer accepts from a raw `writer:tools` JSON value,
/// skipping a malformed entry individually on both twins (an AST value of the kept raw entries;
/// `None` when the value is not an array). The note parser (`chat_store::parse_section`) uses the
/// same rule so the raw turn JSON and the folded state agree. The nested `writerCommand` and `ask`
/// objects are reduced to the canonical shape the TS `normalizeToolEntry` writes (dropping an
/// explicit `vault: null` and canonical key order); the rest of each entry stays verbatim.
pub(crate) fn filter_tool_entries(value: &Value) -> Option<Value> {
    let items = value.as_array()?;
    Some(Value::Array(
        items
            .iter()
            .filter_map(|item| {
                let tool: Tool = serde_json::from_value(item.clone()).ok()?;
                let mut obj = item.as_object()?.clone();
                if obj.contains_key("input") {
                    obj.insert("input".into(), serde_json::to_value(&tool.input).ok()?);
                }
                if let Some(w) = &tool.writer_command {
                    obj.insert("writerCommand".into(), serde_json::to_value(w).ok()?);
                }
                if let Some(a) = &tool.ask {
                    obj.insert("ask".into(), serde_json::to_value(a).ok()?);
                }
                Some(Value::Object(obj))
            })
            .collect(),
    ))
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
#[derive(Debug, PartialEq, Default)]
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

#[cfg(test)]
thread_local! {
    static NOTE_STATE_CLONES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn note_state_clones() -> usize {
    NOTE_STATE_CLONES.with(|c| c.get())
}

#[cfg(test)]
pub(crate) fn reset_note_state_clones() {
    NOTE_STATE_CLONES.with(|c| c.set(0));
}

impl Clone for NoteState {
    fn clone(&self) -> Self {
        #[cfg(test)]
        NOTE_STATE_CLONES.with(|c| c.set(c.get() + 1));
        Self {
            meta: self.meta.clone(),
            messages: self.messages.clone(),
            trimmed: self.trimmed,
            extra_frontmatter: self.extra_frontmatter.clone(),
            session_changes: self.session_changes.clone(),
            pending: self.pending.clone(),
            steers: self.steers.clone(),
            handoff: self.handoff.clone(),
        }
    }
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

/// The backend facts shared with the web picker (`shared/agent-backends.json`): the default
/// backend id and which backend ids use the chat id as their CLI session id.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentBackends {
    pub default_backend_id: String,
    pub session_backend_ids: Vec<String>,
    /// The backends whose blank model is the program's own default.
    pub own_default_model_ids: Vec<String>,
    /// What a person calls the built-in backend.
    pub claude_name: String,
    /// The settings of the built-in backend.
    pub claude_keys: super::backend::SettingKeys,
}

impl AgentBackends {
    /// Is the chat id also the backend's session id? An empty id is never a backend.
    pub fn chat_id_is_session(&self, backend_id: &str) -> bool {
        !backend_id.is_empty() && self.session_backend_ids.iter().any(|id| id == backend_id)
    }
}

pub(super) fn agent_backends() -> &'static AgentBackends {
    static BACKENDS: LazyLock<AgentBackends> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../shared/agent-backends.json"))
            .expect("shared/agent-backends.json is valid")
    });
    &BACKENDS
}

fn chat_id_is_session(backend_id: &str) -> bool {
    agent_backends().chat_id_is_session(backend_id)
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

/// The note whitespace set: Unicode `White_Space` plus U+FEFF, the twin of the TS
/// `NOTE_WS_*` classes (JS `\s` plus U+0085). Used wherever both folds trim or collapse
/// whitespace so U+FEFF and U+0085 behave the same on both sides.
pub(crate) fn note_ws(c: char) -> bool {
    c.is_whitespace() || c == '\u{FEFF}'
}

pub(crate) fn trim_note_ws(s: &str) -> &str {
    s.trim_matches(note_ws)
}

pub(crate) fn preview_of(text: &str) -> String {
    let one = super::title::without_quotes(text)
        .split(note_ws)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if utf16_len(&one) > 160 {
        format!("{}…", take_utf16(&one, 159))
    } else {
        one
    }
}

fn title_from_message(text: &str) -> String {
    let one = preview_of(text);
    if utf16_len(&one) > 60 {
        format!("{}…", take_utf16(&one, 59).trim_end_matches(note_ws))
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
    let trimmed =
        if path.len() >= 3 && path.as_bytes()[path.len() - 3..].eq_ignore_ascii_case(b".md") {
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
                let title = title
                    .split([',', '[', ']', '\n'])
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                items.push(format!(
                    "{} of {}",
                    if *replay { "replay" } else { "summary" },
                    trim_note_ws(&title)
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

fn selection_quotes(refs: &[ContextRef], text: &str) -> Vec<SelectionQuote> {
    // an inline quote's footer entry has no text of its own: it is in the message text
    let quotes = super::title::quote_refs(text);
    refs.iter()
        .filter_map(|r| match r {
            ContextRef::Selection {
                path,
                text,
                from_line,
                to_line,
            } => {
                let quote_ref = text.is_empty()
                    && quotes
                        .iter()
                        .any(|(p, f, t)| p == path && *f == *from_line && *t == *to_line);
                if quote_ref {
                    return None;
                }
                Some(SelectionQuote {
                    path: path.clone(),
                    from: *from_line,
                    to: *to_line,
                    text: text.clone(),
                })
            }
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
    let selections = selection_quotes(&msg.context, &msg.text);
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

/// The backend will never write the message (`HandOff.dropped`, `steer-undelivered`): marked.
/// Returns whether anything changed.
pub fn mark_undelivered(note: &mut NoteState, message_id: &str) -> bool {
    let mut changed = false;
    for m in note.messages.iter_mut().chain(note.steers.iter_mut()) {
        if m.id == message_id && m.role == Role::User && !m.unsent {
            m.unsent = true;
            changed = true;
        }
    }
    changed
}

pub fn unrecord_send(mut note: NoteState, message_id: &str) -> NoteState {
    note.messages.retain(|m| m.id != message_id);
    note.steers.retain(|m| m.id != message_id);
    note
}

/// [`unrecord_send`] for a turn that is marked unsent only. A host's own: the pane keeps no message id
/// across its runs.
pub fn forget_unsent(mut note: NoteState, message_id: &str) -> NoteState {
    let stays = |m: &ChatNoteMessage| m.id != message_id || !m.unsent;
    note.messages.retain(stays);
    note.steers.retain(stays);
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
    let max = max_subagent_summary_chars();
    if report.chars().count() > max {
        let mut s: String = report.chars().take(max).collect();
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
                let summary = sub.summary.clone().filter(|s| !s.is_empty());
                let interrupted = sub.interrupted;
                let mut order = vec!["at"];
                if summary.is_some() {
                    order.push("summary");
                }
                if interrupted {
                    order.push("interrupted");
                }
                let resume = SubResume {
                    at: u32::try_from(calls).unwrap_or(u32::MAX),
                    summary,
                    interrupted,
                    order,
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
                if !r.is_empty() && sub.summary.as_deref().is_none_or(str::is_empty) {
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
    let json = js_json_plain(input);
    let max = writer_commands().tool_input_chars;
    if utf16_len(&json) <= max {
        return input.clone();
    }
    let body = take_utf16(&json, max - 1);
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
                let writer = writer_command_of(&t.tool, t.foreign);
                let spec = writer.and_then(writer_command_spec);
                t.input = if writer.is_some() {
                    cap_writer_args(input, spec)
                } else {
                    cap_tool_input(input)
                };
                if let Some(w) = writer_command {
                    t.push_order("writerCommand");
                    let writer_input = serde_json::to_value(&w.input).unwrap_or(Value::Null);
                    t.writer_command = Some(WriterCommandNote {
                        command: w.command.clone(),
                        input: cap_writer_args(&writer_input, writer_command_spec(&w.command)),
                        streamed: w.streamed.clone(),
                        vault: w.vault.clone().filter(|v| !v.is_empty()),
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
        .filter(|t| !trim_note_ws(t).is_empty())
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
            AgentEvent::SteerUndelivered { message_id } => {
                // a message the backend accepted and then refused, or dropped with no command to
                // answer
                if mark_undelivered(&mut note, message_id) {
                    finished = true;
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

/// What the saved note holds: its messages and the steers still waiting for their turn's end,
/// which a Writer that quits mid-turn would otherwise lose (`savedMessages` in the TS twin).
fn saved_messages(note: &NoteState) -> Vec<ChatNoteMessage> {
    if note.steers.is_empty() {
        note.messages.clone()
    } else {
        note.messages
            .iter()
            .chain(note.steers.iter())
            .cloned()
            .collect()
    }
}

fn build_doc(
    chat: &BuildChat,
    note: &NoteState,
    now: i64,
    chosen_model: Option<Option<String>>,
) -> ChatNoteDoc {
    let messages = saved_messages(note);
    let first_user = messages.iter().find(|m| m.role == Role::User);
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
    // history counts and previews what was said: a message the backend never took was not
    let sent: Vec<&ChatNoteMessage> = messages
        .iter()
        .filter(|m| m.role == Role::User && !m.unsent)
        .collect();
    meta.turns = sent.len() as u32;
    meta.preview = sent.first().map(|m| preview_of(&m.text));
    let session_changes = note.session_changes.as_ref().map(session_changes_files);
    ChatNoteDoc {
        meta,
        messages,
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
    let messages = saved_messages(note);
    let first_user = messages.iter().find(|m| m.role == Role::User);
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
    chat_store::comment_json(value)
}

fn json_str(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// The largest integer a JavaScript number represents exactly (`Number.MAX_SAFE_INTEGER`): the
/// one source for the safe-integer range checks on both sides of the note store.
pub(crate) const JS_MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// A raw JSON integer beyond the JS safe range is the IEEE-754 double `JSON.parse` rounds it to
/// (`9007199254740993` -> `9007199254740992`), never kept exact.
fn js_rounded_int(n: i128) -> Value {
    js_rounded_number(n as f64)
}

/// A finite JS number as the `serde_json::Value` a reader of its ECMAScript spelling yields
/// (so a rounded double that spells as a plain in-range integer is an integer Value, and one
/// that spells past the integer range stays a float, matching the golden JSON parse).
fn js_rounded_number(f: f64) -> Value {
    match serde_json::from_str::<Value>(&format_js_number(f)) {
        Ok(v @ Value::Number(_)) => v,
        _ => Value::Number(serde_json::Number::from_f64(f).unwrap()),
    }
}

fn de_js_value<'de, D: Deserializer<'de>>(d: D) -> Result<Value, D::Error> {
    Value::deserialize(d).map(js_value)
}

/// A raw JSON value in JS number semantics: an integral finite number becomes an integer
/// (`JSON.parse("1.0")` is `1` in JS), integers beyond the JS safe range become the rounded
/// double, non-integral stays f64, and object keys are sorted by Unicode code point like the
/// canonical writer. The TS twin canonicalizes the same way.
fn js_value(v: Value) -> Value {
    match v {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                if i128::from(i).abs() > i128::from(JS_MAX_SAFE_INTEGER) {
                    return js_rounded_int(i128::from(i));
                }
                return Value::Number(n);
            }
            if let Some(u) = n.as_u64() {
                if i128::from(u) > i128::from(JS_MAX_SAFE_INTEGER) {
                    return js_rounded_int(i128::from(u));
                }
                return Value::Number(n);
            }
            if let Some(f) = n.as_f64() {
                if f.is_finite() {
                    if f == 0.0 {
                        return Value::Number(serde_json::Number::from(0i64));
                    }
                    if f.fract() == 0.0 {
                        return js_rounded_number(f);
                    }
                }
                Value::Number(n)
            } else {
                Value::Number(n)
            }
        }
        Value::Array(a) => Value::Array(a.into_iter().map(js_value).collect()),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let mut sorted = serde_json::Map::new();
            for k in keys {
                if let Some(val) = map.get(k) {
                    sorted.insert(k.clone(), js_value(val.clone()));
                }
            }
            Value::Object(sorted)
        }
        other => other,
    }
}

/// The ECMAScript `Number::toString` spelling of a finite number (the twin of JS `String(x)` and
/// `JSON.stringify(x)`): `ryu-js` implements the spec's shortest-decimal format, including the
/// even-last-digit tie rule Rust's own formatter does not follow.
pub(crate) fn format_js_number(x: f64) -> String {
    if x.is_nan() {
        return "NaN".into();
    }
    if x == 0.0 {
        return "0".into();
    }
    if x.is_infinite() {
        return if x < 0.0 {
            "-Infinity".into()
        } else {
            "Infinity".into()
        };
    }
    let mut buf = ryu_js::Buffer::new();
    let s = buf.format(x.abs());
    if x < 0.0 {
        format!("-{s}")
    } else {
        s.to_string()
    }
}

/// One JSON number in JavaScript spelling: a finite number through [`format_js_number`], a
/// non-finite one as `null` (JS `JSON.stringify` and `canonicalJsonStringify` both write `null`).
fn js_number_value(f: f64) -> String {
    if f.is_finite() {
        format_js_number(f)
    } else {
        "null".into()
    }
}

/// One JSON integer in JS spelling: an integer beyond `Number.MAX_SAFE_INTEGER` is the double
/// `JSON.parse` rounds it to.
fn write_js_int(out: &mut String, n: i128) {
    let max = i128::from(JS_MAX_SAFE_INTEGER);
    if !(-max..=max).contains(&n) {
        out.push_str(&js_number_value(n as f64));
    } else {
        out.push_str(&n.to_string());
    }
}

/// A JavaScript canonical array-index key (ECMAScript `CanonicalNumericIndexString` for an
/// array index): `0` or a decimal without a leading zero, at most `2^32 - 2`.
fn js_array_index(key: &str) -> Option<u32> {
    if key.is_empty() || key.len() > 10 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if key.len() > 1 && key.starts_with('0') {
        return None;
    }
    let value: u64 = key.parse().ok()?;
    (value < u64::from(u32::MAX)).then_some(value as u32)
}

/// One raw-JSON value: compact, JS number spelling, and non-finite numbers as `null`. With
/// `sort_keys`, object keys are sorted by Unicode code point (serde_json's map order): the twin
/// of TS `canonicalJsonStringify`. Without it, object keys keep their insertion order: the twin
/// of JS `JSON.stringify`, which the tool-input cap measures and truncates like the TS
/// `capToolInput`/`capWriterArgs`.
fn write_js_json_impl(v: &Value, out: &mut String, sort_keys: bool) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                write_js_int(out, i128::from(i));
            } else if let Some(u) = n.as_u64() {
                write_js_int(out, i128::from(u));
            } else if let Some(f) = n.as_f64() {
                out.push_str(&js_number_value(f));
            } else {
                out.push_str("null");
            }
        }
        Value::String(s) => out.push_str(&json_str(s)),
        Value::Array(a) => {
            out.push('[');
            for (i, item) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_js_json_impl(item, out, sort_keys);
            }
            out.push(']');
        }
        Value::Object(map) => {
            out.push('{');
            // JavaScript's own object key order: canonical array-index keys ("0", "1", "10" …)
            // first in ascending numeric order, then the remaining keys (sorted by code point
            // with `sort_keys`, insertion order without).
            let mut indexed: Vec<(u32, &String)> = Vec::new();
            let mut others: Vec<&String> = Vec::new();
            for key in map.keys() {
                match js_array_index(key) {
                    Some(index) => indexed.push((index, key)),
                    None => others.push(key),
                }
            }
            indexed.sort_by_key(|(index, _)| *index);
            if sort_keys {
                others.sort();
            }
            let keys: Vec<&String> = indexed
                .into_iter()
                .map(|(_, key)| key)
                .chain(others)
                .collect();
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_str(key));
                out.push(':');
                if let Some(item) = map.get(key) {
                    write_js_json_impl(item, out, sort_keys);
                }
            }
            out.push('}');
        }
    }
}

/// One canonical raw-JSON value: compact, object keys sorted by Unicode code point, JS number
/// spelling, and non-finite numbers as `null` (the twin of TS `canonicalJsonStringify`).
pub(crate) fn write_js_json(v: &Value, out: &mut String) {
    write_js_json_impl(v, out, true);
}

/// One raw-JSON value in JS `JSON.stringify` order (insertion order, no key sort) and JS number
/// spelling: what the TS twin measures and cuts for a tool call's input.
fn js_json_plain(v: &Value) -> String {
    let mut out = String::new();
    write_js_json_impl(v, &mut out, false);
    out
}

fn js_json(v: &Value) -> String {
    let mut out = String::new();
    write_js_json(v, &mut out);
    out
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
        out.push(format!("  costUsd: {}", js_number_value(u.cost_usd)));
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
    let mut parts: Vec<String> = Vec::new();
    for key in &r.order {
        let value = match *key {
            "at" => r.at.to_string(),
            "summary" => match &r.summary {
                Some(s) => json_str(s),
                None => "null".into(),
            },
            "interrupted" => r.interrupted.to_string(),
            _ => continue,
        };
        parts.push(format!("\"{key}\":{value}"));
    }
    format!("{{{}}}", parts.join(","))
}

fn serialize_sub(sub: &Sub) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in &sub.order {
        let value = match *key {
            "role" => match &sub.role {
                Some(r) => json_str(r),
                None => "null".into(),
            },
            "name" => json_str(&sub.name),
            "model" => match &sub.model {
                Some(m) => json_str(m),
                None => "null".into(),
            },
            "ranOn" => match &sub.ran_on {
                Some(r) => json_str(r),
                None => "null".into(),
            },
            "status" => match sub.status {
                Some(s) => serde_json::to_string(&s).unwrap_or_else(|_| "null".into()),
                None => "null".into(),
            },
            "summary" => match &sub.summary {
                Some(s) => json_str(s),
                None => "null".into(),
            },
            "interrupted" => sub.interrupted.to_string(),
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

fn serialize_writer_command(w: &WriterCommandNote) -> String {
    let mut parts = vec![
        format!("\"command\":{}", json_str(&w.command)),
        format!("\"input\":{}", js_json(&w.input)),
        format!(
            "\"streamed\":[{}]",
            w.streamed
                .iter()
                .map(|s| json_str(s))
                .collect::<Vec<_>>()
                .join(",")
        ),
    ];
    if let Some(v) = &w.vault {
        parts.push(format!("\"vault\":{}", json_str(v)));
    }
    format!("{{{}}}", parts.join(","))
}

fn serialize_tool(t: &Tool) -> String {
    let mut parts: Vec<String> = Vec::new();
    for key in &t.order {
        let value = match *key {
            "id" => json_str(&t.id),
            "tool" => json_str(&t.tool),
            "input" => js_json(&t.input),
            "outcome" => {
                serde_json::to_string(&t.outcome).unwrap_or_else(|_| "\"rejected\"".into())
            }
            "parent" => match &t.parent {
                Some(p) => json_str(p),
                None => "null".into(),
            },
            "foreign" => t.foreign.to_string(),
            "sub" => match &t.sub {
                Some(s) => serialize_sub(s),
                None => "null".into(),
            },
            "writerCommand" => match &t.writer_command {
                Some(w) => serialize_writer_command(w),
                None => "null".into(),
            },
            "ask" => match &t.ask {
                Some(a) => serde_json::to_string(a).unwrap_or_else(|_| "null".into()),
                None => "null".into(),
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
                .map(|p| embed_line(p))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let text = normalize_text(&m.text);
    if !text.is_empty() {
        blocks.push(chat_store::escape_text(&text));
    }
    if let Some(context) = &m.context {
        let one = context
            .split(note_ws)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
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
    while a < b && trim_note_ws(lines[a]).is_empty() {
        a += 1;
    }
    while b > a && trim_note_ws(lines[b - 1]).is_empty() {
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

/// The key of one frontmatter line under the TS `splitBlocks` shape (`chat-note.ts`): a quoted
/// double or single key, or a key starting with a character that is not note whitespace, `#`,
/// `:` or `-`; the colon comes after optional note whitespace and must be followed by note
/// whitespace or the end of the line. One leading and one trailing quote are removed. The
/// whitespace classes use the shared note whitespace set (`note_ws`, twin `[\s\u0085]`).
fn block_key(line: &str) -> Option<String> {
    if line.starts_with('"') {
        if let Some(end) = double_quoted_end(line) {
            return key_before_colon(line, end).map(unquote_key);
        }
    } else if line.starts_with('\'') {
        if let Some(end) = single_quoted_end(line) {
            return key_before_colon(line, end).map(unquote_key);
        }
    }
    let first = line.chars().next()?;
    if note_ws(first) || matches!(first, '#' | ':' | '-') {
        return None;
    }
    let colon = line.find(':')?;
    let key = trim_note_ws_end(&line[..colon]);
    if key.is_empty() {
        return None;
    }
    let after = &line[colon + 1..];
    if !after.is_empty() && !note_ws(after.chars().next()?) {
        return None;
    }
    Some(unquote_key(key))
}

fn double_quoted_end(line: &str) -> Option<usize> {
    let mut i = 1;
    while i < line.len() {
        let c = line[i..].chars().next()?;
        if c == '\\' {
            let j = i + c.len_utf8();
            let next = line[j..].chars().next()?;
            i = j + next.len_utf8();
        } else if c == '"' {
            return Some(i + 1);
        } else {
            i += c.len_utf8();
        }
    }
    None
}

fn single_quoted_end(line: &str) -> Option<usize> {
    let mut i = 1;
    while i < line.len() {
        let c = line[i..].chars().next()?;
        if c == '\'' {
            let j = i + 1;
            if line[j..].starts_with('\'') {
                i = j + 1;
            } else {
                return Some(j);
            }
        } else {
            i += c.len_utf8();
        }
    }
    None
}

fn key_before_colon(line: &str, key_end: usize) -> Option<&str> {
    let mut i = key_end;
    loop {
        let c = line[i..].chars().next()?;
        if c == ':' {
            let after = &line[i + 1..];
            if !after.is_empty() && !note_ws(after.chars().next()?) {
                return None;
            }
            return Some(&line[..key_end]);
        }
        if !note_ws(c) {
            return None;
        }
        i += c.len_utf8();
    }
}

pub(crate) fn trim_note_ws_end(s: &str) -> &str {
    s.trim_end_matches(note_ws)
}

fn unquote_key(key: &str) -> String {
    let mut k = key;
    if k.starts_with(['"', '\'']) {
        k = &k[1..];
    }
    if k.ends_with(['"', '\'']) {
        k = &k[..k.len() - 1];
    }
    k.to_string()
}

fn parse_extra_frontmatter(text: &str) -> String {
    let Some(chat) = chat_store::chat_frontmatter(text) else {
        return String::new();
    };
    let fm: &str = &chat.fm;
    let mut blocks: Vec<(String, String)> = Vec::new();
    for line in fm.split('\n') {
        if let Some(k) = block_key(line) {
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
    let body_start = chat_store::chat_frontmatter(text).map_or(0, |c| c.body_start);
    // the last valid block before the first message wins, like the TS `parseBody`
    let mut found = None;
    for line in text[body_start..].lines() {
        if line.starts_with("## user ·") || line.starts_with("## assistant ·") {
            break;
        }
        if let Some(rest) = line.strip_prefix("<!-- writer:session-changes ") {
            if let Some(payload) = trim_note_ws_end(rest).strip_suffix("-->") {
                if let Ok(v) = serde_json::from_str::<Value>(trim_note_ws(payload)) {
                    if let Some(files) = v.get("files").and_then(Value::as_array) {
                        found = Some(
                            files
                                .iter()
                                .filter_map(chat_store::parse_file_change_summary)
                                .collect(),
                        );
                    }
                }
            }
        }
    }
    found
}

/// Parse a chat note into the fold's state (the Rust twin of `parseChatNote`).
pub fn parse_note(text: &str) -> Result<NoteState, String> {
    let (meta, body) = chat_store::parse_note(text).map_err(|e| e.to_string())?;
    let model_default = chat_store::chat_properties(text)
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
            // a hand-edited tool list keeps its well-formed entries and skips a malformed one
            let tools = t.tools.and_then(|v| {
                let items = v.as_array()?;
                Some(
                    items
                        .iter()
                        .filter_map(|item| serde_json::from_value::<Tool>(item.clone()).ok())
                        .collect::<Vec<Tool>>(),
                )
            });
            let changes = t
                .changes
                .and_then(|v| chat_store::parse_turn_changes_summary(&v));
            ChatNoteMessage {
                role,
                id: t.id,
                at: t.at,
                reason: t
                    .reason
                    .as_deref()
                    .and_then(chat_store::parse_finish_reason),
                text: t.text,
                context: t.context,
                selections: (!t.selections.is_empty()).then_some(t.selections),
                summaries: (!t.summaries.is_empty()).then_some(t.summaries),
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

/// `encodeURIComponent` over one path segment (the characters JS keeps, everything else as
/// UTF-8 percent triplets in uppercase hex).
fn encode_uri_component(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for &b in segment.as_bytes() {
        let keep = b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `markdownImage` from `attachments.ts`: `![](destination)` with whitespace, `()`, `<>`
/// percent-encoded (the destination is already ASCII from `encodeURIComponent`).
fn markdown_image(destination: &str) -> String {
    let mut encoded = String::with_capacity(destination.len());
    for c in destination.chars() {
        if note_ws(c) || matches!(c, '(' | ')' | '<' | '>') {
            encoded.push_str(&format!("%{:02X}", c as u32));
        } else {
            encoded.push(c);
        }
    }
    format!("![]({encoded})")
}

/// The embed line for one image path, the twin of `embedLine(path, "")` in `attachments.ts`: a
/// `![[path]]` wikilink, or a markdown image with per-segment percent-encoding when the path
/// holds a wikilink breaker (`[ ] | # ^` from `shared/attachments.json`).
fn embed_line(file_rel: &str) -> String {
    if !crate::attachments::has_wikilink_breaker(file_rel) {
        return format!("![[{file_rel}]]");
    }
    let encoded = file_rel
        .split('/')
        .map(encode_uri_component)
        .collect::<Vec<_>>()
        .join("/");
    markdown_image(&encoded)
}

/// Capped replay of the note's turns (mirror of `chat_store::replay_seed` over the parsed note).
// used by phase 4 host handoff (the host `ChatPort::replay_seed` calls it; TODOS.md server mode)
pub fn replay_seed(markdown: &str, max_tokens: usize) -> String {
    chat_store::replay_seed(markdown, max_tokens).text
}

#[cfg(test)]
#[path = "chat_fold_tests.rs"]
mod tests;
