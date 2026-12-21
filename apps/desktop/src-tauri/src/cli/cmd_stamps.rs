//! `timestamps:migrate`: fill `created_at` and `updated_at` on the notes a vault already has (phase
//! 5 of `SPECs/note-timestamps-spec.md`, ADR 2026-12-18 section 8). A dry run unless `apply` is
//! given; run by the vault's owner, never by an agent.
//!
//! The choice of each value is `note_stamp::migrate` (pure), the history is one pass
//! (`git::note_history`), the write is `vault_ops::write_note_if_unchanged` (a mechanical write: it
//! counts as no update, records its exemption, and writes nothing if the note changed since it was
//! read). With Writer's git live in the vault the apply lands as one commit of those notes and
//! nothing else. Output carries paths and values, never a note's text; the log carries counts.

use super::args::Args;
use super::format::json_pretty;
use super::registry::CommandSpec;
use super::{CliError, Ctx};
use crate::git::message::{Change, Message, Scope};
use crate::git::{self, note_history};
use crate::local_time::Zone;
use crate::note_stamp::migrate::{self, Chosen, Decision, FileTimes, HistoryTimes};
use crate::note_stamp::{self, Stamping};
use crate::vault_ops::{self, ConditionalWrite, Unwritable};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Why a note is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Skip {
    Symlink,
    ReadOnly,
    Conflicted,
    NotText,
    NotAFile,
    Unreadable,
    Unpatchable,
    Changed,
}

impl Skip {
    /// The word of the JSON output.
    fn code(self) -> &'static str {
        match self {
            Skip::Symlink => "symlink",
            Skip::ReadOnly => "read-only",
            Skip::Conflicted => "conflicted",
            Skip::NotText => "not-utf8",
            Skip::NotAFile => "not-a-file",
            Skip::Unreadable => "unreadable",
            Skip::Unpatchable => "unpatchable",
            Skip::Changed => "changed",
        }
    }

    /// The words of the text output.
    fn label(self) -> &'static str {
        match self {
            Skip::Symlink => "a link",
            Skip::ReadOnly => "read-only",
            Skip::Conflicted => "in conflict",
            Skip::NotText => "not UTF-8",
            Skip::NotAFile => "not a regular file",
            Skip::Unreadable => "unreadable",
            Skip::Unpatchable => "front matter cannot be patched safely",
            Skip::Changed => "changed while migrating (run again)",
        }
    }
}

impl From<Unwritable> for Skip {
    fn from(u: Unwritable) -> Skip {
        match u {
            Unwritable::Conflicted => Skip::Conflicted,
            Unwritable::Symlink => Skip::Symlink,
            Unwritable::ReadOnly => Skip::ReadOnly,
            Unwritable::NotText => Skip::NotText,
            Unwritable::NotAFile => Skip::NotAFile,
            Unwritable::Unreadable => Skip::Unreadable,
        }
    }
}

/// What the migration would write into one note.
struct Plan {
    before: String,
    after: String,
    old_created: Option<String>,
    old_updated: Option<String>,
    decision: Decision,
}

enum Verdict {
    Unchanged,
    Write(Box<Plan>),
    Skip(Skip),
}

/// The eligible notes of the vault, sorted: what the index walks (`index::walk_builder_with`, the
/// vault's policy and `.gitignore`s) that [`note_stamp::eligible`] accepts, links included (they
/// are listed as skipped, never followed).
fn notes(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = crate::index::walk_builder_with(root, crate::code_files::policy())
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file() || t.is_symlink()))
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?;
            crate::index::paths::rel_to_string(rel)
        })
        .filter(|rel| note_stamp::eligible(rel))
        .collect();
    out.sort();
    out.dedup();
    out
}

fn file_times(root: &Path, rel: &str) -> Option<FileTimes> {
    let meta = std::fs::symlink_metadata(root.join(rel)).ok()?;
    Some(FileTimes {
        modified: crate::index::ms(meta.modified())?,
        born: crate::index::ms(meta.created()),
    })
}

/// What the migration does with the note at `rel`.
fn plan(
    root: &Path,
    rel: &str,
    history: &BTreeMap<String, note_history::NoteTimes>,
    st: &Stamping,
) -> Verdict {
    let before = match vault_ops::read_rewritable(root, rel) {
        Ok(text) => text,
        Err(why) => return Verdict::Skip(why.into()),
    };
    let Some(file) = file_times(root, rel) else {
        return Verdict::Skip(Skip::Unreadable);
    };
    let props = crate::index::patch::read_properties(&before).unwrap_or_default();
    let stored = |key: &str| {
        props
            .iter()
            .find(|p| p.name == key)
            .and_then(|p| p.value.as_str())
            .map(str::to_string)
    };
    let (old_created, old_updated) = (
        stored(note_stamp::CREATED_AT),
        stored(note_stamp::UPDATED_AT),
    );
    let from_history = history.get(rel).map(|t| HistoryTimes {
        created: t.created,
        updated: t.updated,
    });
    let decision = migrate::decide(
        old_created.as_deref(),
        old_updated.as_deref(),
        from_history,
        file,
        st,
    );
    match migrate::apply(&before, &decision, st.zone) {
        Err(migrate::Unpatchable) => Verdict::Skip(Skip::Unpatchable),
        Ok(None) => Verdict::Unchanged,
        Ok(Some(after)) => Verdict::Write(Box::new(Plan {
            before,
            after,
            old_created,
            old_updated,
            decision,
        })),
    }
}

/// One value of a note, for the output.
fn value_json(old: &Option<String>, chosen: &Chosen) -> Value {
    json!({
        "old": old,
        "new": note_stamp::format_instant(chosen.ms),
        "source": chosen.source.as_str(),
        "kept": chosen.keep,
    })
}

fn value_text(key: &str, old: &Option<String>, chosen: &Chosen) -> String {
    if chosen.keep {
        return format!("{key}: kept");
    }
    format!(
        "{key}: {} -> {} ({})",
        old.as_deref().unwrap_or("none"),
        note_stamp::format_instant(chosen.ms),
        chosen.source.as_str()
    )
}

/// Does `rel` hold, working copy against HEAD, only a difference in the two keys (what an
/// interrupted migration leaves pending)?
fn only_keys_differ(root: &Path, repo: &git::Repo, head: &str, rel: &str) -> bool {
    let Ok(Some(id)) = repo.blob_id_at(head, rel) else {
        return false;
    };
    let (Ok(head), Ok(disk)) = (repo.blob(&id), std::fs::read(root.join(rel))) else {
        return false;
    };
    let hash = |b: &[u8]| std::str::from_utf8(b).ok().and_then(note_stamp::stamp_hash);
    head != disk && hash(&head).is_some() && hash(&head) == hash(&disk)
}

/// A note that is to be (or was) written, without its text: a vault's worth of them stays small.
struct Row {
    rel: String,
    old_created: Option<String>,
    old_updated: Option<String>,
    decision: Decision,
}

impl Row {
    fn of(rel: String, plan: Plan) -> Row {
        Row {
            rel,
            old_created: plan.old_created,
            old_updated: plan.old_updated,
            decision: plan.decision,
        }
    }
}

pub fn migrate(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let apply = args.flag("apply");
    let root = ctx.root()?;
    if apply && ctx.env.mcp.get().is_some() {
        return Err(CliError::fail(
            "timestamps:migrate apply is for the vault's owner: run it from a terminal, not from an agent chat",
        ));
    }
    // a date with no time or a time with no zone is read in the device's zone: with none, fail
    let zone: Zone = ctx.env.zone()?;
    let st = Stamping {
        zone: Some(zone),
        now_ms: crate::index::now_ms(),
    };
    let rels = notes(root);

    // the repository, when there is one: its history is read, and where Writer's git is live the
    // apply is committed
    let (lfs, _) = crate::features::git::cli::lfs_setting(ctx)?;
    let repo = git::Repo::open_with(root, lfs)
        .map_err(|e| CliError::fail(e.to_string()))?
        .filter(git::Repo::has_commits);
    let git_on = ctx
        .env
        .data_dir()
        .is_ok_and(|dir| crate::features::cli_enabled(&dir, crate::features::git::runtime::ID));
    let live = repo.is_some() && git_on && git::is_set_up(root) && !git::state::paused(root);

    let history = match &repo {
        Some(repo) => note_history::read(repo, &rels, &|bytes| {
            std::str::from_utf8(bytes)
                .ok()
                .and_then(note_stamp::stamp_hash)
        })
        .map_err(|e| CliError::fail(format!("the history could not be read: {e}")))?,
        None => note_history::History::default(),
    };

    let (mut writes, mut skipped): (Vec<Row>, Vec<(String, Skip)>) = (Vec::new(), Vec::new());
    let mut unchanged = 0usize;
    for rel in &rels {
        match plan(root, rel, &history.times, &st) {
            Verdict::Unchanged => unchanged += 1,
            Verdict::Skip(why) => skipped.push((rel.clone(), why)),
            Verdict::Write(p) => writes.push(Row::of(rel.clone(), *p)),
        }
    }

    // what makes the apply refuse (the dry run says it too): nothing is written then
    let mut refusals: Vec<String> = Vec::new();
    if let Some(repo) = &repo {
        if let Some(op) = git::operation(root) {
            refusals.push(format!("{}: finish or abort it first", op.label()));
        }
        if git::sync::interrupted(root) {
            refusals.push("a sync was interrupted: finish it first (writer git:sync)".into());
        }
        let conflicted = git::conflicts::paths(root);
        if !conflicted.is_empty() {
            refusals.push(format!(
                "{} file{} in conflict: settle them first",
                conflicted.len(),
                if conflicted.len() == 1 {
                    " is"
                } else {
                    "s are"
                }
            ));
        }
        let touched: BTreeSet<&str> = writes.iter().map(|r| r.rel.as_str()).collect();
        let dirty: Vec<String> = repo
            .changes()
            .map_err(|e| CliError::fail(e.to_string()))?
            .into_iter()
            .filter(|c| match c {
                // a note Git does not track yet has no version to differ from
                Change::Add(_) => false,
                Change::Edit(p) | Change::Delete(p) => touched.contains(p.as_str()),
                Change::Move { from, to } => {
                    touched.contains(from.as_str()) || touched.contains(to.as_str())
                }
            })
            .map(|c| c.path().to_string())
            .collect();
        if !dirty.is_empty() {
            let shown: Vec<&str> = dirty.iter().take(5).map(String::as_str).collect();
            refusals.push(format!(
                "{} note{} to migrate {} uncommitted changes: save a version first ({}{})",
                dirty.len(),
                if dirty.len() == 1 { "" } else { "s" },
                if dirty.len() == 1 { "has" } else { "have" },
                shown.join(", "),
                if dirty.len() > shown.len() {
                    ", ..."
                } else {
                    ""
                }
            ));
        }
    }
    if apply && !refusals.is_empty() {
        return Err(CliError::fail(format!(
            "nothing was written: {}",
            refusals.join("; ")
        )));
    }

    // the apply: each note read again, worked out again, written only if it is still what was read
    let mut written: Vec<Row> = Vec::new();
    if apply {
        for row in writes.drain(..) {
            let again = match plan(root, &row.rel, &history.times, &st) {
                Verdict::Write(p) => *p,
                Verdict::Unchanged => {
                    unchanged += 1;
                    continue;
                }
                Verdict::Skip(why) => {
                    skipped.push((row.rel, why));
                    continue;
                }
            };
            match vault_ops::write_note_if_unchanged(root, &row.rel, &again.before, &again.after) {
                Ok(ConditionalWrite::Written) => written.push(Row::of(row.rel, again)),
                Ok(ConditionalWrite::Changed) => skipped.push((row.rel, Skip::Changed)),
                Ok(ConditionalWrite::Unwritable(why)) => skipped.push((row.rel, why.into())),
                Err(e) => return Err(CliError::fail(interrupted_by(&e.to_string(), &written))),
            }
        }
        skipped.sort_by(|a, b| a.0.cmp(&b.0));
    }
    let rows: &[Row] = if apply { &written } else { &writes };

    // one commit of these notes, and of the ones an interrupted run left pending: nothing else
    let mut commit: Option<String> = None;
    let mut commit_note: Option<&str> = None;
    if apply && live {
        let repo = repo.as_ref().expect("live means a repository");
        let ours: BTreeSet<&str> = written.iter().map(|r| r.rel.as_str()).collect();
        let head = repo.head_id_string().unwrap_or_default();
        // the notes written now that Git tracks, and the ones an interrupted run left pending
        let pick: BTreeSet<String> = repo
            .changes()
            .map_err(|e| CliError::fail(e.to_string()))?
            .into_iter()
            .filter_map(|c| match c {
                Change::Edit(p)
                    if ours.contains(p.as_str())
                        || (rels.binary_search(&p).is_ok()
                            && only_keys_differ(root, repo, &head, &p)) =>
                {
                    Some(p)
                }
                _ => None,
            })
            .collect();
        if pick.is_empty() {
            commit_note = Some("nothing pending to save");
        } else {
            let subject = format!(
                "add created_at and updated_at to {} note{}",
                pick.len(),
                if pick.len() == 1 { "" } else { "s" }
            );
            let message = Message::chore(Scope::Edit, &subject, &git::device::name());
            let exec = git::transport::Exec::new(ctx.env.spawner());
            match git::commit_picked(
                root,
                &git::device::name(),
                &|c| matches!(c, Change::Edit(p) if pick.contains(p)),
                &message,
                lfs,
                Some(&exec),
            ) {
                Ok(Some(id)) => commit = Some(id),
                Ok(None) => commit_note = Some("already saved in a version"),
                Err(e) => {
                    return Err(CliError::fail(format!(
                        "{} note{} written, not saved in a version: {e}; run it again to save them",
                        written.len(),
                        if written.len() == 1 { "" } else { "s" }
                    )))
                }
            }
        }
    }

    log::info!(
        "note timestamps migration: apply {apply}, {} written, {unchanged} unchanged, {} skipped, {} commits read",
        written.len(),
        skipped.len(),
        history.commits
    );

    let keeps = note_stamp::keeps(root);
    if format == "json" {
        let notes: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "path": r.rel,
                    "createdAt": value_json(&r.old_created, &r.decision.created),
                    "updatedAt": value_json(&r.old_updated, &r.decision.updated),
                })
            })
            .collect();
        return Ok(json_pretty(&json!({
            "applied": apply,
            "keepsKeys": keeps,
            "repository": {
                "present": repo.is_some(),
                "commitsRead": history.commits,
                "incomplete": history.incomplete,
                "live": live,
            },
            "refusals": refusals,
            "counts": {
                "notes": rels.len(),
                "write": rows.len(),
                "unchanged": unchanged,
                "skipped": skipped.len(),
            },
            "skipped": skipped
                .iter()
                .map(|(p, why)| json!({ "path": p, "reason": why.code() }))
                .collect::<Vec<_>>(),
            "notes": notes,
            "commit": commit,
        })) + "\n");
    }

    let mut out = String::new();
    if !apply {
        out.push_str("dry run: nothing is written (add `apply` to write)\n");
    }
    out.push_str(&format!(
        "vault keeps the keys: {}\n",
        if keeps {
            "yes".to_string()
        } else {
            format!("no ({} is off)", note_stamp::SETTING_KEY)
        }
    ));
    out.push_str(&match (&repo, live) {
        (None, _) => "history: none (no repository, or no commit yet)\n".to_string(),
        (Some(_), live) => format!(
            "history: {} commit{} read in one pass{}; {}\n",
            history.commits,
            if history.commits == 1 { "" } else { "s" },
            if history.incomplete {
                " (incomplete: a shallow clone)"
            } else {
                ""
            },
            if live {
                "apply saves one version"
            } else {
                "apply saves no version (history is off, paused or not set up)"
            }
        ),
    });
    for why in &refusals {
        out.push_str(&format!(
            "{}: {why}\n",
            if apply {
                "refused"
            } else {
                "apply would be refused"
            }
        ));
    }
    if !apply {
        for r in rows {
            out.push_str(&format!(
                "{}\t{}\t{}\n",
                r.rel,
                value_text("created_at", &r.old_created, &r.decision.created),
                value_text("updated_at", &r.old_updated, &r.decision.updated),
            ));
        }
    }
    for (path, why) in &skipped {
        out.push_str(&format!("skipped\t{path}\t{}\n", why.label()));
    }
    let mut by_reason: BTreeMap<Skip, usize> = BTreeMap::new();
    for (_, why) in &skipped {
        *by_reason.entry(*why).or_default() += 1;
    }
    out.push_str(&format!(
        "{}: {}\nunchanged: {unchanged}\nskipped: {}{}\n",
        if apply { "written" } else { "would write" },
        rows.len(),
        skipped.len(),
        if by_reason.is_empty() {
            String::new()
        } else {
            format!(
                " ({})",
                by_reason
                    .iter()
                    .map(|(why, n)| format!("{} {n}", why.label()))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        }
    ));
    if let Some(id) = &commit {
        out.push_str(&format!("saved a version {}\n", &id[..id.len().min(8)]));
    } else if let Some(note) = commit_note {
        out.push_str(&format!("{note}\n"));
    }
    if rows.is_empty() && skipped.is_empty() && refusals.is_empty() {
        out.push_str("nothing to do\n");
    }
    Ok(out)
}

fn interrupted_by(error: &str, written: &[Row]) -> String {
    format!(
        "{error}; {} note{} written before it: run it again to finish",
        written.len(),
        if written.len() == 1 { "" } else { "s" }
    )
}

#[cfg(test)]
#[path = "stamps_tests.rs"]
mod tests;
