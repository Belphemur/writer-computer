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

/// What the vault or a layer held of a file, cheap to read: size and modification time (ns).
pub type Meta = (u64, u128);
/// Files of a tree by relative path with their [`Meta`].
pub type MetaTree = BTreeMap<String, Meta>;

pub fn meta_of(path: &Path) -> std::io::Result<Meta> {
    let m = fs::metadata(path)?;
    let ns = m
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    Ok((m.len(), ns))
}

/// The one walk of a tree: `visit(relative path, path, metadata)` for every entry under `dir`, never
/// following a link; a folder is entered when it answers `true`.
pub fn walk(
    dir: &Path,
    visit: &mut dyn FnMut(String, &Path, &fs::Metadata) -> bool,
) -> Result<(), Error> {
    let mut stack: Vec<(PathBuf, String)> = vec![(dir.to_path_buf(), String::new())];
    while let Some((at, rel)) = stack.pop() {
        for e in fs::read_dir(&at).map_err(Error::from)? {
            let e = e.map_err(Error::from)?;
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            let m = fs::symlink_metadata(e.path()).map_err(Error::from)?;
            if visit(name.clone(), &e.path(), &m) && m.is_dir() {
                stack.push((e.path(), format!("{name}/")));
            }
        }
    }
    Ok(())
}

/// What a layer held when the run started: its files with their [`Meta`] and the links it had.
#[derive(Debug, Clone, Default)]
pub struct Baseline {
    pub files: MetaTree,
    pub links: BTreeSet<String>,
}

/// Every file under `dir` with size and time, and every link, no file read.
pub fn baseline_of(dir: &Path) -> Result<Baseline, Error> {
    let mut b = Baseline::default();
    walk(dir, &mut |rel, path, m| {
        if m.file_type().is_symlink() {
            b.links.insert(rel);
        } else if m.is_file() {
            if let Ok(meta) = meta_of(path) {
                b.files.insert(rel, meta);
            }
        }
        true
    })?;
    Ok(b)
}

/// What a copy-on-write layer changed, before judgment: (path, kind) and the links it made.
pub type LayerChanges = (Vec<(String, Kind)>, Vec<String>);

/// A tree layer's changes (the clone, or the staged copies): its files now against its baseline.
pub fn tree_changes(layer: &Path, before: &Baseline) -> Result<LayerChanges, Error> {
    let now = baseline_of(layer)?;
    let mut out = Vec::new();
    for (rel, m) in &now.files {
        match before.files.get(rel) {
            None => out.push((rel.clone(), Kind::Created)),
            Some(was) if was != m => out.push((rel.clone(), Kind::Modified)),
            _ => {}
        }
    }
    for rel in before.files.keys().filter(|r| !now.files.contains_key(*r)) {
        out.push((rel.clone(), Kind::Deleted));
    }
    out.sort();
    let links = now.links.difference(&before.links).cloned().collect();
    Ok((out, links))
}

/// Is this overlay entry a whiteout (a deleted name: a character device 0:0)?
fn whiteout(m: &fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    m.file_type().is_char_device() && m.rdev() == 0
}

/// Does the overlay folder hide what is below it (it replaced a folder)? An xattr, Linux only: the
/// `user.` one of an unprivileged overlay and the `trusted.` one of a privileged mount.
#[cfg(target_os = "linux")]
fn opaque(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    [c"user.overlay.opaque", c"trusted.overlay.opaque"]
        .iter()
        .any(|name| {
            let mut v = [0u8; 4];
            // SAFETY: valid NUL-terminated names and a buffer of the length given.
            let n = unsafe {
                libc::lgetxattr(path.as_ptr(), name.as_ptr(), v.as_mut_ptr().cast(), v.len())
            };
            n > 0 && v[0] == b'y'
        })
}

#[cfg(not(target_os = "linux"))]
fn opaque(_: &Path) -> bool {
    false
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
    let (mut out, mut links) = (Vec::new(), Vec::new());
    let (mut seen, mut gone) = (BTreeSet::new(), Vec::new());
    walk(upper, &mut |rel, path, m| {
        let name = join(&rel);
        if m.file_type().is_symlink() {
            links.push(name);
            false
        } else if whiteout(m) {
            gone.push(name);
            false
        } else if m.is_dir() {
            if opaque(path) {
                gone.push(name);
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
    out.extend(
        deleted_below(start, &gone, &seen)
            .into_iter()
            .map(|k| (k, Kind::Deleted)),
    );
    out.sort();
    out.dedup();
    Ok((out, links))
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
pub const NOT_APPROVED: &str = "not approved for writing";
pub const DISCARD_NOTE: &str = "Only the vault paths approved with ` rw` persist; every other change was discarded. To keep one, ask the user to approve that path for writing.";

pub const TIMED_OUT: &str = "The run timed out or was stopped: nothing was written to the vault.";

impl WriteReport {
    pub fn nothing(why: impl Into<String>) -> WriteReport {
        WriteReport {
            nothing: Some(why.into()),
            ..Default::default()
        }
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
                        .map(|(r, k)| format!("{} {r}", k.word()))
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
                        .map(|(r, why)| format!("{r} ({why})"))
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
                        .map(|(r, why)| format!("{r} ({why})"))
                        .collect()
                )
            ));
        }
        if !self.conflicts.is_empty() {
            out.push_str(&format!(
                "conflict (changed in the vault since the run started, not overwritten): {}\n",
                listed(self.conflicts.clone())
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
    crate::code_files::rel_is_visible(Path::new(rel))
        && !rel.split('/').any(crate::code_files::is_secret_name)
}

/// Why a vault path may never be written, `None` when it may: the vault's own rules (`.git` and the
/// protected prefixes, links on the way) and what Writer hides or keeps secret.
fn path_refusal(root: &Path, rel: &str) -> Option<String> {
    if vault_ops::confine_with(root, rel, &super::grants::VAULT_PROTECTED).is_err() {
        return Some("protected or through a link".into());
    }
    if vault_ops::has_hidden_segment(rel) || !shown(rel) {
        return Some("hidden or secret".into());
    }
    None
}

#[cfg(test)]
thread_local! {
    /// How many files this thread has hashed: a test says the caps are checked before any.
    pub static HASHED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn hash_of(path: &Path) -> Option<String> {
    use sha2::{Digest, Sha256};
    #[cfg(test)]
    HASHED.with(|h| h.set(h.get() + 1));
    let bytes = fs::read(path).ok()?;
    Some(crate::hash::hex(&Sha256::digest(&bytes)))
}

/// The first judgment, on paths alone: a link is refused, a change outside the granted paths is
/// discarded, a protected, hidden or secret path inside them is refused; what is left is to apply.
fn judge(
    root: &Path,
    grants: &[WriteGrant],
    changes: Vec<(String, Kind)>,
    links: Vec<String>,
    report: &mut WriteReport,
) -> Vec<(String, Kind)> {
    for rel in links {
        report.refused.push((rel, "a link".into()));
    }
    let mut todo = Vec::new();
    for (rel, kind) in changes {
        if !covered(grants, &rel) {
            report.discarded.push((rel, NOT_APPROVED.into()));
        } else if let Some(why) = path_refusal(root, &rel) {
            report.refused.push((rel, why));
        } else {
            todo.push((rel, kind));
        }
    }
    todo
}

/// The caps (ADR 2026-12-10): the whole copy-back is refused past them, nothing applied. Checked
/// from sizes alone, before any file is hashed or read.
fn over_caps(files: usize, bytes: u64) -> Option<String> {
    (files > MAX_FILES || bytes > MAX_BYTES).then(|| {
        format!(
            "The run wrote too much to the vault (at most {MAX_FILES} files and {} MiB): nothing was written",
            MAX_BYTES >> 20
        )
    })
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
    will_write: &dyn Fn(&[String]),
) -> WriteReport {
    apply_with(
        root,
        &|rel| staged.join(rel),
        grants,
        before,
        after,
        will_write,
    )
}

#[cfg(test)]
pub fn apply_with(
    root: &Path,
    source: &dyn Fn(&str) -> PathBuf,
    grants: &[WriteGrant],
    before: &Tree,
    after: &Tree,
    will_write: &dyn Fn(&[String]),
) -> WriteReport {
    let d = diff(before, after);
    let mut report = WriteReport::default();
    let todo = judge(root, grants, d.changes, d.links, &mut report);
    let bytes = todo
        .iter()
        .filter_map(|(rel, _)| match after.get(rel) {
            Some(Entry::File { len, .. }) => Some(*len),
            _ => None,
        })
        .sum();
    if let Some(why) = over_caps(todo.len(), bytes) {
        report.nothing = Some(why);
        return report;
    }
    commit(root, source, todo, before, after, will_write, &mut report);
    report
}

/// What a finished run left in its layer, applied: `changes` and `links` are the layer's own
/// (`tree_changes`, `overlay_changes`), `start` is what the vault held of each file when the run
/// began. Paths are judged first, then the caps from file sizes (no file is hashed or read for a
/// run that is over them), then a file is hashed only when it is to be applied. The one place a
/// copy-back is decided, whatever the layer.
pub fn finish(
    root: &Path,
    source: &dyn Fn(&str) -> PathBuf,
    grants: &[WriteGrant],
    (changes, links): LayerChanges,
    start: &dyn Fn(&str) -> Option<Meta>,
    will_write: &dyn Fn(&[String]),
) -> WriteReport {
    let mut report = WriteReport::default();
    let todo = judge(root, grants, changes, links, &mut report);
    let bytes = todo
        .iter()
        .filter(|(_, k)| *k != Kind::Deleted)
        .map(|(rel, _)| fs::metadata(source(rel)).map(|m| m.len()).unwrap_or(0))
        .sum();
    if let Some(why) = over_caps(todo.len(), bytes) {
        report.nothing = Some(why);
        return report;
    }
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
        if *kind != Kind::Deleted {
            let src = source(rel);
            let len = fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
            let hash = hash_of(&src).unwrap_or_default();
            after.insert(rel.clone(), Entry::File { len, hash });
        }
    }
    commit(root, source, todo, &before, &after, will_write, &mut report);
    report
}

/// The conflict check and the writes of what is to be applied. Each write goes to the path as it
/// is confined at that moment, never a link: the vault may have changed since the checks.
fn commit(
    root: &Path,
    source: &dyn Fn(&str) -> PathBuf,
    todo: Vec<(String, Kind)>,
    before: &Tree,
    after: &Tree,
    will_write: &dyn Fn(&[String]),
    report: &mut WriteReport,
) {
    // a conflict: the vault's file is not the one the run started with
    let mut apply_now: Vec<(String, Kind)> = Vec::new();
    for (rel, kind) in todo {
        let abs = root.join(&rel);
        let now = if abs.symlink_metadata().is_ok() {
            hash_of(&abs)
        } else {
            None
        };
        let hash_in = |t: &Tree| match t.get(&rel) {
            Some(Entry::File { hash, .. }) => Some(hash.clone()),
            _ => None,
        };
        let (staged_hash, new_hash) = (hash_in(before), hash_in(after));
        let conflict = match kind {
            // the file was there at the start: it must be unchanged. (Deleted and already gone is
            // not a conflict: nothing to do.)
            Kind::Modified | Kind::Deleted => now.is_some() && now != staged_hash,
            // new: the vault must not have grown one meanwhile, unless it is the same bytes
            Kind::Created => now.is_some() && now != new_hash,
        };
        if conflict || (kind == Kind::Modified && now.is_none()) {
            report.conflicts.push(rel);
        } else if now.is_none() && kind == Kind::Deleted || now.is_some() && now == new_hash {
            // already as the script left it
        } else {
            apply_now.push((rel, kind));
        }
    }
    if apply_now.is_empty() {
        return;
    }
    will_write(&apply_now.iter().map(|(r, _)| r.clone()).collect::<Vec<_>>());
    for (rel, kind) in apply_now {
        // confined again right before the write, and never through a link, whatever happened
        // between the first check and now (including during `will_write`)
        let abs = match vault_ops::confine_with(root, &rel, &super::grants::VAULT_PROTECTED) {
            Ok(c)
                if !c
                    .abs
                    .symlink_metadata()
                    .is_ok_and(|m| m.file_type().is_symlink()) =>
            {
                c.abs
            }
            _ => {
                report.refused.push((rel, "changed under the run".into()));
                continue;
            }
        };
        let done = match kind {
            Kind::Deleted => vault_ops::remove_file(&abs),
            _ => fs::read(source(&rel))
                .map_err(Into::into)
                .and_then(|b| vault_ops::write_bytes_creating(&abs, &b)),
        };
        match done {
            Ok(()) => report.written.push((rel, kind)),
            Err(_) => report.refused.push((rel, "could not be written".into())),
        }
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
        super::super::stage::stage_writable(&v.root, &v.staged, grants).unwrap();
        snapshot(&v.staged).unwrap()
    }

    fn dir(rel: &str) -> WriteGrant {
        WriteGrant {
            rel: rel.into(),
            dir: true,
        }
    }

    fn run(v: &V, grants: &[WriteGrant], before: &Tree) -> WriteReport {
        let after = snapshot(&v.staged).unwrap();
        apply(&v.root, &v.staged, grants, before, &after, &|_| {})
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
        let g = [WriteGrant {
            rel: "Reports/q4.md".into(),
            dir: false,
        }];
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
        assert!(path_refusal(&v.root, ".obsidian/app.json").is_some());
        assert!(path_refusal(&v.root, ".writer/x").is_some());
        assert!(path_refusal(&v.root, ".agents/skills/s/SKILL.md").is_some());
        assert!(path_refusal(&v.root, ".claude/x").is_some());
        assert!(path_refusal(&v.root, "Reports/ok.md").is_none());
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
        let source = |rel: &str| layer.join(rel);
        finish(
            &v.root,
            &source,
            g,
            tree_changes(layer, b).unwrap(),
            &|r| start.get(r).copied(),
            &|_| {},
        )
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

    #[test]
    fn a_link_planted_after_the_check_is_never_written_through() {
        let v = vault();
        let (layer, b, start) = layer_of(&v, &[("Reports/a.md", "A")]);
        fs::write(layer.join("Reports/new.md"), "script").unwrap();
        let outside = tempfile::tempdir().unwrap();
        let target = outside.path().join("victim.md");
        fs::write(&target, "mine").unwrap();
        let source = |rel: &str| layer.join(rel);
        let plant = |_: &[String]| {
            std::os::unix::fs::symlink(&target, v.root.join("Reports/new.md")).unwrap();
        };
        let r = finish(
            &v.root,
            &source,
            &[dir("Reports")],
            tree_changes(&layer, &b).unwrap(),
            &|r| start.get(r).copied(),
            &plant,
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
        let start: MetaTree = [("Reports/a.md".to_string(), (1, 1))].into();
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
            ("D/a.md", (1, 1)),
            ("D/sub/b.md", (1, 1)),
            ("D-other.md", (1, 1)),
            ("D/kept.md", (1, 1)),
            ("E/c.md", (1, 1)),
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
}
