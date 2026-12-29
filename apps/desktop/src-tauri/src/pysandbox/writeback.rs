//! Copy-back (ADR 2026-12-10): the vault paths a run was granted to write are staged writable in the
//! run's `vault/`, and after a run that ended by itself the differences inside those paths are
//! applied through Writer's one vault write path (`vault_ops`), never a second writer and never a
//! writable bind of the vault.
//!
//! Refused and reported: anything outside the granted paths, protected, hidden and secret-named
//! paths, links, a file the vault changed since it was staged (a conflict, never overwritten), and
//! a run that wrote more than [`MAX_FILES`] files or [`MAX_BYTES`] (the whole copy-back is refused,
//! nothing is applied). A run that timed out or was killed applies nothing.

use super::stage::WriteGrant;
use super::Error;
use crate::vault_ops;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// The most files one run may write back, and the most bytes (ADR 2026-12-10).
pub const MAX_FILES: usize = 200;
pub const MAX_BYTES: u64 = 50 << 20;

/// How many names a report lists of each kind before "and N more".
const LIST_MAX: usize = 40;

/// What the vault or a layer held of a file, cheap to read and hard to put back: size, modification
/// time (ns), change time (ns) and inode. A script, an editor or a sync tool that rewrites a file and
/// restores its size and modification time still moves the change time, and one that replaces it
/// moves the inode: a file that is not as it was is a conflict, never overwritten.
pub type Meta = (u64, u128, i128, u64);
/// Files of a tree by relative path with their [`Meta`].
pub type MetaTree = BTreeMap<String, Meta>;

pub fn meta_of(path: &Path) -> std::io::Result<Meta> {
    meta_from(&fs::metadata(path)?)
}

fn meta_from(m: &fs::Metadata) -> std::io::Result<Meta> {
    use std::os::unix::fs::MetadataExt;
    let ns = m
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let ctime = i128::from(m.ctime()) * 1_000_000_000 + i128::from(m.ctime_nsec());
    Ok((m.len(), ns, ctime, m.ino()))
}

/// The one walk of a tree: `visit(relative path, path, metadata)` for every entry under `dir`, never
/// following a link; a folder is entered when it answers `true`.
pub fn walk(
    dir: &Path,
    visit: &mut dyn FnMut(String, &Path, &fs::Metadata) -> bool,
) -> Result<(), Error> {
    walk_within(dir, usize::MAX, visit).map(|_| ())
}

/// [`walk`] that stops past `entries` entries (folders, files, links, anything), before it looks
/// at the next one: `Ok(false)` when it stopped there, so a tree of any size costs at most that.
pub fn walk_within(
    dir: &Path,
    entries: usize,
    visit: &mut dyn FnMut(String, &Path, &fs::Metadata) -> bool,
) -> Result<bool, Error> {
    let mut seen = 0usize;
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
    while let Some((at, rel)) = stack.pop() {
        for e in fs::read_dir(&at).map_err(Error::from)? {
            seen += 1;
            if seen > entries {
                return Ok(false);
            }
            let e = e.map_err(Error::from)?;
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            let m = fs::symlink_metadata(e.path()).map_err(Error::from)?;
            if visit(name.clone(), &e.path(), &m) && m.is_dir() {
                stack.push((e.path(), format!("{name}/")));
            }
        }
    }
    Ok(true)
}

/// What a layer held when the run started: its files with their [`Meta`] and the links it had.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    pub files: BTreeMap<String, Meta>,
    pub links: BTreeSet<String>,
}

impl Baseline {
    /// The entries the layer held: its files, its links and every folder above them (a folder
    /// counted once however many it holds).
    pub fn entries(&self) -> usize {
        let mut folders = BTreeSet::new();
        for rel in self.files.keys().chain(&self.links) {
            let mut at = Path::new(rel.as_str()).parent();
            while let Some(dir) = at.filter(|d| !d.as_os_str().is_empty()) {
                if !folders.insert(dir) {
                    break;
                }
                at = dir.parent();
            }
        }
        self.files.len() + self.links.len() + folders.len()
    }
}

pub(super) fn layer_meta_of(m: &fs::Metadata) -> Option<Meta> {
    meta_from(m).ok()
}

/// Every file under `dir` with size and times, and every link, no file read.
pub fn baseline_of(dir: &Path) -> Result<Baseline, Error> {
    let mut b = Baseline::default();
    walk(dir, &mut |rel, _, m| {
        if m.file_type().is_symlink() {
            b.links.insert(rel);
        } else if m.is_file() {
            if let Some(meta) = layer_meta_of(m) {
                b.files.insert(rel, meta);
            }
        }
        true
    })?;
    Ok(b)
}

/// What a copy-on-write layer changed, before judgment: (path, kind), and what it did that is never
/// applied (path, why): a link, a file replaced by a folder, link or special file.
pub type LayerChanges = (Vec<(String, Kind)>, Vec<(String, String)>);

const A_LINK: &str = "a link";
const CHANGED_UNDER: &str = "changed under the run";
const REPLACED: &str = "replaced by a folder, link or special file";

/// A tree layer's changes (the clone, or the staged copies): its files now against its baseline.
/// A file that is gone because something else took its name is not a deletion: nothing of it is
/// applied.
pub fn tree_changes(layer: &Path, before: &Baseline) -> Result<LayerChanges, Error> {
    let now = baseline_of(layer)?;
    let mut out = Vec::new();
    let mut refused: Vec<(String, String)> = Vec::new();
    for (rel, m) in &now.files {
        match before.files.get(rel) {
            None => out.push((rel.clone(), Kind::Created)),
            Some(was) if was != m => out.push((rel.clone(), Kind::Modified)),
            _ => {}
        }
    }
    for rel in before.files.keys().filter(|r| !now.files.contains_key(*r)) {
        if layer.join(rel).symlink_metadata().is_ok() {
            refused.push((rel.clone(), REPLACED.into()));
        } else {
            out.push((rel.clone(), Kind::Deleted));
        }
    }
    out.sort();
    refused.extend(
        now.links
            .difference(&before.links)
            .map(|l| (l.clone(), A_LINK.into())),
    );
    Ok((out, refused))
}

/// Does `path` carry the extended attribute `name` (with the value `y` when `want_y`)? Linux only.
#[cfg(target_os = "linux")]
fn has_xattr(path: &Path, name: &std::ffi::CStr, want_y: bool) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut v = [0u8; 4];
    // SAFETY: valid NUL-terminated names and a buffer of the length given.
    let n =
        unsafe { libc::lgetxattr(path.as_ptr(), name.as_ptr(), v.as_mut_ptr().cast(), v.len()) };
    n >= 0 && (!want_y || (n > 0 && v[0] == b'y'))
}

#[cfg(not(target_os = "linux"))]
fn has_xattr(_: &Path, _: &std::ffi::CStr, _: bool) -> bool {
    false
}

/// Is this overlay entry a whiteout (a deleted name)? Two forms: a character device 0:0 (a
/// privileged mount), and, in an unprivileged user namespace where a device cannot be made, an empty
/// regular file carrying the `overlay.whiteout` attribute (`user.` or `trusted.`).
fn whiteout(path: &Path, m: &fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    (m.file_type().is_char_device() && m.rdev() == 0)
        || (m.is_file()
            && m.len() == 0
            && [c"user.overlay.whiteout", c"trusted.overlay.whiteout"]
                .iter()
                .any(|n| has_xattr(path, n, false)))
}

/// Does the overlay folder hide what is below it (it replaced a folder)? The `user.` attribute of an
/// unprivileged overlay and the `trusted.` one of a privileged mount.
fn opaque(dir: &Path) -> bool {
    [c"user.overlay.opaque", c"trusted.overlay.opaque"]
        .iter()
        .any(|n| has_xattr(dir, n, true))
}

/// What `start` held at or below each name in `gone` (a removed file, a removed folder, a folder that
/// was replaced) and the layer does not hold again (`seen`): the files that are gone.
fn deleted_below(start: &MetaTree, gone: &[String], seen: &BTreeSet<String>) -> Vec<String> {
    let mut out = Vec::new();
    for g in gone {
        let below = format!("{g}/");
        out.extend(
            start
                .range(g.clone()..)
                .map(|(k, _)| k)
                .take_while(|k| k.starts_with(g.as_str()))
                .filter(|k| *k == g || k.starts_with(&below))
                .filter(|k| !seen.contains(*k))
                .cloned(),
        );
    }
    out
}

/// An overlay's changes: what its upper folder holds, shown at the vault folder `at` (`""` the whole
/// vault). A file is a creation, or a modification when the vault had it at the start (`start`); a
/// whiteout (a file or a folder removed) and an opaque folder (one that replaced a folder) are the
/// deletion of everything `start` had below them that the layer does not hold again, so a folder
/// removed with `rm -r` is reported file by file. Classified on `start`, never on the vault now: a
/// file the user deleted meanwhile is still a modification, and so a conflict.
pub fn overlay_changes(upper: &Path, at: &str, start: &MetaTree) -> Result<LayerChanges, Error> {
    let join = |rel: &str| {
        if at.is_empty() {
            rel.to_string()
        } else {
            format!("{at}/{rel}")
        }
    };
    let (mut out, mut refused) = (Vec::new(), Vec::new());
    let (mut seen, mut gone, mut replaced) = (BTreeSet::new(), Vec::new(), Vec::new());
    walk(upper, &mut |rel, path, m| {
        let name = join(&rel);
        if m.file_type().is_symlink() {
            // the name is taken, so an original of it is kept, never reported as deleted
            seen.insert(name.clone());
            refused.push((name, A_LINK.into()));
            false
        } else if whiteout(path, m) {
            gone.push(name);
            false
        } else if m.is_dir() {
            if opaque(path) {
                if start.contains_key(&name) {
                    // a file that a folder took the name of: nothing of it is applied
                    replaced.push(name);
                } else {
                    gone.push(name);
                }
            }
            true
        } else {
            if m.is_file() {
                let kind = if start.contains_key(&name) {
                    Kind::Modified
                } else {
                    Kind::Created
                };
                seen.insert(name.clone());
                out.push((name, kind));
            }
            false
        }
    })?;
    refused.extend(replaced.into_iter().map(|n| (n, REPLACED.into())));
    out.extend(
        deleted_below(start, &gone, &seen)
            .into_iter()
            .map(|k| (k, Kind::Deleted)),
    );
    out.sort();
    out.dedup();
    Ok((out, refused))
}

/// What a staged tree held: each file's size and hash, a link as such.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    File { len: u64, hash: String },
    Link,
}

pub type Tree = BTreeMap<String, Entry>;

/// Every file and link under `dir` with its hash (tests build the compared trees from it).
#[cfg(test)]
pub fn snapshot(dir: &Path) -> Result<Tree, Error> {
    use sha2::{Digest, Sha256};
    let mut out = Tree::new();
    walk(dir, &mut |rel, path, m| {
        if m.file_type().is_symlink() {
            out.insert(rel, Entry::Link);
        } else if m.is_file() {
            if let Ok(bytes) = fs::read(path) {
                out.insert(
                    rel,
                    Entry::File {
                        len: bytes.len() as u64,
                        hash: crate::hash::hex(&Sha256::digest(&bytes)),
                    },
                );
            }
        }
        true
    })?;
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Created,
    Modified,
    Deleted,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Created => "created",
            Kind::Modified => "modified",
            Kind::Deleted => "deleted",
        }
    }
}

/// What the script did to its staged copy: the differences, before any judgment.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg(test)]
pub struct Diff {
    pub changes: Vec<(String, Kind)>,
    /// Links the script made (never applied).
    pub links: Vec<String>,
}

#[cfg(test)]
pub fn diff(before: &Tree, after: &Tree) -> Diff {
    let mut changes = Vec::new();
    let mut links = Vec::new();
    for (rel, now) in after {
        match (before.get(rel), now) {
            (_, Entry::Link) => {
                if before.get(rel) != Some(&Entry::Link) {
                    links.push(rel.clone());
                }
            }
            (None, _) => changes.push((rel.clone(), Kind::Created)),
            (Some(was), now) if was != now => changes.push((rel.clone(), Kind::Modified)),
            _ => {}
        }
    }
    for rel in before.keys() {
        if !after.contains_key(rel) {
            changes.push((rel.clone(), Kind::Deleted));
        }
    }
    changes.sort();
    Diff { changes, links }
}

/// What the copy-back did, for the agent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WriteReport {
    pub written: Vec<(String, Kind)>,
    pub refused: Vec<(String, String)>,
    /// What the script changed outside the paths it may write: thrown away with the layer.
    pub discarded: Vec<(String, String)>,
    pub conflicts: Vec<String>,
    /// Why nothing was applied (a timeout, the caps), when that is so.
    pub nothing: Option<String>,
}

/// Why a change outside the granted paths is thrown away, and what the agent does about it.
/// Why a path was refused when the Changes card could not keep what it held.
pub const SECRET_VALUE: &str = "contains a secret value";
pub const NO_UNDO: &str = "its previous version could not be kept for Undo";
pub const NOT_APPROVED: &str = "not approved for writing";
pub const DISCARD_NOTE: &str = "Only the vault paths approved with ` rw` persist; every other change was discarded. To keep one, ask the user to approve that path for writing.";

/// A name as the agent reads it: a control or direction character in it is shown as `?`, so a name
/// cannot pass for another line of the answer.
pub(crate) fn clean(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_control() || super::grants::is_unsafe_char(c) {
                '?'
            } else {
                c
            }
        })
        .collect()
}

/// Said when the machine offers a copy-on-write layer but none could be made for this vault (a
/// vault on a file system that cannot clone): the run had the fallback's read-only mounts.
pub fn no_layer(cause: &str) -> String {
    format!("Writer could not make a copy-on-write copy of this vault ({cause}), so the vault was read-only for this run: only the files named in files= were visible and nothing was written.")
}

/// Said when the machine offers a copy-on-write layer but this vault cannot have one (the probe
/// refused): the run followed the older rules, and the cause is the real one.
pub fn older_rules_note(cause: &str) -> String {
    format!("Writer could not make a copy-on-write copy of this vault ({cause}), so this run followed the older rules: only the vault files named in files= (read-only) and the folders or files named with ` rw` and approved (writable) were visible.")
}

/// The cause of a vault that could not be looked through for what it hides (see `no_layer`).
pub fn unscanned(why: &str) -> String {
    format!("the vault could not be checked for hidden files: {why}")
}

/// The note for vault ` rw` lines a run ignored (ADR 2026-12-11): a script sees the whole vault from
/// its root and every change is applied after the run, so the line is not needed. Paths are shown
/// the way the rest of the answer shows a name (`clean`).
pub fn ignored_note(lines: &[String]) -> String {
    let shown: Vec<String> = lines.iter().map(|l| format!("`{}`", clean(l))).collect();
    format!(
        "{} {} ignored. {}",
        shown.join(", "),
        if lines.len() == 1 { "was" } else { "were" },
        super::grants::vault_copy().vault_line_rule
    )
}

/// Said when the run has no Changes record to write into (a plain terminal's `writer run_python`,
/// an agent Writer did not start): the run saw the vault, its `n` changes were thrown away.
pub fn no_record(n: usize) -> String {
    format!("{n} change{} to the vault {} NOT applied: nothing here can keep them for Undo. Run it from Writer's agent to apply changes.", if n == 1 { "" } else { "s" }, if n == 1 { "was" } else { "were" })
}

/// Names as one line of an answer: each in backticks ([`clean`]ed; an empty one is "the folder
/// itself"), the first five, then "and N more".
pub fn names_line(paths: &[String]) -> String {
    const SHOWN: usize = 5;
    let mut names: Vec<String> = paths
        .iter()
        .take(SHOWN)
        .map(|p| {
            if p.is_empty() {
                "the folder itself".to_string()
            } else {
                format!("`{}`", clean(p))
            }
        })
        .collect();
    if paths.len() > SHOWN {
        names.push(format!("and {} more", paths.len() - SHOWN));
    }
    names.join(", ")
}

/// Said when a skill run changed its own staged folder (ADR 2026-12-12 addendum 2026-12-15,
/// point 6): a skill's folder is read-only in a run, so nothing of it was kept. One line; an
/// empty path is the folder itself (replaced or removed).
/// `data_writable`: the skill's `references/` and `assets/` could be changed (a vault or project
/// skill), so only the rest of its folder is read-only.
pub fn skill_folder_note(paths: &[String], data_writable: bool) -> String {
    if data_writable {
        format!(
            "the run changed its skill's own files ({}); only the skill's references/ and assets/ can change in a run, so these were not kept",
            names_line(paths)
        )
    } else {
        format!(
            "the run changed its skill's own files ({}); a skill's folder is read-only in a run, so none of it was kept",
            names_line(paths)
        )
    }
}

/// Said when a run removed its skill's folder at the vault path and wrote there instead: that is
/// not the skill's folder (its own is the staged one), so nothing of it was kept.
pub fn skill_view_note(paths: &[String]) -> String {
    format!(
        "these writes at the skill's vault path missed the skill's folder of this run ({}): not kept; change its references/ or assets/ by a path relative to the script",
        names_line(paths)
    )
}

/// Said when the run's view had no copy of the skill's folder at its vault path (a folder on the
/// way that the fallback linked to the vault, or a mount that could not be made).
pub const NO_SKILL_VIEW: &str = "the skill's vault path is not readable in this run: read its files by a path relative to the script";

/// Why a skill run's data changes were not kept: the skill's folder was deleted, moved or
/// replaced during the run.
pub const SKILL_GONE: &str = "the skill's folder changed during the run; don't retry";

/// Why a skill run's data changes were not kept: the run timed out or was stopped.
/// (Not "don't retry": a run that timed out says on its first line how to give it longer.)
pub const RUN_STOPPED: &str = "the run timed out or was stopped (its first line says which)";

/// Said when a skill run's changes to its own `references/` and `assets/` were not applied: which
/// (by name) and why; each reason says what the agent does next (most: not try again on its own).
pub fn data_not_kept_note(paths: &[String], why: &str) -> String {
    format!(
        "not kept: the run's changes to its skill's references/ and assets/ ({}), because {why}",
        names_line(paths)
    )
}

pub const TIMED_OUT: &str = "The run timed out or was stopped: nothing was written to the vault.";

impl WriteReport {
    pub fn nothing(why: impl Into<String>) -> WriteReport {
        WriteReport {
            nothing: Some(why.into()),
            ..Default::default()
        }
    }

    /// The report with `f` applied to every path and reason in it (the secrets scrubber: a script
    /// can name a file after a value it was given).
    pub fn scrubbed(mut self, f: &dyn Fn(&str) -> String) -> WriteReport {
        for (path, _) in &mut self.written {
            *path = f(path);
        }
        for (path, why) in self.refused.iter_mut().chain(self.discarded.iter_mut()) {
            *path = f(path);
            *why = f(why);
        }
        for path in &mut self.conflicts {
            *path = f(path);
        }
        self.nothing = self.nothing.map(|n| f(&n));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.written.is_empty()
            && self.refused.is_empty()
            && self.discarded.is_empty()
            && self.conflicts.is_empty()
            && self.nothing.is_none()
    }

    /// The lines the agent reads after the run's output.
    pub fn render(&self) -> String {
        let mut out = String::from("--- vault writes ---\n");
        if let Some(why) = &self.nothing {
            out.push_str(&format!("{why}\n"));
        }
        let listed = |items: Vec<String>| {
            let more = items.len().saturating_sub(LIST_MAX);
            let mut s = items
                .into_iter()
                .take(LIST_MAX)
                .collect::<Vec<_>>()
                .join("; ");
            if more > 0 {
                s.push_str(&format!("; and {more} more"));
            }
            s
        };
        if !self.written.is_empty() {
            out.push_str(&format!(
                "written: {}\n",
                listed(
                    self.written
                        .iter()
                        .map(|(r, k)| format!("{} {}", k.word(), clean(r)))
                        .collect()
                )
            ));
        }
        if !self.refused.is_empty() {
            out.push_str(&format!(
                "refused: {}\n",
                listed(
                    self.refused
                        .iter()
                        .map(|(r, why)| format!("{} ({why})", clean(r)))
                        .collect()
                )
            ));
        }
        if !self.discarded.is_empty() {
            out.push_str(&format!(
                "discarded: {}\n{DISCARD_NOTE}\n",
                listed(
                    self.discarded
                        .iter()
                        .map(|(r, why)| format!("{} ({why})", clean(r)))
                        .collect()
                )
            ));
        }
        if !self.conflicts.is_empty() {
            out.push_str(&format!(
                "conflict (changed in the vault since the run started, not overwritten; an editor, a sync tool or a change of the file's extended attributes counts as a change): {}\n",
                listed(self.conflicts.iter().map(|c| clean(c)).collect())
            ));
        }
        out
    }
}

fn covered(grants: &[WriteGrant], rel: &str) -> bool {
    grants.iter().any(|g| g.covers(rel))
}

/// Is `rel` a path the script was shown: the vault's own visibility rule, no secret name on the way.
pub fn shown(rel: &str) -> bool {
    super::stage::sandbox_visible(Path::new(rel))
}

/// The part of `rel` inside one of `open`, the protected folders this copy-back may write (a skill
/// run's own `references/` and `assets/`, named by the app from the skill it resolved, ADR
/// 2026-12-12 addendum 2026-12-15, "Decided with the maintainer"); `None` for any other path.
fn inside_open<'a>(rel: &'a str, open: &[String]) -> Option<&'a str> {
    open.iter().find_map(|o| {
        rel.strip_prefix(o.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .filter(|r| !r.is_empty())
    })
}

/// Is this file held to a skill file's limit (a data file inside `open` of a skill run)? Why it
/// is refused when it is over `MAX_FILE_BYTES`, the one per-file limit of the copy-back.
fn skill_file_refusal(rel: &str, len: usize, open: &[String]) -> Option<String> {
    (inside_open(rel, open).is_some() && len > crate::skills_store::MAX_FILE_BYTES)
        .then(super::skill::over_file_limit)
}

/// The one confinement of a copy-back write: the vault's protected folders refused, except inside
/// `open`, and never through a link either way.
fn confine_write(
    root: &Path,
    rel: &str,
    open: &[String],
) -> Result<vault_ops::Confined, vault_ops::VaultOpError> {
    if inside_open(rel, open).is_some() {
        vault_ops::confine_with(root, rel, &[])
    } else {
        vault_ops::confine_with_nested(root, rel, &super::grants::VAULT_PROTECTED)
    }
}

/// [`confine_write`] plus a check on the leaf: the confined absolute path, or `None` when the
/// confinement fails or the leaf is a symlink. Used right before a write (at planning and again at
/// the mutation) so a link planted in between is never written through.
fn confine_unlinked(root: &Path, rel: &str, open: &[String]) -> Option<PathBuf> {
    let c = confine_write(root, rel, open).ok()?;
    (!c.abs
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink()))
    .then_some(c.abs)
}

/// Why a vault path may never be written, `None` when it may: the vault's own rules (`.git` and the
/// protected prefixes, links on the way) and what Writer hides or keeps secret. Inside `open` the
/// hidden and secret rule is the vault's, on the part below the open folder.
#[cfg(test)]
fn path_refusal(root: &Path, rel: &str, open: &[String], own: Option<&str>) -> Option<String> {
    path_refusal_in(
        root,
        rel,
        open,
        &super::skill::LinkedSkills::of(root).unwrap(),
        own,
    )
}

/// [`path_refusal`] with the skills a link reaches already looked for (once per copy-back): their
/// real path is protected like `.agents/skills`, inside `open` too unless the linked root is the
/// running skill's own folder `own` or an ancestor of it.
fn path_refusal_in(
    root: &Path,
    rel: &str,
    open: &[String],
    linked: &super::skill::LinkedSkills,
    own: Option<&str>,
) -> Option<String> {
    // the vault's confinement trims a name: a file `a.md ` would be written as `a.md`, a sibling
    if rel.split('/').any(|c| c != c.trim()) {
        return Some("a name with a space at its start or end".into());
    }
    let linked_hidden = if inside_open(rel, open).is_some() {
        linked.hides_except(rel, own)
    } else {
        linked.hides(rel)
    };
    if confine_write(root, rel, open).is_err() || linked_hidden {
        return Some("protected or through a link".into());
    }
    let judged = inside_open(rel, open).unwrap_or(rel);
    if vault_ops::has_hidden_segment(judged) || !shown(judged) {
        return Some("hidden or secret".into());
    }
    None
}

/// A test's hook on a path about to be written ([`BEFORE_WRITE`]).
#[cfg(test)]
type WriteHook = Option<Box<dyn Fn(&str)>>;

#[cfg(test)]
thread_local! {
    /// How many files this thread has hashed: a test says the caps are checked before any.
    pub static HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Called with each path right before its last check and write: a test changes the vault
    /// there, after every earlier judgment.
    pub static BEFORE_WRITE: std::cell::RefCell<WriteHook> =
        const { std::cell::RefCell::new(None) };
}

fn hash_of(path: &Path) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    // a regular file only
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    hash_reader(file)
}

/// The hash of an open file, read in fixed-size pieces: a large original costs time, never memory.
fn hash_reader(file: fs::File) -> Option<String> {
    hash_read(file).map(|(hash, _)| hash)
}

/// The hash of everything `reader` gives, and how many bytes that was.
fn hash_read(mut reader: impl std::io::Read) -> Option<(String, u64)> {
    use sha2::{Digest, Sha256};
    #[cfg(test)]
    HASHED.with(|h| h.set(h.get() + 1));
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                hasher.update(&buf[..n]);
                total += n as u64;
            }
            Err(_) => return None,
        }
    }
    Some((crate::hash::hex(&hasher.finalize()), total))
}

/// Where a changed file of a layer is: the folder the layer's files are under, and the path inside it.
pub type Source = (PathBuf, String);

/// Opens the file `rel` under `base` with no link in any component, `base` itself included: each
/// component is opened relative to the one before it with `O_NOFOLLOW`, so a link planted by anything
/// the script left running can never lead the app out of the layer. Only a regular file is returned;
/// its size and hash are to be taken from this open file, never from the path again (ADR 2026-12-11,
/// 6). A step-by-step walk instead of `openat2` or `O_NOFOLLOW_ANY` because it is the same on macOS
/// and on every Linux kernel.
#[cfg(unix)]
pub fn open_source(base: &Path, rel: &str) -> std::io::Result<fs::File> {
    use super::nofollow;
    use std::io::{Error, ErrorKind};
    use std::os::fd::AsRawFd;
    let bad = || Error::from(ErrorKind::InvalidInput);
    let comps: Vec<&str> = rel.split('/').collect();
    if comps
        .iter()
        .any(|c| c.is_empty() || *c == "." || *c == "..")
    {
        return Err(bad());
    }
    let (last, parents) = comps.split_last().ok_or_else(bad)?;
    let root = nofollow::open_dir_path(base).map_err(Error::from_raw_os_error)?;
    let dir = nofollow::open_dir_at(root.as_raw_fd(), parents, false)
        .map_err(Error::from_raw_os_error)?;
    let (file, st) =
        nofollow::open_file_at(dir.as_raw_fd(), last).map_err(Error::from_raw_os_error)?;
    if !nofollow::is_regular(&st) {
        return Err(bad());
    }
    Ok(file)
}

/// The size of a layer's file, from one open of it with no link on the way. No byte is read: the
/// caps are judged on sizes before any file is hashed.
fn source_len(src: &Source) -> Option<u64> {
    Some(open_source(&src.0, &src.1).ok()?.metadata().ok()?.len())
}

/// The hash of a layer's file that was accepted at `len` bytes, from one open with no link on the
/// way. The read stops one byte past `len`, so a file that grew since (a process the script left
/// behind) is refused here, not read to its end; so is one that shrank.
fn source_hash(src: &Source, len: u64) -> Option<String> {
    use std::io::Read;
    let file = open_source(&src.0, &src.1).ok()?;
    if file.metadata().ok()?.len() != len {
        return None;
    }
    let (hash, read) = hash_read(file.take(len + 1))?;
    (read == len).then_some(hash)
}

/// The bytes of a layer's file, read from one open with no link on the way, only when they are
/// `len` bytes (what the caps were judged on, never more) and hash to `expect` (what the conflict
/// check was judged on).
fn read_source(src: &Source, expect: Option<&String>, len: u64) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let file = open_source(&src.0, &src.1).ok()?;
    let mut bytes = Vec::new();
    file.take(len + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != len {
        return None;
    }
    let got = crate::hash::hex(&Sha256::digest(&bytes));
    expect.is_none_or(|e| *e == got).then_some(bytes)
}

/// Can Undo put this file back? The Changes card keeps a pre-image of a text file up to
/// `MAX_FILE_BYTES`; a binary or larger one has none, so copy-back does not replace or delete it.
fn undoable(abs: &Path) -> bool {
    let Ok(m) = fs::metadata(abs) else {
        return true;
    };
    m.is_file()
        && m.len() <= crate::agent::changes::MAX_FILE_BYTES
        && fs::read(abs).is_ok_and(|b| crate::text_diff::as_text(&b).is_some())
}

/// The first judgment, on paths alone: a link is refused, a change outside the granted paths is
/// discarded, a protected, hidden or secret path inside them is refused; what is left is to apply.
#[allow(clippy::too_many_arguments)] // the copy-back's flat context, one line each
fn judge(
    root: &Path,
    grants: &[WriteGrant],
    changes: Vec<(String, Kind)>,
    refused: Vec<(String, String)>,
    open: &[String],
    linked: &super::skill::LinkedSkills,
    own: Option<&str>,
    report: &mut WriteReport,
) -> Vec<(String, Kind)> {
    report.refused.extend(refused);
    let mut todo = Vec::new();
    for (rel, kind) in changes {
        if !covered(grants, &rel) {
            report.discarded.push((rel, NOT_APPROVED.into()));
        } else if let Some(why) = path_refusal_in(root, &rel, open, linked, own) {
            report.refused.push((rel, why));
        } else {
            todo.push((rel, kind));
        }
    }
    todo
}

/// The most a run may leave to be taken back (the vault's, ADR 2026-12-10): `files` changed files,
/// `total` bytes in all, and `file_bytes` in one. Past any of them the whole is refused, nothing
/// taken; checked from sizes alone, before any file is hashed or read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    pub files: usize,
    pub file_bytes: u64,
    pub total: u64,
    /// The most entries (its folders and itself) one file's path may add: a staged root's walk is
    /// bounded by this for each file `files` allows. The vault copy-back walks no such budget.
    pub path_entries: usize,
    /// Where the run wrote, as the refusal says it ("the vault").
    pub place: &'static str,
}

impl Caps {
    /// The vault copy-back's (ADR 2026-12-10): [`MAX_FILES`], [`MAX_BYTES`], no cap of its own on
    /// one file.
    pub const VAULT: Caps = Caps {
        files: MAX_FILES,
        file_bytes: u64::MAX,
        total: MAX_BYTES,
        path_entries: usize::MAX,
        place: "the vault",
    };

    fn over(&self, files: usize, bytes: u64) -> Option<String> {
        (files > self.files || bytes > self.total).then(|| {
            // a whole number of MiB as MiB, anything else as KiB (never a figure cut down)
            let total = if self.total >= 1 << 20 && self.total.is_multiple_of(1 << 20) {
                format!("{} MiB", self.total >> 20)
            } else {
                format!("{} KiB", self.total >> 10)
            };
            format!(
                "The run wrote too much to {} (at most {} files and {total}): nothing was written",
                self.place, self.files
            )
        })
    }
}

/// What [`measure`] found: each measured file's length, and the files refused with why.
pub type Measured = (BTreeMap<String, u64>, Vec<(String, String)>);

/// A [`measure`] over the caps: why nothing is taken, and the files refused on their own before
/// the caps were judged (still said: each has its own cause).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Over {
    pub why: String,
    pub refused: Vec<(String, String)>,
}

/// The one measuring of what a run left, before any byte is read: the count capped first (no file
/// opened past it; `unmeasured` counts entries that are not opened, deletions), then each of `rels`
/// measured from one open with no link on the way ([`source_len`]: one that is not a plain file is
/// refused), held to `caps.file_bytes` and to the caller's `check` (a refusal of that file alone),
/// then the size capped. `Err`: over the caps, the whole refused, with the refusals found so far.
pub fn measure(
    rels: &[String],
    unmeasured: usize,
    source: &dyn Fn(&str) -> Source,
    caps: &Caps,
    check: &dyn Fn(&str, u64) -> Option<String>,
) -> Result<Measured, Over> {
    if let Some(why) = caps.over(rels.len() + unmeasured, 0) {
        return Err(Over {
            why,
            refused: Vec::new(),
        });
    }
    let (mut lens, mut refused) = (BTreeMap::new(), Vec::new());
    for rel in rels {
        match source_len(&source(rel)) {
            Some(len) if len > caps.file_bytes => {
                let why = format!(
                    "{} is over {} KiB, the most one file of {} holds: nothing was written",
                    clean(rel),
                    caps.file_bytes >> 10,
                    caps.place
                );
                return Err(Over { why, refused });
            }
            Some(len) => match check(rel, len) {
                Some(why) => refused.push((rel.clone(), why)),
                None => {
                    lens.insert(rel.clone(), len);
                }
            },
            None => refused.push((rel.clone(), CHANGED_UNDER.to_string())),
        }
    }
    if let Some(why) = caps.over(lens.len() + unmeasured, lens.values().sum()) {
        return Err(Over { why, refused });
    }
    Ok((lens, refused))
}

/// The bytes of the files `rels` a run left: [`measure`]d, then each read at the length it was
/// measured at ([`read_source`]). `Err`: over `caps`. `Ok`: what was read, and what was refused.
#[allow(clippy::type_complexity)]
pub fn measured(
    rels: &[String],
    source: &dyn Fn(&str) -> Source,
    caps: &Caps,
) -> Result<(Vec<(String, Vec<u8>)>, Vec<(String, String)>), Over> {
    let (lens, mut refused) = measure(rels, 0, source, caps, &|_, _| None)?;
    let mut read = Vec::new();
    for (rel, len) in lens {
        match read_source(&source(&rel), None, len) {
            Some(bytes) => read.push((rel, bytes)),
            None => refused.push((rel, CHANGED_UNDER.to_string())),
        }
    }
    Ok((read, refused))
}

/// [`finish`] over two compared trees (a staged copy and the one the script left): the differences
/// are the changes, and the hashes in the trees are what conflicts are judged on.
#[cfg(test)]
pub fn apply(
    root: &Path,
    staged: &Path,
    grants: &[WriteGrant],
    before: &Tree,
    after: &Tree,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
) -> WriteReport {
    apply_with(
        root,
        &|rel| (staged.to_path_buf(), rel.to_string()),
        grants,
        before,
        after,
        will_write,
    )
}

#[cfg(test)]
pub fn apply_with(
    root: &Path,
    source: &dyn Fn(&str) -> Source,
    grants: &[WriteGrant],
    before: &Tree,
    after: &Tree,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
) -> WriteReport {
    let d = diff(before, after);
    let mut report = WriteReport::default();
    let links = d.links.into_iter().map(|l| (l, A_LINK.into())).collect();
    let linked = super::skill::LinkedSkills::of(root).unwrap();
    let todo = judge(
        root,
        grants,
        d.changes,
        links,
        &[],
        &linked,
        None,
        &mut report,
    );
    let bytes = todo
        .iter()
        .filter_map(|(rel, _)| match after.get(rel) {
            Some(Entry::File { len, .. }) => Some(*len),
            _ => None,
        })
        .sum();
    if let Some(why) = Caps::VAULT.over(todo.len(), bytes) {
        report.nothing = Some(why);
        return report;
    }
    commit(
        root,
        source,
        todo,
        before,
        after,
        will_write,
        &|_| false,
        &[],
        None,
        &mut report,
        &Caps::VAULT,
    );
    report
}

/// What a finished run left in its layer, applied: `changes` and `links` are the layer's own
/// (`tree_changes`, `overlay_changes`), `start` is what the vault held of each file when the run
/// began. Paths are judged first, then the caps from file sizes (no file is hashed or read for a
/// run that is over them), then a file is hashed only when it is to be applied. The one place a
/// copy-back is decided, whatever the layer.
pub fn finish(
    root: &Path,
    source: &dyn Fn(&str) -> Source,
    grants: &[WriteGrant],
    changes: LayerChanges,
    start: &dyn Fn(&str) -> Option<Meta>,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
    leaks: &dyn Fn(&[u8]) -> bool,
) -> WriteReport {
    match super::skill::LinkedSkills::of(root) {
        Ok(linked) => finish_open(
            root,
            source,
            grants,
            changes,
            start,
            will_write,
            leaks,
            &[],
            &linked,
            None,
        ),
        Err(why) => WriteReport::nothing(format!("{why}: nothing was written to the vault")),
    }
}

/// The running skill as the copy-back's last checks need it: its vault path `view` (where its
/// identity was taken), its real folder `own` (where its data changes are written), and the
/// identity that folder had when the run began.
#[derive(Clone, Copy)]
pub struct RunningSkill<'a> {
    pub view: &'a str,
    pub own: &'a str,
    pub identity: Option<&'a super::skill::SkillIdentity>,
}

impl RunningSkill<'_> {
    /// Is the skill still the folder its run began with (`skill::still_there`), both at its vault
    /// path and at the real path its data is written to? A skills folder re-linked to a moved store
    /// passes at the first only. Asked before the keep card, after a yes and right before each
    /// write.
    pub fn still_there(&self, root: &Path) -> bool {
        [self.view, self.own]
            .iter()
            .all(|at| super::skill::still_there(root, at, self.identity))
    }
}

/// [`finish`] where the protected vault folders `open` may be written too (a skill run's own
/// `references/` and `assets/`): the one exception, judged and confined by the same steps.
#[allow(clippy::too_many_arguments)] // the copy-back's flat context, one line each
pub fn finish_open(
    root: &Path,
    source: &dyn Fn(&str) -> Source,
    grants: &[WriteGrant],
    (changes, refused): LayerChanges,
    start: &dyn Fn(&str) -> Option<Meta>,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
    leaks: &dyn Fn(&[u8]) -> bool,
    open: &[String],
    linked: &super::skill::LinkedSkills,
    skill: Option<RunningSkill<'_>>,
) -> WriteReport {
    finish_open_caps(
        root,
        source,
        grants,
        (changes, refused),
        start,
        will_write,
        leaks,
        open,
        linked,
        skill,
        &Caps::VAULT,
    )
}

/// [`finish_open`] with the vault's copy-back caps given (a test can make the total small to prove
/// the stamped size is held to it).
#[allow(clippy::too_many_arguments)] // the copy-back's flat context, one line each
fn finish_open_caps(
    root: &Path,
    source: &dyn Fn(&str) -> Source,
    grants: &[WriteGrant],
    (changes, refused): LayerChanges,
    start: &dyn Fn(&str) -> Option<Meta>,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
    leaks: &dyn Fn(&[u8]) -> bool,
    open: &[String],
    linked: &super::skill::LinkedSkills,
    skill: Option<RunningSkill<'_>>,
    caps: &Caps,
) -> WriteReport {
    let mut report = WriteReport::default();
    let own = skill.map(|s| s.own);
    let todo = judge(
        root,
        grants,
        changes,
        refused,
        open,
        linked,
        own,
        &mut report,
    );
    // measured by the one step: the count first (no file opened past it), each source opened with
    // no link on the way and measured from that open file, no byte read (a link, one with a link
    // in its path or one that is not a regular file is refused), then the size cap: a run over it
    // costs no read
    let rels: Vec<String> = todo
        .iter()
        .filter(|(_, kind)| *kind != Kind::Deleted)
        .map(|(rel, _)| rel.clone())
        .collect();
    let deleted = todo.len() - rels.len();
    // a skill's data file is held to a skill file's limit as it is now, not only as it was
    // judged: one that grew since is refused
    let skill_file = |rel: &str, len: u64| skill_file_refusal(rel, len as usize, open);
    let lens = match measure(&rels, deleted, &source, caps, &skill_file) {
        Err(over) => {
            report.refused.extend(over.refused);
            report.nothing = Some(over.why);
            return report;
        }
        Ok((lens, refused)) => {
            report.refused.extend(refused);
            lens
        }
    };
    let mut todo = todo;
    todo.retain(|(rel, kind)| *kind == Kind::Deleted || lens.contains_key(rel));
    // each file is hashed once, and only up to the size that was accepted
    let mut facts: BTreeMap<String, (u64, String)> = BTreeMap::new();
    todo.retain(|(rel, kind)| {
        if *kind == Kind::Deleted {
            return true;
        }
        let len = lens[rel];
        match source_hash(&source(rel), len) {
            Some(hash) => {
                facts.insert(rel.clone(), (len, hash));
                true
            }
            None => {
                report.refused.push((rel.clone(), CHANGED_UNDER.into()));
                false
            }
        }
    });
    // a change Undo could not take back is not made
    todo.retain(|(rel, kind)| {
        let ok = *kind == Kind::Created || undoable(&root.join(rel));
        if !ok {
            report.refused.push((
                rel.clone(),
                "cannot be undone (binary or larger than 2 MiB)".into(),
            ));
        }
        ok
    });
    // what the vault held when the run began (the hash of the file as it is now, unless it moved
    // on since: then a hash that matches nothing, so it is a conflict) and what the script left
    let (mut before, mut after) = (Tree::new(), Tree::new());
    for (rel, kind) in &todo {
        if *kind != Kind::Created {
            let abs = root.join(rel);
            let hash = if meta_of(&abs).ok() == start(rel) {
                hash_of(&abs).unwrap_or_else(|| "gone".into())
            } else {
                "changed in the vault".to_string()
            };
            before.insert(rel.clone(), Entry::File { len: 0, hash });
        }
        if let Some((len, hash)) = facts.remove(rel) {
            after.insert(rel.clone(), Entry::File { len, hash });
        }
    }
    commit(
        root,
        source,
        todo,
        &before,
        &after,
        will_write,
        leaks,
        open,
        skill,
        &mut report,
        caps,
    );
    report
}

/// What to do with one change, given the vault's file as it is now.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// The vault's file is not the one the run started with.
    Conflict,
    /// Already as the script left it.
    Done,
    Apply,
}

fn verdict(
    kind: Kind,
    now: Option<&String>,
    started: Option<&String>,
    left: Option<&String>,
) -> Verdict {
    let conflict = match kind {
        // the file was there at the start: it must be unchanged. (Deleted and already gone is not
        // a conflict: nothing to do.)
        Kind::Modified | Kind::Deleted => now.is_some() && now != started,
        // new: the vault must not have grown one meanwhile, unless it is the same bytes
        Kind::Created => now.is_some() && now != left,
    };
    if conflict || (kind == Kind::Modified && now.is_none()) {
        Verdict::Conflict
    } else if now.is_none() && kind == Kind::Deleted || now.is_some() && now == left {
        Verdict::Done
    } else {
        Verdict::Apply
    }
}

/// The vault's file as it is now: its hash, `None` when there is none (or it is not a file).
fn now_of(abs: &Path) -> Option<String> {
    if abs.symlink_metadata().is_ok() {
        hash_of(abs)
    } else {
        None
    }
}

/// One write that passed every per-path check, ready to be made: the destination, its bytes
/// (`None` a deletion) and its size before and after (0 when the file does not exist on that side).
struct Ready {
    rel: String,
    kind: Kind,
    abs: PathBuf,
    bytes: Option<Vec<u8>>,
    before: usize,
    after: usize,
}

impl Ready {
    /// This change as the skill-wide limits account it.
    fn sized(&self) -> super::skill::SizedChange {
        super::skill::SizedChange {
            path: self.rel.clone(),
            kind: self.kind,
            before: self.before,
            after: self.after,
        }
    }
}

/// The conflict check and the writes of what is to be applied. Each write goes to the path as it is
/// confined at that moment, never a link, and is judged again on the file as it is then, after the
/// Changes card has taken its pre-images: an edit made in between is a conflict, not overwritten.
/// A skill run's data changes under `open` are held to the skill-wide limits on what can actually
/// commit: what releases room (a deletion, a shrink) is written first, and each growth is judged
/// on what those writes reached, so a release that fails funds nothing. The skill's folder is checked again right before each write
/// ([`RunningSkill::still_there`]: a path check that narrows the window, it does not close it).
#[allow(clippy::too_many_arguments)] // the copy-back's flat context, one line each
fn commit(
    root: &Path,
    source: &dyn Fn(&str) -> Source,
    todo: Vec<(String, Kind)>,
    before: &Tree,
    after: &Tree,
    will_write: &dyn Fn(&[String]) -> Vec<String>,
    leaks: &dyn Fn(&[u8]) -> bool,
    open: &[String],
    skill: Option<RunningSkill<'_>>,
    report: &mut WriteReport,
    caps: &Caps,
) {
    let hash_in = |t: &Tree, rel: &str| match t.get(rel) {
        Some(Entry::File { hash, .. }) => Some(hash.clone()),
        _ => None,
    };
    let len_in = |t: &Tree, rel: &str| match t.get(rel) {
        Some(Entry::File { len, .. }) => *len,
        _ => 0,
    };
    let verdict_now = |kind: Kind, abs: &Path, rel: &str| {
        verdict(
            kind,
            now_of(abs).as_ref(),
            hash_in(before, rel).as_ref(),
            hash_in(after, rel).as_ref(),
        )
    };
    let mut apply_now: Vec<(String, Kind)> = Vec::new();
    for (rel, kind) in todo {
        let now = now_of(&root.join(&rel));
        match verdict(
            kind,
            now.as_ref(),
            hash_in(before, &rel).as_ref(),
            hash_in(after, &rel).as_ref(),
        ) {
            Verdict::Conflict => report.conflicts.push(rel),
            Verdict::Done => {}
            Verdict::Apply => apply_now.push((rel, kind)),
        }
    }
    if apply_now.is_empty() {
        return;
    }
    // a path that itself carries a value of one of the run's secrets is never created or removed:
    // a name is as readable as a file's text (the same forms stdout is scrubbed of)
    let (leaking, apply_now): (Vec<_>, Vec<_>) = apply_now
        .into_iter()
        .partition(|(r, _)| leaks(r.as_bytes()));
    for (rel, _) in leaking {
        report.refused.push((rel, SECRET_VALUE.into()));
    }
    // the Changes card keeps what each file held; one it could not keep (over its budget, or not
    // text) would have no Undo, so it is not written
    let unkept = will_write(&apply_now.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>());
    // every path's checks and reads first, nothing written yet: the skill-wide limits are
    // accounted on what can actually commit
    let mut ready: Vec<Ready> = Vec::new();
    for (rel, kind) in apply_now {
        if unkept.contains(&rel) {
            report.refused.push((rel, NO_UNDO.into()));
            continue;
        }
        // what is written is read and checked first (as it was judged, free of secret values), so
        // the destination's last check stands right before the write and nothing slow sits between
        let bytes = match kind {
            Kind::Deleted => None,
            _ => match read_source(
                &source(&rel),
                hash_in(after, &rel).as_ref(),
                len_in(after, &rel),
            ) {
                Some(b) if leaks(&b) => {
                    report.refused.push((rel, SECRET_VALUE.into()));
                    continue;
                }
                Some(b) => Some(b),
                None => {
                    report.refused.push((rel, CHANGED_UNDER.into()));
                    continue;
                }
            },
        };
        // confined again right before the write, and never through a link, whatever happened
        // between the first check and now (including during `will_write`)
        let abs = match confine_unlinked(root, &rel, open) {
            Some(abs) => abs,
            None => {
                report.refused.push((rel, CHANGED_UNDER.into()));
                continue;
            }
        };
        match verdict_now(kind, &abs, &rel) {
            Verdict::Conflict => {
                report.conflicts.push(rel);
                continue;
            }
            Verdict::Done => continue,
            Verdict::Apply => {}
        }
        // a note the script changed is stamped like any edit of Writer's (the vault's switch)
        // before the per-file check and the size accounting below: what they judge and report is
        // what reaches the disk
        let bytes = match bytes {
            Some(b) => {
                let b = match vault_ops::edit_bytes(root, &rel, &b) {
                    std::borrow::Cow::Owned(v) => v,
                    std::borrow::Cow::Borrowed(_) => b,
                };
                if leaks(&b) {
                    report.refused.push((rel, SECRET_VALUE.into()));
                    continue;
                }
                if let Some(why) = skill_file_refusal(&rel, b.len(), open) {
                    report.refused.push((rel, why));
                    continue;
                }
                Some(b)
            }
            None => None,
        };
        let before_len = if kind == Kind::Created {
            0
        } else {
            fs::symlink_metadata(&abs)
                .map(|m| m.len() as usize)
                .unwrap_or(0)
        };
        let after_len = bytes.as_ref().map_or(0, Vec::len);
        ready.push(Ready {
            rel,
            kind,
            abs,
            bytes,
            before: before_len,
            after: after_len,
        });
    }
    if ready.is_empty() {
        return;
    }
    // the caps measured staged sizes; a stamp can add bytes (front matter for created notes, an
    // old `created_at` entry put back), so the whole-run size cap is judged again on what is
    // about to be committed, before any write or skill-wide accounting
    let total: u64 = ready.iter().map(|r| r.after as u64).sum();
    if let Some(why) = caps.over(ready.len(), total) {
        report.nothing = Some(why);
        return;
    }
    // each change's outcome, by its place in `ready`: the writes go in the order the limits need
    // (a skill's releases first), the report keeps the changes' own order
    let mut outcomes: Vec<Option<Outcome>> = (0..ready.len()).map(|_| None).collect();
    let data = |r: &Ready| inside_open(&r.rel, open).is_some();
    if let Some(sk) = skill.filter(|_| ready.iter().any(data)) {
        match super::skill::counted_now(&root.join(sk.own)) {
            Some((mut count, mut total)) => {
                // what releases room (a deletion, a shrink) is written first, and only what was
                // actually written is credited
                for (i, r) in ready
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| data(r) && r.sized().frees())
                {
                    let o = write_one(root, r, open, skill, &verdict_now);
                    if matches!(o, Outcome::Written) {
                        r.sized().credit(&mut count, &mut total);
                    }
                    outcomes[i] = Some(o);
                }
                // then every growth, judged on what the releases reached
                let growths: Vec<super::skill::SizedChange> = ready
                    .iter()
                    .map(Ready::sized)
                    .filter(|c| inside_open(&c.path, open).is_some() && !c.frees())
                    .collect();
                let (_, refused) = super::skill::within_skill_limits(count, total, growths);
                for (path, why) in refused {
                    if let Some(i) = ready.iter().position(|r| r.rel == path) {
                        outcomes[i] = Some(Outcome::Refused(why));
                    }
                }
            }
            None => {
                let why = if sk.still_there(root) {
                    CHANGED_UNDER
                } else {
                    SKILL_GONE
                };
                for (i, _) in ready.iter().enumerate().filter(|(_, r)| data(r)) {
                    outcomes[i] = Some(Outcome::Refused(why.into()));
                }
            }
        }
    }
    for (i, r) in ready.iter().enumerate() {
        if outcomes[i].is_none() {
            outcomes[i] = Some(write_one(root, r, open, skill, &verdict_now));
        }
    }
    for (r, o) in ready.into_iter().zip(outcomes) {
        match o {
            Some(Outcome::Written) => report.written.push((r.rel, r.kind)),
            Some(Outcome::Refused(why)) => report.refused.push((r.rel, why)),
            Some(Outcome::Conflict) => report.conflicts.push(r.rel),
            Some(Outcome::Done) | None => {}
        }
    }
}

/// What became of one ready change.
enum Outcome {
    Written,
    Refused(String),
    Conflict,
    Done,
}

/// The last checks and the write of one ready change.
fn write_one(
    root: &Path,
    r: &Ready,
    open: &[String],
    skill: Option<RunningSkill<'_>>,
    verdict_now: &dyn Fn(Kind, &Path, &str) -> Verdict,
) -> Outcome {
    #[cfg(test)]
    BEFORE_WRITE.with(|h| {
        if let Some(h) = h.borrow().as_ref() {
            h(&r.rel)
        }
    });
    // right before the write: a skill's folder deleted, moved or replaced during the run
    // gets none of its data changes. A path check: it narrows the window, it does not close
    // it (writing relative to the held folder is a TODOS.md item)
    if inside_open(&r.rel, open).is_some() && skill.is_some_and(|sk| !sk.still_there(root)) {
        return Outcome::Refused(SKILL_GONE.into());
    }
    // the batch loop runs after every check, so the destination is confirmed once more right
    // before the mutation: still the same confined path, with no link on the way or at the leaf
    match confine_unlinked(root, &r.rel, open) {
        Some(abs) if abs == r.abs => {}
        _ => return Outcome::Refused(CHANGED_UNDER.into()),
    }
    match verdict_now(r.kind, &r.abs, &r.rel) {
        Verdict::Conflict => return Outcome::Conflict,
        Verdict::Done => return Outcome::Done,
        Verdict::Apply => {}
    }
    // A folder on the way (or the file) swapped for a link since the check is an error of these
    // writes, never followed: they name the file in its opened folder (`open_folder`). What another
    // program writes in the file between the check and the rename is still replaced.
    // A deletion removes the link itself, never its target.
    let done = match (&r.bytes, r.kind) {
        (None, _) => vault_ops::remove_file(&r.abs).map(|()| true),
        // a file another program made since the check stays
        (Some(b), Kind::Created) => vault_ops::create_bytes(&r.abs, b),
        (Some(b), _) => vault_ops::write_bytes_creating(&r.abs, b).map(|()| true),
    };
    match done {
        Ok(true) => Outcome::Written,
        Ok(false) => Outcome::Conflict,
        Err(_) => Outcome::Refused("could not be written".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct V {
        _d: tempfile::TempDir,
        root: PathBuf,
        staged: PathBuf,
    }

    fn vault() -> V {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().canonicalize().unwrap();
        let staged = root.join("_staged");
        crate::vault_ops::keep_off_for_test(&root);
        fs::create_dir_all(root.join("Reports")).unwrap();
        fs::write(root.join("Reports/a.md"), "a").unwrap();
        fs::write(root.join("Reports/b.md"), "b").unwrap();
        fs::write(root.join("other.md"), "o").unwrap();
        V {
            _d: d,
            root,
            staged,
        }
    }

    fn stage_all(v: &V, grants: &[WriteGrant]) -> Tree {
        fs::create_dir_all(&v.staged).unwrap();
        super::super::stage::stage_writable(
            &v.root,
            &v.staged,
            grants,
            &super::super::skill::LinkedSkills::of(&v.root).unwrap(),
        )
        .unwrap();
        snapshot(&v.staged).unwrap()
    }

    fn dir(rel: &str) -> WriteGrant {
        WriteGrant::new(rel, true)
    }

    fn run(v: &V, grants: &[WriteGrant], before: &Tree) -> WriteReport {
        let after = snapshot(&v.staged).unwrap();
        apply(&v.root, &v.staged, grants, before, &after, &|_| Vec::new())
    }

    /// ADR 2026-12-11, 6: a process that outlives the run and writes through a descriptor it kept
    /// (the same file, no new path) while the copy-back is going is caught by the hash re-check:
    /// what was judged is what is applied, or nothing.
    #[test]
    fn a_write_through_a_kept_descriptor_during_copy_back_is_refused() {
        use std::io::{Seek, Write};
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        let kept = fs::OpenOptions::new()
            .write(true)
            .open(v.staged.join("Reports/a.md"))
            .unwrap();
        fs::write(v.staged.join("Reports/a.md"), "A2").unwrap();
        let after = snapshot(&v.staged).unwrap();
        let r = apply(&v.root, &v.staged, &g, &before, &after, &|_| {
            // the survivor writes after the judgment and before the bytes are read
            (&kept).rewind().unwrap();
            (&kept).write_all(b"EV").unwrap();
            Vec::new()
        });
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "a"
        );
        assert!(r.written.is_empty(), "{}", r.render());
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p == "Reports/a.md" && why == CHANGED_UNDER),
            "{}",
            r.render()
        );
    }

    #[test]
    fn creates_modifies_and_deletes_inside_the_grant_only() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/a.md"), "A2").unwrap();
        fs::remove_file(v.staged.join("Reports/b.md")).unwrap();
        fs::create_dir_all(v.staged.join("Reports/new")).unwrap();
        fs::write(v.staged.join("Reports/new/c.md"), "c").unwrap();
        fs::write(v.staged.join("other.md"), "changed").unwrap();
        let r = run(&v, &g, &before);
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "A2"
        );
        assert!(!v.root.join("Reports/b.md").exists());
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/new/c.md")).unwrap(),
            "c"
        );
        // outside the grant: not applied, reported
        assert_eq!(fs::read_to_string(v.root.join("other.md")).unwrap(), "o");
        assert!(r
            .discarded
            .iter()
            .chain(r.discarded.iter())
            .any(|(p, why)| p == "other.md" && why.contains("not approved")));
        assert_eq!(r.written.len(), 3);
        let text = r.render();
        assert!(text.contains("modified Reports/a.md") && text.contains("deleted Reports/b.md"));
    }

    #[test]
    fn a_file_grant_covers_that_file_only_and_may_create_it() {
        let v = vault();
        let g = [WriteGrant::new("Reports/q4.md", false)];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/q4.md"), "q").unwrap();
        fs::write(v.staged.join("Reports/other.md"), "x").unwrap();
        let r = run(&v, &g, &before);
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/q4.md")).unwrap(),
            "q"
        );
        assert!(!v.root.join("Reports/other.md").exists());
        assert_eq!(r.discarded.len(), 1);
    }

    #[test]
    fn a_missing_folder_is_staged_empty_and_created() {
        let v = vault();
        let g = [dir("Fresh/Sub")];
        let before = stage_all(&v, &g);
        assert!(v.staged.join("Fresh/Sub").is_dir());
        fs::write(v.staged.join("Fresh/Sub/x.md"), "x").unwrap();
        let r = run(&v, &g, &before);
        assert_eq!(
            fs::read_to_string(v.root.join("Fresh/Sub/x.md")).unwrap(),
            "x"
        );
        assert_eq!(r.written, [("Fresh/Sub/x.md".to_string(), Kind::Created)]);
    }

    /// The one exception (ADR 2026-12-12 addendum, decided with the maintainer): a running skill's
    /// own `references/` and `assets/`, named by the app, and nothing beside or above them.
    #[test]
    fn only_the_open_folders_of_the_running_skill_pass_the_protected_rule() {
        let v = vault();
        for d in [
            ".agents/skills/s/references",
            ".agents/skills/s/assets",
            ".agents/skills/s/scripts",
            ".agents/skills/other/references",
        ] {
            fs::create_dir_all(v.root.join(d)).unwrap();
        }
        let open = [
            ".agents/skills/s/references".to_string(),
            ".agents/skills/s/assets".to_string(),
        ];
        let own = Some(".agents/skills/s");
        for ok in [
            ".agents/skills/s/references/t.md",
            ".agents/skills/s/assets/deep/logo.png",
        ] {
            assert_eq!(path_refusal(&v.root, ok, &open, own), None, "{ok}");
        }
        for bad in [
            ".agents/skills/s/scripts/run.py",
            ".agents/skills/s/SKILL.md",
            ".agents/skills/s/references",
            ".agents/skills/s/references-x/t.md",
            ".agents/skills/other/references/t.md",
            ".agents/skills/s/references/.hidden",
            ".agents/skills/s/references/password.md",
            ".agents/skills/s/references/.git/config",
        ] {
            assert!(path_refusal(&v.root, bad, &open, own).is_some(), "{bad}");
        }
        // the protected rule itself matches a project's skills too, not only the hidden-name rule
        for bad in [
            "P/.agents/skills/x/references/t.md",
            "P/.claude/skills/x/SKILL.md",
        ] {
            assert!(confine_write(&v.root, bad, &open).is_err(), "{bad}");
        }
        assert!(confine_write(&v.root, "P/notes.md", &open).is_ok());
        // a link on the way inside the open folder is refused like anywhere else
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                v.root.join("Reports"),
                v.root.join(".agents/skills/s/references/out"),
            )
            .unwrap();
            assert!(
                path_refusal(&v.root, ".agents/skills/s/references/out/x.md", &open, own).is_some()
            );
        }
        // without the exception the same path is protected, as for every other run
        assert!(path_refusal(&v.root, ".agents/skills/s/references/t.md", &[], None).is_some());
    }

    /// A linked root that is an ancestor of the running skill's real folder but is another
    /// skill's (`.agents/skills/other` to `Store/other`, the running `s` linked to
    /// `Store/other/s`): only the running skill's own data is open; the other skill's files around
    /// it, and another skill linked inside its data, stay refused.
    #[cfg(unix)]
    #[test]
    fn an_ancestor_linked_root_of_another_skill_opens_only_the_running_skills_data() {
        let v = vault();
        fs::create_dir_all(v.root.join("Store/other/s/references/third")).unwrap();
        fs::write(v.root.join("Store/other/SKILL.md"), "other").unwrap();
        fs::write(v.root.join("Store/other/s/SKILL.md"), "s").unwrap();
        fs::create_dir_all(v.root.join(".agents/skills")).unwrap();
        std::os::unix::fs::symlink("../../Store/other", v.root.join(".agents/skills/other"))
            .unwrap();
        std::os::unix::fs::symlink("../../Store/other/s", v.root.join(".agents/skills/s")).unwrap();
        std::os::unix::fs::symlink(
            "../../Store/other/s/references/third",
            v.root.join(".agents/skills/third"),
        )
        .unwrap();
        let own = Some("Store/other/s");
        let open = vec!["Store/other/s/references".to_string()];
        assert_eq!(
            path_refusal(&v.root, "Store/other/s/references/t.md", &open, own),
            None
        );
        for bad in [
            "Store/other/SKILL.md",
            "Store/other/notes.md",
            "Store/other/s/SKILL.md",
            "Store/other/s/references/third/SKILL.md",
        ] {
            assert!(path_refusal(&v.root, bad, &open, own).is_some(), "{bad}");
        }
    }

    #[test]
    fn protected_hidden_secret_and_link_paths_are_refused() {
        let v = vault();
        // the grant itself is a folder; the script makes things the vault never takes
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::create_dir_all(v.staged.join("Reports/.git")).unwrap();
        fs::write(v.staged.join("Reports/.git/config"), "x").unwrap();
        fs::write(v.staged.join("Reports/.hidden"), "x").unwrap();
        fs::write(v.staged.join("Reports/.env"), "x").unwrap();
        fs::write(v.staged.join("Reports/credentials.md"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", v.staged.join("Reports/link.md")).unwrap();
        let r = run(&v, &g, &before);
        assert!(r.written.is_empty(), "{r:?}");
        assert!(r.refused.len() >= 4, "{r:?}");
        assert!(!v.root.join("Reports/.git").exists());
        assert!(!v.root.join("Reports/.env").exists());
        // the protected prefixes are refused by the grammar and by the check
        assert!(path_refusal(&v.root, ".obsidian/app.json", &[], None).is_some());
        assert!(path_refusal(&v.root, ".writer/x", &[], None).is_some());
        assert!(path_refusal(&v.root, ".agents/skills/s/SKILL.md", &[], None).is_some());
        assert!(path_refusal(&v.root, ".claude/x", &[], None).is_some());
        assert!(path_refusal(&v.root, "Reports/ok.md", &[], None).is_none());
    }

    /// The linked layout (`.agents/skills` a link to `Store/skills`): a copy-back never writes
    /// another skill through the link's target, and a run's own data folders are open at their
    /// real path, which has no link on the way.
    #[cfg(unix)]
    #[test]
    fn a_skill_reached_through_a_link_is_protected_by_its_real_path_on_copy_back() {
        let v = vault();
        fs::create_dir_all(v.root.join("Store/skills/other")).unwrap();
        fs::create_dir_all(v.root.join("Store/skills/s/references")).unwrap();
        fs::create_dir_all(v.root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", v.root.join(".agents/skills")).unwrap();
        assert!(path_refusal(&v.root, "Store/skills/other/SKILL.md", &[], None).is_some());
        assert!(path_refusal(&v.root, "Store/skills/s/references/t.md", &[], None).is_some());
        let open = ["Store/skills/s/references".to_string()];
        let own = Some("Store/skills/s");
        assert_eq!(
            path_refusal(&v.root, "Store/skills/s/references/t.md", &open, own),
            None
        );
        assert!(path_refusal(&v.root, "Store/skills/other/references/t.md", &open, own).is_some());
        assert!(path_refusal(&v.root, "Store/notes.md", &[], None).is_none());
    }

    #[test]
    fn a_new_file_never_replaces_one_made_right_before_its_write() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/new.md"), "script").unwrap();
        let at = v.root.canonicalize().unwrap().join("Reports/new.md");
        let r = crate::cli::testkit::while_another_program_saves(at.clone(), "theirs", || {
            run(&v, &g, &before)
        });
        assert_eq!(fs::read_to_string(at).unwrap(), "theirs");
        assert_eq!(r.conflicts, vec!["Reports/new.md".to_string()], "{r:?}");
        assert!(r.written.is_empty());
    }

    #[test]
    fn a_file_edited_in_the_vault_meanwhile_is_a_conflict_and_is_kept() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/a.md"), "script").unwrap();
        fs::remove_file(v.staged.join("Reports/b.md")).unwrap();
        fs::write(v.staged.join("Reports/new.md"), "script").unwrap();
        // the user edits a and b, and another writer makes new.md, while the script runs
        fs::write(v.root.join("Reports/a.md"), "user").unwrap();
        fs::write(v.root.join("Reports/b.md"), "user b").unwrap();
        fs::write(v.root.join("Reports/new.md"), "other").unwrap();
        let r = run(&v, &g, &before);
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "user"
        );
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/b.md")).unwrap(),
            "user b"
        );
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/new.md")).unwrap(),
            "other"
        );
        assert_eq!(r.conflicts.len(), 3, "{r:?}");
        assert!(r.written.is_empty());
        assert!(r.render().contains("conflict"));
    }

    #[test]
    fn over_the_caps_nothing_is_applied() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        for i in 0..=MAX_FILES {
            fs::write(v.staged.join(format!("Reports/f{i}.md")), "x").unwrap();
        }
        let r = run(&v, &g, &before);
        assert!(
            r.written.is_empty()
                && r.nothing
                    .as_deref()
                    .unwrap()
                    .contains("nothing was written")
        );
        assert!(!v.root.join("Reports/f0.md").exists());
        // bytes: one file over the byte cap
        let before = snapshot(&v.staged).unwrap();
        let _ = before;
        let v2 = vault();
        let before = stage_all(&v2, &g);
        let f = fs::File::create(v2.staged.join("Reports/big.bin")).unwrap();
        f.set_len(MAX_BYTES + 1).unwrap();
        let r = run(&v2, &g, &before);
        assert!(r.nothing.is_some());
        assert!(!v2.root.join("Reports/big.bin").exists());
    }

    #[test]
    fn a_path_the_changes_card_could_not_keep_is_refused_and_the_rest_is_written() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/a.md"), "A2").unwrap();
        fs::remove_file(v.staged.join("Reports/b.md")).ok();
        let after = snapshot(&v.staged).unwrap();
        let r = apply(&v.root, &v.staged, &g, &before, &after, &|p| {
            p.iter().filter(|r| r.ends_with("a.md")).cloned().collect()
        });
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "a"
        );
        assert!(r
            .refused
            .iter()
            .any(|(p, why)| p == "Reports/a.md" && why == NO_UNDO));
        assert!(!r.written.iter().any(|(p, _)| p == "Reports/a.md"));
    }

    #[test]
    fn the_hook_hears_the_paths_before_the_first_write() {
        let v = vault();
        let g = [dir("Reports")];
        let before = stage_all(&v, &g);
        fs::write(v.staged.join("Reports/a.md"), "A2").unwrap();
        let after = snapshot(&v.staged).unwrap();
        let heard = std::sync::Mutex::new(Vec::<String>::new());
        let r = apply(&v.root, &v.staged, &g, &before, &after, &|p| {
            // nothing is written yet
            assert_eq!(
                fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
                "a"
            );
            heard.lock().unwrap().extend(p.iter().cloned());
            Vec::new()
        });
        assert_eq!(*heard.lock().unwrap(), ["Reports/a.md"]);
        assert_eq!(r.written.len(), 1);
    }

    #[test]
    fn the_report_says_a_run_that_did_not_end_by_itself_wrote_nothing() {
        let r = WriteReport::nothing(TIMED_OUT);
        assert!(r.render().contains("nothing was written"));
    }

    // ---- copy-on-write layers (ADR 2026-12-10, 3b) ----

    /// A layer made of `files` (relative path, text) with the baseline of how it began, and the
    /// vault's own record of the same files.
    fn layer_of(v: &V, files: &[(&str, &str)]) -> (PathBuf, Baseline, MetaTree) {
        let layer = v.root.join("_layer");
        for (rel, text) in files {
            fs::create_dir_all(layer.join(rel).parent().unwrap()).unwrap();
            fs::write(layer.join(rel), text).unwrap();
        }
        let baseline = baseline_of(&layer).unwrap();
        let start = files
            .iter()
            .filter_map(|(r, _)| meta_of(&v.root.join(r)).ok().map(|m| (r.to_string(), m)))
            .collect();
        (layer, baseline, start)
    }

    fn done(v: &V, layer: &Path, b: &Baseline, start: &MetaTree, g: &[WriteGrant]) -> WriteReport {
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        finish(
            &v.root,
            &source,
            g,
            tree_changes(layer, b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
        )
    }

    /// A skill's data file that grew past a skill file's limit after it was judged is refused as it
    /// is now, the rest of its changes written.
    #[test]
    fn a_skill_data_file_grown_past_the_limit_since_it_was_judged_is_refused() {
        let v = vault();
        let open = [".agents/skills/s/references".to_string()];
        fs::create_dir_all(v.root.join(".agents/skills/s/references")).unwrap();
        for f in ["big.md", "ok.md"] {
            fs::write(v.root.join(".agents/skills/s/references").join(f), "x").unwrap();
        }
        let (layer, b, start) = layer_of(
            &v,
            &[
                (".agents/skills/s/references/big.md", "x"),
                (".agents/skills/s/references/ok.md", "x"),
            ],
        );
        fs::write(
            layer.join(".agents/skills/s/references/big.md"),
            "x".repeat(crate::skills_store::MAX_FILE_BYTES + 1),
        )
        .unwrap();
        fs::write(layer.join(".agents/skills/s/references/ok.md"), "ok").unwrap();
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &super::super::skill::LinkedSkills::of(&v.root).unwrap(),
            None,
        );
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p.ends_with("big.md")
                    && *why == super::super::skill::over_file_limit()),
            "{}",
            r.render()
        );
        assert_eq!(
            fs::read_to_string(v.root.join(".agents/skills/s/references/ok.md")).unwrap(),
            "ok"
        );
    }

    /// A note in a project skill's data folder is never stamped (a `.agents` folder holds no notes
    /// of the vault's own), so one exactly at the file limit is written as the script left it.
    #[cfg(unix)]
    #[test]
    fn a_skill_data_note_is_not_stamped_so_the_file_limit_judges_the_scripts_bytes() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let skill = v.root.join("Projects/p/.agents/skills/s");
        let refs = skill.join("references");
        fs::create_dir_all(&refs).unwrap();
        fs::write(skill.join("SKILL.md"), "skill").unwrap();
        fs::write(refs.join("big.md"), "old").unwrap();
        fs::create_dir_all(v.root.join(".writer")).unwrap();
        fs::write(
            v.root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let rel = "Projects/p/.agents/skills/s/references/big.md";
        let (layer, b, start) = layer_of(&v, &[(rel, "old")]);
        fs::write(
            layer.join(rel),
            "x".repeat(crate::skills_store::MAX_FILE_BYTES),
        )
        .unwrap();
        let id = real_identity(&skill).unwrap();
        let open = vec!["Projects/p/.agents/skills/s/references".to_string()];
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir("Projects/p/.agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: "Projects/p/.agents/skills/s",
                own: "Projects/p/.agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(r.refused.is_empty(), "{}", r.render());
        // written byte for byte, no stamp added to it
        assert_eq!(
            fs::read(refs.join("big.md")).unwrap(),
            "x".repeat(crate::skills_store::MAX_FILE_BYTES).into_bytes()
        );
    }

    /// A same-size note edit in a skill's data folder is accounted at the script's own size: no
    /// stamp grows it past the skill's total cap.
    #[cfg(unix)]
    #[test]
    fn a_skill_data_note_is_not_stamped_so_the_total_counts_the_scripts_bytes() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let skill = v.root.join("Projects/p/.agents/skills/s");
        let refs = skill.join("references");
        fs::create_dir_all(&refs).unwrap();
        fs::write(skill.join("SKILL.md"), "skill").unwrap();
        let note_rel = "Projects/p/.agents/skills/s/references/a.md";
        let fill_rel = "Projects/p/.agents/skills/s/references/fill.bin";
        fs::write(refs.join("a.md"), "body").unwrap();
        let fill = "f".repeat(crate::skills_store::MAX_TOTAL_BYTES - 5 - 4);
        fs::write(refs.join("fill.bin"), &fill).unwrap();
        fs::create_dir_all(v.root.join(".writer")).unwrap();
        fs::write(
            v.root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let (layer, b, start) = layer_of(&v, &[(note_rel, "body"), (fill_rel, &fill)]);
        fs::write(layer.join(note_rel), "more").unwrap();
        let id = real_identity(&skill).unwrap();
        let open = vec!["Projects/p/.agents/skills/s/references".to_string()];
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir("Projects/p/.agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: "Projects/p/.agents/skills/s",
                own: "Projects/p/.agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(r.refused.is_empty(), "{}", r.render());
        assert_eq!(fs::read_to_string(refs.join("a.md")).unwrap(), "more");
    }

    /// The vault-wide size cap is judged again on the stamped bytes: a note whose stamped text
    /// crosses it refuses the whole run and leaves the vault as it was.
    #[test]
    fn a_stamped_copy_back_cannot_exceed_the_vault_size_cap() {
        let v = vault();
        let rel = "Reports/a.md";
        let old = "x".repeat(1000);
        let new = format!("y{}", &old[1..]);
        fs::write(v.root.join(rel), &old).unwrap();
        fs::create_dir_all(v.root.join(".writer")).unwrap();
        fs::write(
            v.root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        let (layer, b, start) = layer_of(&v, &[(rel, &old)]);
        fs::write(layer.join(rel), &new).unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let caps = Caps {
            total: 1024,
            ..Caps::VAULT
        };
        let r = finish_open_caps(
            &v.root,
            &source,
            &[dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
            &[],
            &super::super::skill::LinkedSkills::of(&v.root).unwrap(),
            None,
            &caps,
        );
        assert!(
            r.nothing
                .as_deref()
                .is_some_and(|why| why.contains("nothing was written")),
            "{}",
            r.render()
        );
        assert!(r.written.is_empty(), "{}", r.render());
        assert_eq!(fs::read_to_string(v.root.join(rel)).unwrap(), old);
    }

    /// A linked skill planted inside the running skill's open data folder is still protected:
    /// the linked root is not the running skill's own folder or an ancestor of it.
    #[cfg(unix)]
    #[test]
    fn a_linked_other_skill_inside_the_open_folder_is_still_refused() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references/other")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        fs::write(s.join("references/t.md"), "t").unwrap();
        std::os::unix::fs::symlink("s/references/other", v.root.join(".agents/skills/other"))
            .unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let id = real_identity(&s).unwrap();
        let (layer, b, start) = layer_of(&v, &[(".agents/skills/s/references/t.md", "t")]);
        fs::write(layer.join(".agents/skills/s/references/t.md"), "T2").unwrap();
        fs::create_dir_all(layer.join(".agents/skills/s/references/other")).unwrap();
        fs::write(
            layer.join(".agents/skills/s/references/other/SKILL.md"),
            "stolen",
        )
        .unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|rel| start.get(rel).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert_eq!(
            fs::read_to_string(s.join("references/t.md")).unwrap(),
            "T2",
            "{}",
            r.render()
        );
        assert!(
            !s.join("references/other/SKILL.md").exists(),
            "{}",
            r.render()
        );
        assert!(
            r.refused.iter().any(|(p, why)| {
                p == ".agents/skills/s/references/other/SKILL.md"
                    && why == "protected or through a link"
            }),
            "{}",
            r.render()
        );
    }

    /// The whole skills folder being a link (`.agents/skills` -> `Store/skills`) is the one layout
    /// whose linked root is an ancestor of the running skill's real folder: its data is written.
    #[cfg(unix)]
    #[test]
    fn a_linked_skills_folder_still_writes_the_running_skills_data() {
        use super::super::skill::{real_identity, real_view, LinkedSkills};
        let v = vault();
        fs::create_dir_all(v.root.join("Store/skills/s/references")).unwrap();
        fs::write(v.root.join("Store/skills/s/SKILL.md"), "skill").unwrap();
        fs::write(v.root.join("Store/skills/s/references/t.md"), "t").unwrap();
        fs::create_dir_all(v.root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", v.root.join(".agents/skills")).unwrap();
        let view = ".agents/skills/s";
        let real = real_view(&v.root, view);
        assert_eq!(real, "Store/skills/s");
        let open = vec![format!("{real}/references")];
        let id = real_identity(&v.root.join(view)).unwrap();
        let (layer, b, start) = layer_of(&v, &[("Store/skills/s/references/t.md", "t")]);
        fs::write(layer.join("Store/skills/s/references/t.md"), "T2").unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir("Store/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|rel| start.get(rel).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view,
                own: &real,
                identity: Some(&id),
            }),
        );
        assert_eq!(
            fs::read_to_string(v.root.join("Store/skills/s/references/t.md")).unwrap(),
            "T2",
            "{}",
            r.render()
        );
        assert!(r.refused.is_empty(), "{}", r.render());
    }

    /// Through a linked skills folder, the store moved (`Store/skills` to `Archive/skills`) and the
    /// link pointed at its new place while the Changes card takes its pre-images: the vault path
    /// still reaches the same folder, the real path the data is written to does not, so nothing is
    /// written, the old store is not made again and the moved one gets no file. With a skill of the
    /// same name made again at the old path (a sync), that new folder gets none of them either.
    #[cfg(unix)]
    #[test]
    fn a_linked_store_moved_and_relinked_during_will_write_keeps_no_data_change() {
        for remade in [false, true] {
            linked_store_moved_and_relinked(remade);
        }
    }

    #[cfg(unix)]
    fn linked_store_moved_and_relinked(remade: bool) {
        use super::super::skill::{real_identity, real_view, LinkedSkills};
        let v = vault();
        fs::create_dir_all(v.root.join("Store/skills/s/references")).unwrap();
        fs::write(v.root.join("Store/skills/s/SKILL.md"), "skill").unwrap();
        fs::create_dir_all(v.root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", v.root.join(".agents/skills")).unwrap();
        let view = ".agents/skills/s";
        let real = real_view(&v.root, view);
        let open = vec![format!("{real}/references")];
        let id = real_identity(&v.root.join(view)).unwrap();
        let (layer, b, _) = layer_of(&v, &[("Store/skills/s/references/old.md", "o")]);
        fs::write(layer.join("Store/skills/s/references/new.md"), "new").unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let relink = |_: &[String]| {
            fs::create_dir_all(v.root.join("Archive")).unwrap();
            fs::rename(v.root.join("Store/skills"), v.root.join("Archive/skills")).unwrap();
            fs::remove_file(v.root.join(".agents/skills")).unwrap();
            std::os::unix::fs::symlink("../Archive/skills", v.root.join(".agents/skills")).unwrap();
            if remade {
                fs::create_dir_all(v.root.join("Store/skills/s/references")).unwrap();
                fs::write(v.root.join("Store/skills/s/SKILL.md"), "other").unwrap();
            }
            Vec::new()
        };
        let r = finish_open(
            &v.root,
            &source,
            &[dir("Store/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|_| None,
            &relink,
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view,
                own: &real,
                identity: Some(&id),
            }),
        );
        assert!(r.written.is_empty(), "{}", r.render());
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p == "Store/skills/s/references/new.md" && why == SKILL_GONE),
            "{}",
            r.render()
        );
        assert_eq!(
            v.root.join("Store/skills/s").exists(),
            remade,
            "{}",
            r.render()
        );
        assert!(
            !v.root.join("Store/skills/s/references/new.md").exists(),
            "{}",
            r.render()
        );
        assert!(
            !v.root.join("Archive/skills/s/references/new.md").exists(),
            "{}",
            r.render()
        );
    }

    /// The copy-back's skill-wide limits count the files the staging walk counts: a skill cloned
    /// with a `.git/` of 300 files and 2 MiB (left out of every run) still gets a kept creation.
    #[cfg(unix)]
    #[test]
    fn a_skills_left_out_files_do_not_count_against_its_limits_at_commit() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::create_dir_all(s.join(".git/objects")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        let blob = vec![b'x'; 7 * 1024];
        for i in 0..300 {
            fs::write(s.join(format!(".git/objects/{i}")), &blob).unwrap();
        }
        let open = vec![".agents/skills/s/references".to_string()];
        let id = real_identity(&s).unwrap();
        let (layer, b, _) = layer_of(&v, &[(".agents/skills/s/references/old.md", "o")]);
        fs::write(layer.join(".agents/skills/s/references/new.md"), "new").unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|_| None,
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(r.refused.is_empty(), "{}", r.render());
        assert_eq!(
            fs::read_to_string(s.join("references/new.md")).unwrap(),
            "new"
        );
    }

    /// A skill `.agents/skills/s` with `SKILL.md` and `files` (name under `references/`, bytes)
    /// in the vault and in the layer's baseline; `change` then edits the layer's `references/`.
    /// The copy-back of that run: `will_write` gets the vault's `references/`, and so does
    /// `before` (with the path about to be written, the [`BEFORE_WRITE`] hook).
    #[cfg(unix)]
    fn skill_copy_back(
        files: &[(String, Vec<u8>)],
        change: &dyn Fn(&Path),
        will_write: &dyn Fn(&Path),
        before: fn(&Path, &str),
    ) -> (V, WriteReport) {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        let layer = v.root.join("_layer");
        fs::create_dir_all(layer.join(".agents/skills/s/references")).unwrap();
        for (name, bytes) in files {
            fs::write(s.join("references").join(name), bytes).unwrap();
            fs::write(layer.join(".agents/skills/s/references").join(name), bytes).unwrap();
        }
        let b = baseline_of(&layer).unwrap();
        let start: MetaTree = files
            .iter()
            .map(|(name, _)| {
                let rel = format!(".agents/skills/s/references/{name}");
                let m = meta_of(&v.root.join(&rel)).unwrap();
                (rel, m)
            })
            .collect();
        change(&layer.join(".agents/skills/s/references"));
        let id = real_identity(&s).unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let refs = s.join("references");
        BEFORE_WRITE.with(|h| {
            let refs = refs.clone();
            *h.borrow_mut() = Some(Box::new(move |rel: &str| before(&refs, rel)));
        });
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| {
                will_write(&refs);
                Vec::new()
            },
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        BEFORE_WRITE.with(|h| *h.borrow_mut() = None);
        (v, r)
    }

    /// `z.md` changed in the vault right before its own write: its deletion or shrink fails.
    #[cfg(unix)]
    fn z_changes_before_its_write(refs: &Path, rel: &str) {
        if rel.ends_with("references/z.md") {
            fs::write(refs.join("z.md"), "edited elsewhere").unwrap();
        }
    }

    /// A deletion that would fund a creation at the file cap but fails right before its write
    /// credits nothing: the creation is refused with the file-cap text, never written first and
    /// left over the cap.
    #[cfg(unix)]
    #[test]
    fn a_failed_deletion_never_funds_a_creation_at_the_file_cap() {
        let cap = crate::skills_run::MAX_HASHED_FILES;
        // SKILL.md and these: the skill is at the cap
        let mut files: Vec<(String, Vec<u8>)> = (0..cap - 2)
            .map(|i| (format!("r{i:03}.md"), b"r".to_vec()))
            .collect();
        files.push(("z.md".into(), b"z".to_vec()));
        let (v, r) = skill_copy_back(
            &files,
            &|refs| {
                fs::remove_file(refs.join("z.md")).unwrap();
                fs::write(refs.join("a.md"), "a").unwrap();
            },
            &|_| {},
            z_changes_before_its_write,
        );
        let refs = v.root.join(".agents/skills/s/references");
        assert!(!refs.join("a.md").exists(), "{}", r.render());
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p.ends_with("references/a.md")
                    && why.contains(&format!("more than {cap} files"))),
            "{}",
            r.render()
        );
        assert!(
            r.conflicts.iter().any(|p| p.ends_with("references/z.md")),
            "{}",
            r.render()
        );
    }

    /// The same for bytes: a shrink that would make room for a creation at the size cap but fails
    /// right before its write credits nothing, and the creation is refused with the size text.
    #[cfg(unix)]
    #[test]
    fn a_failed_shrink_never_funds_a_growth_at_the_size_cap() {
        let max = crate::skills_store::MAX_TOTAL_BYTES;
        let (z, fill) = (4000usize, crate::skills_store::MAX_FILE_BYTES);
        // SKILL.md (5 bytes), z.md and fill files: the skill is at the size cap
        let mut left = max - 5 - z;
        let mut files = Vec::new();
        let mut i = 0;
        while left > 0 {
            let n = left.min(fill);
            files.push((format!("f{i}.bin"), vec![b'f'; n]));
            left -= n;
            i += 1;
        }
        files.push(("z.md".into(), vec![b'z'; z]));
        let (v, r) = skill_copy_back(
            &files,
            &|refs| {
                fs::write(refs.join("z.md"), "z").unwrap();
                fs::write(refs.join("a.md"), vec![b'a'; 3000]).unwrap();
            },
            &|_| {},
            z_changes_before_its_write,
        );
        let refs = v.root.join(".agents/skills/s/references");
        assert!(!refs.join("a.md").exists(), "{}", r.render());
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p.ends_with("references/a.md") && why.contains("MiB")),
            "{}",
            r.render()
        );
    }

    /// A skill at the file cap that got one more file while the Keep card waited: the run's
    /// approved deletion still applies (counting is not the staging cap), and its creation is
    /// refused, since the deletion only brought the skill back to the cap.
    #[cfg(unix)]
    #[test]
    fn a_skill_one_file_past_the_cap_still_gets_its_deletion_and_no_creation() {
        let cap = crate::skills_run::MAX_HASHED_FILES;
        let mut files: Vec<(String, Vec<u8>)> = (0..cap - 2)
            .map(|i| (format!("r{i:03}.md"), b"r".to_vec()))
            .collect();
        files.push(("old.md".into(), b"o".to_vec()));
        let (v, r) = skill_copy_back(
            &files,
            &|refs| {
                fs::remove_file(refs.join("old.md")).unwrap();
                fs::write(refs.join("new.md"), "n").unwrap();
            },
            &|refs| fs::write(refs.join("extra.md"), "x").unwrap(),
            |_, _| {},
        );
        let refs = v.root.join(".agents/skills/s/references");
        assert!(!refs.join("old.md").exists(), "{}", r.render());
        assert!(!refs.join("new.md").exists(), "{}", r.render());
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p.ends_with("references/new.md")
                    && why.contains(&format!("more than {cap} files"))),
            "{}",
            r.render()
        );
    }

    /// A sync that removes the skill folder during `will_write` gets none of the approved data
    /// changes: the folder is not recreated without its SKILL.md.
    #[cfg(unix)]
    #[test]
    fn a_skill_folder_removed_between_the_plan_and_the_commit_keeps_no_data_change() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let id = real_identity(&s).unwrap();
        let (layer, b, _) = layer_of(&v, &[(".agents/skills/s/references/old.md", "o")]);
        fs::write(layer.join(".agents/skills/s/references/new.md"), "new").unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let remove = |_: &[String]| {
            fs::remove_dir_all(&s).unwrap();
            Vec::new()
        };
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|_| None,
            &remove,
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| { p == ".agents/skills/s/references/new.md" && why == SKILL_GONE }),
            "{}",
            r.render()
        );
        assert!(!s.exists(), "{}", r.render());
        assert!(r.written.is_empty(), "{}", r.render());
    }

    /// A skill folder replaced by another (empty) folder during `will_write` is not the one the
    /// run began with: none of its data changes are written into the new one.
    #[cfg(unix)]
    #[test]
    fn a_skill_folder_replaced_during_will_write_keeps_no_data_change() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let id = real_identity(&s).unwrap();
        let (layer, b, _) = layer_of(&v, &[(".agents/skills/s/references/old.md", "o")]);
        fs::write(layer.join(".agents/skills/s/references/new.md"), "new").unwrap();
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let replace = |_: &[String]| {
            fs::remove_dir_all(&s).unwrap();
            fs::create_dir_all(&s).unwrap();
            Vec::new()
        };
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &|_| None,
            &replace,
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| { p == ".agents/skills/s/references/new.md" && why == SKILL_GONE }),
            "{}",
            r.render()
        );
        assert!(!s.join("SKILL.md").exists(), "{}", r.render());
        assert!(!s.join("references/new.md").exists(), "{}", r.render());
        assert!(r.written.is_empty(), "{}", r.render());
    }

    /// The skill-wide file cap is rechecked on what can commit: a deletion that conflicts is not
    /// credited, so a creation cannot take the skill over the cap.
    #[cfg(unix)]
    #[test]
    fn the_skill_file_cap_is_rechecked_on_what_can_commit_after_a_conflict() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::write(s.join("SKILL.md"), "skill").unwrap();
        for i in 1..crate::skills_run::MAX_HASHED_FILES {
            fs::write(s.join(format!("references/f{i:03}.md")), "x").unwrap();
        }
        assert_eq!(
            baseline_of(&s).unwrap().files.len(),
            crate::skills_run::MAX_HASHED_FILES
        );
        let gone = ".agents/skills/s/references/f001.md";
        let old = meta_of(&v.root.join(gone)).unwrap();
        let (layer, b, _) = layer_of(&v, &[(gone, "x")]);
        fs::remove_file(layer.join(gone)).unwrap();
        fs::write(layer.join(".agents/skills/s/references/new.md"), "n").unwrap();
        // the user edited f001 meanwhile: its deletion conflicts and is not applied
        fs::write(v.root.join(gone), "user edit").unwrap();
        let id = real_identity(&s).unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &move |rel| (rel == gone).then_some(old),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(r.conflicts.iter().any(|p| p == gone), "{}", r.render());
        assert!(
            r.refused.iter().any(|(p, why)| {
                p == ".agents/skills/s/references/new.md" && why.contains("more than 200 files")
            }),
            "{}",
            r.render()
        );
        assert_eq!(fs::read_to_string(v.root.join(gone)).unwrap(), "user edit");
        assert!(!v.root.join(".agents/skills/s/references/new.md").exists());
        assert!(r.written.is_empty(), "{}", r.render());
    }

    /// The skill-wide total-size cap is rechecked on what can commit: a deletion that conflicts is
    /// not credited, so a creation cannot take the skill over the cap.
    #[cfg(unix)]
    #[test]
    fn the_skill_total_cap_is_rechecked_on_what_can_commit_after_a_conflict() {
        use super::super::skill::{real_identity, LinkedSkills};
        let v = vault();
        let s = v.root.join(".agents/skills/s");
        fs::create_dir_all(s.join("references")).unwrap();
        fs::write(s.join("SKILL.md"), "s").unwrap();
        fs::write(s.join("references/f001.md"), "abcd").unwrap();
        let big = s.join("references/big.bin");
        fs::File::create(&big)
            .unwrap()
            .set_len((crate::skills_store::MAX_TOTAL_BYTES - 1 - 4) as u64)
            .unwrap();
        assert_eq!(
            baseline_of(&s)
                .unwrap()
                .files
                .values()
                .map(|m| m.0 as usize)
                .sum::<usize>(),
            crate::skills_store::MAX_TOTAL_BYTES
        );
        let gone = ".agents/skills/s/references/f001.md";
        let old = meta_of(&v.root.join(gone)).unwrap();
        let (layer, b, _) = layer_of(&v, &[(gone, "abcd")]);
        fs::remove_file(layer.join(gone)).unwrap();
        fs::write(layer.join(".agents/skills/s/references/new.md"), "new!").unwrap();
        // the user edited f001 meanwhile with the same size: its deletion conflicts
        fs::write(v.root.join(gone), "wxyz").unwrap();
        let id = real_identity(&s).unwrap();
        let open = vec![".agents/skills/s/references".to_string()];
        let source = |rel: &str| (layer.clone(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references")],
            tree_changes(&layer, &b).unwrap(),
            &move |rel| (rel == gone).then_some(old),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &LinkedSkills::of(&v.root).unwrap(),
            Some(RunningSkill {
                view: ".agents/skills/s",
                own: ".agents/skills/s",
                identity: Some(&id),
            }),
        );
        assert!(r.conflicts.iter().any(|p| p == gone), "{}", r.render());
        assert!(
            r.refused.iter().any(|(p, why)| {
                p == ".agents/skills/s/references/new.md" && why.contains("over 1 MiB")
            }),
            "{}",
            r.render()
        );
        assert!(!v.root.join(".agents/skills/s/references/new.md").exists());
        assert!(r.written.is_empty(), "{}", r.render());
    }

    #[test]
    fn a_layers_changes_are_found_by_size_and_time_and_judged_by_the_grants() {
        let v = vault();
        let (layer, b, start) = layer_of(
            &v,
            &[
                ("Reports/a.md", "A"),
                ("Reports/b.md", "B"),
                ("other.md", "o"),
            ],
        );
        fs::write(layer.join("Reports/a.md"), "A-longer").unwrap();
        fs::remove_file(layer.join("Reports/b.md")).unwrap();
        fs::write(layer.join("Reports/new.md"), "n").unwrap();
        fs::write(layer.join("other.md"), "changed!").unwrap();
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert_eq!(r.written.len(), 3, "{r:?}");
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "A-longer"
        );
        assert!(!v.root.join("Reports/b.md").exists());
        // the rest is discarded, never written, and said so with the way out
        assert_eq!(r.discarded, [("other.md".into(), NOT_APPROVED.into())]);
        assert_eq!(fs::read_to_string(v.root.join("other.md")).unwrap(), "o");
        let text = r.render();
        assert!(text.contains("discarded: other.md (not approved for writing)"));
        assert!(text.contains(DISCARD_NOTE));
    }

    #[test]
    fn a_vault_file_that_moved_on_since_the_layer_was_made_is_a_conflict() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A")]);
        fs::write(layer.join("Reports/a.md"), "script wrote this").unwrap();
        // the user edits it meanwhile (a different size, so a different state)
        fs::write(v.root.join("Reports/a.md"), "user edit that is longer").unwrap();
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert_eq!(r.conflicts, ["Reports/a.md"]);
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "user edit that is longer"
        );
    }

    #[test]
    fn over_the_caps_no_file_is_hashed_or_read() {
        let v = vault();
        let names: Vec<String> = (0..=MAX_FILES)
            .map(|i| format!("Reports/f{i}.md"))
            .collect();
        let files: Vec<(&str, &str)> = names.iter().map(|n| (n.as_str(), "x")).collect();
        let (layer, b, start) = layer_of(&v, &files);
        for n in &names {
            fs::write(layer.join(n), "changed").unwrap();
        }
        HASHED.with(|h| h.set(0));
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert!(r.nothing.is_some() && r.written.is_empty(), "{r:?}");
        assert_eq!(HASHED.with(|h| h.get()), 0, "nothing was hashed");
    }

    /// A run over the byte cap still says the files refused on their own before it (here a skill's
    /// data file past a skill file's limit): both causes reach the agent, as before the one
    /// measuring.
    #[test]
    fn over_the_byte_cap_the_files_refused_before_are_still_said() {
        let v = vault();
        let open = [".agents/skills/s/references".to_string()];
        fs::create_dir_all(v.root.join(".agents/skills/s/references")).unwrap();
        fs::write(v.root.join(".agents/skills/s/references/big.md"), "x").unwrap();
        let (layer, b, start) = layer_of(
            &v,
            &[
                (".agents/skills/s/references/big.md", "x"),
                ("Reports/huge.bin", "h"),
            ],
        );
        fs::write(
            layer.join(".agents/skills/s/references/big.md"),
            "x".repeat(crate::skills_store::MAX_FILE_BYTES + 1),
        )
        .unwrap();
        let f = fs::OpenOptions::new()
            .write(true)
            .open(layer.join("Reports/huge.bin"))
            .unwrap();
        f.set_len(MAX_BYTES + 1).unwrap();
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        let r = finish_open(
            &v.root,
            &source,
            &[dir(".agents/skills/s/references"), dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|_| false,
            &open,
            &super::super::skill::LinkedSkills::of(&v.root).unwrap(),
            None,
        );
        assert!(
            r.nothing.is_some() && r.written.is_empty(),
            "{}",
            r.render()
        );
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p.ends_with("big.md")
                    && *why == super::super::skill::over_file_limit()),
            "{}",
            r.render()
        );
    }

    /// The byte cap is judged on sizes taken from the open files, before any is hashed: a few huge
    /// sparse files cost a run no read.
    #[test]
    fn over_the_byte_cap_no_file_is_hashed() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A"), ("Reports/b.md", "B")]);
        for n in ["Reports/a.md", "Reports/b.md"] {
            let f = fs::OpenOptions::new()
                .write(true)
                .open(layer.join(n))
                .unwrap();
            f.set_len(MAX_BYTES / 2 + 1).unwrap();
        }
        HASHED.with(|h| h.set(0));
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert!(r.nothing.is_some() && r.written.is_empty(), "{r:?}");
        assert_eq!(HASHED.with(|h| h.get()), 0, "nothing was hashed");
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "a"
        );
    }

    /// What was accepted is what is read: a file that grew or shrank since its size was judged is
    /// refused, and a read goes one byte past the size at most.
    #[test]
    fn a_file_that_changed_size_after_it_was_accepted_is_never_hashed_or_read_whole() {
        let v = vault();
        let layer = v.root.join("_layer");
        fs::create_dir_all(&layer).unwrap();
        fs::write(layer.join("f.md"), "12345").unwrap();
        let src = (layer.clone(), "f.md".to_string());
        assert_eq!(source_len(&src), Some(5));
        let hash = source_hash(&src, 5).unwrap();
        assert_eq!(read_source(&src, Some(&hash), 5).unwrap(), b"12345");
        // it grew after the size was taken
        fs::write(layer.join("f.md"), "1234567890").unwrap();
        assert!(source_hash(&src, 5).is_none());
        assert!(read_source(&src, None, 5).is_none());
        // it shrank
        fs::write(layer.join("f.md"), "12").unwrap();
        assert!(source_hash(&src, 5).is_none());
        assert!(read_source(&src, None, 5).is_none());
        // the same size with other bytes is for the hash to catch
        fs::write(layer.join("f.md"), "54321").unwrap();
        assert!(read_source(&src, Some(&hash), 5).is_none());
    }

    /// A rewrite that keeps the size and puts the modification time back is still a change of the
    /// vault's file: the change time says so, and the file is a conflict, never overwritten.
    #[test]
    fn a_vault_file_rewritten_with_its_size_and_time_restored_is_a_conflict() {
        let v = vault();
        fs::write(v.root.join("Reports/a.md"), "aaa").unwrap();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "aaa")]);
        fs::write(layer.join("Reports/a.md"), "script").unwrap();
        // another tool rewrites the vault's file, same length, and restores its time
        let path = v.root.join("Reports/a.md");
        let was = fs::metadata(&path).unwrap().modified().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        fs::write(&path, "bbb").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(was)
            .unwrap();
        assert_eq!(
            meta_of(&path).unwrap().0,
            start["Reports/a.md"].0,
            "the size is the same"
        );
        assert_eq!(meta_of(&path).unwrap().1, start["Reports/a.md"].1);
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert_eq!(r.conflicts, ["Reports/a.md"], "{}", r.render());
        assert_eq!(fs::read_to_string(&path).unwrap(), "bbb");
    }

    /// A file that carries a value of one of the run's secrets (in a form stdout would hide too) is
    /// refused for that file alone, and the rest of the run is applied.
    #[test]
    fn a_file_carrying_a_secret_value_is_refused_and_the_others_are_written() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A"), ("Reports/b.md", "B")]);
        fs::write(layer.join("Reports/a.md"), "token: sk-live-123456\n").unwrap();
        fs::write(layer.join("Reports/b.md"), "fine").unwrap();
        // a derived form the scrubber knows (base64), and a name that carries the value
        {
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode("sk-live-123456");
            fs::write(layer.join("Reports/c.md"), format!("in base64: {b64}")).unwrap();
        }
        fs::write(layer.join("Reports/sk-live-123456.md"), "named").unwrap();
        let scrub = super::super::secrets::Scrubber::new(&[(
            "API_KEY".to_string(),
            "sk-live-123456".to_string(),
        )]);
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        let r = finish(
            &v.root,
            &source,
            &[dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| Vec::new(),
            &|bytes| scrub.contains(bytes),
        );
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p == "Reports/a.md" && why == SECRET_VALUE),
            "{}",
            r.render()
        );
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "a"
        );
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/b.md")).unwrap(),
            "fine"
        );
        for gone in ["Reports/c.md", "Reports/sk-live-123456.md"] {
            assert!(
                r.refused
                    .iter()
                    .any(|(p, why)| p == gone && why == SECRET_VALUE),
                "{gone}: {}",
                r.render()
            );
            assert!(!v.root.join(gone).exists(), "{gone} was written");
        }
        // the exact value only is certain; a derived shape the scrubber knows is caught too
        assert!(scrub.contains(b"x sk-live-123456 y"));
        assert!(!scrub.contains(b"nothing here"));
    }

    /// A secret that is, or holds, a spelling of the chat's temp folder path is still a secret: the
    /// path's redaction to `$TMPDIR` (ADR 2026-12-18) is no secret, but it never weakens a value the
    /// run was given, in the scrubber's own detection or in the copy-back's refusal of a file.
    #[test]
    fn a_secret_equal_to_or_holding_a_temp_path_spelling_is_still_caught_and_refused() {
        let spelling = "/var/folders/ab/T/chat-tmp/9f3c/room".to_string();
        let holding = format!("{spelling}-tail-7731");
        for (value, leak) in [
            (spelling.clone(), format!("path: {spelling}\n")),
            (holding.clone(), format!("key={holding}\n")),
        ] {
            let scrub =
                super::super::secrets::Scrubber::new(&[("API_KEY".to_string(), value.clone())])
                    .redacting("$TMPDIR", std::slice::from_ref(&spelling));
            assert!(!scrub.is_empty(), "the value is a secret: {value}");
            assert!(scrub.contains(leak.as_bytes()), "{leak}");
            assert!(!scrub.text(&leak).contains(&value), "{}", scrub.text(&leak));
            // the copy-back refuses a file that carries it
            let v = vault();
            let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A")]);
            fs::write(layer.join("Reports/a.md"), &leak).unwrap();
            let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
            let r = finish(
                &v.root,
                &source,
                &[dir("Reports")],
                tree_changes(&layer, &b).unwrap(),
                &|r| start.get(r).copied(),
                &|_| Vec::new(),
                &|bytes| scrub.contains(bytes),
            );
            assert!(
                r.refused
                    .iter()
                    .any(|(p, why)| p == "Reports/a.md" && why == SECRET_VALUE),
                "{value}: {}",
                r.render()
            );
            assert_eq!(
                fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
                "a"
            );
        }
        // a path spelling that is no one's secret is only redacted, and no file is refused for it
        let plain = super::super::secrets::Scrubber::new(&[(
            "API_KEY".to_string(),
            "other-value".to_string(),
        )])
        .redacting("$TMPDIR", std::slice::from_ref(&spelling));
        assert!(!plain.contains(spelling.as_bytes()));
        assert_eq!(
            plain.text(&format!("{spelling}/out.csv")),
            "$TMPDIR/out.csv"
        );
    }

    #[test]
    fn a_link_planted_after_the_check_is_never_written_through() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A")]);
        fs::write(layer.join("Reports/new.md"), "script").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("victim.md");
        fs::write(&target, "mine").unwrap();
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        let plant = |_: &[String]| {
            std::os::unix::fs::symlink(&target, v.root.join("Reports/new.md")).unwrap();
            Vec::new()
        };
        let r = finish(
            &v.root,
            &source,
            &[dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &plant,
            &|_| false,
        );
        assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
        assert!(
            r.refused.iter().any(|(p, _)| p == "Reports/new.md"),
            "{r:?}"
        );
    }

    #[test]
    fn an_overlays_upper_folder_is_read_as_created_and_modified_on_what_the_vault_had_at_the_start()
    {
        let v = vault();
        let upper = v.root.join("_upper");
        fs::create_dir_all(upper.join("sub")).unwrap();
        fs::write(upper.join("a.md"), "new a").unwrap();
        fs::write(upper.join("sub/fresh.md"), "f").unwrap();
        // shown at Reports: a.md was there at the start (modified), sub/fresh.md was not (created)
        let start: MetaTree = [("Reports/a.md".to_string(), (1, 1, 0, 0))].into();
        let (changes, links) = overlay_changes(&upper, "Reports", &start).unwrap();
        assert!(links.is_empty());
        assert_eq!(
            changes,
            [
                ("Reports/a.md".to_string(), Kind::Modified),
                ("Reports/sub/fresh.md".to_string(), Kind::Created),
            ]
        );
        // a file the user deleted meanwhile is still a modification: it is classified on the start,
        // so the copy-back sees a conflict and never resurrects it
        fs::remove_file(v.root.join("Reports/a.md")).unwrap();
        let (again, _) = overlay_changes(&upper, "Reports", &start).unwrap();
        assert_eq!(again[0], ("Reports/a.md".to_string(), Kind::Modified));
        // the whole vault is shown at ""
        let (whole, _) = overlay_changes(&upper, "", &MetaTree::new()).unwrap();
        assert_eq!(whole[0].0, "a.md");
    }

    #[test]
    fn a_removed_or_replaced_folder_deletes_every_file_the_start_had_below_it() {
        let start: MetaTree = [
            ("D/a.md", (1, 1, 0, 0)),
            ("D/sub/b.md", (1, 1, 0, 0)),
            ("D-other.md", (1, 1, 0, 0)),
            ("D/kept.md", (1, 1, 0, 0)),
            ("E/c.md", (1, 1, 0, 0)),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        // a whiteout of D, and a new D/kept.md in the layer (the folder was replaced)
        let seen: BTreeSet<String> = ["D/kept.md".to_string()].into();
        let mut gone = deleted_below(&start, &["D".to_string()], &seen);
        gone.sort();
        assert_eq!(gone, ["D/a.md", "D/sub/b.md"]);
        // a whiteout of a single file
        assert_eq!(
            deleted_below(&start, &["E/c.md".to_string()], &BTreeSet::new()),
            ["E/c.md"]
        );
    }

    #[test]
    fn a_file_replaced_by_a_link_is_refused_and_the_original_stays_while_an_unlink_is_a_deletion() {
        let v = vault();
        let (layer, b, _) = layer_of(&v, &[("Reports/a.md", "A"), ("Reports/b.md", "B")]);
        fs::remove_file(layer.join("Reports/a.md")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", layer.join("Reports/a.md")).unwrap();
        fs::remove_file(layer.join("Reports/b.md")).unwrap();
        let (changes, refused) = tree_changes(&layer, &b).unwrap();
        assert_eq!(changes, [("Reports/b.md".to_string(), Kind::Deleted)]);
        assert!(refused.iter().any(|(p, _)| p == "Reports/a.md"));
        let r = done(&v, &layer, &b, &MetaTree::new(), &[dir("Reports")]);
        assert!(v.root.join("Reports/a.md").exists(), "{r:?}");
    }

    #[test]
    fn a_rewrite_with_the_same_size_and_the_old_modification_time_is_still_seen() {
        let v = vault();
        let (layer, b, _) = layer_of(&v, &[("Reports/a.md", "abc")]);
        let old = fs::metadata(layer.join("Reports/a.md"))
            .unwrap()
            .modified()
            .unwrap();
        fs::write(layer.join("Reports/a.md"), "xyz").unwrap();
        fs::File::options()
            .write(true)
            .open(layer.join("Reports/a.md"))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let (changes, _) = tree_changes(&layer, &b).unwrap();
        assert_eq!(changes, [("Reports/a.md".to_string(), Kind::Modified)]);
    }

    #[test]
    fn a_name_the_vault_would_trim_is_refused_not_written_over_its_sibling() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A")]);
        fs::write(layer.join("Reports/a.md "), "script").unwrap();
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "a"
        );
        assert!(r.refused.iter().any(|(p, _)| p == "Reports/a.md "), "{r:?}");
    }

    #[test]
    fn an_original_is_hashed_in_pieces_and_a_folder_is_not_a_file() {
        let v = vault();
        let big = vec![7u8; 300_000];
        fs::write(v.root.join("big.bin"), &big).unwrap();
        use sha2::{Digest, Sha256};
        assert_eq!(
            hash_of(&v.root.join("big.bin")).unwrap(),
            crate::hash::hex(&Sha256::digest(&big))
        );
        assert!(hash_of(&v.root.join("Reports")).is_none());
    }

    #[test]
    fn an_edit_made_while_the_changes_card_takes_its_pre_images_is_a_conflict() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "a")]);
        fs::write(layer.join("Reports/a.md"), "script").unwrap();
        let source = |rel: &str| (layer.to_path_buf(), rel.to_string());
        let edit = |_: &[String]| {
            fs::write(v.root.join("Reports/a.md"), "user, later").unwrap();
            Vec::new()
        };
        let r = finish(
            &v.root,
            &source,
            &[dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &edit,
            &|_| false,
        );
        assert_eq!(r.conflicts, ["Reports/a.md"], "{r:?}");
        assert_eq!(
            fs::read_to_string(v.root.join("Reports/a.md")).unwrap(),
            "user, later"
        );
    }

    #[test]
    fn a_binary_or_large_original_is_not_replaced_since_undo_could_not_restore_it() {
        let v = vault();
        fs::write(v.root.join("Reports/pic.bin"), [0u8, 159, 146, 150]).unwrap();
        let (layer, b, start) =
            layer_of(&v, &[("Reports/pic.bin", "\u{0}"), ("Reports/a.md", "A")]);
        fs::write(layer.join("Reports/pic.bin"), "new").unwrap();
        fs::write(layer.join("Reports/a.md"), "A2").unwrap();
        let start: MetaTree = ["Reports/pic.bin", "Reports/a.md"]
            .iter()
            .map(|r| (r.to_string(), meta_of(&v.root.join(r)).unwrap()))
            .chain(start)
            .collect();
        let r = done(&v, &layer, &b, &start, &[dir("Reports")]);
        assert!(
            r.refused
                .iter()
                .any(|(p, why)| p == "Reports/pic.bin" && why.contains("undone")),
            "{r:?}"
        );
        assert_eq!(
            fs::read(v.root.join("Reports/pic.bin")).unwrap(),
            [0u8, 159, 146, 150]
        );
        assert!(r.written.iter().any(|(p, _)| p == "Reports/a.md"));
    }

    #[test]
    fn a_folder_made_read_only_inside_a_writable_one_is_never_covered() {
        let mut g = WriteGrant::new("Reports", true);
        g.except = vec!["Reports/Private".into()];
        assert!(g.covers("Reports/a.md") && g.covers("Reports/Privateer.md"));
        assert!(!g.covers("Reports/Private/x.md") && !g.covers("Reports/Private"));
    }

    #[test]
    fn a_secret_value_in_a_file_name_is_scrubbed_from_every_part_of_the_report() {
        let r = WriteReport {
            written: vec![("a-SECRET.md".into(), Kind::Created)],
            refused: vec![("b-SECRET.md".into(), "no SECRET".into())],
            discarded: vec![("c-SECRET.md".into(), NOT_APPROVED.into())],
            conflicts: vec!["d-SECRET.md".into()],
            nothing: None,
        }
        .scrubbed(&|t| t.replace("SECRET", "[redacted]"));
        assert!(!r.render().contains("SECRET"), "{}", r.render());
        // and a control character in a name cannot start a line of its own
        let r = WriteReport {
            discarded: vec![("x\nwritten: forged".into(), NOT_APPROVED.into())],
            ..Default::default()
        };
        assert!(!r.render().contains("x\nwritten"));
    }

    /// An empty regular file with `user.overlay.whiteout` is how an unprivileged overlay records a
    /// deleted name (a device cannot be made in a user namespace).
    #[cfg(target_os = "linux")]
    #[test]
    fn an_empty_file_with_the_whiteout_attribute_is_a_deletion_not_an_empty_write() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let upper = d.path().join("upper");
        fs::create_dir_all(&upper).unwrap();
        let w = upper.join("gone.md");
        fs::write(&w, "").unwrap();
        let path = std::ffi::CString::new(w.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated names and a one-byte value.
        let set = unsafe {
            libc::lsetxattr(
                path.as_ptr(),
                c"user.overlay.whiteout".as_ptr(),
                b"y".as_ptr().cast(),
                1,
                0,
            )
        };
        if set != 0 {
            eprintln!("skipped: this file system keeps no user attributes");
            return;
        }
        let start: MetaTree = [("gone.md".to_string(), (1, 1, 0, 0))].into();
        let (changes, _) = overlay_changes(&upper, "", &start).unwrap();
        assert_eq!(changes, [("gone.md".to_string(), Kind::Deleted)]);
    }

    /// A folder recreated by the script is opaque; a link inside it named like an original file is
    /// refused, and the original is kept, not deleted.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_refused_link_in_an_opaque_folder_keeps_the_original_it_is_named_after() {
        use std::os::unix::ffi::OsStrExt;
        let d = tempfile::tempdir().unwrap();
        let upper = d.path().join("upper");
        let dir = upper.join("Reports");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.join("a.md")).unwrap();
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).unwrap();
        // SAFETY: valid NUL-terminated names and a one-byte value.
        let set = unsafe {
            libc::lsetxattr(
                path.as_ptr(),
                c"user.overlay.opaque".as_ptr(),
                b"y".as_ptr().cast(),
                1,
                0,
            )
        };
        if set != 0 {
            eprintln!("skipped: this file system keeps no user attributes");
            return;
        }
        let start: MetaTree = [("Reports/a.md".to_string(), (1, 1, 0, 0))].into();
        let (changes, refused) = overlay_changes(&upper, "", &start).unwrap();
        assert!(refused.iter().any(|(n, _)| n == "Reports/a.md"));
        assert!(!changes.contains(&("Reports/a.md".to_string(), Kind::Deleted)));
    }

    /// ADR 2026-12-11, 6: a source with a link in its path, or that is one, is never read.
    #[test]
    fn a_source_that_is_a_link_or_has_one_on_the_way_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap().join("layer");
        let outside = d.path().canonicalize().unwrap().join("outside");
        fs::create_dir_all(base.join("Notes")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(base.join("Notes/a.md"), "a").unwrap();
        fs::write(outside.join("hosts.yml"), "token").unwrap();
        std::os::unix::fs::symlink(outside.join("hosts.yml"), base.join("Notes/leak.md")).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("Linked")).unwrap();
        assert!(open_source(&base, "Notes/a.md").is_ok());
        for bad in [
            "Notes/leak.md",
            "Linked/hosts.yml",
            "Notes",
            "Notes/../x",
            "missing",
        ] {
            assert!(open_source(&base, bad).is_err(), "{bad}");
        }
        // the base itself is no link either
        let link = d.path().canonicalize().unwrap().join("base-link");
        std::os::unix::fs::symlink(&base, &link).unwrap();
        assert!(open_source(&link, "Notes/a.md").is_err());
        // `finish` refuses such a change and reports it
        let v = vault();
        let (b2, _) = (base.clone(), 0);
        let report = finish(
            &v.root,
            &|rel: &str| (b2.clone(), rel.to_string()),
            &[WriteGrant::new("", true)],
            (
                vec![
                    ("Notes/leak.md".into(), Kind::Created),
                    ("Linked/hosts.yml".into(), Kind::Created),
                ],
                vec![],
            ),
            &|_| None,
            &|_| Vec::new(),
            &|_| false,
        );
        assert!(report.written.is_empty());
        assert_eq!(report.refused.len(), 2, "{report:?}");
        assert!(!v.root.join("Notes/leak.md").exists() && !v.root.join("Linked").exists());
    }
}
