//! What `skill_run` runs and how that is checked (ADR 2026-12-02 Addendum, spec
//! `SPECs/agent-skills-spec.md` "Running a skill's script"). Tauri-free and pure over a skill's
//! folder, so the later shell gate (ADR 2026-12-02 "Gate every agent shell call") asks the same
//! questions: [`python_only`] (the finding both refuse a script with), [`within`] (does a path
//! lie inside a skill folder, and which script is it) and [`content_hash`] (what a remembered approval
//! is bound to).
//!
//! The only state is a bounded process-wide cache (`DIGESTS`: at most [`MAX_DIGESTS`] script
//! digests, keyed by path and the file's modified time, size and change time) that spares a
//! `run_python` look the read of every script; it never holds a script's text.
//!
//! Confinement: the script is a plain path under the skill's `scripts/`, no component starts with
//! a dot, and the file it names must resolve inside the skill's own folder, so a link out of it
//! is refused, never followed.

use crate::skills_spec::{Finding, Severity};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

/// What the agent reads when a script is not Python.
pub const NOT_PYTHON: &str = "Writer runs Python skill scripts only; this one cannot run";
/// The largest script `skill_run` reads, and the most files and bytes the hash looks at.
pub const MAX_SCRIPT_BYTES: u64 = 256 * 1024;
pub const MAX_HASHED_FILES: usize = 200;
const MAX_HASHED_BYTES: u64 = 4 * 1024 * 1024;
/// The metadata key a skill declares that its scripts need the network with.
pub const NETWORK_KEY: &str = "writer-network";
/// Its one value that turns the network on; a skill without the key (or with any other value) runs offline.
pub const ONLINE: &str = "online";

/// A script that is not Python gets this finding, from `skill_run` and from the shell gate.
pub fn python_only(script_rel: &str) -> Result<(), Finding> {
    if script_rel.to_ascii_lowercase().ends_with(".py") {
        Ok(())
    } else {
        Err(Finding {
            severity: Severity::Error,
            code: "script-not-python",
            field: Some("script"),
            message: NOT_PYTHON.to_string(),
        })
    }
}

/// The skill declares that its scripts use the network (`metadata.writer-network: online`).
pub fn declares_online(metadata: &std::collections::BTreeMap<String, String>) -> bool {
    metadata.get(NETWORK_KEY).map(|v| v.trim()) == Some(ONLINE)
}

/// Does the `SKILL.md` text `md` of the skill `name` declare it (parsed as the validator does)?
/// The one reading, for `skill_run` and the shell gate.
pub fn skill_declares_online(name: &str, md: &str) -> bool {
    crate::skills_spec::check(name, md, true)
        .parsed
        .is_some_and(|p| declares_online(&p.metadata))
}

/// A script resolved inside a skill folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// The path as the skill names it: `scripts/run.py`.
    pub rel: String,
    pub text: String,
}

pub(crate) fn plain(rel: &str) -> bool {
    rel.starts_with("scripts/")
        && !rel.contains(['\\', '\0'])
        && rel.len() <= 200
        && rel.split('/').all(|c| !c.is_empty() && !c.starts_with('.'))
}

/// The script `rel` of the skill at `skill_dir` (canonical): a plain path under `scripts/`, a
/// Python file, resolving inside the folder, small enough to read.
pub fn resolve_script(skill_dir: &Path, rel: &str) -> Result<Script, String> {
    let rel = rel.trim();
    if !plain(rel) {
        return Err(format!(
            "{rel}: a skill's script is a plain path under its scripts/ folder, like scripts/run.py"
        ));
    }
    python_only(rel).map_err(|f| f.message)?;
    // a link anywhere on the way (the file or a folder) is refused, never followed: what the hash
    // reads is what runs
    if let Some(link) = crate::fs_entry::symlink_in_path(skill_dir, Path::new(rel)) {
        return Err(format!(
            "{} is a link: a skill's script is a plain file inside its own folder",
            link.display()
        ));
    }
    let abs = skill_dir
        .join(rel)
        .canonicalize()
        .map_err(|_| format!("{rel} does not exist in this skill"))?;
    if !abs.starts_with(skill_dir) || !abs.is_file() {
        return Err(format!("{rel} is not a file inside this skill's folder"));
    }
    let len = fs::metadata(&abs).map_err(|e| e.to_string())?.len();
    if len > MAX_SCRIPT_BYTES {
        return Err(format!("{rel} is over {} KB", MAX_SCRIPT_BYTES / 1024));
    }
    let text = crate::vault_ops::read_text(&abs).map_err(|_| format!("{rel} is not UTF-8 text"))?;
    Ok(Script {
        rel: rel.to_string(),
        text,
    })
}

/// Why a skill's folder could not be read whole: nothing of it is hashed, shown or staged. Each
/// names the skill-relative path it stopped at, so the refusal says what to fix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadStop {
    /// A link where a plain file or folder must be (it could point out of the skill).
    Link(String),
    /// More than [`MAX_HASHED_FILES`] files; the path is the first one over.
    TooManyFiles(String),
    /// More than [`MAX_HASHED_BYTES`] in all; the path is the file that went over.
    TooManyBytes(String),
    /// A file or folder that could not be read, or whose name cannot be a key.
    Unreadable(String),
}

impl ReadStop {
    /// The refusal the agent reads.
    pub fn message(&self) -> String {
        match self {
            ReadStop::Link(p) => {
                format!("{p} is a link: a skill's files are plain files inside its folder")
            }
            ReadStop::TooManyFiles(p) => format!(
                "the skill has more than {MAX_HASHED_FILES} files to stage ({p} is over the limit)"
            ),
            ReadStop::TooManyBytes(p) => format!(
                "the skill's files are over {} MiB together ({p} goes over the limit)",
                MAX_HASHED_BYTES / (1024 * 1024)
            ),
            ReadStop::Unreadable(p) => format!("{p} cannot be read"),
        }
    }
}

/// Every file under `dir` (a folder of the skill at `root`), in name order, into `out`. A link is a
/// stop (it could point out of the skill, so nothing is hashed over it), and so is going past
/// `max` files ([`MAX_HASHED_FILES`] for what is staged or hashed): a partial list is never a hash. `left_out(rel, is_dir)` is asked first for
/// every entry (skill-relative path): an entry it takes is neither descended into, nor counted, nor
/// looked at for links.
fn walk_into(
    root: &Path,
    dir: &Path,
    out: &mut Vec<PathBuf>,
    left_out: &mut dyn FnMut(&str, bool) -> bool,
    max: usize,
) -> Result<(), ReadStop> {
    let rel_of = |p: &Path| {
        p.strip_prefix(root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    };
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        // no such folder is an empty list; one that cannot be read is not (only `NotFound` means
        // missing: a parent that cannot be searched is a stop, not an empty subtree)
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ReadStop::Unreadable(rel_of(dir))),
    };
    let mut entries = Vec::new();
    for e in rd {
        entries.push(e.map_err(|_| ReadStop::Unreadable(rel_of(dir)))?);
    }
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        // generated cache and Finder junk are never covered, staged or counted: a local
        // Python run's __pycache__ or a browsed folder's .DS_Store must not break every run
        // or invalidate the remembered approval (the one place they are skipped)
        let name = e.file_name();
        if name.to_str().is_some_and(|n| WALK_SKIPS.contains(&n)) {
            continue;
        }
        let path = e.path();
        let rel = rel_of(&path);
        let t = e
            .file_type()
            .map_err(|_| ReadStop::Unreadable(rel.clone()))?;
        if left_out(&rel, t.is_dir()) {
            continue;
        }
        if t.is_symlink() {
            return Err(ReadStop::Link(rel));
        }
        if t.is_dir() {
            walk_into(root, &path, out, left_out, max)?;
        } else if t.is_file() {
            out.push(path);
        }
        if out.len() > max {
            return Err(ReadStop::TooManyFiles(rel));
        }
    }
    Ok(())
}

/// The names the skill walk skips everywhere ([`walk_into`]): generated cache and Finder junk,
/// never covered, staged or counted, and never written by a run ([`data_write_refusal`]).
pub const WALK_SKIPS: &[&str] = &["__pycache__", ".DS_Store", ".gitkeep"];

/// [`walk_into`] with nothing left out, `None` for any stop.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Option<()> {
    walk_into(dir, dir, out, &mut |_, _| false, MAX_HASHED_FILES).ok()
}

/// The files of a skill that a trust covers, as the user was shown them: path under the skill's
/// folder and the bytes read.
pub type Covered = Vec<(String, Vec<u8>)>;

/// Is `rel` a file a trust covers: `SKILL.md` or anything under `scripts/`.
pub fn is_covered(rel: &str) -> bool {
    rel == "SKILL.md" || rel.starts_with("scripts/")
}

/// Every covered file of the skill at `skill_dir` with its bytes, `SKILL.md` first then `scripts/`
/// in name order. `None` when the folder cannot be read whole: a link, too many files or bytes, an unreadable
/// file. One read, so what the card shows and what is hashed are the same bytes.
pub fn covered_files(skill_dir: &Path) -> Option<Covered> {
    read_files(skill_dir, false).ok().map(|r| r.files)
}

/// Why a file outside `scripts/` is not staged with a run (ADR 2026-12-12 addendum 2026-12-15,
/// review round).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// What the vault view itself hides: a hidden entry, an ignored folder, a secret name
    /// (`pysandbox::sandbox_visible`, the vault's one rule).
    Hidden,
    /// Code outside `scripts/` ([`CODE_OUTSIDE_SCRIPTS`]): runnable by an approved entry, yet not
    /// on the card and not in the trust.
    Code,
}

/// The extensions of files that are code, never staged outside `scripts/` nor written there by a
/// run. A speed bump, not a boundary: approved code can execute any text file; the boundary is the
/// approved entry. It keeps the obvious importables out of the area a card does not show. Archives
/// a skill may ship as assets (`zip`, `whl`, `egg`) are not on it.
pub const CODE_OUTSIDE_SCRIPTS: &[&str] = &["py", "pyc", "pyo", "pyd", "pyz", "so", "dylib", "pth"];

/// Is the skill-relative `rel` (outside `scripts/`) left out of a run, and why. Under `scripts/`
/// nothing is left out: what is there is staged or refuses the run ([`staged`]).
pub fn left_out(rel: &str, is_dir: bool) -> Option<LeftOut> {
    if rel == "scripts" || rel.starts_with("scripts/") {
        return None;
    }
    if !crate::pysandbox::sandbox_visible(Path::new(rel)) {
        return Some(LeftOut::Hidden);
    }
    let code = !is_dir
        && rel.rsplit_once('.').is_some_and(|(_, ext)| {
            CODE_OUTSIDE_SCRIPTS.contains(&ext.to_ascii_lowercase().as_str())
        });
    code.then_some(LeftOut::Code)
}

/// The folders of a skill its own run may change (ADR 2026-12-12 addendum 2026-12-15, "Decided
/// with the maintainer"): its data, never its code (`scripts/`, `SKILL.md`), so what "Always allow"
/// approved can never rewrite itself. Only a vault or project skill's: a global one is outside the
/// vault, where nothing keeps a change for Undo.
pub const WRITABLE_DATA: &[&str] = &["references", "assets"];

/// Is the skill-relative `rel` inside one of [`WRITABLE_DATA`]?
pub fn in_writable_data(rel: &str) -> bool {
    WRITABLE_DATA.iter().any(|d| {
        rel.strip_prefix(d)
            .is_some_and(|r| r.starts_with('/') && r.len() > 1)
    })
}

/// Why a run's change to `rel` of its own skill is not applied, by name alone: what the run could
/// not have been given ([`left_out`]: hidden, ignored, secret-named) or code outside `scripts/` (a
/// run must not plant code it could load later). `None` when the name may be written.
pub fn data_write_refusal(rel: &str) -> Option<&'static str> {
    if !in_writable_data(rel) {
        return Some("only references/ and assets/ of the skill are written");
    }
    // a name the walk skips would never be staged, counted or seen again
    if rel.split('/').any(|c| WALK_SKIPS.contains(&c)) {
        return Some("hidden, ignored or secret name");
    }
    match left_out(rel, false) {
        Some(LeftOut::Hidden) => Some("hidden, ignored or secret name"),
        Some(LeftOut::Code) => Some("code belongs under scripts/"),
        None => None,
    }
}

/// What a run read of a skill: the files it stages (`SKILL.md` first) and what it left out, by
/// skill-relative path (a left-out folder is one entry).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SkillRead {
    pub files: Covered,
    pub left_out: Vec<(String, LeftOut)>,
}

/// Every file of the skill at `skill_dir` a run stages, with its bytes, `SKILL.md` first then the
/// rest of the folder (`scripts/`, `references/`, `assets/`, any other) in name order (ADR
/// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
/// addendum 2026-12-15 and its review round). Outside `scripts/`, what [`left_out`] names is
/// skipped (not descended into, not counted, not looked at for links). What is read follows the
/// covered walk's rules and caps: a link, too many files or bytes, or an unreadable file stops it.
/// Its covered part ([`covered_of`]) is byte for byte what [`covered_files`] reads, so the trust
/// hash is unchanged. Staging preserves only paths that hold a retained file: an empty folder of a
/// skill (an empty `assets/templates/`) is not staged, and a script that lists it sees no such
/// folder.
pub fn skill_files(skill_dir: &Path) -> Result<SkillRead, ReadStop> {
    read_files(skill_dir, true)
}

/// The covered part of [`skill_files`]: what a trust is minted from and hashed over.
pub fn covered_of(files: &Covered) -> Covered {
    files
        .iter()
        .filter(|(rel, _)| is_covered(rel))
        .cloned()
        .collect()
}

/// What a run stages of a skill's read: every file, skill-relative. Under `scripts/` only what the
/// card can show whole: a hidden or secret-named file, or one that is not text (an importable
/// `.pyc`/`.so` would execute unseen), refuses the run before any card. Outside it the read has
/// already left out what the vault hides and code ([`left_out`]); a binary there is data (an asset).
pub fn staged(read: &SkillRead) -> Result<Covered, String> {
    for (rel, bytes) in &read.files {
        let Some(under) = rel.strip_prefix("scripts/") else {
            continue;
        };
        if under
            .split('/')
            .any(|c| crate::vault_ops::is_hidden_name(c) || crate::code_files::is_secret_name(c))
        {
            return Err(format!(
                "{rel}: hidden or secret-named files under scripts/ are not staged with a skill run; remove it from scripts/"
            ));
        }
        if std::str::from_utf8(bytes).is_err() {
            return Err(format!(
                "{rel}: not text, so it cannot be staged with a skill run (only Python files and text data files under scripts/ are staged); move binary files to assets/"
            ));
        }
    }
    Ok(read.files.clone())
}

/// The one read of a skill's files: `SKILL.md`, then `scripts/` (`whole` false) or the rest of the
/// folder less what [`left_out`] names (`whole` true). Staging preserves only paths that hold a
/// retained file: an empty folder of a skill (an empty `assets/templates/`) is not staged, and a
/// script that lists it sees no such folder.
fn read_files(skill_dir: &Path, whole: bool) -> Result<SkillRead, ReadStop> {
    // SKILL.md is read by path like the scripts: it must be a plain file of the folder, never
    // a link out of it (a linked target's bytes would become the preview, the hash and the
    // declarations without ever being the file the folder holds)
    let skill_md = skill_dir.join("SKILL.md");
    let md =
        fs::symlink_metadata(&skill_md).map_err(|_| ReadStop::Unreadable("SKILL.md".into()))?;
    if md.file_type().is_symlink() {
        return Err(ReadStop::Link("SKILL.md".into()));
    }
    if !md.is_file() {
        return Err(ReadStop::Unreadable("SKILL.md".into()));
    }
    // every file is opened without following a link and must still be inside this folder
    let real_root = skill_dir
        .canonicalize()
        .map_err(|_| ReadStop::Unreadable(String::new()))?;
    let mut skipped = Vec::new();
    let files = if whole {
        retained_walk(skill_dir, &mut skipped, MAX_HASHED_FILES)?
    } else {
        let mut files = vec![skill_md.clone()];
        walk_into(
            skill_dir,
            &skill_dir.join("scripts"),
            &mut files,
            &mut |_, _| false,
            MAX_HASHED_FILES,
        )?;
        files
    };
    let mut total = 0u64;
    let mut out: Covered = Vec::new();
    for f in &files {
        let shown = f
            .strip_prefix(skill_dir)
            .unwrap_or(f)
            .to_string_lossy()
            .into_owned();
        let rel = f
            .strip_prefix(skill_dir)
            .ok()
            .and_then(lossless_rel)
            .ok_or_else(|| ReadStop::Unreadable(shown.clone()))?;
        // bounded by what the cap has left, read a byte past it at most: an oversized file is
        // refused without ever being read (or allocated) whole
        let room = MAX_HASHED_BYTES - total;
        let mut bytes = Vec::new();
        open_inside(f, &real_root)
            .ok_or_else(|| ReadStop::Unreadable(shown.clone()))?
            .take(room + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| ReadStop::Unreadable(shown.clone()))?;
        if bytes.len() as u64 > room {
            return Err(ReadStop::TooManyBytes(shown));
        }
        total += bytes.len() as u64;
        out.push((rel, bytes));
    }
    // two files can never share a key: a repeat would leave one of them out of the hash
    let mut keys: Vec<&str> = out.iter().map(|(rel, _)| rel.as_str()).collect();
    keys.sort_unstable();
    if let Some(w) = keys.windows(2).find(|w| w[0] == w[1]) {
        return Err(ReadStop::Unreadable(w[0].to_string()));
    }
    Ok(SkillRead {
        files: out,
        left_out: skipped,
    })
}

/// The files of the skill at `skill_dir` that count as the skill: `SKILL.md`, then every file the
/// staging walk keeps (what [`left_out`] names is skipped, with why, into `skipped`), under the
/// walk's rules, past `max` files a stop. The one rule for what a run stages and for what the skill-wide limits
/// count, at planning (the staged baseline) and at the copy-back (the real folder now,
/// [`counted_files`]).
fn retained_walk(
    skill_dir: &Path,
    skipped: &mut Vec<(String, LeftOut)>,
    max: usize,
) -> Result<Vec<PathBuf>, ReadStop> {
    let mut files = vec![skill_dir.join("SKILL.md")];
    walk_into(
        skill_dir,
        skill_dir,
        &mut files,
        &mut |rel, is_dir| {
            if rel == "SKILL.md" {
                return true;
            }
            match left_out(rel, is_dir) {
                Some(why) => {
                    skipped.push((rel.to_string(), why));
                    true
                }
                None => false,
            }
        },
        max,
    )?;
    Ok(files)
}

/// How many files [`counted_files`] walks before it stops: far past the skill's own cap, so a
/// skill that grew past it while a card waited is still counted (a deletion can bring it back),
/// yet a huge folder is never walked whole.
pub const COUNT_HARD_STOP: usize = 10 * MAX_HASHED_FILES;

/// [`retained_walk`] of the skill at `skill_dir` as it is now (no bytes read): the files the
/// skill-wide limits count. Not held to the staging cap (the limits are enforced on the count),
/// only to [`COUNT_HARD_STOP`]; a link or a folder that cannot be read still stops it.
pub fn counted_files(skill_dir: &Path) -> Result<Vec<PathBuf>, ReadStop> {
    retained_walk(skill_dir, &mut Vec::new(), COUNT_HARD_STOP)
}

/// `path` opened for reading only if it is, at the moment of the open, a regular file whose real
/// path is inside `real_root`: the last component is never followed (`O_NOFOLLOW`), the handle's
/// own type is checked (`fstat`), and a folder on the way swapped for a link since the walk is
/// caught by the handle's real path. `None` otherwise: the read fails closed.
#[cfg(unix)]
pub(crate) fn open_inside(path: &Path, real_root: &Path) -> Option<fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    let f = fs::OpenOptions::new()
        .read(true)
        // a FIFO swapped in is refused below, never waited on
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !f.metadata().ok()?.is_file() {
        return None;
    }
    fd_path(&f)?.starts_with(real_root).then_some(f)
}

#[cfg(not(unix))]
pub(crate) fn open_inside(_: &Path, _: &Path) -> Option<fs::File> {
    None
}

/// The real path of an open file, from the kernel.
#[cfg(target_os = "macos")]
fn fd_path(f: &fs::File) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::AsRawFd;
    let mut buf = vec![0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes into the buffer given.
    if unsafe { libc::fcntl(f.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr()) } == -1 {
        return None;
    }
    let len = buf.iter().position(|&b| b == 0)?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..len])))
}

#[cfg(target_os = "linux")]
fn fd_path(f: &fs::File) -> Option<PathBuf> {
    use std::os::unix::io::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", f.as_raw_fd())).ok()
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "linux"))))]
fn fd_path(_: &fs::File) -> Option<PathBuf> {
    None
}

/// A path under the skill as a key, built from its components and never rewritten: `None` for a
/// name that is not UTF-8 or holds a separator character (a `\` in a Unix name would otherwise
/// collide with a nested path), so such a skill has no hash and asks every time.
fn lossless_rel(rel: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for c in rel.components() {
        let name = c.as_os_str().to_str()?;
        if name.contains(['/', '\\']) {
            return None;
        }
        parts.push(name);
    }
    Some(parts.join("/"))
}

/// A skill's covered files by path and digest (`plugin_store::digest32`): what the user approved,
/// kept per file so that one file's change can be told from another's.
pub type Manifest = std::collections::BTreeMap<String, String>;

/// The manifest of the bytes [`covered_files`] read.
pub fn manifest_of(files: &Covered) -> Manifest {
    files
        .iter()
        .map(|(rel, bytes)| (rel.clone(), crate::plugin_store::digest32(bytes)))
        .collect()
}

/// What the user trusts of a skill that uses no secret (ADR 2026-12-02, addendum "an enabled skill
/// without secrets runs without a card"): the digest of its [`Manifest`], whatever the arguments
/// and the files a run reads. Editing `SKILL.md` or anything in `scripts/` changes it.
pub fn content_hash(manifest: &Manifest) -> String {
    let mut buf = String::new();
    for (rel, digest) in manifest {
        buf.push_str(&format!("{rel}\0{digest}\n"));
    }
    crate::plugin_store::sha256_hex(buf.as_bytes())
}

/// Does `path` lie inside one of `skill_dirs` (the skill folders Writer lists), and which script
/// of which skill is it: the folder and the path under it. The seam of the shell gate: "a shell
/// call that runs a file in a skill folder is refused, with the redirect to `skill_run`". Pure
/// over paths: the caller resolves a relative path against the command's directory first.
pub fn within<'a>(skill_dirs: &'a [PathBuf], path: &Path) -> Option<(&'a Path, String)> {
    skill_dirs.iter().find_map(|d| {
        let rel = path.strip_prefix(d).ok()?;
        let text = rel.to_str()?.replace('\\', "/");
        (!text.is_empty()).then_some((d.as_path(), text))
    })
}

// ---- recognising a skill's script in a `run_python` call --------------------------------------
// (ADR 2026-12-02, addendum 2026-12-03). Pure over the skill folders Writer lists and literal-based:
// the code is never evaluated, a path built at run time is simply no match. The shell gate asks
// the same functions; the cases are one table, `shared/skill-script-vectors.json`.

/// How a `run_python` call named a skill's script.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The call's `code` is the script's text (line endings and trailing whitespace aside).
    SameText,
    /// The call points at the file or its folder: an entry of `files`, or a string literal of the
    /// code (a path, a command, the parts of a path joined, a folder put on `sys.path`).
    Reference,
}

/// A skill's script a call runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Recognised<'a> {
    /// The skill's folder, one of the list asked.
    pub dir: &'a Path,
    /// The script under it (`scripts/run.py`); `None` for a reference to its `scripts/` folder (an
    /// import path), where the code names no file.
    pub script: Option<String>,
    pub via: Via,
}

/// What the agent reads when a call runs a skill's script by reference: nothing ran.
pub fn redirect(name: &str, script: Option<&str>) -> String {
    format!(
        "This runs `{name}`'s script: call skill_run skill=`{name}` script=`{}` args=[…]",
        script.unwrap_or("scripts/<file>.py")
    )
}

/// The first line of the result of a call that was the text of a skill's script.
pub fn ran_as(name: &str, script: &str) -> String {
    format!("Ran as skill_run of `{name}` (`{script}`); call skill_run next time.")
}

/// The first line of the result of a call that was a skill's script and now waits on the skill's
/// card: nothing ran yet.
pub fn waiting_on_card(name: &str, script: &str) -> String {
    format!(
        "This is `{name}`'s script (`{script}`): it runs as skill_run once the user approves the card. Do not call again: when they approve, Writer runs it and tells you the output in a message."
    )
}

/// The first line of the result of a call that was a skill's script and `skill_run`'s own path
/// refused (a secret not granted, the network off, files that changed): nothing ran.
pub fn refused_by_skill_run(name: &str, script: &str, message: &str) -> String {
    format!(
        "Not run: `{name}`'s script (`{script}`) goes through skill_run, which refused it: {message}"
    )
}

/// The refusal for a skill that is switched off.
pub fn switched_off(name: &str) -> String {
    format!("`{name}` is switched off in Settings > Agent > Skills")
}

/// `text` as the comparison reads it: `\n` line ends, no trailing whitespace on a line or at the
/// end.
fn normal(text: &str) -> String {
    let unified = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = unified.split('\n').map(str::trim_end).collect();
    lines.join("\n").trim_end().to_string()
}

/// The normalised-text digest of a script file, by (path, modified time, size): a call reads a
/// file again only when it changed, so looking at every call of an agent costs one directory
/// listing per skill, not a read of every script.
static DIGESTS: std::sync::Mutex<Option<DigestTable>> = std::sync::Mutex::new(None);

/// The most files whose digest is kept; the table starts again past it.
const MAX_DIGESTS: usize = 4096;

fn digest_of(text: &str) -> String {
    crate::plugin_store::sha256_hex(normal(text).as_bytes())
}

/// Path to (stamp of the file when read, digest).
type DigestTable = std::collections::HashMap<PathBuf, (Stamp, String)>;

/// What says a file is the one that was read: modified time, size and (where the system tells)
/// the change time, which an in-place rewrite that restores the modified time still moves.
type Stamp = (std::time::SystemTime, u64, i128);

/// A file modified within this long of now is not cached: a second rewrite in the same clock
/// tick would carry the same stamp.
const FRESH: std::time::Duration = std::time::Duration::from_secs(2);

fn stamp_of(meta: &fs::Metadata) -> Option<Stamp> {
    #[cfg(unix)]
    let changed = {
        use std::os::unix::fs::MetadataExt;
        i128::from(meta.ctime()) * 1_000_000_000 + i128::from(meta.ctime_nsec())
    };
    #[cfg(not(unix))]
    let changed = 0;
    Some((meta.modified().ok()?, meta.len(), changed))
}

fn script_digest(skill_dir: &Path, rel: &str, file: &Path) -> Option<String> {
    let stamp = stamp_of(&fs::metadata(file).ok()?)?;
    let mut table = DIGESTS.lock().unwrap_or_else(|p| p.into_inner());
    let table = table.get_or_insert_with(Default::default);
    if let Some((was, d)) = table.get(file) {
        if *was == stamp {
            return Some(d.clone());
        }
    }
    let digest = digest_of(&resolve_script(skill_dir, rel).ok()?.text);
    let fresh = stamp.0.elapsed().map_or(true, |age| age < FRESH);
    if !fresh {
        if table.len() >= MAX_DIGESTS {
            table.clear();
        }
        table.insert(file.to_path_buf(), (stamp, digest.clone()));
    }
    Some(digest)
}

/// Every skill whose script is exactly `code` ([`normal`]ised), in the order of `dirs`, then of
/// the script's path: two skills may hold a copy, and the caller picks the one it can use.
pub fn same_text<'a>(dirs: &'a [PathBuf], code: &str) -> Vec<Recognised<'a>> {
    let want = normal(code);
    if want.is_empty() {
        return Vec::new();
    }
    let digest = digest_of(code);
    let mut found = Vec::new();
    for dir in dirs {
        let mut files = Vec::new();
        if walk(&dir.join("scripts"), &mut files).is_none() {
            continue;
        }
        for f in &files {
            let Some(rel) = f
                .strip_prefix(dir)
                .ok()
                .and_then(Path::to_str)
                .map(|r| r.replace('\\', "/"))
            else {
                continue;
            };
            // a file shorter than the text cannot normalise to it: no read
            let long_enough = fs::metadata(f).is_ok_and(|m| m.len() >= want.len() as u64);
            if python_only(&rel).is_ok()
                && long_enough
                && script_digest(dir, &rel, f).as_deref() == Some(digest.as_str())
            {
                found.push(Recognised {
                    dir: dir.as_path(),
                    script: Some(rel),
                    via: Via::SameText,
                });
            }
        }
    }
    found
}

/// What [`tokens`] tells of Python code: a string literal (`None` for an f-string with a field,
/// which builds what is not read), a connector that can join literals (`/ + , )`), or anything else.
enum Tok {
    Str(Option<String>),
    Op(char),
    Other,
}

fn is_prefix(word: &str) -> bool {
    word.len() <= 2
        && word
            .chars()
            .all(|c| matches!(c.to_ascii_lowercase(), 'r' | 'b' | 'u' | 'f'))
}

/// The string literal that starts at `c[at]` (the quote), its end and text.
fn read_string(c: &[char], at: usize, prefix: &str) -> (usize, Tok) {
    let raw = prefix.to_ascii_lowercase().contains('r');
    let fmt = prefix.to_ascii_lowercase().contains('f');
    let q = c[at];
    let triple = c.get(at + 1) == Some(&q) && c.get(at + 2) == Some(&q);
    let mut j = at + if triple { 3 } else { 1 };
    let (mut text, mut hole) = (String::new(), false);
    while j < c.len() {
        if c[j] == '\\' && j + 1 < c.len() {
            match (raw, c[j + 1]) {
                (false, '\\' | '\'' | '"') => text.push(c[j + 1]),
                _ => {
                    text.push('\\');
                    text.push(c[j + 1]);
                }
            }
            j += 2;
        } else if c[j] == q && (!triple || (c.get(j + 1) == Some(&q) && c.get(j + 2) == Some(&q))) {
            j += if triple { 3 } else { 1 };
            break;
        } else if !triple && c[j] == '\n' {
            break; // an unterminated literal ends with its line
        } else {
            hole |= fmt && c[j] == '{';
            text.push(c[j]);
            j += 1;
        }
    }
    (j, Tok::Str((!hole).then_some(text)))
}

fn tokens(code: &str) -> Vec<Tok> {
    let c: Vec<char> = code.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        match c[i] {
            '#' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '"' | '\'' => {
                let (end, tok) = read_string(&c, i, "");
                out.push(tok);
                i = end;
            }
            ch if ch.is_alphanumeric() || ch == '_' => {
                let mut end = i;
                while end < c.len() && (c[end].is_alphanumeric() || c[end] == '_') {
                    end += 1;
                }
                let word: String = c[i..end].iter().collect();
                if end < c.len() && (c[end] == '"' || c[end] == '\'') && is_prefix(&word) {
                    let (end, tok) = read_string(&c, end, &word);
                    out.push(tok);
                    i = end;
                } else {
                    out.push(Tok::Other);
                    i = end;
                }
            }
            ch @ ('/' | '+' | ',' | ')') => {
                out.push(Tok::Op(ch));
                i += 1;
            }
            ch if ch.is_whitespace() => i += 1,
            _ => {
                out.push(Tok::Other);
                i += 1;
            }
        }
    }
    out
}

/// The longest run of literals that one expression joins: `Path("a") / "b"`, `Path("a", "b")`,
/// `os.path.join("a", "b")`, `"a" + "b"`. Each run is its parts with the text that joins each to
/// the next (`/`, or nothing for `+`).
fn runs(code: &str) -> Vec<(Vec<String>, Vec<&'static str>)> {
    let mut found = Vec::new();
    let (mut parts, mut joins): (Vec<String>, Vec<&'static str>) = (Vec::new(), Vec::new());
    let (mut pending, mut paren) = (None, false);
    let mut flush = |parts: &mut Vec<String>, joins: &mut Vec<&'static str>| {
        if !parts.is_empty() {
            found.push((std::mem::take(parts), std::mem::take(joins)));
        }
    };
    for t in tokens(code) {
        match t {
            Tok::Str(Some(s)) => {
                match pending.take() {
                    Some(j) if !parts.is_empty() => joins.push(j),
                    _ => flush(&mut parts, &mut joins),
                }
                paren = false;
                parts.push(s);
            }
            Tok::Op(')') if pending.is_none() && !paren && !parts.is_empty() => paren = true,
            Tok::Op(ch @ ('/' | '+' | ',')) if pending.is_none() && !parts.is_empty() => {
                pending = Some(if ch == '+' { "" } else { "/" });
                paren = false;
            }
            _ => {
                pending = None;
                paren = false;
                flush(&mut parts, &mut joins);
            }
        }
    }
    flush(&mut parts, &mut joins);
    found
}

/// The most parts of one expression that are tried joined, from any start.
const MAX_RUN: usize = 16;

/// Every text of `code` that may name a file: each literal, each word of a literal (a command
/// line: `python scripts/run.py`), and the parts of a joined expression put together from any part
/// to any later one.
fn candidates(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    for (parts, joins) in runs(code) {
        for part in &parts {
            out.extend(
                part.split_whitespace()
                    .map(|w| w.trim_matches(['"', '\'']).to_string()),
            );
            out.push(part.clone());
        }
        let n = parts.len().min(MAX_RUN);
        for from in 0..n {
            let mut joined = parts[from].clone();
            for to in from + 1..n {
                joined.push_str(joins[to - 1]);
                joined.push_str(&parts[to]);
                out.push(joined.clone());
            }
        }
    }
    out
}

/// `code` reduced to what the recogniser reads of it: every text that may name a file
/// ([`candidates`]), one quoted line each, at most `max` bytes. For a call too large for the
/// socket: the app can still tell a reference from it (never the same text, which is the
/// whole script).
pub fn literals_only(code: &str, max: usize) -> String {
    let mut out = String::new();
    let mut seen = std::collections::HashSet::new();
    for c in candidates(code) {
        if !seen.insert(c.clone()) {
            continue;
        }
        let line = serde_json::to_string(&c).unwrap_or_default();
        if out.len() + line.len() + 1 > max {
            break;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// `path` with `.` and `..` resolved by text (nothing is read, no link followed): the same
/// reading of a path the shell gate gives it.
pub(crate) fn lexical(path: &Path) -> PathBuf {
    use std::path::Component::{CurDir, Normal, ParentDir, Prefix, RootDir};
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            CurDir => {}
            ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            Normal(p) => out.push(p),
            RootDir | Prefix(_) => out.push(c.as_os_str()),
        }
    }
    out
}

/// The skill script (or `scripts/` folder) the text `named` points at: relative to the vault, as
/// the sandbox shows the vault (`vault/...`), or absolute; through [`within`].
fn pointed_at<'a>(
    dirs: &'a [PathBuf],
    vault: &Path,
    named: &str,
) -> Option<(&'a Path, Option<String>)> {
    if named.is_empty() || named.len() > 1024 || named.contains('\0') {
        return None;
    }
    let sandboxed = named.strip_prefix("vault/");
    [Some(named), sandboxed]
        .into_iter()
        .flatten()
        .find_map(|t| {
            let p = Path::new(t);
            let abs = lexical(&if p.is_absolute() {
                p.to_path_buf()
            } else {
                vault.join(p)
            });
            let (dir, rel) = within(dirs, &abs)?;
            if rel == "scripts" {
                return Some((dir, None));
            }
            (plain(&rel) && python_only(&rel).is_ok()).then_some((dir, Some(rel)))
        })
}

/// A skill's script (or its `scripts/` folder) the call refers to: an entry of `files` (vault
/// relative) or a literal of `code` ([`candidates`]); the first file, else the first folder.
pub fn references<'a>(
    dirs: &'a [PathBuf],
    vault: &Path,
    code: &str,
    files: &[String],
) -> Option<Recognised<'a>> {
    let mut hits = files
        .iter()
        .cloned()
        .chain(candidates(code))
        .filter_map(|named| pointed_at(dirs, vault, &named));
    // a file beats a folder: `Path("a") / "scripts" / "run.py"` also names `scripts/` on the way
    let first = hits.next()?;
    let (dir, script) = if first.1.is_some() {
        first
    } else {
        hits.find(|h| h.1.is_some()).unwrap_or(first)
    };
    Some(Recognised {
        dir,
        script,
        via: Via::Reference,
    })
}

/// The skill scripts a `run_python` call runs, in the vault `vault`: every skill that holds the
/// same text, else the one a reference names (at most one). `dirs` are the skill folders Writer
/// lists (canonical).
pub fn recognise<'a>(
    dirs: &'a [PathBuf],
    vault: &Path,
    code: &str,
    files: &[String],
) -> Vec<Recognised<'a>> {
    let same = same_text(dirs, code);
    if !same.is_empty() {
        return same;
    }
    references(dirs, vault, code, files).into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name the walk skips is refused as a data write whatever the ignored-folder setting says:
    /// it would never be staged or counted again.
    #[test]
    fn a_walk_skipped_name_is_never_written_as_data() {
        let policy = crate::code_files::Policy {
            ignored_folders: Default::default(),
            ..Default::default()
        };
        crate::code_files::with_policy_for_test(policy, || {
            for rel in [
                "references/__pycache__/x.txt",
                "assets/.DS_Store",
                "references/sub/.gitkeep",
            ] {
                assert!(data_write_refusal(rel).is_some(), "{rel}");
            }
            assert_eq!(data_write_refusal("references/x.txt"), None);
        });
    }

    fn skill(t: &Path) -> PathBuf {
        let d = t.join("a-skill");
        fs::create_dir_all(d.join("scripts")).unwrap();
        fs::write(
            d.join("SKILL.md"),
            "---\nname: a-skill\ndescription: x\n---\n",
        )
        .unwrap();
        fs::write(d.join("scripts/run.py"), "print(1)\n").unwrap();
        d.canonicalize().unwrap()
    }

    #[test]
    fn only_python_runs_and_the_finding_says_so() {
        assert!(python_only("scripts/run.py").is_ok());
        assert!(python_only("scripts/RUN.PY").is_ok());
        for bad in [
            "scripts/run.sh",
            "scripts/run",
            "scripts/run.py.txt",
            "x.js",
        ] {
            let f = python_only(bad).unwrap_err();
            assert_eq!(f.message, NOT_PYTHON, "{bad}");
        }
    }

    #[test]
    fn a_script_is_a_plain_python_file_inside_the_skill() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let s = resolve_script(&d, "scripts/run.py").unwrap();
        assert_eq!(s.text, "print(1)\n");
        for bad in [
            "run.py",
            "scripts/../SKILL.md",
            "scripts//run.py",
            "scripts/.hidden.py",
            "/etc/passwd",
            "scripts/none.py",
            "scripts\\run.py",
            "references/run.py",
        ] {
            assert!(resolve_script(&d, bad).is_err(), "{bad}");
        }
        assert_eq!(
            resolve_script(&d, "scripts/run.sh").unwrap_err(),
            NOT_PYTHON,
            "the finding text for a script that is not Python"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_skill_is_not_a_script() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("evil.py"), "print('out')").unwrap();
        std::os::unix::fs::symlink(out.path().join("evil.py"), d.join("scripts/link.py")).unwrap();
        std::os::unix::fs::symlink(out.path(), d.join("scripts/dir")).unwrap();
        assert!(resolve_script(&d, "scripts/link.py").is_err());
        assert!(resolve_script(&d, "scripts/dir/evil.py").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_inside_the_skill_is_refused_too_because_the_hash_would_not_read_what_runs() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::create_dir_all(d.join("assets")).unwrap();
        fs::write(d.join("assets/run.py"), "print('assets')").unwrap();
        std::os::unix::fs::symlink("../assets/run.py", d.join("scripts/linked.py")).unwrap();
        std::os::unix::fs::symlink("../assets", d.join("scripts/folder")).unwrap();
        let e = resolve_script(&d, "scripts/linked.py").unwrap_err();
        assert!(e.contains("is a link"), "{e}");
        assert!(resolve_script(&d, "scripts/folder/run.py").is_err());
        // and a link in scripts/ means no hash at all, so no remembered approval
        assert_eq!(covered_files(&d), None);
    }

    #[cfg(unix)]
    #[test]
    fn generated_cache_and_finder_junk_are_not_covered_measured_or_hashed() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let before = manifest_of(&covered_files(&d).unwrap());
        fs::create_dir_all(d.join("scripts/__pycache__")).unwrap();
        fs::write(
            d.join("scripts/__pycache__/run.cpython-312.pyc"),
            vec![7u8; 9000],
        )
        .unwrap();
        fs::write(d.join("scripts/.DS_Store"), vec![0u8; 9000]).unwrap();
        fs::write(d.join("scripts/.gitkeep"), "").unwrap();
        let m = manifest_of(&covered_files(&d).unwrap());
        assert_eq!(
            m, before,
            "cache and junk change neither the files nor the hash"
        );
        assert!(m
            .keys()
            .all(|k| !k.contains("__pycache__") && !k.contains(".DS_Store")));
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_folder_stops_the_read_while_a_missing_one_is_empty() {
        use std::os::unix::fs::PermissionsExt;
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        // a skill without references/ has nothing there, not a stop
        let read = skill_files(&d).unwrap();
        let rels: Vec<&str> = read.files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(rels, ["SKILL.md", "scripts/run.py"]);
        assert!(read.left_out.is_empty());
        // a folder that exists but cannot be read is a stop, not an empty subtree
        let at = d.join("references");
        fs::create_dir_all(&at).unwrap();
        fs::set_permissions(&at, fs::Permissions::from_mode(0o000)).unwrap();
        let got = skill_files(&d);
        fs::set_permissions(&at, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(got.unwrap_err(), ReadStop::Unreadable("references".into()));
    }

    /// A folder that can be listed but not entered (no search permission): its subfolder exists
    /// and still cannot be read. That is a stop, never a missing folder, or a part of the skill
    /// would be staged and hashed as the whole.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_entered_stops_the_read() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root enters any folder
        }
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::create_dir_all(d.join("references/sub")).unwrap();
        fs::write(d.join("references/sub/t.md"), "x").unwrap();
        fs::set_permissions(d.join("references"), fs::Permissions::from_mode(0o600)).unwrap();
        let got = skill_files(&d);
        fs::set_permissions(d.join("references"), fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            matches!(&got, Err(ReadStop::Unreadable(p)) if p == "references/sub"),
            "{:?}",
            got.map(|r| r.files.len())
        );
        assert!(skill_files(&d).is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_skill_md_is_not_read_whole() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let out = tempfile::tempdir().unwrap();
        fs::write(
            out.path().join("SKILL.md"),
            "---\nname: tool\ndescription: x\n---\n",
        )
        .unwrap();
        fs::remove_file(d.join("SKILL.md")).unwrap();
        std::os::unix::fs::symlink(out.path().join("SKILL.md"), d.join("SKILL.md")).unwrap();
        assert_eq!(
            covered_files(&d),
            None,
            "a link is never followed into the hash"
        );
    }

    #[test]
    fn an_oversized_file_is_refused_without_a_hash() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::write(
            d.join("scripts/big.bin"),
            vec![0u8; (MAX_HASHED_BYTES + 1) as usize],
        )
        .unwrap();
        assert_eq!(covered_files(&d), None);
    }

    #[test]
    fn two_paths_that_would_share_a_key_leave_the_skill_unhashed() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        assert!(covered_files(&d).is_some());
        // `a\b.py` (one file, a backslash in its name) and `a/b.py` normalised to the same key
        fs::create_dir_all(d.join("scripts/a")).unwrap();
        fs::write(d.join("scripts/a/b.py"), "print(1)").unwrap();
        fs::write(d.join("scripts/a\\b.py"), "print(2)").unwrap();
        assert_eq!(covered_files(&d), None, "fail closed: no hash");
    }

    #[test]
    fn the_content_hash_is_the_skills_files_and_nothing_a_run_adds() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let hash = |d: &Path| content_hash(&manifest_of(&covered_files(d).unwrap()));
        let c = hash(&d);
        assert_eq!(c, hash(&d));
        // a file outside SKILL.md and scripts/ is not part of it; either of those is
        fs::create_dir_all(d.join("references")).unwrap();
        fs::write(d.join("references/n.md"), "n").unwrap();
        assert_eq!(c, hash(&d));
        fs::write(d.join("scripts/run.py"), "print(2)\n").unwrap();
        assert_ne!(c, hash(&d));
        // the manifest tells which file changed
        let m = manifest_of(&covered_files(&d).unwrap());
        fs::write(d.join("scripts/other.py"), "x\n").unwrap();
        let m2 = manifest_of(&covered_files(&d).unwrap());
        assert_eq!(m2.len(), m.len() + 1);
        assert!(m2.keys().all(|k| is_covered(k)));
        assert_eq!(m2["SKILL.md"], m["SKILL.md"]);
        // too big to read whole: no manifest
        for i in 0..=MAX_HASHED_FILES {
            fs::write(d.join(format!("scripts/s{i}.py")), "x").unwrap();
        }
        assert_eq!(covered_files(&d), None);
    }

    /// A run reads the whole folder once (ADR 2026-12-12 addendum 2026-12-15): `SKILL.md` first,
    /// every other folder kept, and its covered part is exactly what the trust hash reads, so a
    /// change under `references/` alone leaves the hash as it was.
    #[test]
    fn a_runs_read_is_the_whole_folder_and_its_covered_part_is_the_hash() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::create_dir_all(d.join("references/deep")).unwrap();
        fs::create_dir_all(d.join("assets")).unwrap();
        fs::write(d.join("references/table.md"), "| a |\n").unwrap();
        fs::write(d.join("references/deep/b.md"), "b").unwrap();
        fs::write(d.join("assets/logo.png"), [0u8, 159, 146, 150]).unwrap();
        let all = skill_files(&d).unwrap();
        assert!(all.left_out.is_empty());
        let rels: Vec<&str> = all.files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(
            rels,
            [
                "SKILL.md",
                "assets/logo.png",
                "references/deep/b.md",
                "references/table.md",
                "scripts/run.py"
            ]
        );
        assert_eq!(covered_of(&all.files), covered_files(&d).unwrap());
        let hash =
            |d: &Path| content_hash(&manifest_of(&covered_of(&skill_files(d).unwrap().files)));
        let before = hash(&d);
        assert_eq!(
            before,
            content_hash(&manifest_of(&covered_files(&d).unwrap()))
        );
        fs::write(d.join("references/table.md"), "| a |\n| b |\n").unwrap();
        assert_eq!(before, hash(&d), "data is not in the trust");
    }

    /// Review round (2026-12-15): outside `scripts/`, what the vault view hides (a git clone's
    /// `.git/` past the file cap, a `.venv/` holding a link, `.gitignore`, `node_modules/`, a
    /// secret name) and code are left out, not refused, uncounted and unread; the hash is the same
    /// as without them.
    #[cfg(unix)]
    #[test]
    fn what_the_vault_hides_and_code_outside_scripts_are_left_out_not_refused() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let before = content_hash(&manifest_of(&covered_files(&d).unwrap()));
        fs::create_dir_all(d.join(".git/objects")).unwrap();
        for i in 0..=MAX_HASHED_FILES {
            fs::write(d.join(format!(".git/objects/o{i}")), "x").unwrap();
        }
        fs::create_dir_all(d.join(".venv/bin")).unwrap();
        std::os::unix::fs::symlink("/usr/bin/python3", d.join(".venv/bin/python")).unwrap();
        fs::write(d.join(".gitignore"), "x").unwrap();
        fs::create_dir_all(d.join("node_modules/a")).unwrap();
        fs::write(d.join("node_modules/a/i.js"), "x").unwrap();
        fs::create_dir_all(d.join("references")).unwrap();
        fs::create_dir_all(d.join("assets")).unwrap();
        fs::write(d.join("references/password-policy.md"), "x").unwrap();
        fs::write(d.join("references/x.py"), "print(1)").unwrap();
        fs::write(d.join("assets/app.pyz"), [0u8, 1]).unwrap();
        fs::write(d.join("assets/lib.zip"), [0u8, 1]).unwrap();
        fs::write(d.join("assets/x.so"), [0u8, 1]).unwrap();
        fs::write(d.join("assets/logo.png"), [0u8, 1]).unwrap();
        let read = skill_files(&d).unwrap();
        let rels: Vec<&str> = read.files.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(
            rels,
            [
                "SKILL.md",
                "assets/lib.zip",
                "assets/logo.png",
                "scripts/run.py"
            ]
        );
        let left: Vec<(&str, LeftOut)> = read
            .left_out
            .iter()
            .map(|(r, w)| (r.as_str(), *w))
            .collect();
        assert_eq!(
            left,
            [
                (".git", LeftOut::Hidden),
                (".gitignore", LeftOut::Hidden),
                (".venv", LeftOut::Hidden),
                ("assets/app.pyz", LeftOut::Code),
                ("assets/x.so", LeftOut::Code),
                ("node_modules", LeftOut::Hidden),
                ("references/password-policy.md", LeftOut::Hidden),
                ("references/x.py", LeftOut::Code),
            ]
        );
        assert_eq!(
            before,
            content_hash(&manifest_of(&covered_of(&read.files))),
            "the trust hash is byte for byte the same"
        );
        assert_eq!(
            before,
            content_hash(&manifest_of(&covered_files(&d).unwrap()))
        );
        // under scripts/ nothing is left out: a hidden file there is staged, then refused
        fs::write(d.join("scripts/.hidden"), "x").unwrap();
        let read = skill_files(&d).unwrap();
        assert!(read.files.iter().any(|(r, _)| r == "scripts/.hidden"));
        assert!(staged(&read)
            .unwrap_err()
            .contains("hidden or secret-named"));
    }

    #[cfg(unix)]
    #[test]
    fn a_runs_read_stops_on_a_visible_link_and_names_the_cap() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::create_dir_all(d.join("references")).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", d.join("references/hosts")).unwrap();
        assert_eq!(
            skill_files(&d).unwrap_err(),
            ReadStop::Link("references/hosts".into()),
            "a link outside scripts/ too"
        );
        // the covered read is not affected: the trust of other callers stays as it was
        assert!(covered_files(&d).is_some());
        fs::remove_file(d.join("references/hosts")).unwrap();
        for i in 0..MAX_HASHED_FILES {
            fs::write(d.join(format!("references/r{i:03}.md")), "x").unwrap();
        }
        let stop = skill_files(&d).unwrap_err();
        assert_eq!(stop, ReadStop::TooManyFiles("references/r199.md".into()));
        assert!(
            stop.message().contains("references/r199.md"),
            "{}",
            stop.message()
        );
    }

    /// The open checks again what the walk saw: a file, or a folder on the way, swapped for a link
    /// after the walk is not read (`O_NOFOLLOW`, and the handle's real path inside the skill).
    #[cfg(unix)]
    #[test]
    fn a_file_or_folder_swapped_for_a_link_after_the_walk_is_not_read() {
        let t = tempfile::tempdir().unwrap();
        // the real root, as `read_files` passes it (macOS's TMPDIR is under the `/var` link)
        let d = skill(&t.path().canonicalize().unwrap());
        let out = tempfile::tempdir().unwrap();
        let out = out.path().canonicalize().unwrap();
        fs::create_dir_all(out.join("sub")).unwrap();
        fs::write(out.join("evil.md"), "evil").unwrap();
        fs::write(out.join("sub/t.md"), "evil").unwrap();
        fs::create_dir_all(d.join("references/sub")).unwrap();
        fs::write(d.join("references/t.md"), "ok").unwrap();
        assert!(open_inside(&d.join("references/t.md"), &d).is_some());
        // the file swapped for a link
        fs::remove_file(d.join("references/t.md")).unwrap();
        std::os::unix::fs::symlink(out.join("evil.md"), d.join("references/t.md")).unwrap();
        assert!(open_inside(&d.join("references/t.md"), &d).is_none());
        // a folder on the way swapped for a link out of the skill
        fs::remove_dir_all(d.join("references/sub")).unwrap();
        std::os::unix::fs::symlink(out.join("sub"), d.join("references/sub")).unwrap();
        assert!(open_inside(&d.join("references/sub/t.md"), &d).is_none());
        // a FIFO is never waited on
        let fifo = d.join("references/pipe");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(open_inside(&fifo, &d).is_none());
    }

    #[test]
    fn a_path_in_a_skill_folder_is_found_for_the_shell_gate() {
        let dirs = vec![
            PathBuf::from("/v/.agents/skills/x"),
            PathBuf::from("/h/.claude/skills/y"),
        ];
        let (dir, rel) = within(&dirs, Path::new("/v/.agents/skills/x/scripts/run.py")).unwrap();
        assert_eq!(dir, Path::new("/v/.agents/skills/x"));
        assert_eq!(rel, "scripts/run.py");
        assert!(within(&dirs, Path::new("/v/.agents/skills/xy/scripts/run.py")).is_none());
        assert!(within(&dirs, Path::new("/v/notes/a.py")).is_none());
        assert!(within(&dirs, Path::new("/h/.claude/skills/y")).is_none());
    }

    #[test]
    fn a_skill_says_it_needs_the_network_in_its_metadata() {
        let mut m = std::collections::BTreeMap::new();
        assert!(!declares_online(&m));
        m.insert(NETWORK_KEY.to_string(), "online".to_string());
        assert!(declares_online(&m));
        m.insert(NETWORK_KEY.to_string(), "offline".to_string());
        assert!(!declares_online(&m));
    }
    #[derive(serde::Deserialize)]
    struct Vectors {
        vault: String,
        #[serde(rename = "skillDirs")]
        skill_dirs: Vec<PathBuf>,
        vectors: Vec<Vector>,
    }
    #[derive(serde::Deserialize)]
    struct Vector {
        name: String,
        code: String,
        #[serde(default)]
        files: Vec<String>,
        expect: Option<Expect>,
    }
    #[derive(serde::Deserialize)]
    struct Expect {
        dir: PathBuf,
        script: Option<String>,
    }

    /// The one table of what a call may name (`shared/skill-script-vectors.json`, also the shell
    /// gate's): a reference by file, path parts, command line, import path or `files` entry is
    /// found; a path built at run time, a comment, a data file of the skill is not.
    #[test]
    fn the_vectors_say_which_references_name_a_skill_script() {
        let v: Vectors =
            serde_json::from_str(include_str!("../../shared/skill-script-vectors.json")).unwrap();
        assert!(v.vectors.len() >= 30);
        for case in &v.vectors {
            let got = references(&v.skill_dirs, Path::new(&v.vault), &case.code, &case.files);
            match (&case.expect, got) {
                (None, None) => {}
                (Some(e), Some(g)) => {
                    assert_eq!(g.dir, e.dir, "{}", case.name);
                    assert_eq!(g.script, e.script, "{}", case.name);
                    assert_eq!(g.via, Via::Reference, "{}", case.name);
                }
                (e, g) => panic!("{}: expected {:?}, got {g:?}", case.name, e.is_some()),
            }
        }
    }

    #[test]
    fn the_same_text_is_a_match_only_to_the_line_endings_and_trailing_whitespace() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        fs::write(d.join("scripts/two.py"), "a = 1\nprint(a)\n").unwrap();
        let dirs = vec![d.clone()];
        let got = same_text(&dirs, "a = 1\r\nprint(a)   \r\n\r\n").remove(0);
        assert_eq!(got.script.as_deref(), Some("scripts/two.py"));
        assert_eq!(got.dir, d.as_path());
        assert_eq!(got.via, Via::SameText);
        assert_eq!(same_text(&dirs, "print(1)").len(), 1);
        // an edited copy, a prefix, an indent, a comment more: the agent's own code
        for edited in [
            "print(2)",
            "print(1)\nprint(2)",
            "# note\nprint(1)",
            " print(1)",
            "print(1",
            "",
            "   \n",
        ] {
            assert!(same_text(&dirs, edited).is_empty(), "{edited:?}");
        }
        // only a Python file of scripts/
        fs::write(d.join("scripts/run.sh"), "echo hi\n").unwrap();
        fs::write(d.join("references.py"), "x = 1\n").unwrap();
        assert!(same_text(&dirs, "echo hi").is_empty());
        assert!(same_text(&dirs, "x = 1").is_empty());
    }

    #[test]
    fn recognise_prefers_the_same_text_and_falls_back_to_a_reference() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        let dirs = vec![d.clone()];
        let vault = t.path();
        let same = recognise(&dirs, vault, "print(1)\n", &[]).remove(0);
        assert_eq!(same.via, Via::SameText);
        let code = format!("exec(open({:?}).read())", d.join("scripts/run.py"));
        let by_ref = recognise(&dirs, vault, &code, &[]).remove(0);
        assert_eq!(by_ref.via, Via::Reference);
        assert_eq!(by_ref.script.as_deref(), Some("scripts/run.py"));
        assert!(recognise(&dirs, vault, "print(3)", &[]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_with_a_link_in_scripts_is_never_matched_by_its_text() {
        let t = tempfile::tempdir().unwrap();
        let d = skill(t.path());
        std::os::unix::fs::symlink("/etc/hosts", d.join("scripts/link.py")).unwrap();
        assert!(same_text(&[d], "print(1)").is_empty());
    }

    #[test]
    fn the_messages_are_the_adrs_words() {
        assert_eq!(
            redirect("jira", Some("scripts/run.py")),
            "This runs `jira`'s script: call skill_run skill=`jira` script=`scripts/run.py` args=[…]"
        );
        assert!(redirect("jira", None).contains("script=`scripts/<file>.py`"));
        assert_eq!(
            ran_as("jira", "scripts/run.py"),
            "Ran as skill_run of `jira` (`scripts/run.py`); call skill_run next time."
        );
        assert!(waiting_on_card("jira", "scripts/run.py").starts_with(
            "This is `jira`'s script (`scripts/run.py`): it runs as skill_run once the user approves the card."
        ));
        assert_eq!(
            refused_by_skill_run("jira", "scripts/run.py", "boom"),
            "Not run: `jira`'s script (`scripts/run.py`) goes through skill_run, which refused it: boom"
        );
        assert_eq!(
            switched_off("jira"),
            "`jira` is switched off in Settings > Agent > Skills"
        );
    }

    #[test]
    fn two_copies_are_both_found_and_a_change_is_seen_through_the_digest_cache() {
        let t = tempfile::tempdir().unwrap();
        let a = skill(t.path());
        let b = t.path().join("b-skill");
        fs::create_dir_all(b.join("scripts")).unwrap();
        fs::write(b.join("scripts/run.py"), "print(1)\n").unwrap();
        let b = b.canonicalize().unwrap();
        let dirs = vec![a.clone(), b.clone()];
        let found = same_text(&dirs, "print(1)");
        assert_eq!(
            found.iter().map(|r| r.dir).collect::<Vec<_>>(),
            [a.as_path(), b.as_path()]
        );
        // a script edited since the last look (another size) is not the old text, cached or not
        fs::write(a.join("scripts/run.py"), "print(1)\nprint(2)\n").unwrap();
        let found = same_text(&dirs, "print(1)");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].dir, b.as_path());
    }

    #[test]
    fn literals_only_keeps_exactly_what_the_recogniser_reads() {
        let dirs = vec![PathBuf::from("/v/.agents/skills/x")];
        let vault = Path::new("/v");
        for code in [
            "exec(open('.agents/skills/x/scripts/run.py').read())",
            "from pathlib import Path\nexec(Path('.agents', 'skills', 'x', 'scripts', 'run.py').read_text())",
            "import os\nos.system('python vault/.agents/skills/x/scripts/run.py --n 1')",
            "import sys\nsys.path.insert(0, '/v/.agents/skills/x/scripts')\nimport run",
        ] {
            let padded = format!("{code}\n{}", "# padding\n".repeat(1000));
            let reduced = literals_only(&padded, 4096);
            assert!(reduced.len() <= 4096 && !reduced.contains("padding"));
            assert_eq!(
                references(&dirs, vault, &reduced, &[]),
                references(&dirs, vault, &padded, &[]),
                "{code}"
            );
            assert!(references(&dirs, vault, &reduced, &[]).is_some(), "{code}");
        }
        assert_eq!(literals_only("print(1)", 100), "");
        // a limit cuts the list, never a line
        let cut = literals_only("a = 'one'\nb = 'two'\nc = 'three'", 12);
        assert!(cut.lines().all(|l| l.starts_with('"') && l.ends_with('"')));
    }
}
