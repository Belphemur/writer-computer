//! `skill_update`'s `code` (ADR 2026-12-16, section 2): what a script left in its private copy of
//! the skill folder, turned into a [`skills_store::Update`] of whole texts before the one plan
//! (`plan_update`). The run itself is `run_python`'s (`pysandbox::run` with a staged root); this
//! module only maps its read-back. Tauri-free.
//!
//! A changed `SKILL.md` is the update's whole text (the plan refuses one that changed a key the
//! parameters own); changed and new files are its `files`, judged by the plan like any. A file the
//! script deleted is not deleted (no tool deletes a skill's file): it is left in place and named.

use crate::pysandbox::RootChanges;
use crate::skills_store::{Current, Update};

/// The update a script's run produced, and the files it deleted that stay.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub update: Update,
    /// Skill-relative paths the script deleted: left in place.
    pub left: Vec<String>,
}

/// The sentence that tells the agent what a script deleted and Writer kept.
pub fn left_note(left: &[String]) -> String {
    format!(
        "Left in place (no tool deletes a skill's file; ask the user to remove it): {}",
        left.join(", ")
    )
}

/// A result refused whole, with why: the skill is untouched.
fn not_taken(why: &str) -> String {
    format!("the script's result was not taken, so the skill is as it was: {why}")
}

/// `u` with what the script changed in its copy of the skill (`before`: the files it was given,
/// `after`: what it left), and `carried` the length of the script (what the call carried);
/// `on_disk` says whether the skill holds a file at a path. Refused whole: anything the
/// read-back refused (a link, a special file), a file the script made where the skill holds one
/// it was never given (a run stages only what it may), a changed file that is not UTF-8 text, and
/// a run that changed nothing it may write.
pub fn resolve(
    mut u: Update,
    before: &[(String, Vec<u8>)],
    after: &RootChanges,
    carried: usize,
    on_disk: &dyn Fn(&str) -> bool,
) -> Result<Resolved, String> {
    // a path the script made is said as the vault's report says one: no control character
    let clean = crate::pysandbox::writeback::clean;
    if let Some(why) = &after.over {
        return Err(not_taken(why));
    }
    if let Some((path, why)) = after.refused.first() {
        let path = if path.is_empty() {
            "the skill folder".to_string()
        } else {
            clean(path)
        };
        return Err(not_taken(&format!(
            "{path} is {why}; change only plain files of the skill"
        )));
    }
    let mut changed = false;
    for (rel, bytes) in &after.changed {
        let staged = before.iter().find(|(r, _)| r == rel);
        if staged.is_some_and(|(_, b)| b == bytes) {
            continue;
        }
        if staged.is_none() && on_disk(rel) {
            return Err(not_taken(&format!(
                "{} is in the skill but not in the script's copy (Writer does not stage it for a script): give it whole in files",
                clean(rel)
            )));
        }
        let text = String::from_utf8(bytes.clone())
            .map_err(|_| not_taken(&format!("{} is not text", clean(rel))))?;
        changed = true;
        if rel == "SKILL.md" {
            u.skill_md = Some(text);
        } else {
            u.files.insert(rel.clone(), text);
        }
    }
    if !changed {
        let mut why =
            "the script ran and changed no file of the skill: nothing to review".to_string();
        if !after.deleted.is_empty() {
            why.push_str(&format!(". {}", left_note(&after.deleted)));
        }
        return Err(why);
    }
    u.carried = Some(carried);
    // what the copy began as, for every file it was given (what the script could read) and each
    // new file the result writes: the plan refuses the result if the skill on disk is no longer
    // that (the user changed any of it while the script ran, or before the approval)
    for (rel, bytes) in before {
        u.based_on
            .insert(rel.clone(), Current::as_planned(bytes).fold());
    }
    for rel in u.files.keys() {
        u.based_on
            .entry(rel.clone())
            .or_insert_with(|| Current::Absent.fold());
    }
    Ok(Resolved {
        update: u,
        left: after.deleted.clone(),
    })
}

#[cfg(test)]
#[path = "skills_script_tests.rs"]
mod tests;
