//! The folder one run owns, and the vault files it may read. The folder is the only place the
//! script can write; it is made fresh, private to the person, and removed when the run is over
//! (and, for a run that was killed before it could, swept later). The listed vault files are
//! copied into `vault/` inside it, read-only: the script sees a copy at a relative path, never the
//! vault itself, so no vault path or sibling file is reachable and nothing it does reaches a note.

use super::Error;
use crate::fs_entry::{self, EntryKind};
use crate::process_run::SandboxPair;
use crate::vault_ops;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// The suffix of a run folder's pair folder, which sits beside it in `runs/<boot>`.
const PAIR_SUFFIX: &str = ".pair";

/// The one rule of where a run folder's pair is: beside it, named for it. The pair is made with the
/// folder, removed with it ([`Work`]'s drop, [`sweep`], the boot's sweep), and never alone while
/// its folder is there.
fn pair_dir_of(work_dir: &Path) -> PathBuf {
    let mut name = work_dir.as_os_str().to_owned();
    name.push(PAIR_SUFFIX);
    PathBuf::from(name)
}

/// One run's folder. Dropping it removes it.
#[derive(Debug)]
pub struct Work {
    pub dir: PathBuf,
    /// macOS: the two files that tell this run's processes from every other (ADR 2026-12-18-find-a-runs-leftover-processes-on-macos-by-their-sandbox),
    /// in a folder beside `dir`; the profile of every phase forbids writing there. Removed with
    /// the run, after its sweep (the sweep ends inside the run, before the folder is dropped).
    pub pair: Option<SandboxPair>,
}

impl Work {
    /// A new private folder under `runs` (which is made when missing), with `tmp/` and `vault/`
    /// inside. `runs` must be canonical (the sandbox matches real paths). `with_pair`: the pair
    /// of files of the macOS sweep, beside the folder, for a run whose sandbox carries it
    /// ([`Sandbox::uses_pair`](super::Sandbox::uses_pair)).
    pub fn create(runs: &Path, with_pair: bool) -> Result<Work, Error> {
        fs::create_dir_all(runs).map_err(Error::from)?;
        let name = uuid::Uuid::new_v4().simple().to_string();
        let dir = runs.join(&name);
        make_private(&dir)?;
        let mut work = Work { dir, pair: None };
        if with_pair {
            work.pair = Some(SandboxPair::make(&pair_dir_of(&work.dir)).map_err(Error::from)?);
        }
        for sub in ["tmp", "vault"] {
            make_private(&work.dir.join(sub))?;
        }
        Ok(work)
    }

    pub fn script(&self) -> PathBuf {
        self.dir.join("script.py")
    }

    /// Where a skill run's folder is staged (ADR
    /// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
    /// addendum 2026-12-15): its own root, so a skill folder named `vault`, `tmp` or `script.py`
    /// never collides with the run's own entries.
    pub fn staged_skill(&self) -> PathBuf {
        self.dir.join(SKILL_ROOT)
    }

    pub fn vault(&self) -> PathBuf {
        self.dir.join("vault")
    }

    pub fn tmp(&self) -> PathBuf {
        self.dir.join("tmp")
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
        if let Some(pair) = &self.pair {
            let _ = fs::remove_dir_all(&pair.dir);
        }
    }
}

/// Is `rel` a plain relative path: no leading `/`, no `..` or `.` component, no backslash or
/// NUL. Defence in depth for staged scripts (ADR
/// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit):
/// the caller read them from a skill's covered walk, and nothing writes outside the run folder.
pub(super) fn plain_staged(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains(['\\', '\0'])
        && rel
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// The name of a skill run's staged folder in the run's home (`~/skill`): one constant for the
/// staging and for the home grant a skill run refuses because the tree would shadow it.
pub const SKILL_ROOT: &str = "skill";

/// Writes a skill run's staged folder under [`Work::staged_skill`], preserving each skill-relative
/// path, every file read-only (folders stay writable to the run so its folder can be removed)
/// except, when `writable` (a vault or project skill), the files of its `references/` and
/// `assets/`, which are made when missing (the run may change them, ADR 2026-12-12 addendum,
/// decided with the maintainer) and not when a staged file has that exact name, and
/// returns the staged entry's path and what the tree held: the entry itself is executed, so Python
/// puts its folder on `sys.path` and sibling imports resolve by that rule alone, and the tree is
/// compared with that baseline after the run (`skill::skill_changes`). A path that is not plain
/// refuses the run before anything is written for that file. Staging preserves only paths that
/// hold a retained file: an empty folder of a skill (an empty `assets/templates/`) is not staged,
/// and a script that lists it sees no such folder.
pub fn write_skill(
    work: &Work,
    staged: &[(String, Vec<u8>)],
    entry: &str,
    writable: bool,
) -> Result<StagedSkill, Error> {
    if !plain_staged(entry) {
        return Err(Error::BadFile(format!(
            "staged script path is not plain: {entry}"
        )));
    }
    let root = work.staged_skill();
    make_private(&root)?;
    if writable {
        for d in crate::skills_run::WRITABLE_DATA {
            // a skill file named like a data folder (`assets`) is staged as that file, never
            // replaced by a folder made for a missing one
            if !staged.iter().any(|(rel, _)| rel == d) {
                fs::create_dir_all(root.join(d)).map_err(Error::from)?;
            }
        }
    }
    for (rel, bytes) in staged {
        if !plain_staged(rel) {
            return Err(Error::BadFile(format!(
                "staged script path is not plain: {rel}"
            )));
        }
        let to = root.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(Error::from)?;
        }
        fs::write(&to, bytes).map_err(Error::from)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = if writable && crate::skills_run::in_writable_data(rel) {
                0o644
            } else {
                0o444
            };
            fs::set_permissions(&to, fs::Permissions::from_mode(mode)).map_err(Error::from)?;
        }
    }
    // after the permissions: they move the change time the baseline records
    let baseline = super::writeback::baseline_of(&root)?;
    Ok(StagedSkill {
        entry: root.join(entry),
        baseline,
        identity: identity_of(&root).ok_or_else(|| Error::Io("the staged skill folder".into()))?,
    })
}

/// Writes a run's staged root (`Request::staged_root`, ADR 2026-12-16) into [`Work::vault`], where
/// the vault would be: every file writable by the run, each path plain (one that is not refuses the
/// run before anything is written for it).
pub fn write_root(work: &Work, files: &[(String, Vec<u8>)]) -> Result<(), Error> {
    let root = work.vault();
    for (rel, bytes) in files {
        if !plain_staged(rel) {
            return Err(Error::BadFile(format!("staged path is not plain: {rel}")));
        }
        let to = root.join(rel);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent).map_err(Error::from)?;
        }
        fs::write(&to, bytes).map_err(Error::from)?;
    }
    Ok(())
}

/// A staged skill folder as [`write_skill`] left it: the entry to execute, what the folder held,
/// and the folder's own identity (device, inode), so a folder put in its place is never walked.
#[derive(Debug)]
pub struct StagedSkill {
    pub entry: PathBuf,
    pub baseline: super::writeback::Baseline,
    pub identity: (u64, u64),
}

/// A real folder's device and inode (a link is not one).
pub(super) fn identity_of(dir: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::symlink_metadata(dir)
        .ok()
        .filter(|m| m.is_dir() && !m.file_type().is_symlink())
        .map(|m| (m.dev(), m.ino()))
}

/// Shows a run's staged skill folder at the skill's vault path `rel` inside a tree layer (the
/// clone, or the fallback's folder of copies and links): a link at `vault/<rel>` to the staged
/// folder, which lives in the run's own folder, never the vault (ADR 2026-12-12 addendum
/// 2026-12-15, point 2). Every folder on the way must be a real folder of the run's `vault/`
/// (made when missing): one that is a link leads into the real vault (the fallback links a mounted
/// folder), so nothing is placed through it and `false` says the view is not there for this run.
/// Something already at `rel` is left as it is and the view is left out: the vault view hides every
/// skill folder (`sandbox_visible`, at any depth), so nothing should be there.
pub fn link_skill_view(work: &Work, rel: &str) -> Result<bool, Error> {
    if !plain_staged(rel) {
        return Ok(false);
    }
    let mut at = work.vault();
    let parts: Vec<&str> = rel.split('/').collect();
    let (last, parents) = parts.split_last().unwrap_or((&"", &[]));
    for part in parents {
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            Ok(_) => return Ok(false),
            Err(_) => fs::create_dir(&at).map_err(Error::from)?,
        }
    }
    at.push(last);
    if fs::symlink_metadata(&at).is_ok() {
        return Ok(false);
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(work.staged_skill(), &at).map_err(Error::from)?;
    Ok(cfg!(unix))
}

/// The one folder maker of a run's and a chat's folders: a new folder (never an existing one, never
/// through a link at its own name: `create_dir` makes it or fails), owner-only.
pub(super) fn make_private(dir: &Path) -> Result<(), Error> {
    fs::create_dir(dir).map_err(Error::from)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).map_err(Error::from)?;
    }
    Ok(())
}

/// The folder the run folders of this boot are made in: `<base>/runs/<boot>`, canonical (`kind`
/// `runs`); the same for a run's overlay layers (`layers`). Made, never swept here: the folders of
/// another boot are deleted by [`sweep_old_boots`] at startup only, so a boot id that changed under
/// a live run can never remove its folder (ADR 2026-12-10, 3). `boot` is [`super::boot::id`]; where
/// it is unknown the folder is `unknown` and only the age sweep ([`sweep`]) clears it.
/// `<app data>/python`, made and canonical: the one base every run, layer and chat-temp folder is
/// under.
pub(super) fn python_base(data_dir: &Path) -> Result<PathBuf, Error> {
    let base = data_dir.join("python");
    fs::create_dir_all(&base).map_err(Error::from)?;
    base.canonicalize().map_err(Error::from)
}

pub fn boot_dir(base: &Path, kind: &str, boot: Option<&str>) -> Result<PathBuf, Error> {
    let dir = base.join(kind).join(boot_name(boot));
    fs::create_dir_all(&dir).map_err(Error::from)?;
    dir.canonicalize().map_err(Error::from)
}

fn boot_name(boot: Option<&str>) -> String {
    boot.unwrap_or("unknown")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// At startup: every folder of `<base>/runs` and `<base>/layers` that is not this boot's (an earlier
/// boot's, or the layout before this one) is deleted, so a crash or a restart never leaves a
/// script's files, or the vault data of an overlay's upper layer, behind.
pub fn sweep_old_boots(base: &Path, boot: Option<&str>) {
    for kind in ["runs", "layers"] {
        sweep_kind(base, kind, boot);
    }
}

/// Every entry of `<base>/<kind>` but the one named for `keep` ([`boot_dir`]'s name) is deleted
/// ([`remove_tree`]): the one sweep of a kind's earlier folders, for the boot's (`runs`, `layers`)
/// and an app start's (a chat's temp folders, `chat_tmp`).
pub(super) fn sweep_kind(base: &Path, kind: &str, keep: Option<&str>) {
    let keep = boot_name(keep);
    let Ok(entries) = fs::read_dir(base.join(kind)) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_name().to_string_lossy() != keep {
            remove_tree(&e.path());
        }
    }
}

/// Deletes `path` and everything under it, never through a link: a link is removed, never what it
/// leads to (`remove_dir_all` does not follow one, and `path` itself is not followed either). A
/// folder a script made unreadable (`chmod 000`) is opened up for its owner first, by its own name
/// with no link followed, so a script cannot keep its files past the folder's life. Errors are not
/// interesting: what is left is swept at the next start.
pub(super) fn remove_tree(path: &Path) {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return;
    };
    if !meta.is_dir() {
        let _ = fs::remove_file(path);
        return;
    }
    if fs::remove_dir_all(path).is_ok() {
        return;
    }
    open_up(path, 0);
    let _ = fs::remove_dir_all(path);
}

/// The deepest a folder is opened up for [`remove_tree`]: a deeper tree is left to the next sweep.
const OPEN_UP_DEPTH: usize = 64;

/// Gives the owner `rwx` on `dir` and on every folder below it, by name with no link followed
/// (`fchmodat` with `AT_SYMLINK_NOFOLLOW`: a link swapped in is refused, never followed).
/// Removes everything inside `dir` and keeps `dir`: a folder a script locked is opened by name
/// first ([`open_up`]), nothing is followed ([`remove_tree`]).
///
/// `true` only when the folder was read and found empty afterwards: any entry that could not be
/// listed or removed (a failed removal is silent in [`remove_tree`]) makes it `false`.
pub(super) fn clear_contents(dir: &Path) -> bool {
    open_up(dir, 0);
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        // a folder that is not there holds nothing
        Err(e) => return e.kind() == std::io::ErrorKind::NotFound,
    };
    let mut listed = true;
    for e in entries {
        match e {
            Ok(e) => remove_tree(&e.path()),
            Err(_) => listed = false,
        }
    }
    listed && fs::read_dir(dir).is_ok_and(|mut left| left.next().is_none())
}

fn open_up(dir: &Path, depth: usize) {
    if depth > OPEN_UP_DEPTH || !owner_rwx(dir) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            open_up(&e.path(), depth + 1);
        }
    }
}

#[cfg(unix)]
fn owner_rwx(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: a NUL-terminated path we own; the call reads it and changes one mode.
    unsafe { libc::fchmodat(libc::AT_FDCWD, c.as_ptr(), 0o700, libc::AT_SYMLINK_NOFOLLOW) == 0 }
}

#[cfg(not(unix))]
fn owner_rwx(_: &Path) -> bool {
    false
}

/// Removes the entries of `runs` that `only` names and that are older than `max_age`: what a run that was killed
/// before its `Drop` left behind. Errors are not interesting; the next sweep tries again.
pub fn sweep(runs: &Path, max_age: Duration, only: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // a pair goes with its run folder and never before it: its own age says nothing (it is
        // made once), and a run longer than the age must not lose it under its sweep
        if let Some(run) = name.strip_suffix(PAIR_SUFFIX) {
            if runs.join(run).exists() {
                continue;
            }
        }
        if !only(&name) {
            continue;
        }
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| SystemTime::now().duration_since(t).ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = fs::remove_dir_all(entry.path());
            let _ = fs::remove_dir_all(pair_dir_of(&entry.path()));
        }
    }
}

/// A copy-on-write layer's own folders (`upper`, `work` of each overlay), kept outside the run's
/// folder so the script cannot reach them; removed when dropped.
#[derive(Debug)]
pub struct LayerDir {
    pub dir: PathBuf,
}

impl LayerDir {
    pub fn create(base: &Path, id: &std::ffi::OsStr) -> Result<LayerDir, Error> {
        fs::create_dir_all(base).map_err(Error::from)?;
        let dir = base.join(id);
        make_private(&dir)?;
        Ok(LayerDir { dir })
    }

    /// The `upper` and `work` folders of overlay number `n`.
    pub fn pair(&self, n: usize) -> Result<(PathBuf, PathBuf), Error> {
        let at = self.dir.join(n.to_string());
        make_private(&at)?;
        let (upper, work) = (at.join("upper"), at.join("work"));
        make_private(&upper)?;
        make_private(&work)?;
        Ok((upper, work))
    }
}

impl Drop for LayerDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Empties `dir` and keeps it (a clone that could not be made leaves a part behind).
pub fn empty_dir(dir: &Path) -> Result<(), Error> {
    for e in fs::read_dir(dir).map_err(Error::from)?.flatten() {
        let p = e.path();
        if e.file_type().is_ok_and(|t| t.is_dir()) {
            fs::remove_dir_all(&p).map_err(Error::from)?;
        } else {
            fs::remove_file(&p).map_err(Error::from)?;
        }
    }
    Ok(())
}

impl Staging<'_> {
    fn take(&mut self) -> Result<(), Error> {
        self.left = self.left.checked_sub(1).ok_or_else(|| {
            Error::BadFile(
                "the vault has too many entries (or links that repeat folders) to copy".into(),
            )
        })?;
        Ok(())
    }
}

/// What staging does: copy, or clone, and note what each source looked like.
struct Staging<'a> {
    /// How many more entries (files and folders) may be made: links that lead to the same folders by
    /// many routes cannot make a staging walk without end, before any timeout can start.
    left: usize,
    /// Where it goes and what each source was; `None`: a plain copy that records nothing.
    log: Option<CloneLog>,
    /// The skills a link reaches, left out by their real path like `.agents/skills` is.
    linked: &'a super::skill::LinkedSkills,
}

/// What staging a tree into `dest` saw of the vault: each source's size and time when it was taken,
/// the state the copy-back compares the vault with to find a conflict.
struct CloneLog {
    /// Clone (blocks shared), else copy.
    cow: bool,
    dest: PathBuf,
    start: super::writeback::MetaTree,
    /// What each file of `dest` is as it is left (clones only): the layer's baseline, taken as the
    /// files are made, so the tree is walked once to clone and once to compare.
    baseline: super::writeback::Baseline,
}

/// The one rule for what a script is shown of the vault, for explicit inputs, the mask over a folder
/// and the clone alike: the vault's own rule for what is not a file of it (hidden folders, the
/// ignored list, `node_modules`: `code_files::rel_is_visible`), no secret name on any component, and
/// never a protected folder at any depth (`.agents/skills` and `.claude` among them, a project's
/// too, which the sidebar shows when "show agent folders" is on: that is a display choice, not a
/// license to read).
pub fn sandbox_visible(rel: &Path) -> bool {
    crate::code_files::rel_is_visible(rel)
        && !rel
            .components()
            .any(|c| crate::code_files::is_secret_name(&c.as_os_str().to_string_lossy()))
        && crate::vault_ops::rel_allowed_nested(
            &rel.to_string_lossy(),
            &super::grants::VAULT_PROTECTED,
        )
}

fn shared(rel: &Path) -> bool {
    sandbox_visible(rel)
}

fn copy_file(src: &Path, dst: &Path, budget: &mut Staging, writable: bool) -> Result<(), Error> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(Error::from)?;
    }
    // a path named twice (read-only, then writable) replaces the first copy
    if dst.symlink_metadata().is_ok() {
        fs::remove_file(dst).map_err(Error::from)?;
    }
    if let Some(log) = &mut budget.log {
        let seen = super::writeback::meta_of(src).map_err(Error::from)?;
        if log.cow {
            clone_file(src, dst).map_err(Error::from)?;
        } else {
            fs::copy(src, dst).map_err(Error::from)?;
        }
        // keys are the paths as the walks that compare them write them (`writeback::walk`): a
        // backslash is a character of a Unix file name, never a separator
        if let Ok(rel) = dst.strip_prefix(&log.dest) {
            log.start.insert(rel.to_string_lossy().into_owned(), seen);
        }
    } else {
        fs::copy(src, dst).map_err(Error::from)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if writable { 0o644 } else { 0o444 };
        fs::set_permissions(dst, fs::Permissions::from_mode(mode)).map_err(Error::from)?;
    }
    // after the permissions: they move the change time the baseline records
    if let Some(log) = &mut budget.log {
        if log.cow {
            if let (Ok(rel), Ok(m)) = (dst.strip_prefix(&log.dest), fs::symlink_metadata(dst)) {
                if let Some(meta) = super::writeback::layer_meta_of(&m) {
                    log.baseline
                        .files
                        .insert(rel.to_string_lossy().into_owned(), meta);
                }
            }
        }
    }
    Ok(())
}

/// A folder's files, recursively, as `fs_entry` resolves them (a link that stays inside the vault
/// is followed and copied, one that leaves it, dangles or cycles is skipped); what the vault hides
/// or keeps secret is left out (not an error: a folder is a request for what it plainly holds).
/// `real` is the folder's canonical path, `root` the vault's. `chain` holds the folders above this
/// one in the walk: a link back to one of them is a cycle and is not entered, while a folder
/// reached by two names (a real one and a link to it) is copied under each, so a link never takes
/// the real folder's place.
fn copy_dir(
    real: &Path,
    dst: &Path,
    root: &Path,
    budget: &mut Staging,
    chain: &mut Vec<PathBuf>,
    writable: bool,
) -> Result<(), Error> {
    if chain.iter().any(|c| c == real) {
        return Ok(());
    }
    chain.push(real.to_path_buf());
    let walked = copy_entries(real, dst, root, budget, chain, writable);
    chain.pop();
    walked
}

fn copy_entries(
    real: &Path,
    dst: &Path,
    root: &Path,
    budget: &mut Staging,
    chain: &mut Vec<PathBuf>,
    writable: bool,
) -> Result<(), Error> {
    // an empty folder is a folder of the vault too
    fs::create_dir_all(dst).map_err(Error::from)?;
    let mut entries: Vec<_> = fs::read_dir(real).map_err(Error::from)?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let Some(found) = fs_entry::resolve_entry(&entry.path(), kind, real, Some(root)) else {
            continue;
        };
        // the one rule judges both names of the entry: where it is listed and where it really is
        // (a link into a secret-named or protected folder is not a way around them)
        let seen = |rel: &Path| shared(rel) && !budget.linked.hides(&rel.to_string_lossy());
        let visible = found.real.strip_prefix(root).is_ok_and(seen)
            && real
                .join(entry.file_name())
                .strip_prefix(root)
                .is_ok_and(seen);
        if !visible {
            continue;
        }
        budget.take()?;
        let to = dst.join(entry.file_name());
        match found.kind {
            EntryKind::Dir => copy_dir(&found.real, &to, root, budget, chain, writable)?,
            EntryKind::File => copy_file(&found.real, &to, budget, writable)?,
        }
    }
    Ok(())
}

/// One vault path a run may write (ADR 2026-12-10): vault-relative, without a trailing slash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteGrant {
    pub rel: String,
    /// A folder (or a folder to create); else one file.
    pub dir: bool,
    /// Paths inside a folder the user made read-only though the folder is writable: never covered.
    pub except: Vec<String>,
}

impl WriteGrant {
    pub fn new(rel: impl Into<String>, dir: bool) -> WriteGrant {
        WriteGrant {
            rel: rel.into(),
            dir,
            except: Vec::new(),
        }
    }

    /// Does this grant cover the vault-relative file `rel`?
    pub fn covers(&self, rel: &str) -> bool {
        let inside = if self.dir && self.rel.is_empty() {
            // the whole vault (ADR 2026-12-11)
            !rel.is_empty()
        } else if self.dir {
            rel.strip_prefix(&self.rel)
                .is_some_and(|rest| rest.starts_with('/'))
        } else {
            rel == self.rel
        };
        inside
            && !self.except.iter().any(|e| {
                rel == e
                    || rel
                        .strip_prefix(e.as_str())
                        .is_some_and(|r| r.starts_with('/'))
            })
    }
}

/// Stages the vault paths a run may write, writable, at their relative paths in `dest`: what is
/// there is copied (the visibility rules of [`stage`] apply: hidden and secret files are left
/// out), a folder that does not exist yet is made empty, and the folder a new file goes in is made.
/// `root` is the canonical vault.
pub fn stage_writable(
    root: &Path,
    dest: &Path,
    grants: &[WriteGrant],
    linked: &super::skill::LinkedSkills,
) -> Result<super::writeback::MetaTree, Error> {
    let paths: Vec<(String, bool)> = grants.iter().map(|g| (g.rel.clone(), g.dir)).collect();
    stage_paths(root, dest, &paths, false, linked).map(|(start, _)| start)
}

/// The vault paths (`rel`, a folder?; `""` the whole vault) copied, or cloned (`cow`), into `dest`
/// with the visibility rules of [`shared`]: a folder that does not exist yet is made empty, the
/// folder a new file goes in is made. Returns what each source looked like when it was taken.
fn stage_paths(
    root: &Path,
    dest: &Path,
    paths: &[(String, bool)],
    cow: bool,
    linked: &super::skill::LinkedSkills,
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    stage_paths_within(root, dest, paths, cow, MOUNT_ENTRIES, linked)
}

/// [`stage_paths`] with at most `entries` files and folders made: more is an error, and the run
/// goes on the fallback with that cause.
fn stage_paths_within(
    root: &Path,
    dest: &Path,
    paths: &[(String, bool)],
    cow: bool,
    entries: usize,
    linked: &super::skill::LinkedSkills,
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    let mut budget = Staging {
        linked,
        left: entries,
        log: Some(CloneLog {
            cow,
            dest: dest.to_path_buf(),
            start: Default::default(),
            baseline: Default::default(),
        }),
    };
    for (rel, dir) in paths {
        let (abs, to) = if rel.is_empty() {
            (root.to_path_buf(), dest.to_path_buf())
        } else {
            let c =
                vault_ops::confine(root, rel).map_err(|e| Error::BadFile(format!("{rel}: {e}")))?;
            // a path the walk would leave out is never staged by name either
            if budget.linked.hides(&c.rel) {
                return Err(Error::BadFile(format!(
                    "{rel}: hidden, ignored and secret files are not shared with scripts"
                )));
            }
            let to = dest.join(&c.rel);
            (c.abs, to)
        };
        match fs::metadata(&abs) {
            Ok(m) if m.is_dir() => {
                fs::create_dir_all(&to).map_err(Error::from)?;
                copy_dir(&abs, &to, root, &mut budget, &mut Vec::new(), true)?;
            }
            Ok(m) if m.is_file() => copy_file(&abs, &to, &mut budget, true)?,
            _ if *dir => fs::create_dir_all(&to).map_err(Error::from)?,
            _ => {
                if let Some(parent) = to.parent() {
                    fs::create_dir_all(parent).map_err(Error::from)?;
                }
            }
        }
    }
    Ok(budget
        .log
        .map(|l| (l.start, l.baseline))
        .unwrap_or_default())
}

/// `clonefile(2)`: a copy that shares its blocks with the source until either is written. Only
/// APFS has it (an error elsewhere, and across volumes, which the caller takes as "no layer here").
#[cfg(target_os = "macos")]
fn clone_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let cstr = |p: &Path| {
        std::ffi::CString::new(p.as_os_str().as_bytes())
            .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))
    };
    let (s, d) = (cstr(src)?, cstr(dst)?);
    // SAFETY: both are valid NUL-terminated paths for the call's duration.
    if unsafe { libc::clonefile(s.as_ptr(), d.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn clone_file(_: &Path, _: &Path) -> std::io::Result<()> {
    Err(std::io::Error::from(std::io::ErrorKind::Unsupported))
}

/// Can files of `dir`'s volume be cloned into it? (A test's way to skip where the layer is not there.)
pub fn clone_works(dir: &Path) -> bool {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = format!(
        "{}-{}",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    let (a, b) = (
        dir.join(format!(".probe-a-{id}")),
        dir.join(format!(".probe-b-{id}")),
    );
    let ok = fs::write(&a, "x").is_ok() && clone_file(&a, &b).is_ok();
    let _ = fs::remove_file(&a);
    let _ = fs::remove_file(&b);
    ok
}

/// The vault paths of a run as the clone layer holds them (ADR 2026-12-10, 3b): every path it
/// reads or may write, cloned writable into `dest` with no file or size limit, what the vault hides
/// left out. `paths` are (vault-relative, a folder?), `""` the whole vault. Returns what each source
/// looked like, or an error where the machine cannot clone (the caller then uses the mounts).
pub fn clone_layer(
    root: &Path,
    dest: &Path,
    paths: &[(String, bool)],
    linked: &super::skill::LinkedSkills,
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    stage_paths(root, dest, paths, true, linked)
}

/// The whole vault as one mount, without walking it for what it hides: for the clone layer, which
/// leaves hidden entries out as it copies and needs no list of them.
pub fn whole_vault_mount(root: &Path) -> Mount {
    Mount {
        rel: String::new(),
        real: root.to_path_buf(),
        file: false,
        hidden: Vec::new(),
    }
}

/// Can this machine clone files of the vault `root` into `base` (the folder the runs are made
/// in)? Same volume, and `base`'s file system clones. Nothing is written in the vault.
pub fn clone_probe(root: &Path, base: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let dev = |p: &Path| fs::metadata(p).map(|m| m.dev());
    match (dev(root), dev(base)) {
        (Ok(a), Ok(b)) if a == b => {}
        (Ok(_), Ok(_)) => return Err("the vault is on another volume than Writer's data".into()),
        _ => return Err("the vault or Writer's data folder cannot be read".into()),
    }
    if clone_works(base) {
        Ok(())
    } else {
        Err("this file system cannot clone files (not APFS)".into())
    }
}

/// Would an overlay of the vault `root` mount here? One trial with folders made in `base`, which
/// are removed after.
pub fn overlay_probe(
    sandbox: &dyn super::policy::Sandbox,
    root: &Path,
    base: &Path,
) -> Result<(), String> {
    let dir = base.join(format!("probe-{}", uuid::Uuid::new_v4().simple()));
    let made = (|| -> Result<super::policy::Overlay, Error> {
        make_private(&dir)?;
        let paths = ["upper", "work", "dest"].map(|n| dir.join(n));
        for p in &paths {
            make_private(p)?;
        }
        let [upper, work, dest] = paths;
        Ok(super::policy::Overlay {
            lower: root.to_path_buf(),
            upper,
            work,
            dest,
            hidden: Vec::new(),
            shown: Vec::new(),
        })
    })();
    // folders that could not be made are the cause, not a refused mount
    let result = match &made {
        Err(e) => Err(format!("the probe's folders could not be made: {e}")),
        Ok(o) if sandbox.overlay_usable(o) => Ok(()),
        Ok(_) => Err("an overlay would not mount over this vault".into()),
    };
    let _ = fs::remove_dir_all(&dir);
    result
}

/// One vault path a run reads (ADR 2026-12-10, 3b): not a copy, the real path mounted read-only at
/// `vault/<rel>` of the run's folder. `rel` is empty for the whole vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mount {
    pub rel: String,
    /// The real path, canonical.
    pub real: PathBuf,
    /// One file, not a folder.
    pub file: bool,
    /// What inside it the script must not see (hidden entries, secret names, protected folders):
    /// the sandbox hides each with the mechanism that hides a granted home folder's credential files.
    pub hidden: Vec<super::grants::Hidden>,
}

/// How many entries the look for hidden things inside a read mount may visit: past it the mount is
/// refused (a hidden entry could be where it did not look).
const MOUNT_ENTRIES: usize = 2_000_000;

/// The mounts of `inputs` (vault-relative files or folders, `/` or `.` for the whole vault) of the
/// vault `root` (canonical). A listed path that is missing, outside the vault, protected, hidden or
/// secret-named is an error that names it; what a folder holds that the vault hides is listed in
/// `hidden`, not an error. No file or size limit.
pub fn mounts(root: &Path, inputs: &[String]) -> Result<Vec<Mount>, Error> {
    mounts_in(
        root,
        inputs,
        &super::skill::LinkedSkills::of(root)
            .map_err(|e| Error::BadFile(super::skill::run_refused(&e)))?,
    )
}

/// [`mounts`] with the skills a link reaches already looked for (once per run): protected by their
/// real path too.
pub fn mounts_in(
    root: &Path,
    inputs: &[String],
    linked: &super::skill::LinkedSkills,
) -> Result<Vec<Mount>, Error> {
    let mut out: Vec<Mount> = Vec::new();
    for input in inputs {
        let refuse = |why: &str| Error::BadFile(format!("{input}: {why}"));
        let whole = matches!(input.trim(), "/" | "." | "./");
        let (rel, real) = if whole {
            (String::new(), root.to_path_buf())
        } else {
            let c = vault_ops::confine(root, input).map_err(|e| refuse(&e.to_string()))?;
            if !shared(Path::new(&c.rel)) || linked.hides(&c.rel) {
                return Err(refuse(
                    "hidden, ignored and secret files are not shared with scripts",
                ));
            }
            (c.rel, c.abs)
        };
        let meta = fs::metadata(&real).map_err(|_| refuse("no such file"))?;
        let file = meta.is_file();
        if !file && !meta.is_dir() {
            return Err(refuse("not a file or folder"));
        }
        if out.iter().any(|m| m.rel == rel) {
            continue;
        }
        let hidden = if file {
            Vec::new()
        } else {
            hidden_in_vault(root, &real, linked).map_err(|why| refuse(&why))?
        };
        out.push(Mount {
            rel,
            real,
            file,
            hidden,
        });
    }
    Ok(out)
}

/// What the vault hides inside the folder `dir` (a path of the vault `root`): hidden and ignored
/// entries, secret names, `.git`, `.obsidian`, `.writer`, `.agents/skills`, `.claude` (all dot
/// entries), and the skills a link reaches by their real path (`linked`), found by walking the
/// visible part without following links.
fn hidden_in_vault(
    root: &Path,
    dir: &Path,
    linked: &super::skill::LinkedSkills,
) -> Result<Vec<super::grants::Hidden>, String> {
    let mut out = Vec::new();
    let mut seen = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(at) = stack.pop() {
        let entries = fs::read_dir(&at)
            .map_err(|_| "too large or unreadable to check for hidden files".to_string())?;
        for e in entries {
            let e = e.map_err(|_| "unreadable".to_string())?;
            seen += 1;
            if seen > MOUNT_ENTRIES {
                return Err("too large to check for hidden files: name a narrower folder".into());
            }
            let path = e.path();
            let kind = e.file_type().map_err(|_| "unreadable".to_string())?;
            let rel = path.strip_prefix(root).unwrap_or(&path);
            if !sandbox_visible(rel) || linked.hides(&rel.to_string_lossy()) {
                out.push(super::grants::Hidden {
                    dir: kind.is_dir(),
                    path,
                    token: false,
                });
            } else if kind.is_dir() {
                stack.push(path);
            }
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// What an approval of the files a run reads is tied to: the paths (and whether each is a file),
/// never their bytes, so a file edited after the approval is read as it is at run time.
pub fn mounts_digest(mounts: &[Mount]) -> String {
    use sha2::{Digest, Sha256};
    let mut keys: Vec<String> = mounts
        .iter()
        .map(|m| format!("{}:{}", if m.file { "f" } else { "d" }, m.rel))
        .collect();
    keys.sort();
    let mut h = Sha256::new();
    for k in keys {
        h.update(format!("{}:{k};", k.len()).as_bytes());
    }
    crate::hash::hex(&h.finalize())
}

/// The digest of what a run would read from `inputs`, without running it: the one rule of
/// [`mounts`] and [`mounts_digest`]. A listed path that cannot be mounted is the error a run gives.
pub fn inputs_digest(root: &Path, inputs: &[String]) -> Result<String, Error> {
    Ok(mounts_digest(&mounts(root, inputs)?))
}

/// Lays the read mounts out under `vault_dir` (the run's `vault/`): each visible entry of a mount is
/// a link to its real path, so the script finds the same layout and the sandbox only has to allow
/// reading the real path. Paths the run may write (`writes`: staged copies, already in `vault_dir`)
/// are never linked over: a folder above one is made real and filled entry by entry, the path itself
/// is left to its copy. On a sandbox that cannot mount a single file (`copy_files`) a file is copied
/// read-only instead.
pub fn link_mounts(
    vault_dir: &Path,
    mounts: &[Mount],
    writes: &[WriteGrant],
    copy_files: bool,
) -> Result<(), Error> {
    // a file that a folder mount above it, or a staged copy, already provides is not placed again:
    // a copy made through a folder's link would unlink the real vault file, and one made over a
    // staged copy would replace the writable file with a read-only one
    let provided = |m: &Mount| {
        let under = |parent: &str| {
            parent.is_empty()
                || m.rel
                    .strip_prefix(parent)
                    .is_some_and(|r| r.starts_with('/'))
        };
        mounts
            .iter()
            .any(|o| !o.file && o.rel != m.rel && under(&o.rel))
            || writes
                .iter()
                .any(|w| w.rel == m.rel || (w.dir && under(&w.rel)))
    };
    for m in mounts.iter().filter(|m| !(m.file && provided(m))) {
        if m.file && copy_files {
            copy_file(
                &m.real,
                &vault_dir.join(&m.rel),
                &mut Staging {
                    left: MOUNT_ENTRIES,
                    log: None,
                    linked: &super::skill::LinkedSkills::none(),
                },
                false,
            )?;
        } else {
            place(&m.real, &vault_dir.join(&m.rel), &m.rel, m, writes)?;
        }
    }
    Ok(())
}

fn place(
    src: &Path,
    dest: &Path,
    rel: &str,
    m: &Mount,
    writes: &[WriteGrant],
) -> Result<(), Error> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(Error::from)?;
    }
    let exact = writes.iter().any(|w| w.rel == rel);
    let above = writes.iter().any(|w| {
        w.rel
            .strip_prefix(rel)
            .is_some_and(|r| rel.is_empty() || r.starts_with('/'))
    });
    if exact {
        // its staged copy is already there
        return Ok(());
    }
    if m.hidden.iter().any(|h| h.path == src) {
        return Ok(());
    }
    if (above || rel.is_empty()) && src.is_dir() {
        fs::create_dir_all(dest).map_err(Error::from)?;
        for e in fs::read_dir(src).map_err(Error::from)?.flatten() {
            let name = e.file_name();
            let child = if rel.is_empty() {
                name.to_string_lossy().into_owned()
            } else {
                format!("{rel}/{}", name.to_string_lossy())
            };
            place(&e.path(), &dest.join(&name), &child, m, writes)?;
        }
        return Ok(());
    }
    if dest.symlink_metadata().is_ok() {
        return Ok(());
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(src, dest).map_err(Error::from)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::skill::*;
    use super::*;

    /// A probe whose folders cannot be made names that, not a refused mount.
    #[test]
    fn an_overlay_probe_that_cannot_make_its_folders_says_so() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("not-a-folder");
        fs::write(&base, "x").unwrap();
        let err =
            overlay_probe(&super::super::testkit::Passthrough, dir.path(), &base).unwrap_err();
        assert!(err.contains("could not be made"), "{err}");
        assert!(!err.contains("would not mount"), "{err}");
    }

    fn vault() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("data/sub")).unwrap();
        fs::create_dir_all(root.join(".obsidian")).unwrap();
        fs::write(root.join("data/a.csv"), "x,y\n1,2\n").unwrap();
        fs::write(root.join("data/sub/b.txt"), "b").unwrap();
        fs::write(root.join("data/.hidden"), "h").unwrap();
        fs::write(root.join("data/.env"), "SECRET=1").unwrap();
        fs::write(root.join("note.md"), "# n").unwrap();
        fs::write(root.join(".obsidian/app.json"), "{}").unwrap();
        (dir, root)
    }

    #[test]
    fn the_digest_of_inputs_follows_their_paths_and_never_their_bytes() {
        let (_v, root) = vault();
        let one = |files: &[&str]| {
            let files: Vec<String> = files.iter().map(|f| f.to_string()).collect();
            inputs_digest(&root, &files).unwrap()
        };
        let a = one(&["note.md", "data"]);
        assert_eq!(a, one(&["data", "note.md"]));
        assert_ne!(a, one(&["note.md"]));
        // a file edited after the approval is read as it is at run time
        fs::write(root.join("note.md"), "# changed").unwrap();
        assert_eq!(a, one(&["note.md", "data"]));
        assert!(inputs_digest(&root, &["../x".into()]).is_err());
    }

    #[test]
    fn a_folder_is_mounted_not_copied_with_what_the_vault_hides_listed_and_no_limit() {
        let (_v, root) = vault();
        fs::create_dir_all(root.join("big/.git")).unwrap();
        fs::write(root.join("big/.git/config"), "x").unwrap();
        fs::write(root.join("big/.env"), "SECRET=1").unwrap();
        fs::write(root.join("big/credentials.md"), "x").unwrap();
        for i in 0..700 {
            fs::write(root.join(format!("big/f{i}.md")), "x").unwrap();
        }
        let m = mounts(&root, &["big".into(), "note.md".into(), "/".into()]).unwrap();
        assert_eq!(m.len(), 3);
        let big = &m[0];
        assert!(!big.file && big.real == root.join("big"));
        let hidden: Vec<String> = big.hidden.iter().map(|h| h.name()).collect();
        assert_eq!(hidden, [".env", ".git", "credentials.md"]);
        assert!(m[1].file && m[1].hidden.is_empty());
        // the whole vault: its hidden top-level entries are listed too
        assert!(m[2].rel.is_empty() && m[2].real == root);
        assert!(m[2].hidden.iter().any(|h| h.name() == ".obsidian"));
        // laid out as links under vault/, hidden entries left out
        let dest = tempfile::tempdir().unwrap();
        link_mounts(dest.path(), &m, &[], false).unwrap();
        #[cfg(unix)]
        {
            assert!(dest.path().join("big").is_symlink() || dest.path().join("big").is_dir());
            assert!(dest.path().join("big/f699.md").exists());
            assert!(!dest.path().join(".obsidian").exists());
            assert!(dest.path().join("note.md").exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_staged_copy_is_never_linked_over_and_a_folder_above_it_is_filled_entry_by_entry() {
        let (_v, root) = vault();
        let dest = tempfile::tempdir().unwrap();
        let writes = [WriteGrant::new("data/sub", true)];
        stage_writable(
            &root,
            dest.path(),
            &writes,
            &LinkedSkills::of(&root).unwrap(),
        )
        .unwrap();
        let m = mounts(&root, &["/".into()]).unwrap();
        link_mounts(dest.path(), &m, &writes, false).unwrap();
        // data is a real folder with the copy inside, its other entries are links
        assert!(dest.path().join("data").is_dir() && !dest.path().join("data").is_symlink());
        assert!(!dest.path().join("data/sub").is_symlink());
        assert!(dest.path().join("data/a.csv").is_symlink());
        // writing the copy does not reach the vault
        fs::write(dest.path().join("data/sub/b.txt"), "changed").unwrap();
        assert_eq!(
            fs::read_to_string(root.join("data/sub/b.txt")).unwrap(),
            "b"
        );
    }

    #[test]
    fn a_file_outside_the_vault_or_protected_or_secret_is_refused_by_name() {
        let (_v, root) = vault();
        for bad in [
            "../outside.txt",
            "/etc/passwd",
            ".obsidian/app.json",
            "data/.env",
            "data/.hidden",
            "missing.md",
        ] {
            let e = mounts(&root, &[bad.into()]).unwrap_err();
            assert!(matches!(e, Error::BadFile(_)), "{bad}: {e}");
            assert!(e.to_string().contains(bad), "{bad}: {e}");
        }
    }

    /// ADR 2026-12-12-... (addendum 2026-12-15): staged paths keep their skill-relative shape
    /// under the run's own root, every file is read-only, a skill folder named like the run's own
    /// entries does not collide with them, and a path that is not plain is refused.
    #[test]
    fn a_staged_skill_keeps_its_layout_under_its_own_root_and_unplain_paths_are_refused() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let work = Work::create(&runs, false).unwrap();
        let staged = vec![
            ("SKILL.md".to_string(), b"---".to_vec()),
            ("scripts/run.py".to_string(), b"import helper".to_vec()),
            ("scripts/sub/helper.py".to_string(), b"X = 1".to_vec()),
            ("references/table.md".to_string(), b"| a |".to_vec()),
            ("vault/x.md".to_string(), b"not the run's vault".to_vec()),
            ("tmp/y.md".to_string(), b"not the run's tmp".to_vec()),
        ];
        let skill = write_skill(&work, &staged, "scripts/run.py", false).unwrap();
        let (entry, baseline) = (skill.entry.clone(), &skill.baseline);
        assert_eq!(entry, work.staged_skill().join("scripts/run.py"));
        assert_eq!(fs::read(&entry).unwrap(), b"import helper");
        assert_eq!(
            fs::read(work.staged_skill().join("references/table.md")).unwrap(),
            b"| a |"
        );
        assert_eq!(baseline.files.len(), staged.len());
        // the run's own `vault/` and `tmp/` are untouched by the skill's folders of those names
        assert!(fs::read_dir(work.vault()).unwrap().next().is_none());
        assert!(fs::read_dir(work.tmp()).unwrap().next().is_none());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&entry).unwrap().permissions().mode();
            assert_eq!(mode & 0o222, 0, "read-only");
        }
        let layers = runs.join("layers");
        let (_held, taken) = take_skill(&work, &skill, &layers).unwrap();
        assert_eq!(skill_changes(&taken, &skill, None), SkillChanges::default());
        for bad in [
            "../evil.py",
            "/abs.py",
            "a\\\\b.py",
            "./x.py",
            "a//b.py",
            "",
        ] {
            let work = Work::create(&runs, false).unwrap();
            let e = write_skill(
                &work,
                &[(bad.to_string(), b"x".to_vec())],
                "scripts/run.py",
                false,
            )
            .unwrap_err();
            assert!(matches!(e, Error::BadFile(_)), "{bad}: {e}");
        }
        let work = Work::create(&runs, false).unwrap();
        assert!(write_skill(&work, &staged, "../run.py", false).is_err());
    }

    /// A regular skill file named like a writable data folder (`assets`) is staged as that file:
    /// the folder made for a missing data folder is not made over it, so the run is not refused.
    #[test]
    fn a_skill_file_named_like_a_data_folder_is_staged_not_replaced_by_its_folder() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let staged = vec![
            ("SKILL.md".to_string(), b"---".to_vec()),
            ("scripts/run.py".to_string(), b"x".to_vec()),
            ("assets".to_string(), b"a data file".to_vec()),
        ];
        for writable in [false, true] {
            let work = Work::create(&runs, false).unwrap();
            let skill = write_skill(&work, &staged, "scripts/run.py", writable).unwrap();
            let at = work.staged_skill().join("assets");
            assert!(at.is_file(), "writable={writable}");
            assert_eq!(fs::read(&at).unwrap(), b"a data file");
            assert!(skill.entry.is_file());
        }
    }

    /// A write to the staged folder is found after the run, whatever the file's mode was; for a
    /// skill with a vault path, changes of `references/` and `assets/` are to apply (vault paths)
    /// unless a rule refuses them, the rest is read-only.
    #[cfg(unix)]
    #[test]
    fn a_change_to_the_staged_skill_is_found_and_split_by_the_writable_rule() {
        use super::super::writeback::Kind;
        use std::os::unix::fs::PermissionsExt;
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let staged = vec![
            ("SKILL.md".to_string(), b"---".to_vec()),
            ("scripts/run.py".to_string(), b"x".to_vec()),
            ("references/t.md".to_string(), b"a".to_vec()),
            ("assets/old.png".to_string(), b"o".to_vec()),
        ];
        let write = |writable: bool| {
            let work = Work::create(&runs, false).unwrap();
            let skill = write_skill(&work, &staged, "scripts/run.py", writable).unwrap();
            let r = work.staged_skill();
            let mode = |p: &str| fs::metadata(r.join(p)).unwrap().permissions().mode() & 0o222;
            assert_eq!(mode("references/t.md") != 0, writable);
            assert_eq!(mode("scripts/run.py"), 0, "code is read-only");
            fs::set_permissions(r.join("references/t.md"), fs::Permissions::from_mode(0o644))
                .unwrap();
            fs::write(r.join("references/t.md"), "ab").unwrap();
            fs::write(r.join("references/new.md"), "n").unwrap();
            fs::remove_file(r.join("assets/old.png")).unwrap();
            fs::write(r.join("assets/plant.py"), "x").unwrap();
            fs::write(r.join("references/.hidden"), "x").unwrap();
            fs::write(r.join("references/big.md"), vec![b'x'; 300 * 1024]).unwrap();
            std::os::unix::fs::symlink("/etc/hosts", r.join("references/l.md")).unwrap();
            fs::set_permissions(r.join("scripts/run.py"), fs::Permissions::from_mode(0o644))
                .unwrap();
            fs::write(r.join("scripts/run.py"), "changed").unwrap();
            fs::write(r.join("root.md"), "x").unwrap();
            let (held, taken) = take_skill(&work, &skill, &runs.join("layers")).unwrap();
            let got = skill_changes(&taken, &skill, writable.then_some(".agents/skills/s"));
            drop(held);
            got
        };
        let ro = write(false);
        assert!(ro.apply.is_empty() && ro.refused.is_empty());
        assert!(ro.read_only.contains(&"references/t.md".to_string()));
        let w = write(true);
        let v = |p: &str| format!(".agents/skills/s/{p}");
        assert_eq!(
            w.apply,
            [
                (v("assets/old.png"), Kind::Deleted),
                (v("references/new.md"), Kind::Created),
                (v("references/t.md"), Kind::Modified),
            ]
        );
        let refused: Vec<&str> = w.refused.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            refused,
            [
                ".agents/skills/s/references/l.md",
                ".agents/skills/s/assets/plant.py",
                ".agents/skills/s/references/.hidden",
                ".agents/skills/s/references/big.md",
            ]
        );
        assert_eq!(w.read_only, ["root.md", "scripts/run.py"]);
    }

    /// A staged folder replaced by a link, or by another folder with the same files, is the change
    /// itself: it is never taken, so never walked or applied.
    #[cfg(unix)]
    #[test]
    fn a_replaced_staged_folder_is_never_taken() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let layers = runs.join("layers");
        let staged = vec![("scripts/run.py".to_string(), b"x".to_vec())];
        // a link to a folder elsewhere
        let work = Work::create(&runs, false).unwrap();
        let skill = write_skill(&work, &staged, "scripts/run.py", true).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        fs::write(elsewhere.path().join("big"), "x").unwrap();
        fs::rename(work.staged_skill(), work.dir.join("moved")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), work.staged_skill()).unwrap();
        assert!(take_skill(&work, &skill, &layers).is_none());
        assert!(
            elsewhere.path().join("big").exists(),
            "nothing moved or read"
        );
        // another real folder in its place, holding the same paths
        let work = Work::create(&runs, false).unwrap();
        let skill = write_skill(&work, &staged, "scripts/run.py", true).unwrap();
        fs::rename(work.staged_skill(), work.dir.join("moved")).unwrap();
        fs::create_dir_all(work.staged_skill().join("references")).unwrap();
        fs::write(work.staged_skill().join("references/t.md"), "x").unwrap();
        assert!(take_skill(&work, &skill, &layers).is_none());
    }

    /// The vault view of a staged skill is a link in a tree layer's real folders, never through a
    /// link the fallback placed (that would write into the real vault).
    #[cfg(unix)]
    #[test]
    fn the_skill_view_is_a_link_in_real_folders_only() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let work = Work::create(&runs, false).unwrap();
        let staged = vec![("scripts/run.py".to_string(), b"x".to_vec())];
        write_skill(&work, &staged, "scripts/run.py", true).unwrap();
        assert!(link_skill_view(&work, ".agents/skills/s").unwrap());
        assert_eq!(
            fs::read(work.vault().join(".agents/skills/s/scripts/run.py")).unwrap(),
            b"x"
        );
        // a folder on the way that is a link (a mounted vault folder) is never written through
        let real = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(real.path(), work.vault().join("Projects")).unwrap();
        assert!(!link_skill_view(&work, "Projects/p/.agents/skills/s").unwrap());
        assert!(fs::read_dir(real.path()).unwrap().next().is_none());
        assert!(!link_skill_view(&work, "../out").unwrap());
        // a project skill's path: placed the same way, through real folders made when missing
        assert!(link_skill_view(&work, "P/.agents/skills/x").unwrap());
        assert_eq!(
            fs::read(work.vault().join("P/.agents/skills/x/scripts/run.py")).unwrap(),
            b"x"
        );
        // anything already there (here a link) is never removed, nor what it points to
        let other = tempfile::tempdir().unwrap();
        fs::write(other.path().join("keep"), "k").unwrap();
        fs::create_dir_all(work.vault().join("Q/.agents/skills")).unwrap();
        std::os::unix::fs::symlink(other.path(), work.vault().join("Q/.agents/skills/y")).unwrap();
        assert!(!link_skill_view(&work, "Q/.agents/skills/y").unwrap());
        assert!(other.path().join("keep").exists());
    }

    #[test]
    fn the_work_folder_is_private_and_goes_away_with_its_owner() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let dir = {
            let work = Work::create(&runs, false).unwrap();
            fs::write(work.script(), "print(1)").unwrap();
            assert!(work.tmp().is_dir() && work.vault().is_dir());
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&work.dir).unwrap().permissions().mode();
                assert_eq!(mode & 0o077, 0);
            }
            work.dir.clone()
        };
        assert!(!dir.exists());
    }

    #[test]
    fn the_sweep_removes_only_old_folders() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        fs::create_dir(runs.join("fresh")).unwrap();
        sweep(&runs, Duration::from_secs(3600), |_| true);
        assert!(runs.join("fresh").exists());
        std::thread::sleep(Duration::from_millis(30));
        sweep(&runs, Duration::from_millis(1), |_| true);
        assert!(!runs.join("fresh").exists());
    }

    /// A pair is never alone while its run folder is there (its own age says nothing: it is made
    /// once), and goes with the folder.
    #[test]
    fn an_old_pair_beside_a_live_run_folder_survives_the_age_sweep_and_goes_with_it() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let work = Work::create(&runs, true).unwrap();
        let pair = work.pair.clone().unwrap();
        let old = SystemTime::now() - Duration::from_secs(7200);
        let age = |p: &Path| fs::File::open(p).unwrap().set_modified(old).unwrap();
        age(&pair.dir);
        sweep(&runs, Duration::from_secs(3600), |_| true);
        assert!(
            work.dir.is_dir() && pair.intact(),
            "a live run lost its pair"
        );
        // the folder is old too: both go, whichever the sweep meets first
        age(&work.dir);
        sweep(&runs, Duration::from_secs(3600), |_| true);
        assert!(!work.dir.exists() && !pair.dir.exists());
        // a pair whose folder is already gone is swept by its own age
        let (alone, orphan) = (runs.join("x.pair"), runs.join("y.pair"));
        fs::create_dir(&alone).unwrap();
        fs::create_dir(&orphan).unwrap();
        age(&orphan);
        sweep(&runs, Duration::from_secs(3600), |_| true);
        assert!(alone.exists() && !orphan.exists());
        // dropped with the run
        let work = Work::create(&runs, true).unwrap();
        let dir = work.pair.clone().unwrap().dir;
        drop(work);
        assert!(!dir.exists());
    }

    #[test]
    fn the_folders_of_an_earlier_boot_go_at_startup_and_a_changed_id_never_removes_a_live_run() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let first = boot_dir(&base, "runs", Some("boot-1")).unwrap();
        let layers = boot_dir(&base, "layers", Some("boot-1")).unwrap();
        let work = Work::create(&first, false).unwrap();
        // a legacy run folder sits beside the boot folders
        fs::create_dir_all(base.join("runs/legacy-run")).unwrap();
        // the id moved under a live run: making this boot's folder removes nothing
        let second = boot_dir(&base, "runs", Some("boot-2")).unwrap();
        assert_ne!(first, second);
        assert!(work.dir.is_dir() && base.join("runs/legacy-run").is_dir());
        // a start of the app: only the current boot's folders stay
        sweep_old_boots(&base, Some("boot-2"));
        assert!(!work.dir.exists() && !first.exists() && !layers.exists());
        assert!(!base.join("runs/legacy-run").exists() && second.is_dir());
        std::mem::forget(work);
        // an unknown boot is a folder of its own, a name from outside never leaves the folder
        assert!(boot_dir(&base, "runs", None).unwrap().ends_with("unknown"));
        assert!(boot_dir(&base, "runs", Some("../x"))
            .unwrap()
            .starts_with(base.join("runs")));
    }

    #[test]
    fn a_file_named_with_its_folder_is_not_copied_through_the_folders_link_in_either_order() {
        let (_d, root) = vault();
        for inputs in [["data", "data/a.csv"], ["data/a.csv", "data"]] {
            let dest = tempfile::tempdir().unwrap();
            let m = mounts(&root, &inputs.map(String::from)).unwrap();
            // a sandbox that cannot mount one file (Landlock) copies it: not over the folder's link
            link_mounts(dest.path(), &m, &[], true).unwrap();
            assert_eq!(
                fs::read_to_string(root.join("data/a.csv")).unwrap(),
                "x,y\n1,2\n"
            );
            assert_eq!(
                fs::read_to_string(dest.path().join("data/a.csv")).unwrap(),
                "x,y\n1,2\n",
                "{inputs:?}"
            );
            assert!(dest.path().join("data/sub/b.txt").exists(), "{inputs:?}");
        }
    }

    #[test]
    fn a_file_that_is_also_read_keeps_its_writable_staged_copy() {
        let (_d, root) = vault();
        let dest = tempfile::tempdir().unwrap();
        let writes = [WriteGrant::new("data/a.csv", false)];
        stage_writable(
            &root,
            dest.path(),
            &writes,
            &LinkedSkills::of(&root).unwrap(),
        )
        .unwrap();
        let m = mounts(&root, &["data/a.csv".into()]).unwrap();
        link_mounts(dest.path(), &m, &writes, true).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(dest.path().join("data/a.csv"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o200, 0o200, "still writable");
    }

    #[test]
    fn the_sandbox_never_shows_a_protected_folder_whatever_the_sidebar_shows() {
        for hidden in [
            ".agents/skills/x/SKILL.md",
            ".claude/skills/x/SKILL.md",
            ".obsidian/app.json",
            "Notes/.env",
            "Notes/credentials.md",
        ] {
            assert!(!sandbox_visible(Path::new(hidden)), "{hidden}");
        }
        assert!(sandbox_visible(Path::new("Notes/a.md")));
    }

    /// A vault whose `.agents/skills` is a link to a folder of the vault (a supported layout,
    /// fixture `linked-row.json`): the skills are protected by their real path too, so no run reads
    /// another skill through the link's target, whether it names it or mounts a folder above it.
    #[cfg(unix)]
    #[test]
    fn a_skill_folder_reached_through_a_link_is_hidden_by_its_real_path() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("Store/skills/other")).unwrap();
        fs::write(root.join("Store/skills/other/SKILL.md"), "x").unwrap();
        fs::write(root.join("Store/notes.md"), "x").unwrap();
        fs::create_dir(root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", root.join(".agents/skills")).unwrap();
        for named in [
            "Store/skills/other/SKILL.md",
            "Store/skills",
            "store/Skills/other",
        ] {
            assert!(mounts(&root, &[named.into()]).is_err(), "{named}");
        }
        for above in ["Store", "/"] {
            let m = mounts(&root, &[above.into()]).unwrap();
            assert!(
                m[0].hidden
                    .iter()
                    .any(|h| h.path == root.join("Store/skills")),
                "{above}: {:?}",
                m[0].hidden.iter().map(|h| &h.path).collect::<Vec<_>>()
            );
        }
        assert!(mounts(&root, &["Store/notes.md".into()]).is_ok());
    }

    /// An archived project is a project of the vault for linked skills too: the real folders its
    /// linked skills folder reaches are protected like a live project's, and projects beyond the
    /// project UI walk's bound are all covered: every linked real folder of theirs is hidden.
    #[cfg(unix)]
    #[test]
    fn linked_skills_cover_archived_projects_and_projects_past_the_ui_bound() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("Archive/Projects/P/.agents")).unwrap();
        fs::write(
            root.join("Archive/Projects/P/project.md"),
            "---\ncopilot-project-id: p-1\ncopilot-project-name: P\ncopilot-project-archived-at: 5\n---\n",
        )
        .unwrap();
        fs::create_dir_all(root.join("ArchiveStore/skills/other")).unwrap();
        fs::write(root.join("ArchiveStore/skills/other/SKILL.md"), "x").unwrap();
        std::os::unix::fs::symlink(
            "../../../../ArchiveStore/skills",
            root.join("Archive/Projects/P/.agents/skills"),
        )
        .unwrap();
        let linked = super::super::skill::LinkedSkills::of(&root).unwrap();
        for real in ["ArchiveStore/skills", "ArchiveStore/skills/other"] {
            assert!(linked.hides(real), "{real}");
        }
        // more projects than the UI walk covers: the linked-skills walk has its own bounds above
        // the UI's, finds every project and hides every linked real folder of theirs
        let many = tempfile::tempdir().unwrap();
        let many = many.path().canonicalize().unwrap();
        for i in 0..=crate::agent::project::MAX_PROJECTS {
            let dir = many.join(format!("p{i:03}"));
            fs::create_dir_all(dir.join(".agents")).unwrap();
            fs::write(
                dir.join("project.md"),
                format!("---\ncopilot-project-id: p-{i}\ncopilot-project-name: P{i}\n---\n"),
            )
            .unwrap();
            let skills = many.join(format!("store{i}/skills"));
            fs::create_dir_all(&skills).unwrap();
            std::os::unix::fs::symlink(
                format!("../../store{i}/skills"),
                dir.join(".agents/skills"),
            )
            .unwrap();
        }
        let linked = super::super::skill::LinkedSkills::of(&many).unwrap();
        for i in 0..=crate::agent::project::MAX_PROJECTS {
            let real = format!("store{i}/skills");
            assert!(linked.hides(&real), "{real}");
        }
    }

    /// The one rule of a skill's real folder: every `real_dir` the skills scan finds (the layout of
    /// `linked-row.json`) is hidden, and so is more than the scan lists: the whole folder a skills
    /// folder links to, an empty one included, a project's (not only the chat's), and a skill
    /// shadowed by another of its name.
    #[cfg(unix)]
    #[test]
    fn the_sandbox_hides_every_real_folder_the_skills_scan_finds_and_each_linked_skills_folder() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let skill = |dir: &Path| {
            fs::create_dir_all(dir).unwrap();
            fs::write(
                dir.join("SKILL.md"),
                "---\nname: viaclaude\ndescription: Does a thing. Use when asked.\n---\n",
            )
            .unwrap();
        };
        skill(&root.join("Store/skills/viaclaude"));
        fs::create_dir(root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", root.join(".agents/skills")).unwrap();
        fs::create_dir_all(root.join("Empty")).unwrap();
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../Empty", root.join(".claude/skills")).unwrap();
        fs::create_dir_all(root.join("P/.agents")).unwrap();
        fs::write(
            root.join("P/project.md"),
            "---\ncopilot-project-id: p-1\ncopilot-project-name: P\ncopilot-project-created: 5\n---\n",
        )
        .unwrap();
        skill(&root.join("PStore/viaclaude"));
        std::os::unix::fs::symlink("../../PStore", root.join("P/.agents/skills")).unwrap();
        let linked = super::super::skill::LinkedSkills::of(&root).unwrap();
        let scanned: Vec<String> = [None, Some("P")]
            .into_iter()
            .flat_map(|p| {
                crate::agent::skills::list_skills(&root, p, None, None)
                    .unwrap()
                    .into_iter()
                    .filter_map(|s| s.real_dir)
            })
            .collect();
        assert!(!scanned.is_empty());
        for real in &scanned {
            assert!(linked.hides(real), "{real}");
        }
        for more in [
            "Store/skills",
            "Store/skills/new",
            "Empty",
            "PStore",
            "PStore/viaclaude",
        ] {
            assert!(linked.hides(more), "{more}");
        }
        assert!(!linked.hides("Store"));
        assert!(!linked.hides("P/notes.md"));
    }

    /// A link anywhere on the way counts, not only the last name: `.agents` itself a link, and a
    /// skill folder that is a link of its own.
    #[cfg(unix)]
    #[test]
    fn a_skill_reached_through_a_linked_parent_or_its_own_link_is_hidden_by_its_real_path() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        fs::create_dir_all(root.join("Agents/skills/other")).unwrap();
        fs::write(root.join("Agents/skills/other/SKILL.md"), "x").unwrap();
        std::os::unix::fs::symlink("Agents", root.join(".agents")).unwrap();
        fs::create_dir_all(root.join("Kept/solo")).unwrap();
        fs::write(root.join("Kept/solo/SKILL.md"), "x").unwrap();
        fs::create_dir_all(root.join(".claude/skills")).unwrap();
        std::os::unix::fs::symlink("../../Kept/solo", root.join(".claude/skills/solo")).unwrap();
        for named in ["Agents/skills/other/SKILL.md", "Kept/solo/SKILL.md"] {
            assert!(mounts(&root, &[named.into()]).is_err(), "{named}");
        }
        assert!(mounts(&root, &["Agents".into()]).is_ok());
    }
    /// The whole vault, copied into a fresh folder as a run's clone is (a plain copy: the walk and
    /// the names are the same as the clone's).
    #[cfg(unix)]
    fn copied(root: &Path) -> (tempfile::TempDir, MetaTree) {
        let dest = tempfile::tempdir().unwrap();
        let start = stage_writable(
            root,
            dest.path(),
            &[WriteGrant::new("", true)],
            &LinkedSkills::of(root).unwrap(),
        )
        .unwrap();
        (dest, start)
    }

    #[cfg(unix)]
    use super::super::writeback::MetaTree;

    /// A link to a folder never takes the real folder's place in the copy, whichever sorts first.
    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_never_hides_the_real_folder_in_either_order() {
        use std::os::unix::fs::symlink;
        for (alias, real) in [("A", "Z"), ("Z", "A")] {
            let (_d, root) = vault();
            fs::create_dir_all(root.join(real)).unwrap();
            fs::write(root.join(real).join("a.md"), "a").unwrap();
            symlink(real, root.join(alias)).unwrap();
            let (dest, _) = copied(&root);
            for name in [alias, real] {
                assert_eq!(
                    fs::read_to_string(dest.path().join(name).join("a.md")).unwrap(),
                    "a",
                    "{name} (the link {alias} to {real})"
                );
            }
        }
    }

    /// Links that lead back to a folder being walked are not entered, so a walk ends.
    #[cfg(unix)]
    #[test]
    fn links_between_folders_that_go_round_end_the_walk() {
        use std::os::unix::fs::symlink;
        let (_d, root) = vault();
        for d in ["P", "Q"] {
            fs::create_dir_all(root.join(d)).unwrap();
        }
        fs::write(root.join("Q/q.md"), "q").unwrap();
        symlink("../Q", root.join("P/toQ")).unwrap();
        symlink("../P", root.join("Q/toP")).unwrap();
        let (dest, _) = copied(&root);
        assert!(dest.path().join("P/toQ/q.md").exists());
        assert!(!dest.path().join("P/toQ/toP/toQ").exists(), "no second lap");
    }

    /// A visible name is no way to a file the vault keeps from scripts: the target is judged by the
    /// same rule as the name, whole path, not its file name alone.
    #[cfg(unix)]
    #[test]
    fn a_link_into_a_secret_named_folder_copies_nothing_of_it() {
        use std::os::unix::fs::symlink;
        let (_d, root) = vault();
        fs::create_dir_all(root.join("credentials")).unwrap();
        fs::write(root.join("credentials/data.md"), "token").unwrap();
        symlink("credentials/data.md", root.join("link.md")).unwrap();
        symlink("credentials", root.join("dir-link")).unwrap();
        // and a visible target still comes through under its own name and a link's
        fs::write(root.join("plain.md"), "p").unwrap();
        symlink("plain.md", root.join("alias.md")).unwrap();
        let (dest, _) = copied(&root);
        assert!(!dest.path().join("link.md").exists());
        assert!(!dest.path().join("dir-link").exists());
        assert!(!dest.path().join("credentials").exists());
        assert_eq!(
            fs::read_to_string(dest.path().join("alias.md")).unwrap(),
            "p"
        );
    }

    /// A backslash is a character of a Unix file name: the clone's keys are written as the compare
    /// walk writes them, so an untouched file is no creation and deletion.
    #[cfg(unix)]
    #[test]
    fn a_file_name_with_a_backslash_keeps_its_name_in_the_keys_the_compare_uses() {
        let (_d, root) = vault();
        fs::write(root.join("n0\\x.md"), "x").unwrap();
        fs::create_dir_all(root.join("n0")).unwrap();
        fs::write(root.join("n0/x.md"), "y").unwrap();
        let (dest, start) = copied(&root);
        let walked = super::super::writeback::baseline_of(dest.path()).unwrap();
        assert!(start.contains_key("n0\\x.md") && start.contains_key("n0/x.md"));
        let (changes, refused) =
            super::super::writeback::tree_changes(dest.path(), &walked).unwrap();
        assert!(changes.is_empty() && refused.is_empty());
        // the clone's own baseline, where the machine can clone
        if clone_works(dest.path()) {
            let to = tempfile::tempdir().unwrap();
            let (_, baseline) = clone_layer(
                &root,
                to.path(),
                &[(String::new(), true)],
                &LinkedSkills::of(&root).unwrap(),
            )
            .unwrap();
            let walked = super::super::writeback::baseline_of(to.path()).unwrap();
            assert_eq!(
                baseline.files.keys().collect::<Vec<_>>(),
                walked.files.keys().collect::<Vec<_>>()
            );
        }
    }
    /// Links that reach the same folders by many routes (a diamond, 12 levels) cannot make the walk
    /// exponential: past the entry budget staging stops with an error, long before 2^12 copies.
    #[cfg(unix)]
    #[test]
    fn a_diamond_of_links_stops_at_the_entry_budget() {
        use std::os::unix::fs::symlink;
        let (_d, root) = vault();
        let levels = 12;
        for i in 0..levels {
            fs::create_dir_all(root.join(format!("L{i}"))).unwrap();
        }
        fs::create_dir_all(root.join(format!("L{levels}"))).unwrap();
        fs::write(root.join(format!("L{levels}/leaf.md")), "x").unwrap();
        for i in 0..levels {
            for name in ["a", "b"] {
                symlink(format!("../L{}", i + 1), root.join(format!("L{i}/{name}"))).unwrap();
            }
        }
        let dest = tempfile::tempdir().unwrap();
        let r = stage_paths_within(
            &root,
            dest.path(),
            &[(String::new(), true)],
            false,
            500,
            &LinkedSkills::of(&root).unwrap(),
        );
        assert!(r.is_err(), "over the budget");
        fn count(p: &Path) -> usize {
            fs::read_dir(p)
                .map(|d| {
                    d.flatten()
                        .map(|e| {
                            1 + if e.path().is_dir() {
                                count(&e.path())
                            } else {
                                0
                            }
                        })
                        .sum()
                })
                .unwrap_or(0)
        }
        assert!(
            count(dest.path()) < 1 << levels,
            "far fewer than 2^12 entries"
        );
        // a vault within the budget stages whole
        let (_d, root) = vault();
        let dest = tempfile::tempdir().unwrap();
        assert!(stage_paths_within(
            &root,
            dest.path(),
            &[(String::new(), true)],
            false,
            500,
            &LinkedSkills::of(&root).unwrap(),
        )
        .is_ok());
    }
}
