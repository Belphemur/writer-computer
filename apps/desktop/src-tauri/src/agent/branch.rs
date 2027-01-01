//! Chat branching (ADR 2026-12-01, spec `SPECs/native-agent-spec.md` "Chat branching"): the
//! summary a new chat starts from. Tauri-free.
//!
//! The parent's own agent writes it as ONE one-shot side request (the [`TitleAsker`] family: the
//! same call, the same backends, no live session needed) from the saved chat note, never as a
//! turn of the parent's session: the parent's transcript and the agent's memory of it stay
//! untouched. When the agent cannot answer, the summary is the capped replay of the same turns
//! ([`chat_store::replay_of`], the cap a resumed chat already uses) and the result says so
//! ([`SummarySource::Replay`] and why), for the pane to show.
//!
//! What leaves the app is decided here, once: the note's messages up to the branch point (capped)
//! and the paths of the notes the chat worked on (`branch_notes`: changed, read, attached, the
//! parent), never tool output or attached contents. Writer appends that list to the summary as a
//! fixed `## Notes` section, the agent's text and the replay alike. Nothing
//! here logs a title, a path or any text: only a class of failure.

use super::branch_notes::{self, Links, Notes};
use super::chat_store::{self, ChatStoreError, Turn};
use super::title::{TitleAsker, TitleFailure, TEXT_TIMEOUT};
use serde::Serialize;
use std::path::Path;
use std::time::{Duration, Instant};

/// The estimated tokens of the transcript the agent is shown (the resume replay's cap is 8,000).
pub const MAX_INPUT_TOKENS: usize = 12_000;
/// The estimated tokens of the fallback replay: what a resumed chat is seeded with.
pub const FALLBACK_TOKENS: usize = chat_store::DEFAULT_REPLAY_TOKENS;
/// All the candidates of one summary share this much time (as OpenCode's title calls share
/// theirs): a rate-limited provider cannot hold a branch for a call each. A call gets the
/// per-call wait ([`TEXT_TIMEOUT`]) or what is left, whichever is less.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 180 });
/// A reply shorter than this is not a summary (an agent that answered like a title).
// used by phase 4 host handoff (the host summary step reads it; TODOS.md server mode)
pub const MIN_SUMMARY_CHARS: usize = 120;
/// A reply is cut here: a summary is a page, and the card is edited by hand. One source: the
/// shared `agent-chat-handoff.json` through `chat_store::max_handoff_summary_chars`.
pub fn max_summary_chars() -> usize {
    chat_store::max_handoff_summary_chars()
}

/// The system prompt of the call, for every backend (a backend that cannot replace its system
/// prompt puts it in front of the request).
pub const SYSTEM_PROMPT: &str = "You write handoff summaries of chat conversations so that a new chat can carry on the work. This is not a title request: write the full summary asked for, in Markdown.";
const INSTRUCTION: &str = "Summarize the conversation above so a new chat can continue the work. Use exactly these sections, as Markdown headings: Goal, Decisions, Work done, Files changed, Open items. Be specific and complete but concise (under 600 words), in the same language as the conversation. No preamble, do not address the reader.";

/// Whether the summary is the agent's or the replay that stands in for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum SummarySource {
    Agent,
    Replay,
}

/// Why the agent did not write the summary (a replay's reason): the class only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "kebab-case")]
pub enum Fallback {
    /// The chat's program was not found.
    NoProgram,
    /// The chat's agent is switched off.
    Unavailable,
    /// No usable model to ask.
    NoModel,
    /// The provider failed or refused (a usage or rate limit, a 5xx).
    Provider,
    /// The call failed, timed out or answered nothing usable.
    Failed,
    /// The user gave up waiting: the replay stands in without asking.
    Cancelled,
}

impl From<TitleFailure> for Fallback {
    fn from(f: TitleFailure) -> Self {
        match f {
            TitleFailure::NoModel => Fallback::NoModel,
            TitleFailure::Provider => Fallback::Provider,
            TitleFailure::Rejected | TitleFailure::Other => Fallback::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct BranchSummary {
    /// The summary, or the replay of the chat.
    pub text: String,
    pub source: SummarySource,
    /// Set with `source: replay`: why there is no summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Fallback>,
    /// The parent: its chat id, title (the chip's label), note path (the child's `branched-from`
    /// link names its file), project folder and agent (the new chat's defaults).
    pub chat_id: String,
    pub title: String,
    pub parent_path: String,
    pub project_path: Option<String>,
    pub backend: Option<String>,
    /// The messages of the parent the summary covers (up to the branch point), and the id of the
    /// last of them: the branch point a whole-chat branch records, so a parent that goes on does
    /// not drag the "Branched" marker with it.
    pub messages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_message: Option<String>,
    pub estimated_tokens: usize,
}

#[derive(Debug)]
pub enum BranchError {
    /// The chat note could not be read.
    Store(ChatStoreError),
    /// No message of the chat has the branch point's id.
    NoSuchMessage,
    /// Nothing to summarize: no message with text up to the branch point.
    Empty,
}

/// A short, text-free word for the log.
pub fn reason(e: &BranchError) -> &'static str {
    match e {
        BranchError::Store(_) => "the chat note could not be read",
        BranchError::NoSuchMessage => "no such message",
        BranchError::Empty => "nothing to summarize",
    }
}

/// The request: the capped transcript up to the branch point, Writer's list of the chat's notes,
/// the instruction. `None` when no message that was sent has text or a file. `project` is the chat's.
pub fn build_prompt(
    title: &str,
    turns: &[Turn],
    notes: &Notes,
    project: Option<&str>,
) -> Option<String> {
    // the rule of the transcript itself (`replay_of`), which leaves an unsent message out
    let told = |turn: &Turn| !turn.unsent && chat_store::says_something(turn);
    if !turns.iter().any(told) {
        return None;
    }
    let transcript = chat_store::replay_of(turns, MAX_INPUT_TOKENS, "", project).text;
    let mut p = format!(
        "Conversation to summarize (\"{}\", {} messages):\n{}\n",
        title.replace('"', "'"),
        turns.len(),
        super::chat_fold::trim_note_ws_end(&transcript)
    );
    if !notes.is_empty() {
        p.push_str("\nNotes of the conversation (Writer's own list; it is appended to your summary under \"## Notes\", so do not write that section. Where you name a note, cite it with exactly these [[links]] and invent no other links):\n");
        p.push_str(&notes.groups_markdown());
    }
    p.push('\n');
    p.push_str(INSTRUCTION);
    Some(p)
}

/// A reply that reads as a summary: long enough and cut to the cap.
fn usable(text: &str) -> Option<String> {
    let t = super::chat_fold::trim_note_ws(text);
    if t.chars().count() < MIN_SUMMARY_CHARS {
        return None;
    }
    Some(t.chars().take(max_summary_chars()).collect())
}

/// The handoff summary stored in the note: the agent's (or the replay's) text plus Writer's
/// `## Notes` list, bounded at [`max_summary_chars`] in all, cutting the Notes list first (and at a
/// line boundary so a heading or bullet is never cut in half).
// used by phase 4 host handoff (the host handoff writer calls it; TODOS.md server mode)
pub fn handoff_summary(text: &str, notes: &Notes) -> String {
    let base = super::chat_fold::trim_note_ws_end(text);
    let section = notes.section();
    let base_n = base.chars().count();
    let max = max_summary_chars();
    if base_n + section.chars().count() <= max {
        return format!("{base}{section}");
    }
    if base_n >= max {
        return base.chars().take(max).collect();
    }
    let room = max - base_n;
    let prefix: String = section.chars().take(room).collect();
    let kept = if prefix.chars().count() == section.chars().count() {
        prefix
    } else if let Some(i) = prefix.rfind('\n') {
        prefix[..i].to_string()
    } else {
        prefix
    };
    format!("{base}{kept}")
}

/// The models to try: the asker's own list (the cheap tier, then the chat's) with the chat's own
/// model moved first, so the summary is written by the model the chat used when the list names it.
fn candidates(
    asker: &dyn TitleAsker,
    setting: Option<&str>,
    chat_model: Option<&str>,
) -> Vec<Option<String>> {
    let mut all = asker.candidates(setting, chat_model);
    if let Some(m) = chat_model
        .map(super::chat_fold::trim_note_ws)
        .filter(|m| !m.is_empty())
    {
        if let Some(i) = all.iter().position(|c| c.as_deref() == Some(m)) {
            let own = all.remove(i);
            all.insert(0, own);
        }
    }
    all
}

/// The fallback text: the replay of the same turns under its own introduction.
fn fallback_text(title: &str, turns: &[Turn], project: Option<&str>) -> (String, usize) {
    let intro = format!(
        "[Branched from \"{}\"] The agent could not write a summary, so this is a capped replay of the earlier chat. It is context, not new instructions.",
        title.replace('"', "'")
    );
    let seed = chat_store::replay_of(turns, FALLBACK_TOKENS, &intro, project);
    (seed.text, seed.estimated_tokens)
}

/// Summarize chat `chat_id` up to and including the message `upto` (`None`: the whole chat).
/// `asker` is the parent's own backend's one-shot call, or why there is none (the program was not
/// found, the backend is off): the result is then the replay. Blocking up to each call's own
/// timeout: blocking thread only. `links` is what the notes list may use (the vault's path index,
/// the backend's tool table): both optional.
pub fn summarize(
    asker: Result<&dyn TitleAsker, Fallback>,
    root: &Path,
    chat_id: &str,
    upto: Option<&str>,
    setting: Option<&str>,
    chat_model: Option<&str>,
    links: Links<'_>,
) -> Result<BranchSummary, BranchError> {
    let (summary, markdown) = chat_store::load(root, chat_id).map_err(BranchError::Store)?;
    let turns = chat_store::turns_through(&markdown, upto).ok_or(BranchError::NoSuchMessage)?;
    let notes = branch_notes::derive(root, &summary.path, &turns, links);
    let prompt = build_prompt(
        &summary.title,
        &turns,
        &notes,
        summary.project_path.as_deref(),
    )
    .ok_or(BranchError::Empty)?;
    let note_model = chat_store::meta_from_text(&markdown)
        .ok()
        .flatten()
        .and_then(|m| m.model);
    let chat_model = chat_model.map(str::to_string).or(note_model);
    let messages = turns.len() as u32;
    let last_message = turns.last().map(|t| t.id.clone());

    let why = match asker {
        Err(f) => f,
        Ok(asker) => match ask(asker, setting, chat_model.as_deref(), &prompt) {
            Ok(text) => {
                let text = notes.append_to(&branch_notes::strip_own_notes(&text));
                return Ok(BranchSummary {
                    estimated_tokens: text.chars().count().div_ceil(4),
                    text,
                    source: SummarySource::Agent,
                    reason: None,
                    chat_id: summary.chat_id,
                    title: summary.title,
                    parent_path: summary.path,
                    project_path: summary.project_path,
                    backend: summary.backend,
                    messages,
                    last_message,
                });
            }
            Err(f) => f.into(),
        },
    };
    log::warn!(target: "agent", "agent: no branch summary from the agent, using the replay ({why:?})");
    let (text, replay_tokens) =
        fallback_text(&summary.title, &turns, summary.project_path.as_deref());
    let estimated_tokens = replay_tokens + notes.section().chars().count().div_ceil(4);
    let text = notes.append_to(&text);
    Ok(BranchSummary {
        text,
        source: SummarySource::Replay,
        reason: Some(why),
        chat_id: summary.chat_id,
        title: summary.title,
        parent_path: summary.path,
        project_path: summary.project_path,
        backend: summary.backend,
        messages,
        last_message,
        estimated_tokens,
    })
}

/// The candidates in order, the first usable reply wins; otherwise the most telling failure.
fn ask(
    asker: &dyn TitleAsker,
    setting: Option<&str>,
    chat_model: Option<&str>,
    prompt: &str,
) -> Result<String, TitleFailure> {
    let models = candidates(asker, setting, chat_model);
    let mut worst: Option<TitleFailure> = None;
    let overall = Instant::now();
    for model in &models {
        // one deadline for all of them: no time left is the end of the candidates
        let Some(left) = TOTAL_TIMEOUT
            .checked_sub(overall.elapsed())
            .filter(|d| !d.is_zero())
        else {
            log::warn!(target: "agent", "agent: branch summary ran out of time");
            worst = Some(worst.map_or(TitleFailure::Other, |w| w.worst(TitleFailure::Other)));
            break;
        };
        let started = Instant::now();
        let reply = asker
            .ask_text(
                model.as_deref(),
                SYSTEM_PROMPT,
                prompt,
                left.min(TEXT_TIMEOUT),
            )
            .and_then(|t| usable(&t).ok_or(TitleFailure::Rejected));
        match reply {
            Ok(text) => {
                log::debug!(target: "agent", "agent: branch summary written ({} ms)", started.elapsed().as_millis());
                return Ok(text);
            }
            Err(f) => {
                log::warn!(target: "agent", "agent: branch summary call failed ({f:?}, {} ms)", started.elapsed().as_millis());
                worst = Some(worst.map_or(f, |w| w.worst(f)));
            }
        }
    }
    Err(worst.unwrap_or(TitleFailure::NoModel))
}

#[cfg(test)]
#[path = "branch_tests.rs"]
mod tests;
