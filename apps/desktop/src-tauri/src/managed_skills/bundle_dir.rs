//! The skill bundle every agent session of Writer is handed (ADR 2026-12-01, spec
//! `SPECs/managed-vault-skills-spec.md` "The session bundle"): a folder in the app data, built
//! from the bundled sources (`bundle.rs`: the core skills plus the skills of the live features),
//! never inside a vault. Tauri-free; the glue that knows which features are live is
//! `features::refresh_skills_bundle`.
//!
//! ```text
//! agent-skills/writer-<fp8>/.claude-plugin/plugin.json   {"name":"writer","version":"<BUNDLE_VERSION>"}
//! agent-skills/writer-<fp8>/skills/<name>/SKILL.md ...   the skills, as in the sources (no marker)
//! agent-skills/writer-<fp8>/writer-bundle.json           the stamp: version, fingerprint, skills
//! agent-skills/writer-current.json                       {"folder":"writer-<fp8>"}: the current one
//! ```
//!
//! **A folder never changes once written.** Its name is the first eight characters of the stamp's
//! fingerprint (the version, each skill's name and content), so a different content is a different
//! folder: it is built as a sibling temp folder and renamed to its new name (no folder is ever
//! absent), then the pointer is replaced atomically. A session is given a folder at spawn
//! ([`Bundle::open`]) and its path never changes under it. Older folders stay until the next
//! startup sweeps them ([`Sweep::Startup`]); nothing is deleted while the app runs, so a running
//! session never loses what it reads. The plugin manifest is a detail of Claude's adapter; it sits
//! in the one folder so there is a single bundle, and the OpenCode adapter points at `skills/`
//! alone. A symlink at `agent-skills`, at the pointer or at a folder is refused, never followed.

use super::{skill_hash, BundledSkill, BUNDLE_VERSION};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The plugin name: what Claude calls the bundle, and so the prefix of its skills (`writer:<name>`).
pub const PLUGIN_NAME: &str = "writer";
/// Under the app data folder.
const PARENT: &str = "agent-skills";
/// A folder's name is this, a dash and eight hex characters of the fingerprint.
const FOLDER_PREFIX: &str = "writer-";
const FP_CHARS: usize = 8;
const POINTER_FILE: &str = "writer-current.json";
const STAMP_FILE: &str = "writer-bundle.json";
const MANIFEST_FILE: &str = ".claude-plugin/plugin.json";
const SKILLS_FOLDER: &str = "skills";
const SKILL_FILE: &str = "SKILL.md";

/// One writer or opener at a time inside the process: a [`Bundle::open`] never sees a pointer
/// that is half replaced, and two writes never build the same folder.
static LOCK: Mutex<()> = Mutex::new(());
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// What a written bundle says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamp {
    pub version: u32,
    pub fingerprint: String,
    /// The skills in it, sorted: the feature set (a feature that is off holds its skills out).
    pub skills: Vec<String>,
}

impl Stamp {
    fn of(skills: &[&BundledSkill]) -> Stamp {
        let mut names: Vec<String> = skills.iter().map(|s| s.name.to_string()).collect();
        names.sort();
        Stamp {
            version: BUNDLE_VERSION,
            fingerprint: fingerprint_of(skills.iter().copied()),
            skills: names,
        }
    }

    fn folder_name(&self) -> String {
        format!("{FOLDER_PREFIX}{}", &self.fingerprint[..FP_CHARS])
    }
}

/// SHA-256 over each skill's name and content hash (sorted by name, so the order the features
/// answer in does not matter) and the version.
pub fn fingerprint_of<'a>(skills: impl IntoIterator<Item = &'a BundledSkill>) -> String {
    let mut rows: Vec<(&str, String)> = skills
        .into_iter()
        .map(|s| (s.name, skill_hash(s)))
        .collect();
    rows.sort();
    let mut buf = format!("version {BUNDLE_VERSION}\n");
    for (name, hash) in rows {
        buf.push_str(&format!("{name}\0{hash}\n"));
    }
    crate::plugin_store::sha256_hex(buf.as_bytes())
}

/// A written bundle: the folder a session is handed, and the skills in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    root: PathBuf,
    skills: Vec<String>,
}

impl Bundle {
    /// The bundle folder itself (Claude's plugin directory).
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The folder of the skills (OpenCode's skills path).
    pub fn skills_dir(&self) -> PathBuf {
        self.root.join(SKILLS_FOLDER)
    }

    /// The names of the skills in it, from its stamp (sorted).
    pub fn skills(&self) -> &[String] {
        &self.skills
    }

    /// The current bundle under `data_dir`: the folder the pointer names, a real folder (never a
    /// link) with a readable stamp. `None` before the first write.
    pub fn open(data_dir: &Path) -> Option<Bundle> {
        let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        current(&parent(data_dir))
    }

    /// The app data folder this bundle was written under. A written bundle lives in
    /// `<data dir>/agent-skills/writer-<fp8>`; a view keeps that same shape.
    pub fn app_data_dir(&self) -> Option<&Path> {
        self.root.parent()?.parent()
    }

    /// A bundle-shaped view of `root` holding `skills`, unchecked: a backend that leaves some
    /// skills out still hands over the same shape (ADR 2026-12-01, addendum 2026-12-08).
    pub fn view(root: impl Into<PathBuf>, skills: Vec<String>) -> Bundle {
        Bundle {
            root: root.into(),
            skills,
        }
    }

    /// A bundle at `root` holding `skills`, unchecked: for the tests of a backend's launch.
    #[cfg(test)]
    pub(crate) fn at(root: impl Into<PathBuf>, skills: &[&str]) -> Bundle {
        Bundle::view(root, skills.iter().map(|s| s.to_string()).collect())
    }
}

pub(super) fn parent(data_dir: &Path) -> PathBuf {
    data_dir.join(PARENT)
}

pub(super) fn is_real_dir(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

fn is_real_file(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
}

/// `writer-` and eight lowercase hex characters: the only folder name the pointer may name.
fn is_folder_name(name: &str) -> bool {
    name.strip_prefix(FOLDER_PREFIX).is_some_and(|fp| {
        fp.len() == FP_CHARS && fp.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    })
}

fn read_stamp_in(folder: &Path) -> Option<Stamp> {
    let file = folder.join(STAMP_FILE);
    if !is_real_file(&file) {
        return None;
    }
    serde_json::from_str(&fs::read_to_string(file).ok()?).ok()
}

/// The bundle the pointer names; the caller holds [`LOCK`].
fn current(parent: &Path) -> Option<Bundle> {
    if !is_real_dir(parent) || !is_real_file(&parent.join(POINTER_FILE)) {
        return None;
    }
    let pointer: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(parent.join(POINTER_FILE)).ok()?).ok()?;
    let name = pointer["folder"].as_str().filter(|n| is_folder_name(n))?;
    let root = parent.join(name);
    let stamp = is_real_dir(&root).then(|| read_stamp_in(&root)).flatten()?;
    (stamp.folder_name() == name).then_some(Bundle {
        root,
        skills: stamp.skills,
    })
}

/// The stamp of the current bundle under `data_dir`, or `None` when there is none.
pub fn read_stamp(data_dir: &Path) -> Option<Stamp> {
    let bundle = Bundle::open(data_dir)?;
    read_stamp_in(bundle.path())
}

/// What [`ensure`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    /// There was no bundle.
    Created,
    /// The current bundle is another folder now (written, or an earlier one that is still there).
    Replaced,
    /// The pointer already names the folder for these skills: nothing was written.
    Unchanged,
}

/// Whether [`ensure`] also removes the folders that are not the current one, nor the one the pointer
/// named when it was called, and the temp folders of an interrupted write. Only the startup does:
/// no session of this run reads an older folder, except one given the pointer's folder just before
/// (which is why that one stays until the next startup).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sweep {
    Startup,
    Keep,
}

/// Makes the current bundle under `data_dir` hold exactly `skills`: writes its folder when it is
/// not there, points at it, and does nothing when the pointer already does.
pub fn ensure(
    data_dir: &Path,
    skills: &[&BundledSkill],
    sweep: Sweep,
) -> Result<(Bundle, Written), String> {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let parent = parent(data_dir);
    match fs::symlink_metadata(&parent) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err("the skills folder of the app data is not a plain folder".into())
        }
        Ok(_) => {}
        Err(_) => {
            fs::create_dir_all(&parent).map_err(|e| format!("create the skills folder: {e}"))?
        }
    }
    // the agent-readable parent is 0755 whatever the process umask (SPECs/server-mode-spec.md
    // §5.1: dirs 0755, files 0644, never group/other-writable)
    set_mode(&parent, 0o755).map_err(|e| format!("restrict the skills folder: {e}"))?;
    let stamp = Stamp::of(skills);
    let name = stamp.folder_name();
    let target = parent.join(&name);
    let before = current(&parent);
    let result = match fs::symlink_metadata(&target) {
        Ok(m) if m.file_type().is_symlink() || !m.is_dir() => {
            return Err("a skill bundle folder is not a plain folder".into())
        }
        Ok(_) => {
            // a folder of this name is complete (its stamp is written last, before the rename)
            if read_stamp_in(&target).as_ref() != Some(&stamp) {
                return Err("a skill bundle folder does not hold what its name says".into());
            }
            if before.as_ref().map(Bundle::path) == Some(target.as_path()) {
                Ok((
                    Bundle {
                        root: target,
                        skills: stamp.skills,
                    },
                    Written::Unchanged,
                ))
            } else {
                point_at(&parent, &name)?;
                Ok((
                    Bundle {
                        root: target,
                        skills: stamp.skills,
                    },
                    Written::Replaced,
                ))
            }
        }
        Err(_) => {
            let tmp = parent.join(format!(
                ".{FOLDER_PREFIX}{}-{}.tmp",
                std::process::id(),
                TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            if let Err(e) = build(&tmp, skills, &stamp) {
                let _ = fs::remove_dir_all(&tmp);
                return Err(e);
            }
            // a rename to a name nothing has: no folder is ever absent
            if let Err(e) = fs::rename(&tmp, &target) {
                let _ = fs::remove_dir_all(&tmp);
                return Err(format!("put the skill bundle in place: {e}"));
            }
            point_at(&parent, &name)?;
            let written = if before.is_some() {
                Written::Replaced
            } else {
                Written::Created
            };
            Ok((
                Bundle {
                    root: target,
                    skills: stamp.skills,
                },
                written,
            ))
        }
    };
    if sweep == Sweep::Startup && result.is_ok() {
        // the folder the pointer named on entry stays too: a chat that started before this write
        // may have been given it, so it goes at the next startup (the sweep is never under a session)
        let given = before
            .as_ref()
            .and_then(|b| b.path().file_name())
            .map(|n| n.to_string_lossy().into_owned());
        let keep: Vec<&str> = std::iter::once(name.as_str())
            .chain(given.as_deref())
            .collect();
        sweep_leftovers(&parent, &keep);
    }
    result
}

/// Replaces the pointer atomically with mode 0644 (a link at the name is replaced).
fn point_at(parent: &Path, name: &str) -> Result<(), String> {
    let text = serde_json::json!({ "folder": name }).to_string() + "\n";
    crate::plugins::write_atomic_mode(parent, POINTER_FILE, text.as_bytes(), 0o644)
}

/// Sets `path`'s mode explicitly (Unix); on other OSes the profile folder is already per-user.
#[cfg(unix)]
pub(super) fn set_mode(path: &Path, mode: u32) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

#[cfg(not(unix))]
pub(super) fn set_mode(_path: &Path, _mode: u32) -> std::io::Result<()> {
    Ok(())
}

/// Forces every bundle folder to 0755 and every bundle file to 0644 after `build`, so the mode
/// never depends on the process umask (SPECs/server-mode-spec.md §5.1).
fn set_bundle_modes(root: &Path) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        set_mode(&dir, 0o755).map_err(|e| format!("bundle mode {}: {e}", dir.display()))?;
        let entries =
            fs::read_dir(&dir).map_err(|e| format!("bundle mode {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("bundle mode: {e}"))?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| format!("bundle mode: {e}"))?;
            if meta.file_type().is_dir() {
                stack.push(path);
            } else {
                set_mode(&path, 0o644)
                    .map_err(|e| format!("bundle mode {}: {e}", path.display()))?;
            }
        }
    }
    Ok(())
}

/// Removes every bundle folder but those in `keep`, and the temp folders of an interrupted write. A link
/// is never followed or removed here.
fn sweep_leftovers(parent: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stale = (is_folder_name(&name) && !keep.contains(&name.as_str()))
            || (name.starts_with(&format!(".{FOLDER_PREFIX}")) && name.ends_with(".tmp"));
        if stale && is_real_dir(&e.path()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

/// A relative path that stays inside the folder it is joined to.
fn is_plain_relative(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.contains('\\')
        && rel
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != "..")
}

/// No `sync_all`: the rename is the atomicity, and the startup sweep removes the temp folder a
/// crash leaves.
fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o644);
    }
    let mut f = options.open(path).map_err(|e| e.to_string())?;
    set_mode(path, 0o644).map_err(|e| e.to_string())?;
    f.write_all(bytes).map_err(|e| e.to_string())
}

/// The bundle's whole content in `dir`, which must not exist.
fn build(dir: &Path, skills: &[&BundledSkill], stamp: &Stamp) -> Result<(), String> {
    #[cfg(unix)]
    let dir_builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = fs::DirBuilder::new();
        builder.mode(0o755);
        builder
    };
    #[cfg(not(unix))]
    let dir_builder = fs::DirBuilder::new();
    dir_builder
        .create(dir)
        .map_err(|e| format!("create the bundle folder: {e}"))?;
    let manifest = serde_json::json!({"name": PLUGIN_NAME, "version": BUNDLE_VERSION.to_string()});
    write_file(&dir.join(MANIFEST_FILE), manifest.to_string().as_bytes())
        .map_err(|e| format!("plugin manifest: {e}"))?;
    for skill in skills {
        if !is_plain_relative(skill.name) {
            return Err("a skill has a name that is not a folder name".into());
        }
        let base = dir.join(SKILLS_FOLDER).join(skill.name);
        for file in skill.files {
            if !is_plain_relative(file.rel) {
                return Err(format!("a file of {} has an unsafe path", skill.name));
            }
            write_file(&base.join(file.rel), file.content.as_bytes())
                .map_err(|e| format!("{}: {e}", skill.name))?;
        }
        if !base.join(SKILL_FILE).is_file() {
            return Err(format!("{} has no {SKILL_FILE}", skill.name));
        }
    }
    let text = serde_json::to_string_pretty(stamp).map_err(|e| e.to_string())? + "\n";
    write_file(&dir.join(STAMP_FILE), text.as_bytes()).map_err(|e| format!("stamp: {e}"))?;
    set_bundle_modes(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed_skills::{BundledFile, SKILLS};

    static A: BundledSkill = BundledSkill {
        name: "alpha",
        query: false,
        cli_route: false,
        files: &[
            BundledFile {
                rel: "SKILL.md",
                content: "---\nname: alpha\ndescription: a\n---\none\n",
            },
            BundledFile {
                rel: "references/x.md",
                content: "x\n",
            },
        ],
    };
    static B: BundledSkill = BundledSkill {
        name: "beta",
        query: false,
        cli_route: false,
        files: &[BundledFile {
            rel: "SKILL.md",
            content: "---\nname: beta\ndescription: b\n---\n",
        }],
    };
    static B2: BundledSkill = BundledSkill {
        name: "beta",
        query: false,
        cli_route: false,
        files: &[BundledFile {
            rel: "SKILL.md",
            content: "---\nname: beta\ndescription: b\n---\ntwo\n",
        }],
    };

    fn folders(data: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(parent(data))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| is_folder_name(n))
            .collect();
        v.sort();
        v
    }

    fn names(b: &Bundle) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(b.skills_dir())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn the_bundle_holds_the_manifest_the_skills_and_the_stamp_in_a_folder_named_by_its_content() {
        let data = tempfile::tempdir().unwrap();
        let (b, w) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        assert_eq!(w, Written::Created);
        let fp = fingerprint_of([&A, &B]);
        assert_eq!(
            b.path(),
            parent(data.path()).join(format!("writer-{}", &fp[..8]))
        );
        assert_eq!(b.skills_dir(), b.path().join("skills"));
        let m: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(b.path().join(".claude-plugin/plugin.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(m["name"], "writer");
        assert_eq!(m["version"], BUNDLE_VERSION.to_string());
        assert_eq!(names(&b), ["alpha", "beta"]);
        assert_eq!(
            fs::read_to_string(b.skills_dir().join("alpha/references/x.md")).unwrap(),
            "x\n"
        );
        let stamp = read_stamp(data.path()).unwrap();
        assert_eq!(stamp.version, BUNDLE_VERSION);
        assert_eq!(stamp.skills, ["alpha", "beta"]);
        assert_eq!(stamp.fingerprint, fp);
        assert_eq!(b.skills(), ["alpha", "beta"]);
        assert_eq!(Bundle::open(data.path()), Some(b));
    }

    /// ADR 2026-12-02: the session bundle is skills, never a server. It holds no `.mcp.json` and its
    /// manifest names no MCP server, so Writer's server is never registered under another name, or
    /// in a plugin, to get past a policy that blocks it.
    #[test]
    fn the_bundle_carries_no_mcp_server_of_its_own() {
        let data = tempfile::tempdir().unwrap();
        let (b, _) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
            for e in fs::read_dir(dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, out);
                } else {
                    out.push(p);
                }
            }
        }
        let mut files = Vec::new();
        walk(b.path(), &mut files);
        assert!(files.len() >= 3);
        for f in &files {
            assert_ne!(f.file_name().unwrap(), ".mcp.json", "{}", f.display());
        }
        let manifest = fs::read_to_string(b.path().join(".claude-plugin/plugin.json")).unwrap();
        assert!(
            !manifest.contains("mcpServers") && !manifest.contains("mcp"),
            "{manifest}"
        );
    }

    #[test]
    fn nothing_is_rewritten_while_the_content_matches() {
        let data = tempfile::tempdir().unwrap();
        let (first, _) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        let marker = first.skills_dir().join("alpha/mark");
        fs::write(&marker, "x").unwrap();
        // the order the features answer in does not change the folder
        let (b, w) = ensure(data.path(), &[&B, &A], Sweep::Keep).unwrap();
        assert_eq!(w, Written::Unchanged);
        assert_eq!(b, first);
        assert!(marker.exists(), "the folder was not touched");
    }

    #[test]
    fn a_changed_skill_or_feature_set_is_a_new_folder_and_the_old_one_stays_whole() {
        let data = tempfile::tempdir().unwrap();
        let (v1, _) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        // content change
        let (v2, w) = ensure(data.path(), &[&A, &B2], Sweep::Keep).unwrap();
        assert_eq!(w, Written::Replaced);
        assert_ne!(v1.path(), v2.path());
        assert!(fs::read_to_string(v2.skills_dir().join("beta/SKILL.md"))
            .unwrap()
            .contains("two"));
        // a session spawned under v1 still reads exactly what it had
        assert!(fs::read_to_string(v1.skills_dir().join("beta/SKILL.md"))
            .unwrap()
            .ends_with("---\n"));
        // a feature that is off: its skill is not in the bundle
        let (v3, w) = ensure(data.path(), &[&A], Sweep::Keep).unwrap();
        assert_eq!(w, Written::Replaced);
        assert_eq!(names(&v3), ["alpha"]);
        assert_eq!(Bundle::open(data.path()).unwrap().skills(), ["alpha"]);
        // and back on: the folder is still there, the pointer returns to it
        let (back, w) = ensure(data.path(), &[&A, &B2], Sweep::Keep).unwrap();
        assert_eq!((w, back.path()), (Written::Replaced, v2.path()));
        assert_eq!(folders(data.path()).len(), 3);
        assert!(
            v1.path().is_dir() && v3.path().is_dir(),
            "nothing is deleted while running"
        );
    }

    #[test]
    fn a_version_change_is_a_new_folder_too() {
        // the version is part of the fingerprint: a stamp of another version names another folder
        let a = fingerprint_of([&A]);
        let mut other = format!("version {}\n", BUNDLE_VERSION + 1);
        other.push_str("alpha\0x\n");
        assert_ne!(a, crate::plugin_store::sha256_hex(other.as_bytes()));
        let data = tempfile::tempdir().unwrap();
        let (b, _) = ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        // a folder whose stamp is not what its name says is refused, not trusted
        let mut stamp = read_stamp_in(b.path()).unwrap();
        stamp.version = BUNDLE_VERSION - 1;
        fs::write(
            b.path().join(STAMP_FILE),
            serde_json::to_string(&stamp).unwrap(),
        )
        .unwrap();
        assert!(ensure(data.path(), &[&A], Sweep::Keep).is_err());
    }

    #[test]
    fn the_startup_sweeps_every_older_folder_and_a_switch_never_does() {
        let data = tempfile::tempdir().unwrap();
        let (v1, _) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        let (v2, _) = ensure(data.path(), &[&A], Sweep::Keep).unwrap();
        let stale = parent(data.path()).join(format!(".{FOLDER_PREFIX}1-1.tmp"));
        fs::create_dir_all(&stale).unwrap();
        // a user file and a folder that is not a bundle's are not ours
        let other = parent(data.path()).join("notes");
        fs::create_dir_all(&other).unwrap();
        ensure(data.path(), &[&A], Sweep::Keep).unwrap();
        assert!(v1.path().exists() && stale.exists());
        let (cur, _) = ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        assert_eq!(cur, v2);
        assert!(!v1.path().exists() && !stale.exists());
        assert!(v2.path().is_dir() && other.is_dir());
        assert_eq!(folders(data.path()).len(), 1);
    }

    /// A chat that started in the first milliseconds was given the previous run's folder: the
    /// startup write that follows keeps it, and the startup after that removes it.
    #[test]
    fn a_startup_write_keeps_the_folder_a_chat_was_just_given() {
        let data = tempfile::tempdir().unwrap();
        ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        // a later run starts with the same pointer; a chat opens before the startup write
        let given = Bundle::open(data.path()).unwrap();
        let (new, _) = ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        assert_ne!(given.path(), new.path());
        assert!(
            given.skills_dir().join("beta/SKILL.md").is_file(),
            "still readable"
        );
        assert_eq!(Bundle::open(data.path()), Some(new.clone()));
        // the next startup, unchanged: the pointer's folder is the new one, the old goes
        let (again, w) = ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        assert_eq!((again, w), (new, Written::Unchanged));
        assert!(!given.path().exists());
        assert_eq!(folders(data.path()).len(), 1);
    }

    #[test]
    fn open_is_never_empty_while_another_thread_rewrites_and_an_old_path_stays_readable() {
        let data = tempfile::tempdir().unwrap();
        let (first, _) = ensure(data.path(), &[&A, &B], Sweep::Startup).unwrap();
        let dir = data.path().to_path_buf();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        // rewrites the writer has finished: the reader waits on it, not on a fixed open count
        let done = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // opens the reader has finished: the writer waits on it between two rewrites
        let opened = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // Stops and joins the writer on every exit, a failed assertion included, before `data`
        // (declared earlier, dropped later) removes the folder it writes into.
        struct Writer {
            stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
            handle: Option<std::thread::JoinHandle<usize>>,
        }
        impl Writer {
            fn finish(&mut self) -> usize {
                self.stop.store(true, Ordering::Relaxed);
                self.handle.take().map_or(0, |h| h.join().unwrap())
            }
        }
        impl Drop for Writer {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Relaxed);
                if let Some(h) = self.handle.take() {
                    let _ = h.join();
                }
            }
        }
        let mut writer = Writer {
            stop: stop.clone(),
            handle: Some({
                let (dir, stop, done) = (dir.clone(), stop.clone(), done.clone());
                let opened = opened.clone();
                std::thread::spawn(move || {
                    let sets: [&[&BundledSkill]; 3] = [&[&A], &[&A, &B2], &[&A, &B]];
                    let mut n = 0;
                    while !stop.load(Ordering::Relaxed) {
                        ensure(&dir, sets[n % 3], Sweep::Keep).unwrap();
                        n += 1;
                        done.store(n, Ordering::Release);
                        // the lock is unfair: a writer that takes it again at once can starve
                        // the reader, so one more open must finish before the next rewrite
                        let seen = opened.load(Ordering::Acquire);
                        while opened.load(Ordering::Acquire) == seen
                            && !stop.load(Ordering::Relaxed)
                        {
                            std::thread::yield_now();
                        }
                    }
                    n
                })
            }),
        };
        // at least 400 opens and at least 4 rewrites, however slow the runner
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        let mut opens = 0;
        while opens < 400 || done.load(Ordering::Acquire) <= 3 {
            assert!(
                std::time::Instant::now() < deadline,
                "gave up after {opens} opens and {} rewrites",
                done.load(Ordering::Acquire)
            );
            let b = Bundle::open(&dir).expect("a bundle is always there");
            assert!(b.skills_dir().join("alpha/SKILL.md").is_file());
            opens += 1;
            opened.store(opens, Ordering::Release);
        }
        assert!(writer.finish() > 3, "the writer ran");
        // the folder of the first bundle is still readable after all those switches ...
        assert!(first.skills_dir().join("beta/SKILL.md").is_file());
        // ... until a startup sweeps it (the first one keeps the folder the pointer named on entry)
        ensure(&dir, &[&A], Sweep::Startup).unwrap();
        let (cur, _) = ensure(&dir, &[&A], Sweep::Startup).unwrap();
        if cur.path() != first.path() {
            assert!(!first.path().exists());
        }
        assert_eq!(folders(&dir).len(), 1);
    }

    /// The agent-readable bundle is 0755 dirs / 0644 files regardless of the process umask
    /// (SPECs/server-mode-spec.md §5.1): the image runs writer serve with umask 0002.
    #[cfg(unix)]
    #[test]
    fn the_bundle_is_0755_dirs_and_0644_files_under_a_0002_umask() {
        use std::os::unix::fs::PermissionsExt;
        let data = tempfile::tempdir().unwrap();
        let previous = unsafe { libc::umask(0o002) };
        let built = ensure(data.path(), &[&A, &B], Sweep::Startup);
        unsafe { libc::umask(previous) };
        let _ = built.unwrap();
        let mut checked = 0;
        let mut stack = vec![parent(data.path())];
        while let Some(dir) = stack.pop() {
            let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(dir_mode, 0o755, "{}", dir.display());
            checked += 1;
            for e in fs::read_dir(&dir).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                } else {
                    let mode = fs::metadata(&p).unwrap().permissions().mode() & 0o777;
                    assert_eq!(mode, 0o644, "{}", p.display());
                    checked += 1;
                }
            }
        }
        assert!(checked >= 5, "checked {checked} bundle entries");
        assert_eq!(
            fs::metadata(parent(data.path()).join(POINTER_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o644
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_link_is_never_followed_or_replaced() {
        use std::os::unix::fs::symlink;
        let outside = tempfile::tempdir().unwrap();
        // the parent is a link
        let data = tempfile::tempdir().unwrap();
        symlink(outside.path(), parent(data.path())).unwrap();
        assert!(ensure(data.path(), &[&A], Sweep::Startup).is_err());
        assert!(Bundle::open(data.path()).is_none());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        // the folder of the content is a link
        let data = tempfile::tempdir().unwrap();
        fs::create_dir_all(parent(data.path())).unwrap();
        let name = format!("writer-{}", &fingerprint_of([&A])[..8]);
        symlink(outside.path(), parent(data.path()).join(&name)).unwrap();
        assert!(ensure(data.path(), &[&A], Sweep::Startup).is_err());
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
        // a bundle whose folder was swapped for a link after the write is not opened
        let data = tempfile::tempdir().unwrap();
        let (b, _) = ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        let real = parent(data.path()).join("moved");
        fs::rename(b.path(), &real).unwrap();
        symlink(&real, b.path()).unwrap();
        assert!(Bundle::open(data.path()).is_none());
        // the sweep neither follows nor removes a link that looks like a bundle folder
        let data = tempfile::tempdir().unwrap();
        ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        let lure = parent(data.path()).join("writer-0badc0de");
        symlink(outside.path(), &lure).unwrap();
        fs::write(outside.path().join("keep"), "x").unwrap();
        ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        assert!(outside.path().join("keep").exists());
        assert!(fs::symlink_metadata(&lure).is_ok());
        // a pointer that is a link is not followed
        let data = tempfile::tempdir().unwrap();
        ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        let ptr = parent(data.path()).join(POINTER_FILE);
        let real_ptr = outside.path().join("ptr.json");
        fs::rename(&ptr, &real_ptr).unwrap();
        symlink(&real_ptr, &ptr).unwrap();
        assert!(Bundle::open(data.path()).is_none());
    }

    #[test]
    fn a_pointer_may_only_name_a_bundle_folder() {
        let data = tempfile::tempdir().unwrap();
        ensure(data.path(), &[&A], Sweep::Startup).unwrap();
        for bad in [
            "../x",
            "writer",
            "writer-ZZZZZZZZ",
            "writer-0123456",
            "/etc",
        ] {
            fs::write(
                parent(data.path()).join(POINTER_FILE),
                serde_json::json!({ "folder": bad }).to_string(),
            )
            .unwrap();
            assert!(Bundle::open(data.path()).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_skill_with_an_unsafe_path_is_refused_and_leaves_nothing() {
        static BAD: BundledSkill = BundledSkill {
            name: "bad",
            query: false,
            cli_route: false,
            files: &[
                BundledFile {
                    rel: "SKILL.md",
                    content: "x",
                },
                BundledFile {
                    rel: "../escape.md",
                    content: "x",
                },
            ],
        };
        let data = tempfile::tempdir().unwrap();
        assert!(ensure(data.path(), &[&BAD], Sweep::Startup).is_err());
        assert!(Bundle::open(data.path()).is_none());
        let left: Vec<_> = fs::read_dir(parent(data.path()))
            .unwrap()
            .flatten()
            .collect();
        assert!(left.is_empty(), "no temp folder is left behind");
        assert!(!data.path().join("escape.md").exists());
    }

    #[test]
    fn the_real_sources_make_a_bundle_with_every_core_skill() {
        let data = tempfile::tempdir().unwrap();
        let all: Vec<&BundledSkill> = SKILLS.iter().collect();
        let (b, _) = ensure(data.path(), &all, Sweep::Startup).unwrap();
        for s in SKILLS {
            assert!(b.skills_dir().join(s.name).join("SKILL.md").is_file());
        }
    }
}
