//! The managed block of the vault's `.gitignore` (spec "What is synced"): Writer owns only the
//! lines between `# writer:begin` and `# writer:end`; the user's own lines are never touched.
//! Pure text in, text out ([`apply`]), so it is idempotent by construction; [`ensure`] is the one
//! file write.

use std::io;
use std::path::Path;

pub const BEGIN: &str = "# writer:begin";
pub const END: &str = "# writer:end";

/// Device-local state that never syncs.
pub const LINES: &[&str] = &[
    ".obsidian/workspace*.json",
    ".obsidian/cache",
    ".writer/index/",
    ".writer/cache/",
    ".writer/git/",
    ".trash/",
    "node_modules/",
    ".DS_Store",
    "Thumbs.db",
];

/// A line of the managed links of `.claude/skills` (`managed_skills::claude_folder`): a path
/// below a `.claude/skills/` folder, the vault's or a project's.
pub fn is_skill_link(line: &str) -> bool {
    line.contains(".claude/skills/")
}

/// The lines inside the block that are not the fixed ones and survive a rewrite: the "Never sync
/// this plugin" lines (`.obsidian/plugins/<id>/data.json`) and the managed skill links
/// ([`set_skill_links`]); any other line in the block is Writer's and is replaced.
fn extras(existing: &str) -> Vec<String> {
    block_lines(existing)
        .into_iter()
        .filter(|t| super::plugin_scan::plugin_of(t).is_some() || is_skill_link(t))
        .map(String::from)
        .collect()
}

/// A managed block holding `lines`, markers included, newline-terminated: the one shape both
/// blocks (`.gitignore`, `.gitattributes`) are written in.
pub(super) fn block_of<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    let mut out = format!("{BEGIN}\n");
    for l in lines {
        out.push_str(l);
        out.push('\n');
    }
    out.push_str(END);
    out.push('\n');
    out
}

fn block(extra: &[String]) -> String {
    block_of(
        LINES
            .iter()
            .copied()
            .chain(extra.iter().map(String::as_str)),
    )
}

/// `existing` with the managed block present and current: replaced in place when there is one,
/// appended (after a blank line) when there is not. Every other line is byte for byte as it was.
pub fn apply(existing: &str) -> String {
    replace_block(existing, &block(&extras(existing)))
}

/// `existing` with the block between [`BEGIN`] and [`END`] replaced by `wanted` (which carries both
/// markers and ends with a newline), or appended after a blank line when there is none. The one
/// splice of every managed block (`.gitignore` here, `.gitattributes` for LFS): lines outside the
/// markers are never touched.
pub(super) fn replace_block(existing: &str, wanted: &str) -> String {
    let lines: Vec<&str> = existing.split_inclusive('\n').collect();
    let begin = lines.iter().position(|l| l.trim_end() == BEGIN);
    let end = begin.and_then(|b| {
        lines[b..]
            .iter()
            .position(|l| l.trim_end() == END)
            .map(|e| b + e)
    });
    match (begin, end) {
        (Some(b), Some(e)) => {
            let mut out: String = lines[..b].concat();
            out.push_str(wanted);
            out.push_str(&lines[e + 1..].concat());
            out
        }
        _ => {
            let mut out = existing.to_string();
            if !out.is_empty() {
                if !out.ends_with('\n') {
                    out.push('\n');
                }
                out.push('\n');
            }
            out.push_str(wanted);
            out
        }
    }
}

/// The lines between the markers (none without a complete block).
pub(super) fn block_lines(text: &str) -> Vec<&str> {
    let mut inside = false;
    let mut out = Vec::new();
    for l in text.lines() {
        let t = l.trim_end();
        if t == BEGIN {
            inside = true;
        } else if t == END {
            if inside {
                return out;
            }
        } else if inside {
            out.push(t);
        }
    }
    Vec::new()
}

/// Adds `line` to the managed block (once). The block is written first when the file has none.
pub fn add_line(root: &Path, line: &str) -> io::Result<()> {
    let path = root.join(".gitignore");
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let current = apply(&existing);
    if extras(&current).iter().any(|l| l == line) {
        return if current == existing {
            Ok(())
        } else {
            std::fs::write(&path, current)
        };
    }
    let lines: Vec<&str> = current.split_inclusive('\n').collect();
    let end = lines
        .iter()
        .position(|l| l.trim_end() == END)
        .unwrap_or(lines.len());
    let mut out: String = lines[..end].concat();
    out.push_str(line);
    out.push('\n');
    out.push_str(&lines[end..].concat());
    std::fs::write(path, out)
}

/// Can `line` be a `.gitignore` line that means exactly this path? A control character, a leading
/// `#` or `!`, a glob character, a backslash or a trailing space would mean something else (or
/// nothing), so the line is not written. The one rule: the owner of the file applies it to what
/// any contributor asks for.
pub fn is_literal_line(line: &str) -> bool {
    !line.is_empty()
        && !line.starts_with(['#', '!'])
        && !line.ends_with(' ')
        && !line.chars().any(|c| c.is_control() || "*?[]\\".contains(c))
}

/// Makes the skill-link lines of the managed block exactly `lines` (vault-relative paths of the
/// links Writer made under `.claude/skills`, so devices that cannot follow links never sync
/// them), keeping every other line. Git's own write, for a vault it has set up
/// ([`crate::git::api::IGNORE_LINES`]); it never creates the block, and writes nothing when there
/// are no lines and none of ours to drop. Returns whether the file changed.
pub fn set_skill_links(root: &Path, lines: &[String]) -> io::Result<bool> {
    let path = root.join(".gitignore");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    // never creates the block: with nothing to add and no line of ours to drop, the file is
    // not touched, and without a block there is nothing to extend
    if !has_block(&existing)
        || (!lines.iter().any(|l| is_literal_line(l))
            && !block_lines(&existing).iter().any(|l| is_skill_link(l)))
    {
        return Ok(false);
    }
    let kept: Vec<String> = extras(&existing)
        .into_iter()
        .filter(|l| !is_skill_link(l))
        .collect();
    let mut all: Vec<&str> = LINES.to_vec();
    all.extend(kept.iter().map(String::as_str));
    let mut links: Vec<&str> = lines
        .iter()
        .map(String::as_str)
        .filter(|l| is_literal_line(l))
        .collect();
    links.sort_unstable();
    links.dedup();
    all.extend(links);
    let updated = replace_block(&existing, &block_of(all));
    if updated == existing {
        return Ok(false);
    }
    std::fs::write(&path, updated)?;
    Ok(true)
}

/// Does the file hold the block, whatever its lines?
pub fn has_block(text: &str) -> bool {
    text.lines().any(|l| l.trim_end() == BEGIN) && text.lines().any(|l| l.trim_end() == END)
}

/// Writes the block into `<root>/.gitignore`; returns whether the file changed.
pub fn ensure(root: &Path) -> io::Result<bool> {
    let path = root.join(".gitignore");
    let existing = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let updated = apply(&existing);
    if updated == existing {
        return Ok(false);
    }
    std::fs::write(&path, updated)?;
    Ok(true)
}

/// Is a vault-relative path device-local state, one the managed block ignores? The cadence uses
/// it so a write to `.obsidian/workspace.json` (rewritten all the time) never resets the quiet
/// timer. A small matcher for the shapes in [`LINES`], not a gitignore engine.
pub fn device_local(rel: &str) -> bool {
    if rel == ".git" || rel.starts_with(".git/") {
        return true;
    }
    LINES.iter().any(|p| matches(p, rel))
}

fn matches(pattern: &str, rel: &str) -> bool {
    if let Some(dir) = pattern.strip_suffix('/') {
        return rel == dir || rel.starts_with(pattern);
    }
    if let Some((head, tail)) = pattern.split_once('*') {
        return rel.starts_with(head) && rel.ends_with(tail) && !rel[head.len()..].contains('/');
    }
    if !pattern.contains('/') {
        return rel.rsplit('/').next() == Some(pattern);
    }
    rel == pattern || rel.starts_with(&format!("{pattern}/"))
}
