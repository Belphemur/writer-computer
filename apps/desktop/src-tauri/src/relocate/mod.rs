//! Rename or move one vault file and keep every link to it working. The one
//! implementation behind `writer move` and the app's
//! sidebar rename (`commands/fs.rs::relocate_entry`); spec:
//! `SPECs/filename-links-and-rename-spec.md`, decision:
//! `docs/decisions/2026-11-16-links-resolve-by-file-name-and-rename-rewrites-links-through-one-rust-function.md`.
//!
//! [`plan`] computes the whole edit set first (no write); [`apply`] stages
//! every changed file next to its target, moves the file, then commits the
//! staged files, rolling back on an I/O error. Nothing here touches
//! `.obsidian` (confinement refuses it) and the text rewrite is byte-minimal
//! (`linkfix.rs`).

pub mod linkfix;
pub mod retitle;

use crate::index::kinds;
use crate::index::link_rewrite::{LinkSource, Moves};
use crate::index::resolve::PathIndex;
use crate::index::Index;
use crate::open_folder;
use crate::vault_ops::{self, VaultOpError};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// One file whose text changes. `rel` is its path *before* the move.
#[derive(Debug, Clone)]
pub struct FileEdit {
    pub rel: String,
    pub before: String,
    pub after: String,
    pub links: usize,
}

#[derive(Debug, Clone)]
pub struct Plan {
    pub root: PathBuf,
    pub from: String,
    pub to: String,
    pub from_abs: PathBuf,
    pub to_abs: PathBuf,
    /// A folder move: every indexed file under `from` goes to the same place under `to`.
    pub is_dir: bool,
    /// The link pass ran (an index was ready and the move is of something a link can point at).
    pub linked: bool,
    /// Where each file that moves goes, vault-relative (the one file, or every file of a folder).
    /// A referrer in it is rewritten at its new place, after the move.
    pub moved: Moves,
    /// Only the letter case changes (two names for one file on a
    /// case-insensitive filesystem): done through a temporary name.
    pub case_only: bool,
    pub edits: Vec<FileEdit>,
    /// Links that point at the file but whose text could not be rewritten.
    pub skipped: usize,
    /// Files that could not be read as UTF-8 text and were left alone.
    pub unreadable: Vec<String>,
    /// Chat-note referrers owned by another device: read-only here, so their links stay broken
    /// and the move reports it rather than claiming the vault is clean (D4).
    pub foreign: Vec<String>,
}

impl Plan {
    pub fn links(&self) -> usize {
        self.edits.iter().map(|e| e.links).sum()
    }
}

const RESERVED_WINDOWS: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// A file name (no folders) Writer is willing to create. Mirrors the
/// characters Obsidian refuses (`* " \ / < > : | ?`) plus the ones that break
/// wikilinks (`# ^ [ ]`), control characters, names the OS reserves, hidden
/// names (the index ignores them) and the protected folders.
pub fn validate_file_name(name: &str) -> Result<(), VaultOpError> {
    let bad = |why: &str| {
        Err(VaultOpError::Invalid(format!(
            "invalid file name {name:?}: {why}"
        )))
    };
    if name.trim().is_empty() {
        return bad("empty");
    }
    if name != name.trim() || name.ends_with('.') {
        return bad("no leading/trailing space or trailing dot");
    }
    if name.len() > 255 {
        return bad("longer than 255 bytes");
    }
    if let Some(c) = name
        .chars()
        .find(|c| c.is_control() || "*\"\\/<>:|?#^[]".contains(*c))
    {
        return bad(&format!("contains {c:?}"));
    }
    if name.starts_with('.') {
        return bad("hidden names are not indexed");
    }
    let stem = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    if RESERVED_WINDOWS.contains(&stem.as_str()) {
        return bad("reserved name");
    }
    Ok(())
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

/// Are `a` and `b` two spellings of one entry of a folder (a disk that ignores case)? Two entries
/// that are one file (hard links) are not.
pub(crate) fn same_entry(a: &Path, b: &Path) -> bool {
    let fold = |p: &Path| crate::index::resolve::lower(&p.to_string_lossy());
    if a == b {
        return true;
    }
    if fold(a) != fold(b) || !same_file(a, b) {
        return false;
    }
    let listed = |p: &Path| {
        let (folder, name) = open_folder::Folder::of(p).ok()?;
        Some(folder.names().ok()?.iter().any(|n| n == name))
    };
    !(listed(a) == Some(true) && listed(b) == Some(true))
}

fn name_of(path: &str) -> &str {
    path.rfind('/').map_or(path, |i| &path[i + 1..])
}

/// What a move checks, by who asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveScope {
    /// The CLI, a project's archive: the vault's rules (`.obsidian` and `.git` are refused, a
    /// file name is validated) for every path.
    Strict,
    /// The app, for a path the window has authorized (`authorize_path`: the sidebar, the Obsidian
    /// host's vault, a chat). What the caller authorized in a protected or hidden folder
    /// (`.obsidian/plugins/x/data.json`) is moved with no link pass (nothing links to it), and a
    /// file name is validated only for a note whose links are rewritten.
    Authorized,
}

/// Which referrers the link pass may edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkEdits<'a> {
    /// Every referrer (and a moved chat-note target) with a link to what moves. A chat-note
    /// referrer is edited only when the acting `device` owns it (or it is a legacy/unowned note):
    /// `None` cannot prove ownership of an owned chat note, so a foreign device's note is never
    /// rewritten or moved.
    All(Option<&'a str>),
    /// Skip chat-shaped referrers entirely: the test-only skip-all policy. Production callers use
    /// [`LinkEdits::All`] with the acting device so own and legacy chat notes follow while a
    /// foreign device's note is gated; `relink_children` stays the child-property safety net.
    ExceptChatNotes,
}

/// Can the acting device rewrite the chat-note referrer holding `text`? A chat note is edited
/// only when the device owns it (or it is legacy/unowned); a foreign, half-owned or malformed
/// note is left untouched. The one ownership guard shared by every link-rewriting caller.
pub(crate) fn chat_note_allows(text: &str, device: Option<&str>) -> bool {
    let Ok(Some(meta)) = crate::agent::chat_store::meta_from_text(text) else {
        return false;
    };
    crate::agent::chat_store::owner_allows(&meta, device).is_ok()
}

/// Is `rel` somewhere a link can point: not in a hidden or protected folder (a chat note is the
/// one hidden file that is a link target)?
fn linkable_place(rel: &str) -> bool {
    crate::code_files::is_chat_note_shape(rel) || !rel.split('/').any(|part| part.starts_with('.'))
}

/// Compute (without writing) what moving `from` to `to` (vault-relative or
/// absolute paths; a file or a folder) changes. `update_links: false` plans the move alone.
pub fn plan(
    root: &Path,
    index: &Index,
    from: &str,
    to: &str,
    update_links: bool,
) -> Result<Plan, VaultOpError> {
    plan_with(
        root,
        Some(index),
        from,
        to,
        update_links,
        MoveScope::Strict,
        LinkEdits::All(None),
    )
}

/// [`plan`] with the acting device identity: a chat-note referrer is edited only when that device
/// owns it (or it is legacy/unowned). `writer move` uses this.
pub fn plan_for_device(
    root: &Path,
    index: &Index,
    from: &str,
    to: &str,
    update_links: bool,
    device: Option<&str>,
) -> Result<Plan, VaultOpError> {
    plan_with(
        root,
        Some(index),
        from,
        to,
        update_links,
        MoveScope::Strict,
        LinkEdits::All(device),
    )
}

fn plan_with(
    root: &Path,
    index: Option<&Index>,
    from: &str,
    to: &str,
    update_links: bool,
    scope: MoveScope,
    edits: LinkEdits<'_>,
) -> Result<Plan, VaultOpError> {
    let confine_any = |p: &str| match scope {
        MoveScope::Strict => vault_ops::confine(root, p),
        MoveScope::Authorized => vault_ops::confine_unprotected(root, p),
    };
    let src = confine_any(from)?;
    let lexical_from = vault_ops::lexical_rel(root, from)?;
    let is_dir = src.abs.is_dir();
    if !is_dir && !src.abs.is_file() {
        return Err(VaultOpError::NotFound(format!(
            "file not found: {}",
            src.rel
        )));
    }
    // Chat-shape is decided on both spellings: the lexical path as typed and the resolved one
    // (a folder link can reach or create a chat note under an alias that is not chat-shaped).
    // A lexically chat-shaped path is refused for its link first, as before; a path that only
    // resolves to a chat shape is judged by ownership first (a foreign note is refused as
    // ownership, an own/legacy one for the link); a moved chat-note file must be writable by
    // the acting device (refused with the shared ownership message).
    let lexical_shaped = crate::agent::chat_store::is_chat_shaped_path(&lexical_from);
    let resolved_shaped = crate::agent::chat_store::is_chat_shaped_path(&src.rel);
    let chat_note = crate::agent::chat_store::is_chat_note_path(&lexical_from)
        || crate::agent::chat_store::is_chat_note_path(&src.rel);
    if lexical_shaped {
        if let Some(link) = crate::fs_entry::symlink_in_path(root, Path::new(&lexical_from)) {
            return Err(VaultOpError::Invalid(format!(
                "{from} goes through the link {}, which Writer does not write through",
                link.display()
            )));
        }
    }
    // A project folder is never moved through a symlink either (the same no-links rule as
    // `chat_store::chats_dir`): its lexical path, not the resolved target, is what the user sees.
    if is_dir
        && src.abs.join(crate::agent::project::PROJECT_FILE).is_file()
        && crate::fs_entry::symlink_in_path(root, Path::new(&lexical_from)).is_some()
    {
        return Err(VaultOpError::Invalid(format!(
            "{from} goes through a link, which Writer does not move a project through"
        )));
    }
    if !is_dir && chat_note {
        let text = vault_ops::read_text(&src.abs)?;
        let device = match edits {
            LinkEdits::All(device) => device,
            LinkEdits::ExceptChatNotes => None,
        };
        if !chat_note_allows(&text, device) {
            return Err(VaultOpError::Refused(
                crate::agent::chat_store::ownership_refused_message().to_string(),
            ));
        }
    }
    if (lexical_shaped || resolved_shaped)
        && crate::fs_entry::symlink_in_path(root, Path::new(&lexical_from)).is_some()
    {
        return Err(VaultOpError::Invalid(format!(
            "{from} goes through a link, which Writer does not write through"
        )));
    }
    let (to_rel, to_abs) = {
        let c = confine_any(to)?;
        let lexical_to = vault_ops::lexical_rel(root, to)?;
        if crate::agent::chat_store::is_chat_shaped_path(&lexical_to)
            || crate::agent::chat_store::is_chat_shaped_path(&c.rel)
        {
            if let Some(link) = crate::fs_entry::symlink_in_path(root, Path::new(&lexical_to)) {
                return Err(VaultOpError::Invalid(format!(
                    "{to} goes through the link {}, which Writer does not write through",
                    link.display()
                )));
            }
        }
        let wanted = to.trim().trim_start_matches('/');
        if c.rel != wanted && c.rel.eq_ignore_ascii_case(wanted) {
            // keep the spelling asked for on a case-insensitive file system
            let mut abs = c.abs.clone();
            abs.pop();
            abs.push(name_of(wanted));
            (wanted.to_string(), abs)
        } else {
            (c.rel, c.abs)
        }
    };
    // The link pass: only for what a link can point at, in a place a link can point
    let linked =
        index.is_some() && update_links && linkable_place(&src.rel) && linkable_place(&to_rel);
    let must_validate = match scope {
        MoveScope::Strict => !is_dir,
        MoveScope::Authorized => linked && !is_dir && kinds::is_markdown_path(&src.rel),
    };
    if must_validate {
        validate_file_name(name_of(&to_rel))?;
    }
    if is_dir && to_rel.starts_with(&format!("{}/", src.rel)) {
        return Err(VaultOpError::Invalid(
            "a folder cannot be moved into itself".into(),
        ));
    }
    if to_rel == src.rel {
        return Err(VaultOpError::Invalid(
            "source and destination are the same".into(),
        ));
    }
    let case_only = to_rel.eq_ignore_ascii_case(&src.rel) && same_file(&src.abs, &to_abs);
    if to_abs.exists() && !case_only {
        return Err(VaultOpError::Invalid(format!("{to_rel} already exists")));
    }
    let mut plan = Plan {
        root: root.to_path_buf(),
        from: src.rel.clone(),
        to: to_rel.clone(),
        from_abs: src.abs.clone(),
        to_abs,
        is_dir,
        linked: false,
        moved: Moves::new(),
        case_only,
        edits: Vec::new(),
        skipped: 0,
        unreadable: Vec::new(),
        foreign: Vec::new(),
    };
    // Code files are not link targets: renaming `run.py` rewrites no note.
    let Some(index) = index.filter(|_| {
        linked && (is_dir || !crate::code_files::is_code_path(std::path::Path::new(&src.rel)))
    }) else {
        if !is_dir {
            plan.moved.insert(src.rel.clone(), to_rel);
        }
        return Ok(plan);
    };

    let cached = index
        .cached_paths()
        .map_err(|e| VaultOpError::Io(e.to_string()))?;
    plan.linked = true;
    // the files of a kind whose feature is off: the index lists none of them, the vault is walked,
    // and they take part in the resolution of every link like any listed file
    let unlisted = unlisted_link_files(root, &cached);
    let mut before: PathIndex = (*cached).clone();
    for path in &unlisted {
        before.insert(path.clone());
    }
    plan.moved = if is_dir {
        let prefix = format!("{}/", src.rel);
        before
            .paths()
            .filter_map(|p| {
                p.strip_prefix(&prefix)
                    .map(|rest| (p.clone(), format!("{to_rel}/{rest}")))
            })
            .collect()
    } else {
        Moves::from([(src.rel.clone(), to_rel.clone())])
    };
    let mut after: PathIndex = before.clone();
    for old in plan.moved.keys() {
        after.remove(old);
    }
    for new in plan.moved.values() {
        after.insert(new.clone());
    }
    // Candidates: the files the index says link to a moved file, the moved files themselves (their
    // relative links follow them) and the files of a kind whose referrers are found by name. What
    // rewrites a file is its kind's entry in the file-kind registry (`index::kinds`), found by its
    // name: this function knows no format. Each candidate is re-read and every link re-resolved,
    // so a stale index row can only cause a missed file, never a wrong edit. Chat notes are notes
    // like any other: every link is rewritten.
    let mut sources: BTreeSet<String> = BTreeSet::new();
    for old in plan.moved.keys() {
        sources.extend(
            index
                .backlinks(old)
                .map_err(|e| VaultOpError::Io(e.to_string()))?
                .into_iter()
                .map(|b| b.source),
        );
        if kinds::link_kind_of(old).is_some() {
            sources.insert(old.clone());
        }
    }
    sources.extend(named_referrers(root, &cached, &unlisted, &plan.moved));
    let moves = plan.moved.clone();
    for s in sources {
        let is_chat = crate::agent::chat_store::is_chat_note_path(&s);
        let chat_shaped = crate::agent::chat_store::is_chat_shaped_path(&s);
        if chat_shaped && matches!(edits, LinkEdits::ExceptChatNotes) {
            continue;
        }
        let Some((_, links)) = kinds::link_kind_of(&s) else {
            continue;
        };
        let abs = if chat_shaped {
            match vault_ops::confine_with(root, &s, &[]) {
                Ok(c) => c.abs,
                Err(_) => continue,
            }
        } else {
            vault_ops::confine(root, &s)?.abs
        };
        let text = match vault_ops::read_text(&abs) {
            Ok(t) => t,
            Err(_) => {
                plan.unreadable.push(s);
                continue;
            }
        };
        if is_chat {
            // ownership-aware: a chat note is rewritten only when the caller's device owns it
            // (or it is legacy/unowned); a foreign or malformed note is left untouched
            let device = match edits {
                LinkEdits::All(device) => device,
                LinkEdits::ExceptChatNotes => None,
            };
            if !chat_note_allows(&text, device) {
                plan.foreign.push(s);
                continue;
            }
        }
        let s_after = moves.get(&s).map_or(s.as_str(), String::as_str);
        let rewritten = (links.rewrite)(&LinkSource {
            text: &text,
            src: &s,
            src_after: s_after,
            moves: &moves,
            before: &before,
            after: &after,
        });
        let Ok(rw) = rewritten else {
            plan.unreadable.push(s);
            continue;
        };
        plan.skipped += rw.skipped;
        if rw.changed > 0 {
            plan.edits.push(FileEdit {
                rel: s,
                before: text,
                after: rw.text,
                links: rw.changed,
            });
        }
    }
    Ok(plan)
}

/// The files of a kind with a link entry that the index does not list (its feature is off), found
/// by walking the vault as the index would with every feature on. Empty, with no walk, while every
/// such kind is listed.
fn unlisted_link_files(root: &Path, listed: &PathIndex) -> Vec<String> {
    let policy = crate::code_files::policy();
    if !kinds::has_unlisted_link_kind(&policy) {
        return Vec::new();
    }
    let open = crate::code_files::Policy {
        features_off: Default::default(),
        ..policy.clone()
    };
    let known: BTreeSet<&String> = listed.paths().collect();
    crate::index::walk_builder_with(root, open)
        .build()
        .flatten()
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .filter_map(|e| {
            let rel = e.path().strip_prefix(root).ok()?;
            Some(rel.to_string_lossy().replace('\\', "/"))
        })
        .filter(|rel| {
            kinds::link_kind_of(rel).is_some_and(|(kind, _)| kinds::scans_by_name(&policy, kind))
                && !known.contains(rel)
        })
        .collect()
}

/// The files of the kinds whose referrers are found by name (`kinds::scans_by_name`: a `.base`, or a
/// kind whose feature is off, so the index holds none of its links) that mention a moved file: the
/// text holds the name of something that moves, compared the way links resolve (`bucket_key`: NFC,
/// lowercase, the note extension dropped), the cheap test before the kind's rewrite parses it. A
/// file above its kind's read guard (`Extract::max_bytes`, the one the index applies) is never
/// read, with the feature on or off.
fn named_referrers(
    root: &Path,
    listed: &PathIndex,
    unlisted: &[String],
    moved: &Moves,
) -> BTreeSet<String> {
    let policy = crate::code_files::policy();
    let scanned = |rel: &str| {
        kinds::link_kind_of(rel).is_some_and(|(kind, _)| kinds::scans_by_name(&policy, kind))
    };
    let candidates: BTreeSet<&String> = listed
        .paths()
        .filter(|p| scanned(p))
        .chain(unlisted.iter().filter(|p| scanned(p)))
        .collect();
    let names: Vec<String> = moved
        .keys()
        .map(|p| crate::index::resolve::bucket_key(p))
        .collect();
    candidates
        .into_iter()
        .filter(|rel| {
            let cap = kinds::link_kind_of(rel)
                .and_then(|(kind, _)| kind.extract.as_ref().map(|e| (e.max_bytes)()))
                .unwrap_or(u64::MAX);
            let Ok(c) = vault_ops::confine(root, rel) else {
                return false;
            };
            if std::fs::metadata(&c.abs).map_or(true, |m| m.len() > cap) {
                return false;
            }
            let mentions = |t: &str| {
                let t = crate::index::resolve::lower(t);
                names.iter().any(|n| t.contains(n.as_str()))
            };
            let Ok(bytes) = open_folder::read(&c.abs) else {
                return false;
            };
            // the text names it, or the links the kind's own reader finds do (a link inside an
            // encoded block, or spelled with escapes, is not in the raw text)
            std::str::from_utf8(&bytes).is_ok_and(mentions)
                || kinds::link_kind_of(rel)
                    .and_then(|(kind, _)| kind.extract.as_ref())
                    .and_then(|e| (e.run)(Path::new(rel), &bytes).ok())
                    .is_some_and(|x| x.links.iter().any(|l| mentions(l)))
        })
        .cloned()
        .collect()
}

/// What an I/O failure left behind (empty lists: the vault is as it was).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApplyError {
    pub message: String,
    /// Files still carrying the rewritten links although the operation failed.
    pub changed: Vec<String>,
    /// True when the file itself is at the new path although the run failed.
    pub moved: bool,
}

impl std::fmt::Display for ApplyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)?;
        if self.changed.is_empty() && !self.moved {
            write!(f, "; nothing was changed")
        } else {
            write!(
                f,
                "; left in a partial state: file {}, links rewritten in [{}]",
                if self.moved { "moved" } else { "not moved" },
                self.changed.join(", ")
            )
        }
    }
}

/// One rewritten file, staged in a hidden temp file before anything moves. A referrer that does
/// not move is committed over itself; a note that moves (the moved file, or a note inside the
/// moved folder) has its temp next to it BEFORE the move, so it travels with a folder, and is
/// committed over the note at its new place.
struct Staged {
    rel: String,
    /// Where the temp is before the move, and where it is after.
    temp: PathBuf,
    temp_after: PathBuf,
    /// The file the temp replaces: after the move.
    target: PathBuf,
    before: String,
}

fn temp_beside(target: &Path) -> PathBuf {
    target
        .parent()
        .unwrap_or(Path::new("."))
        .join(format!(".~{}", uuid::Uuid::new_v4()))
}

/// Renames by the folders that hold both names (`open_folder`): the paths come with their links
/// resolved, and one put on the way since is an error. It is one move to whoever listens
/// (`vault_writes`), also when it takes two steps.
fn rename_atomic(from: &Path, to: &Path, case_only: bool) -> std::io::Result<()> {
    crate::vault_writes::moving(from, to, || rename_steps(from, to, case_only))
}

/// Gives the file at `from`, which a move brought there, its path `to` back, never over another file
/// (`false` when one is there).
pub(crate) fn put_back(from: &Path, to: &Path) -> std::io::Result<bool> {
    if same_entry(from, to) {
        return rename_atomic(from, to, true).map(|()| true);
    }
    vault_ops::rename_new(from, to)
}

fn rename_steps(from: &Path, to: &Path, case_only: bool) -> std::io::Result<()> {
    if case_only {
        let tmp = temp_beside(from);
        open_folder::rename(from, &tmp)?;
        if let Err(e) = open_folder::rename(&tmp, to) {
            let _ = open_folder::rename(&tmp, from);
            return Err(e);
        }
        Ok(())
    } else {
        open_folder::rename(from, to)
    }
}

/// Writes `text` as the new file `temp`, with the permissions of the file `like` beside it.
fn stage(temp: &Path, text: &str, like: &Path) -> std::io::Result<()> {
    let (folder, name) = open_folder::Folder::of(temp)?;
    let permissions = like.file_name().and_then(|n| folder.permissions(n));
    vault_ops::write_new(&folder, name, &mut text.as_bytes(), permissions).map(|_| ())
}

/// Apply a plan: verify nothing changed since planning, stage the new text of every rewritten
/// file (referrers and moved notes alike), move the file or folder, commit the staged files. On
/// an I/O error everything already done is undone (a committed rewrite gets its old text back);
/// whatever could not be undone is listed in the error.
pub fn apply(plan: &Plan) -> Result<(), ApplyError> {
    apply_with(plan, &open_folder::rename)
}

/// [`apply`] with the commit of one staged file injectable (a test makes it fail).
fn apply_with(
    plan: &Plan,
    commit: &dyn Fn(&Path, &Path) -> std::io::Result<()>,
) -> Result<(), ApplyError> {
    let fail = |message: String, changed: Vec<String>, moved: bool| ApplyError {
        message,
        changed,
        moved,
    };
    // The stamper cannot rename its text over a staged file or a restored one while this runs.
    let _held = vault_ops::hold_note_writes(&plan.root);
    // 1. Verify: a referrer edited since planning would be overwritten.
    for e in &plan.edits {
        match actual_abs(plan, &e.rel).and_then(|abs| vault_ops::read_text(&abs)) {
            Ok(t) if t == e.before => {}
            Ok(_) => {
                return Err(fail(
                    format!("{} changed while planning; retry", e.rel),
                    vec![],
                    false,
                ))
            }
            Err(err) => return Err(fail(format!("cannot read {}: {err}", e.rel), vec![], false)),
        }
    }
    // 2. Stage every rewritten file, the moved notes included (their temp travels with them).
    let moves = plan.from != plan.to;
    let mut staged: Vec<Staged> = Vec::new();
    let cleanup = |staged: &[Staged]| {
        for s in staged {
            let _ = open_folder::remove(&s.temp);
            let _ = open_folder::remove(&s.temp_after);
        }
    };
    for e in &plan.edits {
        let placed = actual_abs(plan, &e.rel).and_then(|here| {
            Ok(match plan.moved.get(&e.rel) {
                Some(new_rel) => (
                    here,
                    vault_ops::settle(&plan.root, &plan.root.join(new_rel))?,
                ),
                None => (here.clone(), here),
            })
        });
        let (here, target) = match placed {
            Ok(placed) => placed,
            Err(err) => {
                cleanup(&staged);
                return Err(fail(
                    format!("cannot stage {}: {err}", e.rel),
                    vec![],
                    false,
                ));
            }
        };
        // a link rewrite is not an edit of the note: the stamper is told, for the note's final
        // name, before anything is written (`vault_ops::exempt_note`)
        vault_ops::exempt_note(
            &plan.root,
            plan.moved.get(&e.rel).unwrap_or(&e.rel),
            &e.after,
        );
        let temp = temp_beside(&here);
        // after the move a temp inside a moved folder is at the same place under the new folder
        let temp_after = if plan.is_dir && moves {
            temp.strip_prefix(&plan.from_abs)
                .map_or_else(|_| temp.clone(), |rest| plan.to_abs.join(rest))
        } else {
            temp.clone()
        };
        if let Err(err) = stage(&temp, &e.after, &here) {
            cleanup(&staged);
            return Err(fail(
                format!("cannot stage {}: {err}", e.rel),
                vec![],
                false,
            ));
        }
        staged.push(Staged {
            rel: e.rel.clone(),
            temp,
            temp_after,
            target,
            before: e.before.clone(),
        });
    }
    // 3. Move the file (a retitle plan, `from == to`, only rewrites text).
    let mut created_dir: Option<PathBuf> = None;
    if let Some(parent) = plan.to_abs.parent().filter(|_| moves) {
        if !parent.exists() {
            if let Err(err) = open_folder::make_parent(&plan.to_abs) {
                cleanup(&staged);
                return Err(fail(
                    format!("cannot create {}: {err}", parent.display()),
                    vec![],
                    false,
                ));
            }
            created_dir = Some(parent.to_path_buf());
        }
    }
    let moved = if moves {
        rename_atomic(&plan.from_abs, &plan.to_abs, plan.case_only)
    } else {
        Ok(())
    };
    if let Err(err) = moved {
        cleanup(&staged);
        if let Some(d) = &created_dir {
            let _ = open_folder::remove_dir(d);
        }
        return Err(fail(
            format!("cannot move {} to {}: {err}", plan.from, plan.to),
            vec![],
            false,
        ));
    }
    // 4. Commit the staged files over their targets.
    let mut done: Vec<&Staged> = Vec::new();
    let mut error: Option<String> = None;
    for s in &staged {
        match commit(&s.temp_after, &s.target) {
            Ok(()) => done.push(s),
            Err(err) => {
                error = Some(format!("cannot update links in {}: {err}", s.rel));
                break;
            }
        }
    }
    let Some(message) = error else {
        // The per-path stores (icons, ignored words) of the moved file or folder follow it;
        // a failure there never fails the move.
        if moves {
            crate::vault_events::moved(&plan.root, &plan.from, &plan.to);
        }
        return Ok(());
    };
    // Roll back: restore committed files (moved notes while they are still at their new place),
    // drop the temps that were not committed, move the file back.
    cleanup(&staged[done.len()..]);
    let mut still_changed: Vec<String> = Vec::new();
    for s in done {
        vault_ops::exempt_note(
            &plan.root,
            plan.moved.get(&s.rel).unwrap_or(&s.rel),
            &s.before,
        );
        if vault_ops::write_text(&s.target, &s.before).is_err() {
            still_changed.push(s.rel.clone());
        }
    }
    let moved_back = !moves || rename_atomic(&plan.to_abs, &plan.from_abs, plan.case_only).is_ok();
    if moved_back {
        if let Some(d) = &created_dir {
            let _ = open_folder::remove_dir(d);
        }
    }
    Err(fail(message, still_changed, !moved_back))
}

/// What [`move_path`] did.
#[derive(Debug, Clone)]
pub struct Moved {
    /// Links rewritten across the vault, the files holding them, and links that could not be.
    pub links: usize,
    pub files: usize,
    pub skipped: usize,
    /// Files that hold links to what moved but that their kind could not read: left as they are
    /// (their links are not updated).
    pub unreadable: usize,
    /// Chat-note referrers owned by another device (read-only here, links left broken).
    pub foreign: usize,
    /// False when the move was done alone (no index, or it was still building): a partial link
    /// graph would miss referrers, so no link was touched.
    pub links_updated: bool,
}

/// The checks every move starts with, for `move_path` and for a caller that shows its plan first
/// (`writer move` with `dry-run`): the vault's canonical root, and a symbolic link itself is never
/// moved (the file or folder it points at is). A caller that passes an index must have one that is
/// ready (the CLI's is built before it returns; `move_path` checks it itself).
pub fn prepare(root: &Path, from: &str) -> Result<PathBuf, VaultOpError> {
    let root = root.canonicalize()?;
    let raw = if Path::new(from).is_absolute() {
        PathBuf::from(from)
    } else {
        root.join(from)
    };
    if std::fs::symlink_metadata(&raw).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err(VaultOpError::Invalid(format!(
            "{from} is a symbolic link: rename or move the real file or folder instead"
        )));
    }
    Ok(root)
}

/// The move of a vault file or folder for every caller that does not show a plan first (the
/// sidebar, the Obsidian host's vault, a chat's rename, a project's archive): the links to what
/// moves are rewritten when `index` is ready, the move is done alone when there is none or it is
/// not. `writer move` plans first (dry run, counts) with [`prepare`], [`plan`] and [`apply`], the
/// same code. `from` and `to` are vault-relative or absolute; `root` is the vault. Nothing else
/// renames a vault file (`rename_inventory_tests` says so).
pub fn move_path(
    root: &Path,
    index: Option<&Index>,
    scope: MoveScope,
    from: &str,
    to: &str,
) -> Result<Moved, VaultOpError> {
    move_path_filtered(root, index, scope, from, to, LinkEdits::All(None))
}

/// [`move_path`] with the link pass admitting `edits`: `LinkEdits::All(device)` gates chat-note
/// referrers by ownership (the chat rename passes the acting device, so own and legacy notes
/// follow while foreign ones are skipped), and `LinkEdits::ExceptChatNotes` is the test-only
/// skip-all policy. The chat store's ownership-aware `relink_children` remains the child-property
/// safety net either way.
pub fn move_path_filtered(
    root: &Path,
    index: Option<&Index>,
    scope: MoveScope,
    from: &str,
    to: &str,
    edits: LinkEdits<'_>,
) -> Result<Moved, VaultOpError> {
    let root = prepare(root, from)?;
    let ready = index.filter(|i| i.is_ready());
    let plan = plan_with(&root, ready, from, to, true, scope, edits)?;
    apply(&plan).map_err(|e| VaultOpError::Io(e.to_string()))?;
    if !plan.unreadable.is_empty() {
        log::warn!(
            "rename: {} file(s) could not be read and keep their old links",
            plan.unreadable.len()
        );
    }
    if !plan.foreign.is_empty() {
        log::warn!(
            "rename: {} link(s) in chat notes owned by another device were not rewritten",
            plan.foreign.len()
        );
    }
    Ok(Moved {
        links: plan.links(),
        files: plan.edits.len(),
        skipped: plan.skipped,
        unreadable: plan.unreadable.len(),
        foreign: plan.foreign.len(),
        links_updated: plan.linked,
    })
}

/// Absolute path of a planned referrer (the moved note: before the move), its links resolved.
fn actual_abs(plan: &Plan, rel: &str) -> Result<PathBuf, VaultOpError> {
    if rel == plan.from {
        Ok(plan.from_abs.clone())
    } else {
        vault_ops::settle(&plan.root, &plan.root.join(rel))
    }
}

#[cfg(test)]
mod rename_inventory_tests;
#[cfg(test)]
mod tests;
