//! `timestamps:migrate`: fill `created_at` and `updated_at` on the notes a vault already has (phase
//! 5 of `SPECs/note-timestamps-spec.md`, ADR 2026-12-18 section 8). A dry run unless `apply` is
//! given; run by the vault's owner, never by an agent.
//!
//! The choice of each value is `note_stamp::migrate` (pure), the history is one pass
//! (`git::note_history`), the write is `vault_ops::rewrite_checked` (the one read-and-rewrite the
//! stamper and a turn end use too: a mechanical write that counts as no update, records its
//! exemption, writes nothing if the note moved since it was read, and never follows a link). With
//! Writer's git live in the vault (`cli::versions`) the apply lands as one commit of those notes
//! and nothing else. Output carries paths and values, never a note's text; the log carries counts,
//! never a path (a refusal's list of notes goes to stdout, its message to the log has counts).

use super::args::Args;
use super::format::json_pretty;
use super::registry::CommandSpec;
use super::{cmd_app, versions, CliError, Ctx};
use crate::git::message::{Change, Message, Scope};
use crate::git::{self, note_history};
use crate::ipc::client::ClientError;
use crate::ipc::commands::{StatusArgs, StatusReply};
use crate::local_time::Zone;
use crate::note_stamp::migrate::{self, Chosen, Decision, FileTimes, HistoryTimes, Source};
use crate::note_stamp::{self, Stamping};
use crate::vault_ops::{self, Rewrote, Unwritable};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// How many values sharing one commit, or one minute of file times, make the dry run warn (and
/// more than half of that key's values from the same kind of source).
const MASS_THRESHOLD: usize = 20;
/// Paths a refusal lists (the count says the rest).
const LISTED: usize = 50;

/// Why a note is left as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Skip {
    /// The note may not be rewritten (the one list `vault_ops` keeps).
    Unwritable(Unwritable),
    Unpatchable,
    Changed,
    /// A Git LFS placeholder: the note's text is not on this device, and a rewrite would make the
    /// placeholder's own text the new content.
    LfsPointer,
}

impl Skip {
    /// The word of the JSON output.
    fn code(self) -> &'static str {
        match self {
            Skip::Unwritable(Unwritable::Symlink) => "symlink",
            Skip::Unwritable(Unwritable::ReadOnly) => "read-only",
            Skip::Unwritable(Unwritable::Conflicted) => "conflicted",
            Skip::Unwritable(Unwritable::NotText) => "not-utf8",
            Skip::Unwritable(Unwritable::NotAFile) => "not-a-file",
            Skip::Unwritable(Unwritable::Unreadable) => "unreadable",
            Skip::Unwritable(Unwritable::Gone) => "gone",
            Skip::Unpatchable => "unpatchable",
            Skip::Changed => "changed",
            Skip::LfsPointer => "lfs-placeholder",
        }
    }

    /// The words of the text output.
    fn label(self) -> &'static str {
        match self {
            Skip::Unwritable(Unwritable::Symlink) => "a link",
            Skip::Unwritable(Unwritable::ReadOnly) => "read-only",
            Skip::Unwritable(Unwritable::Conflicted) => "in conflict",
            Skip::Unwritable(Unwritable::NotText) => "not UTF-8",
            Skip::Unwritable(Unwritable::NotAFile) => "not a regular file",
            Skip::Unwritable(Unwritable::Unreadable) => "unreadable",
            Skip::Unwritable(Unwritable::Gone) => "deleted while migrating",
            Skip::Unpatchable => "front matter cannot be patched safely",
            Skip::Changed => "changed while migrating (run again)",
            Skip::LfsPointer => "a Git LFS placeholder (the note's text is not here)",
        }
    }
}

/// What a stored value was, for the output: its text when it is text, else only its kind (the
/// text of anything else is not shown).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Old {
    Absent,
    Text(String),
    Kind(&'static str),
}

impl Old {
    fn of(value: Option<&Value>) -> Old {
        match value {
            None => Old::Absent,
            Some(Value::String(s)) => Old::Text(s.clone()),
            Some(Value::Null) => Old::Kind("empty"),
            Some(Value::Bool(_)) => Old::Kind("a boolean"),
            Some(Value::Number(_)) => Old::Kind("a number"),
            Some(Value::Array(_)) => Old::Kind("a list"),
            Some(Value::Object(_)) => Old::Kind("a map"),
        }
    }

    fn text(&self) -> Option<&str> {
        match self {
            Old::Text(s) => Some(s),
            _ => None,
        }
    }

    fn shown(&self) -> String {
        match self {
            Old::Absent => "none".into(),
            Old::Text(s) => s.clone(),
            Old::Kind(k) => format!("<{k}>"),
        }
    }
}

/// What the migration would write into one note, without its text: a vault's worth stays small.
struct Row {
    rel: String,
    old_created: Old,
    old_updated: Old,
    decision: Decision,
    /// A fingerprint of the text the decision was made from: the apply writes only that text.
    fingerprint: u64,
    /// A fingerprint of the text the apply wrote (0 before it did): the version takes the note
    /// only while the file still holds exactly that.
    wrote: u64,
}

enum Verdict {
    Unchanged(Decision),
    Write(Box<Row>),
    Skip(Skip),
}

fn fingerprint(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut h);
    h.finish()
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

/// The two stored values of a note's text.
fn stored(text: &str) -> (Old, Old) {
    let props = crate::index::patch::read_properties(text).unwrap_or_default();
    let get = |key: &str| Old::of(props.iter().find(|p| p.name == key).map(|p| &p.value));
    (get(note_stamp::CREATED_AT), get(note_stamp::UPDATED_AT))
}

/// A note and, for a stored date-only `updated_at`, its day, for the one history pass.
fn target(root: &Path, rel: &str, st: &Stamping) -> note_history::Target {
    let day = vault_ops::read_rewritable(root, rel)
        .ok()
        .and_then(|text| migrate::stored_day(stored(&text).1.text(), st));
    note_history::Target {
        path: rel.to_string(),
        day,
    }
}

/// What the migration does with the note at `rel`.
fn plan(root: &Path, rel: &str, history: &note_history::History, st: &Stamping) -> Verdict {
    let text = match vault_ops::read_rewritable(root, rel) {
        Ok(text) => text,
        Err(why) => return Verdict::Skip(Skip::Unwritable(why)),
    };
    if crate::git::lfs::Pointer::parse(text.as_bytes()).is_some() {
        return Verdict::Skip(Skip::LfsPointer);
    }
    let Some(file) = file_times(root, rel) else {
        return Verdict::Skip(Skip::Unwritable(Unwritable::Unreadable));
    };
    let (old_created, old_updated) = stored(&text);
    let from_history = history.times.get(rel).map(|t| {
        let beyond = history.created_beyond.contains(rel);
        HistoryTimes {
            created_beyond: beyond,
            // still being followed at the boundary with no content commit seen: its last edit is
            // beyond it as well
            updated_beyond: beyond && t.updated.is_none(),
            ..*t
        }
    });
    let decision = migrate::decide(
        old_created.text(),
        old_updated.text(),
        from_history,
        file,
        st,
    );
    match migrate::apply(&text, &decision, st.zone) {
        Err(migrate::Unpatchable) => Verdict::Skip(Skip::Unpatchable),
        Ok(None) => Verdict::Unchanged(decision),
        Ok(Some(_)) => Verdict::Write(Box::new(Row {
            rel: rel.to_string(),
            old_created,
            old_updated,
            decision,
            fingerprint: fingerprint(&text),
            wrote: 0,
        })),
    }
}

/// Does `rel` hold, working copy against HEAD, only a difference in the two keys (what an
/// interrupted migration leaves pending)?
fn only_keys_differ(root: &Path, repo: &git::Repo, head: &str, rel: &str) -> bool {
    let Ok(Some(id)) = repo.blob_id_at(head, rel) else {
        return false;
    };
    let (Ok(head), Ok(disk)) = (
        repo.blob(&id),
        vault_ops::read_bytes_in(root, &root.join(rel)),
    ) else {
        return false;
    };
    let hash = |b: &[u8]| std::str::from_utf8(b).ok().and_then(note_stamp::stamp_hash);
    head != disk && hash(&head).is_some() && hash(&head) == hash(&disk)
}

// ---- what is wrong before anything is written ------------------------------------------------

/// What makes the apply refuse: the reason (no path in it, it reaches the log) and the notes it is
/// about (stdout only).
struct Refusal {
    reason: String,
    paths: Vec<String>,
}

impl Refusal {
    fn of(reason: impl Into<String>) -> Refusal {
        Refusal {
            reason: reason.into(),
            paths: Vec::new(),
        }
    }
}

fn plural(n: usize, one: &'static str, many: &'static str) -> &'static str {
    if n == 1 {
        one
    } else {
        many
    }
}

/// Does Writer have this vault open? A running app answers `status`; none answering (a stale
/// socket left by a crash refuses the connection, which reads as not running) means no. Any other
/// failure is not a no: the apply refuses when it cannot tell.
fn app_has_open(ctx: &Ctx, root: &Path) -> Option<Refusal> {
    if ctx.env.in_app() {
        return Some(Refusal::of("Writer has this vault open: quit Writer first"));
    }
    match cmd_app::send_typed::<StatusReply, _>(ctx, "status", Some(root), &StatusArgs {}) {
        Ok(reply) if reply.vault_open == Some(false) => None,
        Ok(_) => Some(Refusal::of("Writer has this vault open: quit Writer first")),
        Err(ClientError::NotRunning) => None,
        Err(_) => Some(Refusal::of(
            "could not tell whether Writer has this vault open: quit Writer first",
        )),
    }
}

/// Is `root` a vault: a folder with `.obsidian` or `.writer`, or one of Writer's workspaces?
fn is_vault(ctx: &Ctx, root: &Path) -> bool {
    root.join(".obsidian").is_dir()
        || root.join(".writer").is_dir()
        || ctx
            .env
            .data_dir()
            .ok()
            .and_then(|dir| super::vault::load_recents(&dir).ok())
            .is_some_and(|recents| {
                recents
                    .iter()
                    .any(|r| Path::new(r).canonicalize().is_ok_and(|p| p == root))
            })
}

/// The refusals of the repository's state, against the notes that would be written.
fn repository_refusals(
    root: &Path,
    repo: &git::Repo,
    touched: &BTreeSet<&str>,
    saves_version: bool,
) -> Result<Vec<Refusal>, CliError> {
    let mut out = Vec::new();
    if let Some(op) = git::operation(root) {
        out.push(Refusal::of(format!(
            "{}: finish or abort it first",
            op.label()
        )));
    }
    if git::sync::interrupted(root) {
        out.push(Refusal::of(
            "a sync was interrupted: finish it first (writer git:sync)",
        ));
    }
    let conflicted = git::conflicts::paths(root).map_err(|e| CliError::fail(e.to_string()))?;
    if !conflicted.is_empty() {
        out.push(Refusal {
            reason: format!(
                "{} file{} in conflict: settle them first",
                conflicted.len(),
                plural(conflicted.len(), " is", "s are")
            ),
            paths: conflicted.into_iter().take(LISTED).collect(),
        });
    }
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
        out.push(Refusal {
            reason: format!(
                "{} note{} to migrate {} uncommitted changes: save a version first",
                dirty.len(),
                plural(dirty.len(), "", "s"),
                plural(dirty.len(), "has", "have")
            ),
            paths: dirty.into_iter().take(LISTED).collect(),
        });
    }
    // a version that cannot be saved is found out now, not after the notes are written
    if saves_version {
        if let Err(e) = repo.commit_blockers() {
            out.push(Refusal::of(format!("no version can be saved: {e}")));
        }
    }
    Ok(out)
}

// ---- the summary ------------------------------------------------------------------------------

/// How the values of one key were chosen.
#[derive(Default)]
struct Tally {
    history: usize,
    stored: usize,
    file_time: usize,
    lowered: usize,
    kept: usize,
    beyond: usize,
    /// The values from history, by instant.
    commits: BTreeMap<i64, usize>,
    /// The values from file times, by minute.
    minutes: BTreeMap<i64, usize>,
}

impl Tally {
    fn add(&mut self, c: &Chosen) {
        match (c.keep, c.source) {
            (_, Source::Beyond) => self.beyond += 1,
            (true, _) => self.kept += 1,
            (false, Source::History) => {
                self.history += 1;
                *self.commits.entry(c.ms).or_default() += 1;
            }
            (false, Source::Stored) => self.stored += 1,
            (false, Source::FileTime) => {
                self.file_time += 1;
                *self.minutes.entry(c.ms.div_euclid(60_000)).or_default() += 1;
            }
            (false, Source::Lowered) => self.lowered += 1,
        }
    }

    fn json(&self) -> Value {
        json!({
            "history": self.history,
            "stored": self.stored,
            "fileTime": self.file_time,
            "lowered": self.lowered,
            "kept": self.kept,
            "historyEndsBefore": self.beyond,
        })
    }

    fn line(&self, key: &str) -> String {
        let mut line = format!(
            "{key}: history {}, stored {}, file time {}, lowered {}, kept {}",
            self.history, self.stored, self.file_time, self.lowered, self.kept
        );
        if self.beyond > 0 {
            line.push_str(&format!(
                ", {} left as they are (the history ends before them)",
                self.beyond
            ));
        }
        line
    }
}

/// Many values that share one source: what a wrong run looks like.
struct Warning {
    key: &'static str,
    count: usize,
    /// The commits (id, subject) made at the shared time, or none for file times. Several commits
    /// can share a committer second, and the values are counted by that second.
    commits: Option<Vec<(String, String)>>,
    at: i64,
}

impl Warning {
    fn text(&self) -> String {
        let when = note_stamp::format_instant(self.at);
        let named = |(id, subject): &(String, String)| {
            format!("{} \"{}\"", &id[..id.len().min(8)], subject)
        };
        match self.commits.as_deref() {
            Some([one]) => format!(
                "warning: {}: {} values come from one commit, {} ({when})",
                self.key,
                self.count,
                named(one)
            ),
            Some(many) if !many.is_empty() => format!(
                "warning: {}: {} values come from {} commits made in the same second ({when}), among them {}",
                self.key,
                self.count,
                many.len(),
                named(&many[0])
            ),
            _ => format!(
                "warning: {}: {} values are file times within one minute ({when})",
                self.key, self.count
            ),
        }
    }

    fn json(&self) -> Value {
        json!({
            "key": self.key,
            "count": self.count,
            "commits": self.commits.as_ref().map(|c| c.iter().map(|(id, subject)| json!({ "id": id, "subject": subject })).collect::<Vec<_>>()),
            "at": note_stamp::format_instant(self.at),
        })
    }
}

fn warnings(key: &'static str, tally: &Tally, history: &note_history::History) -> Vec<Warning> {
    let big = |n: usize, total: usize| n >= MASS_THRESHOLD && n * 2 > total;
    let mut out = Vec::new();
    if let Some((&at, &count)) = tally.commits.iter().max_by_key(|(_, n)| **n) {
        if big(count, tally.history) {
            out.push(Warning {
                key,
                count,
                commits: Some(history.dated_by.get(&at).cloned().unwrap_or_default()),
                at,
            });
        }
    }
    if let Some((&minute, &count)) = tally.minutes.iter().max_by_key(|(_, n)| **n) {
        if big(count, tally.file_time) {
            out.push(Warning {
                key,
                count,
                commits: None,
                at: minute * 60_000,
            });
        }
    }
    out
}

struct Summary {
    created: Tally,
    updated: Tally,
    warnings: Vec<Warning>,
}

// ---- the report -------------------------------------------------------------------------------

fn value_json(old: &Old, chosen: &Chosen) -> Value {
    // a kept value stays as the note has it: what it says, not the instant re-formatted
    let new = match (chosen.source, chosen.keep, old.text()) {
        (Source::Beyond, ..) => None,
        (_, true, Some(text)) => Some(text.to_string()),
        _ => Some(note_stamp::format_instant(chosen.ms)),
    };
    let mut v = json!({
        "old": old.text(),
        "new": new,
        "source": chosen.source.as_str(),
        "kept": chosen.keep,
    });
    if let Old::Kind(kind) = old {
        v["oldKind"] = json!(kind);
    }
    v
}

fn value_text(key: &str, old: &Old, chosen: &Chosen) -> String {
    if chosen.source == Source::Beyond {
        return format!("{key}: left as it is ({})", chosen.source.as_str());
    }
    if chosen.keep {
        return format!("{key}: kept");
    }
    format!(
        "{key}: {} -> {} ({})",
        old.shown(),
        note_stamp::format_instant(chosen.ms),
        chosen.source.as_str()
    )
}

/// The last lines: what an apply does to the notes' file times (it does not restore them).
fn file_time_note(keeps: bool, applied: bool) -> String {
    let mut out = if applied {
        "note: every note written now has the time of this run as its file modified time (not restored): by modified time they sort first\n".to_string()
    } else {
        "note: apply gives every note it writes the time of the run as its file modified time (not restored)\n".to_string()
    };
    if !keeps {
        out.push_str(&format!(
            "note: this vault does not keep the keys: turn on {} so recents sort by updated_at\n",
            note_stamp::SETTING_KEY
        ));
    }
    out
}

struct Report<'a> {
    apply: bool,
    keeps: bool,
    repo_present: bool,
    live: bool,
    history: &'a note_history::History,
    refusals: &'a [Refusal],
    rows: &'a [Row],
    skipped: &'a [(String, Skip)],
    unchanged: usize,
    notes: usize,
    summary: &'a Summary,
    commit: Option<&'a str>,
    commit_note: Option<&'a str>,
    shallow_beyond: usize,
    /// Notes this run wrote that were saved by someone else before the version: left out of it.
    held_back: &'a [String],
}

impl Report<'_> {
    fn json(&self) -> String {
        let notes: Vec<Value> = self
            .rows
            .iter()
            .map(|r| {
                json!({
                    "path": r.rel,
                    "createdAt": value_json(&r.old_created, &r.decision.created),
                    "updatedAt": value_json(&r.old_updated, &r.decision.updated),
                })
            })
            .collect();
        json_pretty(&json!({
            "applied": self.apply && self.refusals.is_empty(),
            "refused": self.apply && !self.refusals.is_empty(),
            "keepsKeys": self.keeps,
            "repository": {
                "present": self.repo_present,
                "commitsRead": self.history.commits,
                "incomplete": self.history.incomplete,
                "live": self.live,
            },
            "refusals": self.refusals.iter().map(|r| json!({
                "reason": r.reason,
                "paths": r.paths,
            })).collect::<Vec<_>>(),
            "counts": {
                "notes": self.notes,
                "write": self.rows.len(),
                "unchanged": self.unchanged,
                "skipped": self.skipped.len(),
                "createdBeyondHistory": self.shallow_beyond,
            },
            "summary": {
                "createdAt": self.summary.created.json(),
                "updatedAt": self.summary.updated.json(),
                "warnings": self.summary.warnings.iter().map(Warning::json).collect::<Vec<_>>(),
            },
            "skipped": self
                .skipped
                .iter()
                .map(|(p, why)| json!({ "path": p, "reason": why.code() }))
                .collect::<Vec<_>>(),
            "notes": notes,
            "commit": self.commit,
            "heldBack": self.held_back,
            "fileTimes": "every written note gets the time of the run as its file modified time",
        })) + "\n"
    }

    fn text(&self) -> String {
        let apply = self.apply;
        // the apply that was asked for and went through: a refused one wrote nothing
        let done = apply && self.refusals.is_empty();
        let mut out = String::new();
        if !apply {
            out.push_str("dry run: nothing is written (add `apply` to write)\n");
        }
        out.push_str(&format!(
            "vault keeps the keys: {}\n",
            if self.keeps {
                "yes".to_string()
            } else {
                format!("no ({} is off)", note_stamp::SETTING_KEY)
            }
        ));
        out.push_str(&if self.repo_present {
            format!(
                "history: {} commit{} read in one pass{}; {}\n",
                self.history.commits,
                plural(self.history.commits, "", "s"),
                if self.history.incomplete {
                    " (incomplete: a shallow clone)"
                } else {
                    ""
                },
                if self.live {
                    "apply saves one version"
                } else {
                    "apply saves no version (history is off, paused or not set up)"
                }
            )
        } else {
            "history: none (no repository, or no commit yet)\n".to_string()
        });
        for r in self.refusals {
            out.push_str(&format!(
                "{}: {}\n",
                if apply {
                    "refused"
                } else {
                    "apply would be refused"
                },
                r.reason
            ));
            for p in &r.paths {
                out.push_str(&format!("\t{p}\n"));
            }
        }
        if !apply {
            for r in self.rows {
                out.push_str(&format!(
                    "{}\t{}\t{}\n",
                    r.rel,
                    value_text("created_at", &r.old_created, &r.decision.created),
                    value_text("updated_at", &r.old_updated, &r.decision.updated),
                ));
            }
        }
        for (path, why) in self.skipped {
            out.push_str(&format!("skipped\t{path}\t{}\n", why.label()));
        }
        for path in self.held_back {
            out.push_str(&format!(
                "held back\t{path}\tchanged since it was written: left pending, not in the version\n"
            ));
        }
        out.push_str(&format!("{}\n", self.summary.created.line("created_at")));
        out.push_str(&format!("{}\n", self.summary.updated.line("updated_at")));
        for w in &self.summary.warnings {
            out.push_str(&format!("{}\n", w.text()));
        }
        let mut by_reason: BTreeMap<Skip, usize> = BTreeMap::new();
        for (_, why) in self.skipped {
            *by_reason.entry(*why).or_default() += 1;
        }
        out.push_str(&format!(
            "{}: {}\nunchanged: {}\nskipped: {}{}\n",
            if done { "written" } else { "would write" },
            self.rows.len(),
            self.unchanged,
            self.skipped.len(),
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
        if let Some(id) = self.commit {
            out.push_str(&format!("saved a version {}\n", &id[..id.len().min(8)]));
        } else if let Some(note) = self.commit_note {
            out.push_str(&format!("{note}\n"));
        }
        if self.rows.is_empty() && self.skipped.is_empty() && self.refusals.is_empty() {
            out.push_str("nothing to do\n");
        }
        if !self.rows.is_empty() && self.refusals.is_empty() {
            out.push_str(&file_time_note(self.keeps, done));
        }
        out
    }
}

pub fn migrate(ctx: &Ctx, args: &Args, spec: &CommandSpec) -> Result<String, CliError> {
    let format = args.format(spec)?;
    let apply = args.flag("apply");
    let root = ctx.root()?;
    if apply && ctx.env.mcp.get().is_some() {
        return Err(CliError::fail(
            "timestamps:migrate apply is for the vault's owner: run it yourself in a terminal, not from an agent chat",
        ));
    }
    // the environment's chat variables are not the only way a call comes from an agent: a shell
    // an agent starts has no terminal
    if apply && !(ctx.env.interactive)() {
        return Err(CliError::fail(
            "timestamps:migrate apply needs a terminal (standard input and output): run it yourself, not from a script or an agent's shell",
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
    let live_lfs = versions::live(ctx, root)?;
    let repo = git::Repo::open_with(root, live_lfs.unwrap_or(git::Lfs::OFF))
        .map_err(|e| CliError::fail(e.to_string()))?
        .filter(git::Repo::has_commits);
    let live = repo.is_some() && live_lfs.is_some();
    let head_read = repo.as_ref().and_then(git::Repo::head_id_string);

    let history = match &repo {
        Some(repo) => {
            let targets: Vec<note_history::Target> =
                rels.iter().map(|rel| target(root, rel, &st)).collect();
            note_history::read(repo, &targets, &|bytes| {
                std::str::from_utf8(bytes)
                    .ok()
                    .and_then(note_stamp::stamp_hash)
            })
            .map_err(|e| CliError::fail(format!("the history could not be read: {e}")))?
        }
        None => note_history::History::default(),
    };

    let mut writes: Vec<Row> = Vec::new();
    let mut skipped: Vec<(String, Skip)> = Vec::new();
    let mut unchanged = 0usize;
    // the notes already holding their values, kept only where an interrupted run can have left
    // them pending
    let mut settled: BTreeSet<String> = BTreeSet::new();
    let mut summary = Summary {
        created: Tally::default(),
        updated: Tally::default(),
        warnings: Vec::new(),
    };
    for rel in &rels {
        let decided = match plan(root, rel, &history, &st) {
            Verdict::Unchanged(d) => {
                unchanged += 1;
                if live {
                    settled.insert(rel.clone());
                }
                d
            }
            Verdict::Skip(why) => {
                skipped.push((rel.clone(), why));
                continue;
            }
            Verdict::Write(row) => {
                let d = row.decision;
                writes.push(*row);
                d
            }
        };
        summary.created.add(&decided.created);
        summary.updated.add(&decided.updated);
    }
    summary.warnings = warnings("created_at", &summary.created, &history)
        .into_iter()
        .chain(warnings("updated_at", &summary.updated, &history))
        .collect();

    // what makes the apply refuse (the dry run says it too): nothing is written then
    let mut refusals: Vec<Refusal> = Vec::new();
    if let Some(r) = app_has_open(ctx, root) {
        refusals.push(r);
    }
    if !is_vault(ctx, root) {
        refusals.push(Refusal::of(
            "this folder is not a vault (no .obsidian or .writer folder, and not one of Writer's workspaces): go to the vault's folder or give vault=",
        ));
    }
    if let Some(repo) = &repo {
        let touched: BTreeSet<&str> = writes.iter().map(|r| r.rel.as_str()).collect();
        refusals.extend(repository_refusals(root, repo, &touched, live)?);
    }
    let keeps = note_stamp::keeps(root);
    let shallow_beyond = history.created_beyond.len();
    let report = |rows: &[Row],
                  skipped: &[(String, Skip)],
                  unchanged: usize,
                  refusals: &[Refusal],
                  commit: Option<&str>,
                  commit_note: Option<&str>,
                  held_back: &[String]|
     -> String {
        let r = Report {
            apply,
            keeps,
            repo_present: repo.is_some(),
            live,
            history: &history,
            refusals,
            rows,
            skipped,
            unchanged,
            notes: rels.len(),
            summary: &summary,
            commit,
            commit_note,
            shallow_beyond,
            held_back,
        };
        if format == "json" {
            r.json()
        } else {
            r.text()
        }
    };
    if apply && !refusals.is_empty() {
        // the message has counts; the notes it is about are listed on stdout, never in the log
        ctx.set_failure_output(report(
            &writes,
            &skipped,
            unchanged,
            &refusals,
            None,
            None,
            &[],
        ));
        return Err(CliError::fail(format!(
            "nothing was written: {}",
            refusals
                .iter()
                .map(|r| r.reason.as_str())
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    if !apply {
        return Ok(report(
            &writes,
            &skipped,
            unchanged,
            &refusals,
            None,
            None,
            &[],
        ));
    }

    // the apply: the history must be what was read
    let moved = |repo: &git::Repo| repo.head_id_string() != head_read;
    let history_moved =
        "the history changed while it was read (a sync, or a commit by another program)";
    if repo.as_ref().is_some_and(moved) {
        return Err(CliError::fail(format!(
            "nothing was written: {history_moved}: run it again"
        )));
    }
    // each note read again under the note-write lock and written only if it is still the text the
    // decision was made from
    let mut written: Vec<Row> = Vec::new();
    for mut row in writes.drain(..) {
        let Ok(at) = vault_ops::confine(root, &row.rel) else {
            skipped.push((row.rel, Skip::Unwritable(Unwritable::Unreadable)));
            continue;
        };
        let wrote = std::cell::Cell::new(0u64);
        let decide = |text: &str, _: i64, _: u64| -> Result<String, Skip> {
            if fingerprint(text) != row.fingerprint {
                return Err(Skip::Changed);
            }
            match migrate::apply(text, &row.decision, st.zone) {
                Ok(Some(out)) => {
                    wrote.set(fingerprint(&out));
                    Ok(out)
                }
                Ok(None) => Err(Skip::Changed),
                Err(migrate::Unpatchable) => Err(Skip::Unpatchable),
            }
        };
        match vault_ops::rewrite_checked(root, &row.rel, &at.abs, true, decide) {
            Ok(Rewrote::Wrote) => {
                row.wrote = wrote.get();
                written.push(row);
            }
            Ok(Rewrote::Skipped(why)) => skipped.push((row.rel, why)),
            Ok(Rewrote::Moved { .. }) => skipped.push((row.rel, Skip::Changed)),
            Ok(Rewrote::Unwritable(why)) => skipped.push((row.rel, Skip::Unwritable(why))),
            Err(e) => {
                ctx.set_failure_output(format!("error: {e}\n"));
                return Err(CliError::fail(format!(
                    "{} note{} written before a write failed: run it again to finish",
                    written.len(),
                    plural(written.len(), "", "s")
                )));
            }
        }
    }
    skipped.sort_by(|a, b| a.0.cmp(&b.0));

    // one commit of these notes, and of the ones an interrupted run left pending: nothing else
    let mut commit: Option<String> = None;
    let mut commit_note: Option<&str> = None;
    let mut held_back: Vec<String> = Vec::new();
    if let (true, Some(repo), Some(lfs)) = (live, repo.as_ref(), live_lfs) {
        if moved(repo) {
            return Err(CliError::fail(format!(
                "{} note{} written, not saved in a version: {history_moved}; run it again to save them",
                written.len(),
                plural(written.len(), "", "s")
            )));
        }
        // a note written now goes into the version only while the file holds exactly the text this
        // run wrote: one saved by someone else since stays pending, and is said
        let mut ours: BTreeSet<&str> = BTreeSet::new();
        for r in &written {
            let holds = vault_ops::read_text_in(root, &root.join(&r.rel))
                .is_ok_and(|text| fingerprint(&text) == r.wrote);
            if holds {
                ours.insert(r.rel.as_str());
            } else {
                held_back.push(r.rel.clone());
            }
        }
        let head = repo.head_id_string().unwrap_or_default();
        // the notes written now that Git tracks, and the ones an interrupted run left pending: a
        // note this run found already holding its values (`unchanged`) whose only difference from
        // HEAD is the two keys, which is what an interrupted run leaves
        let pick: BTreeSet<String> = repo
            .changes()
            .map_err(|e| CliError::fail(e.to_string()))?
            .into_iter()
            .filter_map(|c| match c {
                Change::Edit(p)
                    if ours.contains(p.as_str())
                        || (settled.contains(&p) && only_keys_differ(root, repo, &head, &p)) =>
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
                plural(pick.len(), "", "s")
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
                Ok(None) => {
                    commit_note = Some("nothing left to save in a version (check the history)")
                }
                Err(e) => {
                    ctx.set_failure_output(format!("error: {e}\n"));
                    return Err(CliError::fail(format!(
                        "{} note{} written, not saved in a version: run it again to save them",
                        written.len(),
                        plural(written.len(), "", "s")
                    )));
                }
            }
        }
    }

    log::info!(
        "note timestamps migration: apply, {} written, {unchanged} unchanged, {} skipped, {} commits read",
        written.len(),
        skipped.len(),
        history.commits
    );
    Ok(report(
        &written,
        &skipped,
        unchanged,
        &refusals,
        commit.as_deref(),
        commit_note,
        &held_back,
    ))
}

#[cfg(test)]
#[path = "stamps_tests.rs"]
mod tests;
