//! Message rendering, splitting and cards (SPECs/server-mode-spec.md §6.6–§6.7). Pure: no IO.

use crate::agent::events::Question;
use serde_json::Value;

/// The Matrix message size bound: messages over this are split at paragraph then line boundaries
/// (16 KiB, safe under Matrix's 64 KiB event limit after encryption/base64 overhead).
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// The approval card cap in characters. Shell commands are never truncated; over this they are
/// auto-denied with [`TOO_LONG_SHELL`].
pub const APPROVAL_CARD_MAX_CHARS: usize = 8_000;
/// The Changes block lists at most this many `+a −b path` lines.
pub const CHANGES_LIST_MAX: usize = 10;
/// The fenced diff excerpt shows this many lines; the rest is counted.
pub const CHANGES_EXCERPT_LINES_MAX: usize = 24;
/// The Matrix event budget (65,536 bytes) with headroom: an encrypted event is the JSON
/// envelope (with base64 ciphertext) plus metadata. Parts and cards are bounded by an estimate
/// of the serialized encrypted event, never by raw message bytes alone (issue #121 G18).
pub const MATRIX_EVENT_BUDGET: usize = 65_000;
/// A fence this long in the middle of prose is treated as plain text by the splitter, so a
/// hostile run of backticks cannot turn every line into a fence marker (issue #121 G14).
const FENCE_MARKER_MAX: usize = 64;
/// Hard cap on the number of parts one message may become (issue #121 G14).
pub const MAX_PARTS: usize = 64;

/// Escape every Markdown-active ASCII punctuation so agent-controlled labels, descriptions and
/// question text can never open raw HTML, a link, a fence or a heading on a card (issue #121 G2).
pub fn escape_md(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for ch in text.chars() {
        if matches!(
            ch,
            '\\' | '`'
                | '*'
                | '_'
                | '~'
                | '['
                | ']'
                | '('
                | ')'
                | '<'
                | '>'
                | '&'
                | '!'
                | '|'
                | '{'
                | '}'
                | '#'
        ) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Escape every `<` that would start raw HTML once `text` is rendered as Markdown, so a client
/// that removes unknown tags never drops the words inside them (`Vec<String>`, `<id>`). Code
/// spans and fences are left alone, and so is a `<` that is already escaped. The adapter renders
/// this form and sends `text` itself as the plain body: the one place replies are made safe.
pub fn escape_raw_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut prose = String::new();
    let mut fence: Option<String> = None;
    for line in text.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\n', '\r']);
        if let Some(open) = &fence {
            if fence_close(open, stripped) {
                fence = None;
            }
            out.push_str(line);
        } else if let Some(marker) = fence_marker(stripped) {
            escape_prose(&std::mem::take(&mut prose), &mut out);
            fence = Some(marker);
            out.push_str(line);
        } else {
            // a code span never crosses into another block
            let block = block_start(stripped);
            if block.is_some() {
                escape_prose(&std::mem::take(&mut prose), &mut out);
            }
            prose.push_str(line);
            if stripped.trim().is_empty() || block == Some(Block::Heading) {
                escape_prose(&std::mem::take(&mut prose), &mut out);
            }
        }
    }
    escape_prose(&prose, &mut out);
    out
}

#[derive(PartialEq, Eq)]
enum Block {
    Heading,
    /// A list item or a quote: the lines after it may still belong to it.
    Item,
}

/// The block a line begins in the middle of prose. Taking one too many is harmless: at worst a tag
/// in a code span shows a backslash, never the other way round.
fn block_start(line: &str) -> Option<Block> {
    let line = line.trim_start();
    let after = |marker: &str| marker.is_empty() || marker.starts_with([' ', '\t']);
    let hashes = line.len() - line.trim_start_matches('#').len();
    if (1..=6).contains(&hashes) && after(&line[hashes..]) {
        return Some(Block::Heading);
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let bullet = line.strip_prefix(['-', '*', '+']).is_some_and(after);
    let number = digits > 0 && line[digits..].strip_prefix(['.', ')']).is_some_and(after);
    (bullet || number || line.starts_with('>')).then_some(Block::Item)
}

/// [`escape_raw_html`] of one paragraph.
fn escape_prose(text: &str, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find(['\\', '`', '<']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let taken = match rest.as_bytes()[0] {
            // an escape keeps the character it already covers
            b'\\' => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            b'`' => {
                let run = rest.len() - rest.trim_start_matches('`').len();
                code_span_len(rest, run).unwrap_or(run)
            }
            _ => {
                out.push('\\');
                1
            }
        };
        out.push_str(&rest[..taken]);
        rest = &rest[taken..];
    }
    out.push_str(rest);
}

/// The length of the code span `text` opens with `run` backticks: it closes at the next run of
/// exactly as many. `None` when nothing closes it and the backticks are plain text.
fn code_span_len(text: &str, run: usize) -> Option<usize> {
    let mut at = run;
    while let Some(found) = text[at..].find('`') {
        let start = at + found;
        let len = text.len() - start - text[start..].trim_start_matches('`').len();
        at = start + len;
        if len == run {
            return Some(at);
        }
    }
    None
}

/// The longest run of backticks in `text`.
fn longest_backtick_run(text: &str) -> usize {
    let mut longest = 0;
    let mut run = 0;
    for ch in text.chars() {
        if ch == '`' {
            run += 1;
            longest = longest.max(run);
        } else {
            run = 0;
        }
    }
    longest
}

/// Fence `text` with a run of backticks longer than any run inside it, so raw HTML or Markdown
/// in it is rendered as literal code (the one helper behind cards, G2, and diff excerpts, G17).
pub fn safe_fence(info: &str, text: &str) -> String {
    let fence = "`".repeat((longest_backtick_run(text) + 1).max(3));
    let mut out = format!("{fence}{info}\n{text}");
    if !text.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&fence);
    out.push('\n');
    out
}

/// A conservative upper bound of the encrypted Matrix event bytes for one Markdown message:
/// plain body JSON + the formatted (HTML) body (escaped characters and Markdown structure) +
/// envelope, base64-expanded. Used to bound message parts and cards under the 64 KiB limit.
pub fn estimated_event_bytes(text: &str) -> usize {
    let mut escaped: usize = 0;
    let mut punctuation: usize = 0;
    let mut lines: usize = 1;
    for ch in text.chars() {
        if ch == '\n' {
            lines += 1;
            escaped += 2; // "\n" in JSON
            continue;
        }
        if ch.is_ascii_control() {
            escaped += 6;
            continue;
        }
        match ch {
            '&' => escaped += 5,
            '<' | '>' => escaped += 4,
            '"' | '\\' => escaped += 2,
            _ => escaped += ch.len_utf8(),
        }
        punctuation += match ch {
            '*' | '_' | '~' | '[' | ']' | '(' | ')' | '!' | '|' | '#' | '-' | '+' => 6,
            '`' => 3,
            _ => 0,
        };
    }
    let structure = lines.saturating_mul(32).saturating_add(punctuation);
    let plain_json = 256 + escaped;
    let formatted_json = 256 + escaped.saturating_add(structure);
    let event = 512 + plain_json + formatted_json;
    event.div_ceil(3) * 4
}

/// Whether one rendered message fits the Matrix event budget.
fn fits_event_budget(text: &str) -> bool {
    estimated_event_bytes(text) <= MATRIX_EVENT_BUDGET
}

pub const TOO_LONG_SHELL: &str = "Too long to approve from chat — run it on the desktop";
pub const TRUNCATED_CARD: &str = "truncated — deny or use the desktop";
pub const TRUNCATED_QUESTION: &str = "\n… (truncated)";
pub const APPROVAL_ALLOW: &str = "✅";
pub const APPROVAL_DENY: &str = "❌";

/// One changed path of a turn, as the changes block shows it (never the file's contents).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    pub path: String,
    pub added: u32,
    pub removed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ChangesBlock {
    pub turn_id: String,
    pub files: Vec<ChangeEntry>,
}

/// The compact Changes block appended to a turn's final message: `Changed N notes`, up to 10
/// `+a −b path` lines, then the first lines of the diff in a fence. What does not fit is counted.
pub fn changes_text(changes: &ChangesBlock, excerpt: Option<&[String]>) -> Option<String> {
    if changes.files.is_empty() {
        return None;
    }
    let count = changes.files.len();
    let mut out = format!("Changed {count} {}\n", plural(count, "note"));
    for f in changes.files.iter().take(CHANGES_LIST_MAX) {
        out.push_str(&format!("+{} −{} {}\n", f.added, f.removed, f.path));
    }
    if count > CHANGES_LIST_MAX {
        out.push_str(&format!("and {} more\n", count - CHANGES_LIST_MAX));
    }
    if let Some(lines) = excerpt.filter(|l| !l.is_empty()) {
        let mut body = String::new();
        for line in lines.iter().take(CHANGES_EXCERPT_LINES_MAX) {
            body.push_str(line);
            if !line.ends_with('\n') {
                body.push('\n');
            }
        }
        out.push_str(&safe_fence("diff", &body));
        let more = lines.len().saturating_sub(CHANGES_EXCERPT_LINES_MAX);
        if more > 0 {
            out.push_str(&format!("… {more} more {}\n", plural(more, "line")));
        }
    }
    Some(out.trim_end().to_string())
}

fn plural(count: usize, word: &str) -> String {
    if count == 1 {
        word.to_string()
    } else {
        format!("{word}s")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCard {
    /// Messages sent before the card: the full request, when it does not fit the card.
    pub lead: Vec<String>,
    pub body: String,
    /// Can a verified reaction allow it? Truncated cards can only be denied.
    pub approvable: bool,
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalOutcome {
    Card(ApprovalCard),
    /// A shell command over the cap: auto-deny, no approvable card; the bot posts this line.
    TooLongShell,
}

/// Cut `s` to at most `max_bytes` UTF-8 bytes, appending `…` when anything was dropped.
fn truncate_bytes(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_string();
    }
    let ellipsis = '…';
    let budget = max_bytes.saturating_sub(ellipsis.len_utf8());
    let mut end = 0usize;
    for (idx, ch) in s.char_indices() {
        if idx + ch.len_utf8() > budget {
            break;
        }
        end = idx + ch.len_utf8();
    }
    format!("{}{ellipsis}", &s[..end])
}

/// The approval card for a permission request. Tool and description are escaped Markdown and
/// the description is labelled as the agent's words; arguments sit in a fence longer than any
/// backtick run inside them. Shell tools are never truncated (over the cap is auto-denied). For
/// other tools over the cap the full request goes ahead of a short card (`lead`), so nothing
/// hidden is ever approved; one that is too long even for that shows a bounded head marked
/// truncated and takes no approve reaction.
/// Every card fits one Matrix event (`MATRIX_EVENT_BUDGET`).
pub fn approval_card(
    tool: &str,
    description: Option<&str>,
    input: &Value,
    shell: bool,
) -> ApprovalOutcome {
    let args_text = if shell {
        match input.get("command").and_then(Value::as_str) {
            Some(command) => command.to_string(),
            None => serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string()),
        }
    } else {
        serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string())
    };
    let over = args_text.chars().count() > APPROVAL_CARD_MAX_CHARS;
    let safe_tool = escape_md(tool);
    let header = format!("Permission: {safe_tool}\n");
    let desc = description.map(str::trim).filter(|d| !d.trim().is_empty());
    let desc_block = desc
        .map(|d| format!("Agent's words:\n{}\n\n", escape_md(d)))
        .unwrap_or_default();
    let fenced_args = safe_fence("", &args_text);
    let normal_footer = format!("\nReact {APPROVAL_ALLOW} to allow once, {APPROVAL_DENY} to deny.");
    let normal_body = format!("{header}{desc_block}{fenced_args}{normal_footer}");
    let normal_len = normal_body.len();
    if shell {
        // shell commands are never truncated: over the character, byte or event cap is auto-denied
        if over || normal_len > MAX_MESSAGE_BYTES || !fits_event_budget(&normal_body) {
            return ApprovalOutcome::TooLongShell;
        }
        return ApprovalOutcome::Card(ApprovalCard {
            lead: Vec::new(),
            body: normal_body,
            approvable: true,
            truncated: false,
        });
    }
    if !over && normal_len <= MAX_MESSAGE_BYTES && fits_event_budget(&normal_body) {
        return ApprovalOutcome::Card(ApprovalCard {
            lead: Vec::new(),
            body: normal_body,
            approvable: true,
            truncated: false,
        });
    }
    if tool.len() <= 200 {
        let lead = split_all(
            &format!("{header}{desc_block}{fenced_args}"),
            MAX_MESSAGE_BYTES,
        );
        if lead.len() <= MAX_PARTS {
            return ApprovalOutcome::Card(ApprovalCard {
                lead,
                body: format!("{header}The full request is above.\n{normal_footer}"),
                approvable: true,
                truncated: false,
            });
        }
    }
    let truncated_footer = format!("\n\n{TRUNCATED_CARD}\nReact {APPROVAL_DENY} to deny.");
    let safe_header = format!("Permission: {}\n", escape_md(&truncate_bytes(tool, 200)));
    let mut budget = MAX_MESSAGE_BYTES.saturating_sub(safe_header.len() + truncated_footer.len());
    let body = loop {
        let desc_budget = budget.min(2048);
        let desc_block = desc
            .map(|d| {
                format!(
                    "Agent's words:\n{}\n\n",
                    escape_md(&truncate_bytes(d, desc_budget))
                )
            })
            .unwrap_or_default();
        let args_budget = budget.saturating_sub(desc_block.len());
        let args_head = truncate_bytes(&args_text, args_budget);
        let body = format!(
            "{safe_header}{desc_block}{}{truncated_footer}",
            safe_fence("", &args_head)
        );
        if (body.len() <= MAX_MESSAGE_BYTES && fits_event_budget(&body)) || budget <= 512 {
            break body;
        }
        budget = (budget * 3 / 4).max(512);
    };
    debug_assert!(body.len() <= MAX_MESSAGE_BYTES);
    ApprovalOutcome::Card(ApprovalCard {
        lead: Vec::new(),
        body,
        approvable: false,
        truncated: true,
    })
}

/// The closing edit of an approval/question card: a short body (first line + status), never the
/// whole card repeated, so closing edits always fit one event (issue #121 G18).
pub fn card_edit_body(original: &str, status: &str) -> String {
    let head = original.lines().next().unwrap_or("Card");
    format!("{}\n\n{}", truncate_bytes(head, 512), escape_md(status))
}

/// The numbered questions card: single question options are `1. label`, multiple questions use
/// `<q><letter>` tokens (`1a`, `2b`).
pub fn question_card(questions: &[Question]) -> String {
    let mut out = String::new();
    if questions.len() == 1 {
        let q = &questions[0];
        out.push_str(&format!(
            "Question: {}\n{}\n",
            escape_md(&q.header),
            escape_md(&q.question)
        ));
        for (i, opt) in q.options.iter().enumerate() {
            out.push_str(&format!("{}. {}", i + 1, escape_md(&opt.label)));
            if !opt.description.trim().is_empty() {
                out.push_str(&format!(" — {}", escape_md(opt.description.trim())));
            }
            out.push('\n');
        }
        if q.multi_select {
            out.push_str("Reply with option numbers, e.g. 1 2. No free text.");
        } else {
            out.push_str("Reply with an option number (1). No free text.");
        }
    } else {
        for (qi, q) in questions.iter().enumerate() {
            out.push_str(&format!(
                "{}. {}: {}\n",
                qi + 1,
                escape_md(&q.header),
                escape_md(&q.question)
            ));
            for (oi, opt) in q.options.iter().enumerate() {
                let letter = (b'a' + oi as u8) as char;
                out.push_str(&format!(
                    "   {}{}. {}",
                    qi + 1,
                    letter,
                    escape_md(&opt.label)
                ));
                if !opt.description.trim().is_empty() {
                    out.push_str(&format!(" — {}", escape_md(opt.description.trim())));
                }
                out.push('\n');
            }
        }
        out.push_str("Reply with <question><letter> tokens (1a 2b). No free text.");
    }
    if out.len() > MAX_MESSAGE_BYTES || !fits_event_budget(&out) {
        let marker = TRUNCATED_QUESTION;
        let mut budget = MAX_MESSAGE_BYTES.saturating_sub(marker.len());
        loop {
            let head = truncate_bytes(&out, budget);
            let card = format!("{head}{marker}");
            if fits_event_budget(&card) || budget <= 512 {
                return card;
            }
            budget = (budget * 3 / 4).max(512);
        }
    }
    out
}

/// The secret-request line: the secret names only, never a value (§6.7).
pub fn secret_request_text(names: &[String]) -> String {
    let label = if names.is_empty() {
        "a secret".to_string()
    } else {
        names.join(", ")
    };
    format!(
        "The agent needs {label}. Never send it here: open this chat on the desktop to enter it, \
         or send !stop."
    )
}

fn fence_marker(line: &str) -> Option<String> {
    let t = line.trim_start();
    for ch in ['`', '~'] {
        let n = t.chars().take_while(|c| *c == ch).count();
        if (3..=FENCE_MARKER_MAX).contains(&n) {
            return Some(std::iter::repeat_n(ch, n).collect());
        }
    }
    None
}

/// Does `line` close a fence opened with `open`? CommonMark: only a line that is the same
/// character repeated at least as many times, followed by whitespace alone (no info string).
fn fence_close(open: &str, line: &str) -> bool {
    let trimmed = line.trim();
    let ch = open.chars().next().unwrap_or('`');
    let n = trimmed.chars().take_while(|c| *c == ch).count();
    n >= open.chars().count() && trimmed[n..].trim().is_empty()
}

/// Split into paragraph blocks, never on blank lines inside a code fence. Blocks keep their own
/// trailing newlines when present.
fn split_blocks(text: &str) -> Vec<String> {
    let mut blocks: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut fence: Option<String> = None;
    for line in text.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\n', '\r']);
        let trimmed = stripped.trim();
        if let Some(marker) = fence_marker(stripped) {
            match &fence {
                None => fence = Some(marker),
                Some(open) if fence_close(open, stripped) => fence = None,
                Some(_) => {}
            }
        }
        if trimmed.is_empty() && fence.is_none() {
            if !current.is_empty() {
                blocks.push(std::mem::take(&mut current));
            }
            continue;
        }
        current.push_str(line);
    }
    if !current.is_empty() {
        blocks.push(current);
    }
    blocks
}

fn marker_line(marker: &str) -> String {
    format!("{marker}\n")
}

/// Split one oversized block at line boundaries, closing and reopening an open code fence at
/// each split so no part ever breaks inside a fence. A single line longer than the budget is
/// hard-cut at a UTF-8 character boundary.
fn split_block_lines(block: &str, budget: usize, bodies: &mut Vec<String>, current: &mut String) {
    let mut fence: Option<String> = None;
    for line in block.split_inclusive('\n') {
        let stripped = line.trim_end_matches(['\n', '\r']);
        let opens = fence_marker(stripped);
        let is_fence_toggle = match &fence {
            None => opens.is_some(),
            Some(open) => fence_close(open, stripped),
        };
        let line_len = line.len();
        // How much room is left in the current body, reserving a closing fence if one is open.
        let close_reserve = fence.as_ref().map_or(0, |m| marker_line(m).len());
        let fits = !current.is_empty() && current.len() + line_len + close_reserve <= budget;
        if !fits {
            if !current.is_empty() {
                if let Some(m) = &fence {
                    current.push_str(&marker_line(m));
                }
                bodies.push(std::mem::take(current));
                if let Some(m) = &fence {
                    current.push_str(&marker_line(m));
                }
            } else if let Some(m) = &fence {
                // current empty inside a fence: open it
                current.push_str(&marker_line(m));
            }
        }
        if line_len <= budget.saturating_sub(current.len() + close_reserve) {
            current.push_str(line);
            if is_fence_toggle {
                fence = match &fence {
                    None => opens,
                    Some(_) => None,
                };
            }
            continue;
        }
        // A single huge line: cut at char boundaries. Close/reopen fences around each cut.
        let mut rest: &str = line;
        while !rest.is_empty() {
            let close_reserve = fence.as_ref().map_or(0, |m| marker_line(m).len());
            let avail = budget.saturating_sub(current.len() + close_reserve).max(1);
            let mut cut = 0usize;
            for (idx, ch) in rest.char_indices() {
                if idx + ch.len_utf8() > avail {
                    break;
                }
                cut = idx + ch.len_utf8();
            }
            if cut == 0 {
                cut = rest.chars().next().map_or(rest.len(), char::len_utf8);
            }
            current.push_str(&rest[..cut]);
            rest = &rest[cut..];
            if !rest.is_empty() {
                if let Some(m) = &fence {
                    // the hard cut ends mid-line: a closing fence must start on its own line
                    if !current.ends_with('\n') {
                        current.push('\n');
                    }
                    current.push_str(&marker_line(m));
                }
                bodies.push(std::mem::take(current));
                if let Some(m) = &fence {
                    current.push_str(&marker_line(m));
                }
            }
        }
        if is_fence_toggle {
            fence = match &fence {
                None => opens,
                Some(_) => None,
            };
        }
    }
}

/// Split `text` for Matrix when it exceeds `max_bytes`. Returns one part when it fits (no part
/// markers); otherwise parts at paragraph then line boundaries, never inside a code fence, with
/// `(i/n)` markers only when split. A hostile message cannot become unboundedly many parts
/// (issue #121 G14): past [`MAX_PARTS`] the tail is dropped and the last part says so.
pub fn split_message(text: &str, max_bytes: usize) -> Vec<String> {
    let parts = split_all(text, max_bytes);
    if parts.len() <= MAX_PARTS {
        return parts;
    }
    // end the last allowed part within the event budget (joining the tail would exceed
    // Matrix's event limit)
    const TRUNCATED_TEXT: &str = "\n… (truncated)";
    let mut kept: Vec<String> = parts[..MAX_PARTS - 1].to_vec();
    let source = &parts[MAX_PARTS - 1];
    let max_body = max_bytes.saturating_sub(TRUNCATED_TEXT.len());
    let mut cut = source.len().min(max_body);
    while cut > 0 && !source.is_char_boundary(cut) {
        cut -= 1;
    }
    loop {
        let candidate = format!("{}{}", &source[..cut], TRUNCATED_TEXT);
        if (candidate.len() <= max_bytes && fits_event_budget(&candidate)) || cut == 0 {
            kept.push(candidate);
            break;
        }
        cut = cut * 3 / 4;
        while cut > 0 && !source.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    kept
}

/// Every part of `text`, however many they are.
fn split_all(text: &str, max_bytes: usize) -> Vec<String> {
    if text.is_empty() {
        return Vec::new();
    }
    if text.len() <= max_bytes && fits_event_budget(text) {
        return vec![text.to_string()];
    }
    // reserve room for a `(100/100)\n` marker on every part
    let mut budget = max_bytes.saturating_sub(16).max(32);
    loop {
        let bodies = split_bodies(text, budget);
        let n = bodies.len();
        let marked: Vec<String> = if n <= 1 {
            bodies
        } else {
            bodies
                .into_iter()
                .enumerate()
                .map(|(i, body)| format!("({}/{})\n{body}", i + 1, n))
                .collect()
        };
        if marked.iter().all(|p| fits_event_budget(p)) || budget <= 128 {
            return marked;
        }
        budget = (budget * 3 / 4).max(64);
    }
}

/// Split `text` into raw bodies (before part markers) at `budget` bytes.
fn split_bodies(text: &str, budget: usize) -> Vec<String> {
    let mut bodies: Vec<String> = Vec::new();
    let mut current = String::new();
    for block in split_blocks(text) {
        let sep = if current.is_empty() { "" } else { "\n\n" };
        let trimmed_block = block.trim_end_matches('\n');
        if current.len() + sep.len() + trimmed_block.len() <= budget {
            current.push_str(sep);
            current.push_str(trimmed_block);
        } else {
            if !current.is_empty() {
                bodies.push(std::mem::take(&mut current));
            }
            if trimmed_block.len() <= budget {
                current.push_str(trimmed_block);
            } else {
                split_block_lines(&block, budget, &mut bodies, &mut current);
            }
        }
    }
    if !current.is_empty() {
        bodies.push(current);
    }
    let _ = budget;
    bodies
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::events::{Question, QuestionOption};
    use serde_json::json;

    #[test]
    fn short_text_is_one_part_with_no_marker() {
        assert_eq!(split_message("hello", MAX_MESSAGE_BYTES), vec!["hello"]);
        let short = "a".repeat(MAX_MESSAGE_BYTES);
        assert_eq!(split_message(&short, MAX_MESSAGE_BYTES).len(), 1);
    }

    #[test]
    fn large_text_splits_at_paragraphs_and_marks_the_parts() {
        let para = "x".repeat(600);
        let text = (0..10)
            .map(|_| para.clone())
            .collect::<Vec<_>>()
            .join("\n\n");
        let parts = split_message(&text, 1300);
        assert!(parts.len() > 1);
        for (i, p) in parts.iter().enumerate() {
            assert!(p.starts_with(&format!("({}/{})\n", i + 1, parts.len())));
            assert!(p.len() <= 1300 + 16, "{} > 1300", p.len());
        }
        // paragraphs are not broken mid-line: every body is whole paragraphs
        for p in &parts {
            let body = p.split_once('\n').unwrap().1;
            for para in body.split("\n\n") {
                assert!(!para.is_empty());
            }
        }
    }

    #[test]
    fn a_fence_line_with_an_info_string_never_closes_the_fence_on_split() {
        let line = "x".repeat(60);
        let body = (0..8).map(|_| line.as_str()).collect::<Vec<_>>().join("\n");
        let text = format!("```md\n{body}\n```rust\n{body}\n```\n");
        let parts = split_message(&text, 400);
        assert!(
            parts.len() > 2,
            "test needs multiple parts: {}",
            parts.len()
        );
        for part in &parts {
            let mut open: Option<String> = None;
            for line in part.lines() {
                if let Some(marker) = fence_marker(line) {
                    match &open {
                        None => open = Some(marker),
                        Some(open_marker) if fence_close(open_marker, line) => open = None,
                        Some(_) => {}
                    }
                }
            }
            assert!(open.is_none(), "unbalanced fences in part: {part:?}");
        }
        let with_info: Vec<_> = parts.iter().filter(|p| p.contains("```rust")).collect();
        assert_eq!(with_info.len(), 1, "the info line stays in one part");
    }

    #[test]
    fn splitting_never_breaks_inside_a_code_fence() {
        let code = (0..40)
            .map(|i| format!("line {i} of the code\n"))
            .collect::<String>();
        let text = format!("Intro\n\n```rust\n{code}```\n\nOutro");
        let parts = split_message(&text, 400);
        assert!(parts.len() > 1);
        let mut total_fences = 0;
        for p in &parts {
            let body = p.split_once('\n').unwrap().1;
            let fences = body
                .lines()
                .filter(|l| l.trim_start().starts_with("```"))
                .count();
            assert_eq!(fences % 2, 0, "unbalanced fence in part:\n{body}");
            total_fences += fences / 2;
        }
        assert!(total_fences >= 1);
        // every code line is present exactly once
        let all: String = parts
            .iter()
            .map(|p| p.split_once('\n').unwrap().1.to_string())
            .collect::<Vec<_>>()
            .join("\n");
        for i in 0..40 {
            assert_eq!(all.matches(&format!("line {i} of the code")).count(), 1);
        }
    }

    #[test]
    fn a_huge_line_inside_a_fence_keeps_fences_balanced() {
        let code = "a".repeat(3000);
        let text = format!("```\n{code}\n```\n");
        let parts = split_message(&text, 400);
        assert!(parts.len() > 2, "test needs multiple parts");
        let mut rebuilt = String::new();
        for part in &parts {
            let mut lines = part.lines().peekable();
            if lines.peek().is_some_and(|l| {
                l.starts_with('(') && l.ends_with(')') && l[1..l.len() - 1].contains('/')
            }) {
                lines.next();
            }
            let mut fences = 0usize;
            for line in lines {
                if line.trim() == "```" {
                    fences += 1;
                } else {
                    rebuilt.push_str(line);
                }
            }
            assert_eq!(fences % 2, 0, "unbalanced fence in part:\n{part}");
        }
        assert_eq!(rebuilt, code, "the code text reassembles");
    }

    #[test]
    fn a_single_huge_line_is_hard_cut() {
        let line = "é".repeat(1000); // 2000 bytes
        let parts = split_message(&line, 300);
        assert!(parts.len() > 1);
        let rebuilt: String = parts
            .iter()
            .map(|p| p.split_once('\n').unwrap().1.to_string())
            .collect();
        assert_eq!(rebuilt, line);
    }

    #[test]
    fn changes_block_lists_up_to_10_files_and_24_lines_and_counts_the_rest() {
        let files: Vec<ChangeEntry> = (0..12)
            .map(|i| ChangeEntry {
                path: format!("Notes/{i}.md"),
                added: 2,
                removed: 1,
            })
            .collect();
        let changes = ChangesBlock {
            turn_id: "t1".into(),
            files,
        };
        let text = changes_text(&changes, Some(&["+new line".into(), "-old line".into()])).unwrap();
        assert!(text.starts_with("Changed 12 notes"));
        assert_eq!(text.matches("Notes/").count(), 10);
        assert!(text.contains("+2 −1 Notes/0.md"));
        assert!(text.contains("```diff"));
        assert!(text.contains("+new line"));
        assert!(text.contains("\nand 2 more\n"), "{text}");
        assert!(!text.contains("more line"));
        assert!(text.lines().filter(|l| l.starts_with(['+', '-'])).count() <= 12);

        // a large change shows its first lines and counts the others
        let big = ChangesBlock {
            turn_id: "t2".into(),
            files: vec![ChangeEntry {
                path: "a.md".into(),
                added: 200,
                removed: 0,
            }],
        };
        let lines: Vec<String> = (0..200).map(|i| format!("+{i}")).collect();
        let text = changes_text(&big, Some(&lines)).unwrap();
        assert!(text.starts_with("Changed 1 note\n"), "{text}");
        let fenced = text.split("```diff\n").nth(1).unwrap();
        let body = fenced.split("```").next().unwrap();
        assert_eq!(body.lines().count(), CHANGES_EXCERPT_LINES_MAX);
        assert!(text.ends_with("… 176 more lines"), "{text}");
        // no excerpt: the counts stand alone, and nothing points at the desktop
        for none in [None, Some(&[][..])] {
            let text = changes_text(&big, none).unwrap();
            assert_eq!(text, "Changed 1 note\n+200 −0 a.md");
        }
    }

    #[test]
    fn raw_tags_are_escaped_outside_code_only_and_never_twice() {
        for (text, escaped) in [
            ("Use a Vec<String> here.", "Use a Vec\\<String> here."),
            ("Use `Vec<String>` here.", "Use `Vec<String>` here."),
            ("``a ` <b>`` <c>", "``a ` <b>`` \\<c>"),
            ("a ` half <b>", "a ` half \\<b>"),
            // a span never crosses a paragraph
            ("a `<b>\n\n<c>` d", "a `\\<b>\n\n\\<c>` d"),
            // nor from one list item, heading or quote into the next line's block
            ("- a ` b\n- <c> ` d", "- a ` b\n- \\<c> ` d"),
            ("1. a ` b\n2) <c> `", "1. a ` b\n2) \\<c> `"),
            ("# a ` b\n<c> `", "# a ` b\n\\<c> `"),
            ("a ` b\n> <c> `", "a ` b\n> \\<c> `"),
            ("a `b\n<c>` d", "a `b\n<c>` d"),
            ("\\<b\\> and \\\\<b>", "\\<b\\> and \\\\\\<b>"),
            ("\\` <b> `", "\\` \\<b> `"),
            (
                "```rust\nVec<u8>\n```\n<x>\n",
                "```rust\nVec<u8>\n```\n\\<x>\n",
            ),
            ("~~~\n<a>\n~~~", "~~~\n<a>\n~~~"),
            ("é<ü>", "é\\<ü>"),
            ("ends with \\", "ends with \\"),
            ("", ""),
        ] {
            assert_eq!(escape_raw_html(text), escaped, "{text:?}");
        }
    }

    #[test]
    fn approval_card_never_truncates_shell_and_sends_a_long_request_ahead_of_its_card() {
        let big = "a".repeat(APPROVAL_CARD_MAX_CHARS + 10);
        let shell_input = json!({ "command": big });
        assert_eq!(
            approval_card("Bash", None, &shell_input, true),
            ApprovalOutcome::TooLongShell
        );
        // the exact boundary fits
        let at_cap = "a".repeat(APPROVAL_CARD_MAX_CHARS);
        assert!(matches!(
            approval_card("Bash", None, &json!({"command": at_cap}), true),
            ApprovalOutcome::Card(ApprovalCard {
                approvable: true,
                truncated: false,
                ..
            })
        ));

        let other = json!({ "text": big });
        match approval_card("Write", Some("Write a file"), &other, false) {
            ApprovalOutcome::Card(card) => {
                assert!(card.approvable);
                assert!(!card.truncated);
                assert!(card
                    .body
                    .starts_with("Permission: Write\nThe full request is above."));
                assert!(card.body.len() < 300);
                let lead = card.lead.concat();
                assert!(lead.contains("Write a file"));
                assert!(lead.contains(&big), "every argument is shown");
            }
            _ => panic!("expected a card"),
        }
        // past the part cap nothing hidden can be approved
        let huge = json!({ "text": "a".repeat(MAX_PARTS * MAX_MESSAGE_BYTES) });
        match approval_card("Write", None, &huge, false) {
            ApprovalOutcome::Card(card) => {
                assert!(!card.approvable);
                assert!(card.truncated);
                assert!(card.lead.is_empty());
                assert!(card.body.contains(TRUNCATED_CARD));
                assert!(card.body.contains("Permission: Write"));
                assert!(card.body.len() <= MAX_MESSAGE_BYTES);
            }
            _ => panic!("expected a truncated card"),
        }
        let small = approval_card("Write", None, &json!({"file_path": "a.md"}), false);
        match small {
            ApprovalOutcome::Card(card) => {
                assert!(card.approvable);
                assert!(!card.truncated);
                assert!(card.body.contains("✅"));
                assert!(card.body.contains("❌"));
            }
            _ => panic!("expected a card"),
        }
    }

    #[test]
    fn question_card_numbers_options_and_shows_headers() {
        let q = Question {
            question: "Which fruit?".into(),
            header: "Fruit".into(),
            multi_select: false,
            options: vec![
                QuestionOption {
                    label: "Apple".into(),
                    description: "Red".into(),
                    preview: None,
                },
                QuestionOption {
                    label: "Pear".into(),
                    description: String::new(),
                    preview: None,
                },
            ],
        };
        let text = question_card(std::slice::from_ref(&q));
        assert!(text.contains("Fruit"));
        assert!(text.contains("Which fruit?"));
        assert!(text.contains("1. Apple — Red"));
        assert!(text.contains("2. Pear"));
        assert!(text.contains("Reply with an option number (1). No free text."));
        // one multi-select question asks for option numbers only (no letter tokens)
        let multi = Question {
            multi_select: true,
            ..q.clone()
        };
        let card = question_card(std::slice::from_ref(&multi));
        assert!(card.contains("Reply with option numbers, e.g. 1 2. No free text."));
        assert!(!card.contains("1a 2b"));
        let two = question_card(&[q.clone(), q]);
        assert!(two.contains("1a. Apple"));
        assert!(two.contains("2b. Pear"));
        assert!(two.contains("Reply with <question><letter> tokens (1a 2b). No free text."));
    }

    #[test]
    fn secret_line_names_only_the_secret() {
        let line = secret_request_text(&["github-token".into()]);
        assert_eq!(
            line,
            "The agent needs github-token. Never send it here: open this chat on the desktop to \
         enter it, or send !stop."
        );
    }

    #[test]
    fn cards_are_bounded_to_one_message_in_bytes() {
        // 6000 emoji in the description and in a non-shell argument: both stay <= 16 KiB
        let emoji_desc = "😀".repeat(6000);
        let outcome = approval_card(
            "Edit",
            Some(&emoji_desc),
            &json!({"file_path": "a.md"}),
            false,
        );
        match outcome {
            ApprovalOutcome::Card(card) => {
                assert!(card.body.len() <= MAX_MESSAGE_BYTES, "{}", card.body.len());
                assert!(card.approvable && !card.lead.is_empty());
                assert!(card.lead.iter().all(|p| fits_event_budget(p)));
            }
            other => panic!("expected a card: {other:?}"),
        }
        let emoji_args = "😀".repeat(6000);
        match approval_card("Write", None, &json!({"content": emoji_args}), false) {
            ApprovalOutcome::Card(card) => {
                assert!(card.body.len() <= MAX_MESSAGE_BYTES, "{}", card.body.len());
                assert!(card.approvable && !card.lead.is_empty());
                assert!(card.lead.iter().all(|p| fits_event_budget(p)));
            }
            other => panic!("expected a card: {other:?}"),
        }
        assert!(matches!(
            approval_card(
                "Edit",
                None,
                &json!({"file_path": "a.md"}),
                false
            ),
            ApprovalOutcome::Card(card) if card.approvable && card.body.len() <= MAX_MESSAGE_BYTES
        ));
        // a shell command over the byte cap (but under the char cap) is still auto-denied
        assert!(matches!(
            approval_card("Bash", Some(&emoji_desc), &json!({"command": "ls"}), true),
            ApprovalOutcome::TooLongShell
        ));
        assert!(matches!(
            approval_card("Bash", None, &json!({"command": "😀".repeat(6000)}), true),
            ApprovalOutcome::TooLongShell
        ));
        // a huge question card is one message too
        let q = Question {
            question: "Q".into(),
            header: "H".into(),
            multi_select: false,
            options: vec![QuestionOption {
                label: "😀".repeat(9000),
                description: String::new(),
                preview: None,
            }],
        };
        let card = question_card(&[q]);
        assert!(card.len() <= MAX_MESSAGE_BYTES, "{}", card.len());
        assert!(card.ends_with(TRUNCATED_QUESTION));
    }

    #[test]
    fn a_hostile_backtick_run_does_not_explode_the_splitter() {
        for (name, text) in [
            (
                "8184 ticks + 20000",
                format!("{}\n{}\n", "`".repeat(8184), "x".repeat(20_000)),
            ),
            ("17000 ticks", format!("{}\n", "`".repeat(17_000))),
            (
                "17000 ticks + 100",
                format!("{}\n{}\n", "`".repeat(17_000), "x".repeat(100)),
            ),
            (
                "4000 ticks + 20000",
                format!("{}\n{}\n", "`".repeat(4000), "x".repeat(20_000)),
            ),
        ] {
            let parts = split_message(&text, MAX_MESSAGE_BYTES);
            assert!(parts.len() <= MAX_PARTS, "{name}: {} parts", parts.len());
            for part in &parts {
                assert!(
                    fits_event_budget(part) || part.len() <= 256,
                    "{name}: a part exceeds the event budget ({} bytes)",
                    part.len()
                );
            }
        }
        let parts = split_message(
            &format!("{}\n{}\n", "`".repeat(8184), "x".repeat(20_000)),
            MAX_MESSAGE_BYTES,
        );
        assert!(parts.len() < 10, "{} parts", parts.len());
    }

    #[test]
    fn a_card_edit_is_short_and_fences_are_longer_than_any_run_inside() {
        let body = safe_fence("", "a ``` b");
        assert!(body.starts_with("````\n"));
        assert!(body.trim_end().ends_with("````"));
        let edit = card_edit_body("Permission: Bash\n\n```\nls\n```", "Allowed");
        assert!(edit.ends_with("Allowed"));
        assert!(edit.len() < 600);
        assert!(!edit.contains("ls"));
    }

    #[test]
    fn a_message_over_max_parts_stays_within_budget_and_ends_with_a_truncation_notice() {
        let text = format!("{}\n", "a".repeat(1_500_000));
        let parts = split_message(&text, MAX_MESSAGE_BYTES);
        assert!(parts.len() <= MAX_PARTS, "{} parts", parts.len());
        assert!(!parts.is_empty());
        for (i, part) in parts.iter().enumerate() {
            assert!(
                fits_event_budget(part),
                "part {i} over budget: {}",
                part.len()
            );
        }
        assert!(
            parts.last().unwrap().ends_with("… (truncated)"),
            "{:?}",
            parts
                .last()
                .unwrap()
                .chars()
                .rev()
                .take(40)
                .collect::<String>()
        );
    }
}
