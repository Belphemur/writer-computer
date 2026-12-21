//! What the history says of each note's two times, read in one pass for the whole vault (phase 5
//! of `SPECs/note-timestamps-spec.md`, ADR 2026-12-18 section 8): the migration's source of
//! `updated_at` and `created_at`. Tauri-free, and it names no `gix`: it reads through [`Repo`].
//!
//! The walk follows the first-parent chain from HEAD, newest commit first, once, whatever the
//! number of notes: each commit's tree changes are looked at only for the notes still being
//! followed, and only a changed note's two blobs are read (one at a time, their hashes
//! remembered), so memory does not grow with the history. A note is followed backwards under the
//! path it had in the newer commit; a rename moves it to the old path (Writer's own
//! `Writer-Move` trailers, then the same blob, then a unique similar text, `renames::detect`).
//!
//! - `updated`: the committer time of the newest commit that changed the note's content. A commit
//!   that only moved or renamed it, or changed only the two keys' lines (the `stamp_hash` is the
//!   same on both sides), is skipped; so is every modification in a commit that carries a
//!   `Writer-Move` trailer, which is where a move's link rewrites of other notes live.
//! - `created`: the committer time of the commit that first added it, following renames back.
//!
//! A merge commit is read against its first parent only, so what it brought in is dated by the
//! merge. Writer's own sync replays in a line, which makes this exact for its history.

use super::message;
use super::renames::{self, Similar};
use super::repo::{Entry, Mode, Repo, Result, TreeChange};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// A note to date and, for a stored date-only `updated_at`, the local day it names (`[start, end)`,
/// UTC milliseconds): the pass then also keeps the newest content commit that falls on that day,
/// which is the one that settles a date-only value, not the newest one overall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub path: String,
    pub day: Option<(i64, i64)>,
}

pub use crate::note_stamp::migrate::HistoryTimes as NoteTimes;

/// The result of one pass.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct History {
    /// The notes that are in HEAD, by their vault-relative path now. A note that is not in HEAD
    /// (new, ignored) has no entry.
    pub times: BTreeMap<String, NoteTimes>,
    /// How many commits the pass looked at.
    pub commits: usize,
    /// The history ends in a commit whose parent is missing (a shallow clone): a note whose
    /// first commit lies beyond has no `created`.
    pub incomplete: bool,
    /// With `incomplete`: the notes whose first commit lies beyond the boundary, so no time is
    /// known for when they were created (not even a lower bound is claimed).
    pub created_beyond: BTreeSet<String>,
    /// The commits (id and subject line) that dated at least one value, by their time: what the
    /// migration names when many values share one. More than one commit can share a second.
    pub dated_by: BTreeMap<i64, Vec<(String, String)>>,
}

#[cfg(test)]
thread_local! {
    /// Passes started on this thread (a test asserts one pass for any number of notes).
    pub(crate) static PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Is what differs between two versions of a note nothing but links a move retargeted?
fn links_only(repo: &Repo, before: &Entry, after: &Entry) -> bool {
    let text = |e: &Entry| {
        repo.blob(&e.id)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    };
    match (text(before), text(after)) {
        (Some(b), Some(a)) => crate::relocate::linkfix::only_links_retargeted(&b, &a),
        _ => false,
    }
}

/// The times of `notes` (vault-relative paths) in one pass over the history of `repo`.
/// `hash` is the content hash a commit's two sides are compared by (`note_stamp::stamp_hash` of
/// the bytes as text): equal hashes are no content change. `None` from it (not UTF-8, front
/// matter that does not parse) never counts as equal.
pub fn read(repo: &Repo, notes: &[Target], hash: &dyn Fn(&[u8]) -> Option<i64>) -> Result<History> {
    #[cfg(test)]
    PASSES.with(|p| p.set(p.get() + 1));
    let mut out = History::default();
    let Some(head) = repo.head_id_string() else {
        return Ok(out);
    };
    // the path a followed note has in the commit being looked at -> its path now
    let mut alive: BTreeMap<String, String> = BTreeMap::new();
    let mut days: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for note in notes {
        let tracked = repo
            .entry_at(Some(&head), &note.path)?
            .is_some_and(|e| e.mode != Mode::Link);
        if tracked {
            alive.insert(note.path.clone(), note.path.clone());
            out.times.insert(note.path.clone(), NoteTimes::default());
            days.extend(note.day.map(|d| (note.path.clone(), d)));
        }
    }
    let mut hashes: HashMap<String, Option<i64>> = HashMap::new();
    let mut hash_of = |e: &Entry| -> Option<i64> {
        *hashes
            .entry(e.id.clone())
            .or_insert_with(|| repo.blob(&e.id).ok().and_then(|b| hash(&b)))
    };
    let mut next = Some(head);
    while let Some(rev) = next.take().filter(|_| !alive.is_empty()) {
        let data = repo.commit_data(&rev)?;
        let parent = data.parents.first().cloned();
        if let Some(p) = &parent {
            // a shallow clone's boundary: its changes against a parent that is not here are not
            // changes, so nothing of it is read
            if repo.commit_data(p).is_err() {
                out.incomplete = true;
                break;
            }
        }
        out.commits += 1;
        let changes = repo.tree_changes(parent.as_deref(), Some(&rev))?;
        next = parent;
        if !changes
            .iter()
            .any(|c| c.after.is_some() && alive.contains_key(&c.path))
        {
            continue;
        }
        let time = data.committer.seconds.saturating_mul(1000);
        let mut used = false;
        let moves = message::parse(&String::from_utf8_lossy(&data.message)).moves;
        // the files that can pair as a rename: every note added and every note removed here (an
        // addition that is not followed still takes its own source, so another note's earlier
        // dates are never handed to a followed one); only the vault's notes, never a tool's
        // Markdown file
        let relevant: Vec<TreeChange> = changes
            .iter()
            .filter(|c| {
                matches!((&c.before, &c.after), (None, Some(_)) | (Some(_), None))
                    && crate::note_stamp::eligible(&c.path)
            })
            .cloned()
            .collect();
        let renamed: BTreeMap<String, String> = if relevant.iter().any(|c| c.after.is_none()) {
            renames::detect(
                &relevant,
                &moves,
                &|e| repo.blob(&e.id).ok(),
                Similar::InCommit,
            )
            .into_iter()
            .map(|(from, to)| (to, from))
            .collect()
        } else {
            BTreeMap::new()
        };
        let mut rekey: Vec<(String, String, String)> = Vec::new();
        let mut ended: Vec<String> = Vec::new();
        for c in changes {
            let Some(note) = alive.get(&c.path) else {
                continue;
            };
            let Some(after) = c.after.as_ref().filter(|e| e.mode != Mode::Link) else {
                continue;
            };
            let times = out.times.entry(note.clone()).or_default();
            let day = days.get(note);
            let wanted = |t: &NoteTimes| {
                t.updated.is_none() || day.is_some_and(|_| t.updated_on_day.is_none())
            };
            // a content commit: the note's two sides differ in more than the two keys, and, in a
            // commit that carries Writer moves, in more than the links a move retargeted
            let changed = |before: &Entry, hash_of: &mut dyn FnMut(&Entry) -> Option<i64>| {
                let differs =
                    !matches!((hash_of(before), hash_of(after)), (Some(a), Some(b)) if a == b);
                differs && (moves.is_empty() || !links_only(repo, before, after))
            };
            let mut content = |times: &mut NoteTimes| {
                used = true;
                times.updated.get_or_insert(time);
                if day.is_some_and(|&(s, e)| (s..e).contains(&time)) {
                    times.updated_on_day.get_or_insert(time);
                }
            };
            match (&c.before, renamed.get(&c.path)) {
                (Some(before), _) => {
                    if wanted(times) && changed(before, &mut hash_of) {
                        content(times);
                    }
                }
                (None, Some(from)) => {
                    let moved_from = relevant
                        .iter()
                        .find(|r| r.path == *from)
                        .and_then(|r| r.before.as_ref());
                    if wanted(times) && moved_from.is_none_or(|b| changed(b, &mut hash_of)) {
                        content(times);
                    }
                    rekey.push((c.path.clone(), from.clone(), note.clone()));
                }
                (None, None) => {
                    times.created = Some(time);
                    content(times);
                    ended.push(c.path.clone());
                }
            }
        }
        if used {
            let message = String::from_utf8_lossy(&data.message);
            out.dated_by.entry(time).or_default().push((
                rev.clone(),
                message.lines().next().unwrap_or("").to_string(),
            ));
        }
        for path in ended {
            alive.remove(&path);
        }
        for (to, from, note) in rekey {
            alive.remove(&to);
            alive.entry(from).or_insert(note);
        }
    }
    if out.incomplete {
        out.created_beyond = alive.into_values().collect();
    }
    Ok(out)
}

#[cfg(test)]
#[path = "note_history_tests.rs"]
mod tests;
