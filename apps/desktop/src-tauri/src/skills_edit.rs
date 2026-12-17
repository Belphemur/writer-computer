//! `skill_update`'s `edits` (ADR 2026-12-16, section 1): exact text replacements, resolved into a
//! [`skills_store::Update`] of whole texts before the one plan (`plan_update`), so the review card,
//! the validator and the staged swap are the ones every update goes through. Tauri-free.
//!
//! An edit is `{file, old, new, all}`: `file` defaults to `SKILL.md`, `all` to false. Edits apply in
//! order, each to the text the earlier ones left; matching is byte-exact. In `SKILL.md` an edit
//! changes the body only: the front matter keeps its one route, the tool's own parameters. No edit
//! is applied when one fails.

use crate::skills_store::{self, Current, Update};
use serde::Deserialize;

/// The file an edit names when it names none.
const SKILL_MD: &str = "SKILL.md";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    #[serde(default = "skill_md")]
    pub file: String,
    pub old: String,
    pub new: String,
    #[serde(default)]
    pub all: bool,
}

fn skill_md() -> String {
    SKILL_MD.to_string()
}

/// `edits=`: a JSON array of edits, at least one.
pub fn parse(text: &str) -> Result<Vec<Edit>, String> {
    let edits: Vec<Edit> = serde_json::from_str(text).map_err(|e| {
        format!("edits is a JSON array of {{\"file\", \"old\", \"new\", \"all\"}} objects: {e}")
    })?;
    if edits.is_empty() {
        return Err("edits is empty: give at least one".into());
    }
    Ok(edits)
}

/// What the edits carry in the call: their texts, counted by the one-call limit.
pub fn carried(edits: &[Edit]) -> usize {
    edits.iter().map(|e| e.old.len() + e.new.len()).sum()
}

/// The room an edited text has: `left`, the most bytes the result may hold, and `file`, the cap of
/// the whole file it is part of, which a refusal names (a `SKILL.md` body has what its front
/// matter leaves of the file's cap, none when the front matter alone is over it).
#[derive(Clone, Copy)]
struct Room {
    left: usize,
    file: usize,
}

/// Why edit number `n` (from 1) cannot apply to `text`, or the text after it. The result is held
/// to `room`, judged from the lengths before anything is allocated, so edits that grow a text (an
/// `all` that doubles each match) never build one past it.
fn apply_one(text: &str, n: usize, e: &Edit, room: Room) -> Result<String, String> {
    let at = |why: &str| format!("edit {n} ({}): {why}", e.file);
    if e.old.is_empty() {
        return Err(at("`old` is empty: give the exact text to replace"));
    }
    if e.old == e.new {
        return Err(at("`old` and `new` are the same: nothing would change"));
    }
    let count = match text.matches(e.old.as_str()).count() {
        0 => {
            return Err(at(
                "`old` was not found: the file changed or the text is not exact; read the file again",
            ))
        }
        1 => 1,
        many if e.all => many,
        many => {
            return Err(at(&format!(
                "`old` is found {many} times: give more surrounding text, or set all to replace every one"
            )))
        }
    };
    let after = count
        .checked_mul(e.new.len())
        .and_then(|grown| (text.len() - count * e.old.len()).checked_add(grown));
    if after.is_none_or(|len| len > room.left) {
        return Err(at(&format!(
            "the result would be over {} KiB, the most this file holds: change less in one edit",
            room.file / 1024
        )));
    }
    Ok(text.replace(&e.old, &e.new))
}

/// The edits applied in order to a file of the skill other than `SKILL.md`, all or none, the
/// result never over a skill file's limit ([`skills_store::MAX_FILE_BYTES`]). Pure: text in, text
/// out.
pub fn apply(text: &str, edits: &[(usize, &Edit)]) -> Result<String, String> {
    let room = Room {
        left: skills_store::MAX_FILE_BYTES,
        file: skills_store::MAX_FILE_BYTES,
    };
    edits
        .iter()
        .try_fold(text.to_string(), |t, (n, e)| apply_one(&t, *n, e, room))
}

/// The edits of `SKILL.md` applied to its body only. An `old` that is not in the body but is in the
/// front matter is an error that names the parameters that change it.
fn apply_to_skill_md(text: &str, edits: &[(usize, &Edit)]) -> Result<String, String> {
    let start = crate::skills_spec::body_start(text)
        .ok_or_else(|| "its SKILL.md has no front matter: fix it by hand first".to_string())?;
    let (front, body) = text.split_at(start);
    // the whole SKILL.md is held to its own cap: the body has what the front matter leaves
    let file = crate::skills_spec::MAX_SKILL_FILE_BYTES;
    let room = Room {
        left: file.saturating_sub(front.len()),
        file,
    };
    let mut now = body.to_string();
    for (n, e) in edits {
        now = apply_one(&now, *n, e, room).map_err(|why| {
            if !e.old.is_empty() && !now.contains(e.old.as_str()) && front.contains(e.old.as_str()) {
                format!(
                    "edit {n} (SKILL.md): `old` is in the front matter, which edits do not change: use the {} parameter",
                    skills_store::front_matter_params_text()
                )
            } else {
                why
            }
        })?;
    }
    Ok(format!("{front}{now}"))
}

/// The update with the edits resolved against the skill on disk (`root`, the update's place and
/// name): each edited file becomes its whole new text, `SKILL.md` as the update's whole text. A
/// file the call also gives whole (`body`, `files`) is an error, so is a file that does not exist
/// (a new file is given whole in `files`) or one that is not text. Nothing is planned here.
pub fn resolve(root: &std::path::Path, mut u: Update, edits: &[Edit]) -> Result<Update, String> {
    let mut files: Vec<&str> = Vec::new();
    for e in edits {
        if !files.contains(&e.file.as_str()) {
            files.push(&e.file);
        }
    }
    for f in &files {
        let whole = if *f == SKILL_MD {
            u.body.is_some()
        } else {
            u.files.contains_key(*f)
        };
        if whole {
            return Err(format!(
                "{f} is given whole and by edits in the same call: send one or the other"
            ));
        }
    }
    let dir = skills_store::update_dir(root, &u.place, &u.name).map_err(|e| e.to_string())?;
    let carried = carried(edits) + u.files.values().map(String::len).sum::<usize>();
    for f in files {
        let current = skills_store::current_file(&dir, f).map_err(|e| e.to_string())?;
        // the plan refuses the result if the file changes before it is written
        u.based_on.insert(f.to_string(), current.fold());
        let text = match current {
            Current::Text(t) => t,
            Current::Absent => {
                return Err(format!(
                    "{f} does not exist: give a new file whole in files"
                ))
            }
            Current::Opaque { why, .. } => {
                return Err(format!("{f} cannot be edited ({})", why.label()))
            }
        };
        let mine: Vec<(usize, &Edit)> = edits
            .iter()
            .enumerate()
            .filter(|(_, e)| e.file == f)
            .map(|(i, e)| (i + 1, e))
            .collect();
        if f == SKILL_MD {
            u.skill_md = Some(apply_to_skill_md(&text, &mine)?);
        } else {
            u.files.insert(f.to_string(), apply(&text, &mine)?);
        }
    }
    u.carried = Some(carried);
    Ok(u)
}

#[cfg(test)]
#[path = "skills_edit_tests.rs"]
mod tests;
