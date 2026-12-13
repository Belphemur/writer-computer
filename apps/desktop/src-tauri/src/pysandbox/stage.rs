//! The folder one run owns, and the vault files it may read. The folder is the only place the
//! script can write; it is made fresh, private to the person, and removed when the run is over
//! (and, for a run that was killed before it could, swept later). The listed vault files are
//! copied into `vault/` inside it, read-only: the script sees a copy at a relative path, never the
//! vault itself, so no vault path or sibling file is reachable and nothing it does reaches a note.

use super::Error;
use crate::fs_entry::{self, EntryKind};
use crate::vault_ops;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// One run's folder. Dropping it removes it.
#[derive(Debug)]
pub struct Work {
    pub dir: PathBuf,
}

impl Work {
    /// A new private folder under `runs` (which is made when missing), with `tmp/` and `vault/`
    /// inside. `runs` must be canonical (the sandbox matches real paths).
    pub fn create(runs: &Path) -> Result<Work, Error> {
        fs::create_dir_all(runs).map_err(Error::from)?;
        let dir = runs.join(uuid::Uuid::new_v4().simple().to_string());
        make_private(&dir)?;
        let work = Work { dir };
        for sub in ["tmp", "vault"] {
            make_private(&work.dir.join(sub))?;
        }
        Ok(work)
    }

    pub fn script(&self) -> PathBuf {
        self.dir.join("script.py")
    }

    /// Where a skill run's `scripts/` tree is staged (ADR
    /// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit):
    /// its own folder, so a staged path can never collide with the run's `vault/` or `tmp/`.
    pub fn staged_scripts(&self) -> PathBuf {
        self.dir.join("scripts")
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
    }
}

/// Is `rel` a plain relative path: no leading `/`, no `..` or `.` component, no backslash or
/// NUL. Defence in depth for staged scripts (ADR
/// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit):
/// the caller read them from a skill's covered walk, and nothing writes outside the run folder.
fn plain_staged(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains(['\\', '\0'])
        && rel
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// Writes a skill run's staged `scripts/` tree under the run folder, preserving each path
/// relative to `scripts/`, and returns the staged entry's path: the entry itself is executed,
/// so Python puts its folder on `sys.path` and sibling imports resolve by that rule alone.
/// A path that is not plain refuses the run before anything is written for that file.
pub fn write_scripts(
    work: &Work,
    staged: &[(String, Vec<u8>)],
    entry: &str,
) -> Result<PathBuf, Error> {
    if !plain_staged(entry) {
        return Err(Error::BadFile(format!(
            "staged script path is not plain: {entry}"
        )));
    }
    let root = work.staged_scripts();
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
    }
    Ok(root.join(entry))
}

fn make_private(dir: &Path) -> Result<(), Error> {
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
    let keep = boot_name(boot);
    for kind in ["runs", "layers"] {
        let Ok(entries) = fs::read_dir(base.join(kind)) else {
            continue;
        };
        for e in entries.flatten() {
            if e.file_name().to_string_lossy() != keep {
                let p = e.path();
                let _ = if e.file_type().is_ok_and(|t| t.is_dir()) {
                    fs::remove_dir_all(p)
                } else {
                    fs::remove_file(p)
                };
            }
        }
    }
}

/// Removes the entries of `runs` that `only` names and that are older than `max_age`: what a run that was killed
/// before its `Drop` left behind. Errors are not interesting; the next sweep tries again.
pub fn sweep(runs: &Path, max_age: Duration, only: impl Fn(&str) -> bool) {
    let Ok(entries) = fs::read_dir(runs) else {
        return;
    };
    for entry in entries.flatten() {
        if !only(&entry.file_name().to_string_lossy()) {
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

impl Staging {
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
struct Staging {
    /// How many more entries (files and folders) may be made: links that lead to the same folders by
    /// many routes cannot make a staging walk without end, before any timeout can start.
    left: usize,
    /// Where it goes and what each source was; `None`: a plain copy that records nothing.
    log: Option<CloneLog>,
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
/// never a protected folder (`.agents/skills` among them, which the sidebar shows when "show agent
/// folders" is on: that is a display choice, not a license to read).
pub fn sandbox_visible(rel: &Path) -> bool {
    crate::code_files::rel_is_visible(rel)
        && !rel
            .components()
            .any(|c| crate::code_files::is_secret_name(&c.as_os_str().to_string_lossy()))
        && crate::vault_ops::rel_allowed(&rel.to_string_lossy(), &super::grants::VAULT_PROTECTED)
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
        let visible = found.real.strip_prefix(root).is_ok_and(shared)
            && real
                .join(entry.file_name())
                .strip_prefix(root)
                .is_ok_and(shared);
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
) -> Result<super::writeback::MetaTree, Error> {
    let paths: Vec<(String, bool)> = grants.iter().map(|g| (g.rel.clone(), g.dir)).collect();
    stage_paths(root, dest, &paths, false).map(|(start, _)| start)
}

/// The vault paths (`rel`, a folder?; `""` the whole vault) copied, or cloned (`cow`), into `dest`
/// with the visibility rules of [`shared`]: a folder that does not exist yet is made empty, the
/// folder a new file goes in is made. Returns what each source looked like when it was taken.
fn stage_paths(
    root: &Path,
    dest: &Path,
    paths: &[(String, bool)],
    cow: bool,
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    stage_paths_within(root, dest, paths, cow, MOUNT_ENTRIES)
}

/// [`stage_paths`] with at most `entries` files and folders made: more is an error, and the run
/// goes on the fallback with that cause.
fn stage_paths_within(
    root: &Path,
    dest: &Path,
    paths: &[(String, bool)],
    cow: bool,
    entries: usize,
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    let mut budget = Staging {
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
) -> Result<(super::writeback::MetaTree, super::writeback::Baseline), Error> {
    stage_paths(root, dest, paths, true)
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
    let mut out: Vec<Mount> = Vec::new();
    for input in inputs {
        let refuse = |why: &str| Error::BadFile(format!("{input}: {why}"));
        let whole = matches!(input.trim(), "/" | "." | "./");
        let (rel, real) = if whole {
            (String::new(), root.to_path_buf())
        } else {
            let c = vault_ops::confine(root, input).map_err(|e| refuse(&e.to_string()))?;
            if !shared(Path::new(&c.rel)) {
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
            hidden_in_vault(root, &real).map_err(|why| refuse(&why))?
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
/// entries), found by walking the visible part without following links.
fn hidden_in_vault(root: &Path, dir: &Path) -> Result<Vec<super::grants::Hidden>, String> {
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
            if !sandbox_visible(rel) {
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
        stage_writable(&root, dest.path(), &writes).unwrap();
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

    /// ADR 2026-12-12-...: staged paths keep their `scripts/`-relative shape under the run
    /// folder, and a path that is not plain is refused.
    #[test]
    fn staged_scripts_keep_their_relative_paths_and_unplain_ones_are_refused() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let work = Work::create(&runs).unwrap();
        let staged = vec![
            ("run.py".to_string(), b"import helper".to_vec()),
            ("sub/helper.py".to_string(), b"X = 1".to_vec()),
        ];
        let entry = write_scripts(&work, &staged, "run.py").unwrap();
        assert_eq!(entry, work.staged_scripts().join("run.py"));
        assert_eq!(fs::read(&entry).unwrap(), b"import helper");
        assert_eq!(
            fs::read(work.staged_scripts().join("sub/helper.py")).unwrap(),
            b"X = 1"
        );
        for bad in [
            "../evil.py",
            "/abs.py",
            "a\\\\b.py",
            "./x.py",
            "a//b.py",
            "",
        ] {
            let e =
                write_scripts(&work, &[(bad.to_string(), b"x".to_vec())], "run.py").unwrap_err();
            assert!(matches!(e, Error::BadFile(_)), "{bad}: {e}");
        }
        assert!(write_scripts(&work, &staged, "../run.py").is_err());
    }

    #[test]
    fn the_work_folder_is_private_and_goes_away_with_its_owner() {
        let runs = tempfile::tempdir().unwrap();
        let runs = runs.path().canonicalize().unwrap();
        let dir = {
            let work = Work::create(&runs).unwrap();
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

    #[test]
    fn the_folders_of_an_earlier_boot_go_at_startup_and_a_changed_id_never_removes_a_live_run() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path().canonicalize().unwrap();
        let first = boot_dir(&base, "runs", Some("boot-1")).unwrap();
        let layers = boot_dir(&base, "layers", Some("boot-1")).unwrap();
        let work = Work::create(&first).unwrap();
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
        stage_writable(&root, dest.path(), &writes).unwrap();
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
    /// The whole vault, copied into a fresh folder as a run's clone is (a plain copy: the walk and
    /// the names are the same as the clone's).
    #[cfg(unix)]
    fn copied(root: &Path) -> (tempfile::TempDir, MetaTree) {
        let dest = tempfile::tempdir().unwrap();
        let start = stage_writable(root, dest.path(), &[WriteGrant::new("", true)]).unwrap();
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
            let (_, baseline) = clone_layer(&root, to.path(), &[(String::new(), true)]).unwrap();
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
        let r = stage_paths_within(&root, dest.path(), &[(String::new(), true)], false, 500);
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
        assert!(
            stage_paths_within(&root, dest.path(), &[(String::new(), true)], false, 500).is_ok()
        );
    }
}
