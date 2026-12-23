//! The notes a branch summary links (ADR 2026-12-01 addendum): what the chat worked on, listed
//! by Writer from the note's own record, never by the agent, so the links are right whichever
//! way the summary was made. Tauri-free and backend-neutral: the tools that read a file are the
//! tools with the `read` role (one file's content, not a directory listing) in the backend's table (`shared/agent-tools/<backend>.json`), no tool is
//! named here.
//!
//! Groups, in this order: `Changed` (the turns' `writer:changes`; a deleted file is plain text),
//! `Read` (the path argument of each call of a tool with the `read` role), `Attached` (the notes a user message's
//! context line names: @ mentions, attachments, quote sources) and `Chat` (the parent note). A
//! note appears once, in its first group; a group is capped and says "and N more". Link text is
//! the vault's own rule ([`PathIndex::shortest_text`]); a file outside the vault or in a hidden
//! folder is `code` text; a file that is gone is dropped from `Read` and `Attached`.
//!
//! Only paths leave the app, as the changed paths already did: no contents, no tool output. Nothing
//! here logs a path or a text.

use super::chat_store::{self, Turn};
use super::tool_table::{Role, ToolTable};
use crate::index::markdown::{scan_links, LinkKind};
use crate::index::resolve::PathIndex;
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;

/// The heading of the group of files the chat read.
const READ: &str = "Read";

/// Changed notes listed (the cap this list always had).
pub const MAX_CHANGED: usize = 40;
/// Read notes listed.
pub const MAX_READ: usize = 20;
/// Attached notes listed.
pub const MAX_ATTACHED: usize = 20;

/// What the notes list needs besides the chat: both optional, so a caller without them still
/// gets a list. Without the vault index the link text is the plain file name (the folder is
/// never added, and a file the index does not know is not told from one it does); without a tool
/// table (the backend is off) no `Read` group is derived.
#[derive(Default, Clone, Copy)]
pub struct Links<'a> {
    pub paths: Option<&'a PathIndex>,
    pub tools: Option<&'a ToolTable>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    /// `[[text]]`
    Link(String),
    /// A path that cannot be linked: outside the vault, hidden, or unknown to the index.
    Code(String),
    /// A changed file that no longer exists: plain text.
    Deleted(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Group {
    label: &'static str,
    items: Vec<Item>,
    /// Entries past the cap.
    more: usize,
}

/// The derived list: empty groups are not kept.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Notes {
    groups: Vec<Group>,
}

/// Where a path points relative to the vault.
enum Rel {
    Inside(String),
    /// The vault folder itself: nothing to list.
    Root,
    /// Not in the vault (kept as written, as `code` text).
    Outside,
}

struct Collector<'a> {
    root: &'a Path,
    src: &'a str,
    links: Links<'a>,
    seen: HashSet<String>,
}

impl Collector<'_> {
    /// A path as the vault names it.
    fn rel(&self, path: &str) -> Rel {
        let p = Path::new(path.trim());
        let rel = if p.is_absolute() {
            match p.strip_prefix(self.root) {
                Ok(r) => r,
                Err(_) => return Rel::Outside,
            }
        } else {
            p
        };
        let s = rel.to_string_lossy().replace('\\', "/");
        let s = s.trim_start_matches("./").trim_end_matches('/').to_string();
        if s.is_empty() {
            Rel::Root
        } else if s.split('/').any(|c| c == "..") {
            Rel::Outside
        } else {
            Rel::Inside(s)
        }
    }

    fn item(&self, rel: &str) -> Item {
        if rel.split('/').any(|c| c.starts_with('.')) {
            return Item::Code(rel.to_string());
        }
        match self.links.paths {
            Some(idx) => {
                // the full path resolves to itself exactly when the index has the file
                if idx.resolve(self.src, rel, LinkKind::Wikilink).as_deref() == Some(rel) {
                    Item::Link(idx.shortest_text(self.src, rel, LinkKind::Wikilink, false, true))
                } else {
                    Item::Code(rel.to_string())
                }
            }
            // no index: the plain file name (comment and test pin it)
            None => Item::Link(plain_name(rel)),
        }
    }

    /// The file a context link names, as a path of the vault, if it exists.
    fn existing(&self, raw: &str) -> Option<String> {
        if let Some(idx) = self.links.paths {
            return idx.resolve(self.src, raw, LinkKind::Wikilink);
        }
        [raw.to_string(), format!("{raw}.md")]
            .into_iter()
            .find(|c| self.root.join(c).is_file())
    }

    /// Adds `item` for `rel` to `items` unless the note is already listed or the cap is reached.
    fn push(&mut self, rel_key: String, item: Item, cap: usize, g: &mut Group) {
        if !self.seen.insert(rel_key) {
            return;
        }
        if g.items.len() < cap {
            g.items.push(item);
        } else {
            g.more += 1;
        }
    }
}

/// `Plan` for `a/Plan.md`, `run.py` for `src/run.py`.
fn plain_name(rel: &str) -> String {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.strip_suffix(".md").unwrap_or(name).to_string()
}

fn group(label: &'static str) -> Group {
    Group {
        label,
        items: Vec::new(),
        more: 0,
    }
}

/// The notes of `turns` (the chat up to the branch point). `src` is the parent's note path (the
/// place the links are resolved from), `root` the vault.
pub fn derive(root: &Path, src: &str, turns: &[Turn], links: Links<'_>) -> Notes {
    let mut c = Collector {
        root,
        src,
        links,
        seen: HashSet::new(),
    };
    let mut groups = Vec::new();

    // Changed: from `writer:changes`, every status, deleted files as plain text; a file changed
    // again later (deleted, then created) has its latest status
    let mut latest: Vec<(String, Rel, bool)> = Vec::new();
    for t in turns {
        let Some(Value::Array(files)) = t.changes.as_ref().and_then(|c| c.get("files")) else {
            continue;
        };
        for f in files {
            let Some(path) = f.get("path").and_then(Value::as_str) else {
                continue;
            };
            let deleted = f.get("status").and_then(Value::as_str) == Some("deleted");
            let rel = c.rel(path);
            let key = match &rel {
                Rel::Inside(r) => r.clone(),
                Rel::Root => continue,
                Rel::Outside => path.to_string(),
            };
            match latest.iter_mut().find(|(k, _, _)| *k == key) {
                Some(entry) => *entry = (key, rel, deleted),
                None => latest.push((key, rel, deleted)),
            }
        }
    }
    let mut changed = group("Changed");
    for (key, rel, deleted) in latest {
        let item = match rel {
            _ if deleted => Item::Deleted(key.clone()),
            Rel::Inside(r) => c.item(&r),
            _ => Item::Code(key.clone()),
        };
        c.push(key, item, MAX_CHANGED, &mut changed);
    }
    groups.push(changed);

    // the files read: the path argument of each call of a tool of kind `read`
    let mut read = group(READ);
    if let Some(tools) = c.links.tools {
        for t in turns {
            let Some(Value::Array(calls)) = &t.tools else {
                continue;
            };
            for call in calls {
                let Some(name) = call.get("tool").and_then(Value::as_str) else {
                    continue;
                };
                if tools.role(name) != Some(Role::Read) {
                    continue;
                }
                let Some(path) = call.get("input").and_then(|i| tools.primary_arg(name, i)) else {
                    continue;
                };
                let (key, item) = match c.rel(path) {
                    Rel::Root => continue,
                    // a file that is gone is dropped
                    Rel::Inside(r) if !root.join(&r).is_file() => continue,
                    Rel::Inside(r) => {
                        let item = c.item(&r);
                        (r, item)
                    }
                    // an outside file cannot be told: kept as written
                    Rel::Outside => (path.to_string(), Item::Code(path.to_string())),
                };
                c.push(key, item, MAX_READ, &mut read);
            }
        }
    }
    groups.push(read);

    // Attached: the notes the user messages' context lines name
    let mut attached = group("Attached");
    for t in turns.iter().filter(|t| t.role == chat_store::Role::User) {
        let Some(ctx) = &t.context else { continue };
        for l in scan_links(ctx) {
            if l.kind != LinkKind::Wikilink || l.raw.is_empty() {
                continue;
            }
            let Some(rel) = c.existing(&l.raw) else {
                continue;
            };
            let item = c.item(&rel);
            c.push(rel, item, MAX_ATTACHED, &mut attached);
        }
    }
    groups.push(attached);

    // Chat: the parent note
    let mut chat = group("Chat");
    if let Some(link) = chat_store::link_to(Path::new(src)) {
        if let Some(text) = link.strip_prefix("[[").and_then(|l| l.strip_suffix("]]")) {
            chat.items.push(Item::Link(text.to_string()));
        }
    }
    groups.push(chat);

    groups.retain(|g| !g.items.is_empty() || g.more > 0);
    Notes { groups }
}

/// The agent's text without a `## Notes` section of its own, so Writer's is the only one. Only a
/// TRAILING section goes: the last `## Notes` heading outside a code fence, with no `# ` or `## `
/// heading after it. Any other text is returned as it is (a `## Notes` in the middle is content).
pub fn strip_own_notes(text: &str) -> String {
    let mut fenced = false;
    let mut last: Option<usize> = None;
    let mut heading_after = false;
    for (i, line) in text.lines().enumerate() {
        let t = line.trim_start();
        if t.starts_with("```") || t.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        if line.trim().eq_ignore_ascii_case("## notes") {
            last = Some(i);
            heading_after = false;
        } else if line.starts_with("# ") || line.starts_with("## ") {
            heading_after = true;
        }
    }
    match last {
        Some(i) if !heading_after => text
            .lines()
            .take(i)
            .collect::<Vec<_>>()
            .join("\n")
            .trim_end()
            .to_string(),
        _ => text.to_string(),
    }
}

impl Notes {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The groups as Markdown: one bold label and a bullet list each.
    pub fn groups_markdown(&self) -> String {
        let mut out = String::new();
        for g in &self.groups {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&format!("**{}**\n", g.label));
            for i in &g.items {
                match i {
                    Item::Link(t) => out.push_str(&format!("- [[{t}]]\n")),
                    Item::Code(p) => out.push_str(&format!("- `{p}`\n")),
                    Item::Deleted(p) => out.push_str(&format!("- {p} (deleted)\n")),
                }
            }
            if g.more > 0 {
                out.push_str(&format!("- and {} more\n", g.more));
            }
        }
        out
    }

    /// The `## Notes` section appended to the summary (the agent's or the replay).
    pub fn section(&self) -> String {
        if self.is_empty() {
            return String::new();
        }
        format!("\n\n## Notes\n\n{}", self.groups_markdown().trim_end())
    }

    /// `text` with the section after it (a pure append; the agent's own trailing section is
    /// [`strip_own_notes`]'s, for the agent's text only).
    pub fn append_to(&self, text: &str) -> String {
        format!("{}{}", text.trim_end(), self.section())
    }
}

#[cfg(test)]
impl Notes {
    /// A one-group notes list for the summary-bound tests.
    pub(crate) fn for_test(label: &'static str, links: Vec<String>) -> Self {
        Self {
            groups: vec![Group {
                label,
                items: links.into_iter().map(Item::Link).collect(),
                more: 0,
            }],
        }
    }
}

#[cfg(test)]
#[path = "branch_notes_tests.rs"]
mod tests;
