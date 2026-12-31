//! The folder of a chat's user skills (ADR 2026-12-02, spec `SPECs/agent-skills-spec.md` "Reach"):
//! the skills of the vault, a project and the home that are switched on and valid, as symlinks in
//! the app data folder, never in a vault. Tauri-free; the glue that knows the chat is
//! `features/agent`'s `agent_start`.
//!
//! ```text
//! agent-skills/user-<run>-<fp12>/.claude-plugin/plugin.json   {"name":"skills","version":"1"}  (Claude's)
//! agent-skills/user-<run>-<fp12>/skills/<name> -> <skill folder>
//! ```
//!
//! **A folder never changes once written.** Its name is this run's id and the first twelve
//! characters of a hash of the list (each name and the folder it points to), so another list is
//! another folder, built as a sibling temp folder and renamed into place, and the same list is
//! the same folder: it is rebuilt only when the list changes. A chat is given a folder when it
//! starts and keeps it, so a change in Settings applies to the next chat. The startup sweep runs
//! on a thread that a chat may overtake, so it removes only folders of *other* runs (a different
//! run id in the name): a folder of this run is never touched, whenever the sweep gets to run.
//! Unix only: Writer targets macOS and Linux.

use super::bundle_dir::{is_real_dir, parent, set_mode};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// What Claude calls this plugin, so the prefix of a user skill: `skills:<name>`.
pub const USER_PLUGIN_NAME: &str = "skills";
const FOLDER_PREFIX: &str = "user-";
const FP_CHARS: usize = 12;
const SKILLS_FOLDER: &str = "skills";
#[cfg(unix)]
const MANIFEST_FILE: &str = ".claude-plugin/plugin.json";

static LOCK: Mutex<()> = Mutex::new(());
/// This run's id: the app start's (`app_start::id`, the one id of a start).
fn run_id() -> &'static str {
    crate::app_start::id()
}
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One skill to hand over: its name (the link's name, equal to its folder's) and the folder it is
/// in (canonical).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSkillLink {
    pub name: String,
    pub dir: PathBuf,
}

/// A written folder: what a session is handed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserSkills {
    root: PathBuf,
    skills: Vec<String>,
}

impl UserSkills {
    /// The folder itself (Claude's plugin directory).
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// The folder of the skills (OpenCode's skills path).
    pub fn skills_dir(&self) -> PathBuf {
        self.root.join(SKILLS_FOLDER)
    }

    pub fn skills(&self) -> &[String] {
        &self.skills
    }

    /// A folder at `root` holding `skills`, unchecked: for the tests of a backend's launch.
    #[cfg(test)]
    pub(crate) fn at(root: impl Into<PathBuf>, skills: &[&str]) -> UserSkills {
        UserSkills {
            root: root.into(),
            skills: skills.iter().map(|s| s.to_string()).collect(),
        }
    }
}

fn fingerprint(links: &[UserSkillLink]) -> String {
    let mut buf = String::new();
    for l in links {
        buf.push_str(&format!("{}\0{}\n", l.name, l.dir.to_string_lossy()));
    }
    crate::plugin_store::sha256_hex(buf.as_bytes())[..FP_CHARS].to_string()
}

fn is_plain_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0']) && name != "." && name != ".."
}

/// Makes the folder for `links` (one per name) under `data_dir` and returns it; `None` for an
/// empty list (nothing to hand over, no plugin to load). Idempotent.
pub fn ensure(data_dir: &Path, links: &[UserSkillLink]) -> Result<Option<UserSkills>, String> {
    if links.is_empty() {
        return Ok(None);
    }
    let mut links = links.to_vec();
    links.sort_by(|a, b| a.name.cmp(&b.name));
    links.dedup_by(|a, b| a.name == b.name);
    if let Some(bad) = links.iter().find(|l| !is_plain_name(&l.name)) {
        return Err(format!("{:?} is not a skill name", bad.name));
    }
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
    // the agent of a server is another user than Writer (SPECs/server-mode-spec.md 5.1): it reads
    // the folder whatever this process's umask is, as it reads the bundle's
    set_mode(&parent, 0o755).map_err(|e| format!("open the skills folder: {e}"))?;
    let name = format!("{FOLDER_PREFIX}{}-{}", run_id(), fingerprint(&links));
    let target = parent.join(&name);
    let skills: Vec<String> = links.iter().map(|l| l.name.clone()).collect();
    if is_real_dir(&target) {
        return Ok(Some(UserSkills {
            root: target,
            skills,
        }));
    }
    let tmp = parent.join(format!(
        ".{FOLDER_PREFIX}{}-{}.tmp",
        std::process::id(),
        TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    if let Err(e) = build(&tmp, &links) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(e);
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_dir_all(&tmp);
        // another process wrote the same folder first: it holds the same list
        if !is_real_dir(&target) {
            return Err(format!("put the user skills in place: {e}"));
        }
    }
    Ok(Some(UserSkills {
        root: target,
        skills,
    }))
}

#[cfg(unix)]
fn build(dir: &Path, links: &[UserSkillLink]) -> Result<(), String> {
    let skills = dir.join(SKILLS_FOLDER);
    fs::create_dir_all(&skills).map_err(|e| format!("create the user skills folder: {e}"))?;
    let manifest = serde_json::json!({"name": USER_PLUGIN_NAME, "version": "1"});
    let file = dir.join(MANIFEST_FILE);
    fs::create_dir_all(file.parent().expect("a manifest has a folder"))
        .map_err(|e| e.to_string())?;
    fs::write(&file, manifest.to_string()).map_err(|e| format!("plugin manifest: {e}"))?;
    // each by its path, never through the links below: the skills' own modes are the user's
    let made = [
        dir,
        &skills,
        file.parent().expect("a manifest has a folder"),
    ];
    for (path, mode) in made
        .map(|d| (d, 0o755))
        .into_iter()
        .chain([(&*file, 0o644)])
    {
        set_mode(path, mode).map_err(|e| format!("user skills folder mode: {e}"))?;
    }
    for l in links {
        std::os::unix::fs::symlink(&l.dir, skills.join(&l.name))
            .map_err(|e| format!("link {}: {e}", l.name))?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn build(_: &Path, _: &[UserSkillLink]) -> Result<(), String> {
    Err("user skills are handed over by links, not available on this system".into())
}

/// Removes the folders of other runs and the temp folders of an interrupted write. The startup
/// calls it from a thread, so a chat of this run may already hold a folder: those (this run's
/// id in the name, or this process's temp folders) are kept. A link is never followed.
pub fn sweep(data_dir: &Path) {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let Ok(entries) = fs::read_dir(parent(data_dir)) else {
        return;
    };
    let mine = format!("{FOLDER_PREFIX}{}-", run_id());
    let my_tmp = format!(".{FOLDER_PREFIX}{}-", std::process::id());
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let stale_folder = name.starts_with(FOLDER_PREFIX) && !name.starts_with(&mine);
        let stale_tmp = name.starts_with(&format!(".{FOLDER_PREFIX}"))
            && name.ends_with(".tmp")
            && !name.starts_with(&my_tmp);
        if (stale_folder || stale_tmp) && is_real_dir(&e.path()) {
            let _ = fs::remove_dir_all(e.path());
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn skill(root: &Path, name: &str) -> UserSkillLink {
        let d = root.join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), "---\nname: x\n---\n").unwrap();
        UserSkillLink {
            name: name.into(),
            dir: d.canonicalize().unwrap(),
        }
    }

    #[test]
    fn a_list_is_one_folder_of_links_and_the_same_list_is_the_same_folder() {
        let t = tempfile::tempdir().unwrap();
        let data = t.path().join("data");
        let src = t.path().join("vault");
        let (a, b) = (skill(&src, "alpha"), skill(&src, "beta"));
        assert_eq!(ensure(&data, &[]).unwrap(), None);
        let one = ensure(&data, &[b.clone(), a.clone()]).unwrap().unwrap();
        assert_eq!(one.skills(), ["alpha", "beta"]);
        let link = one.skills_dir().join("alpha");
        assert!(fs::symlink_metadata(&link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_link(&link).unwrap(), a.dir);
        assert!(one.skills_dir().join("beta/SKILL.md").is_file());
        assert!(one.path().join(MANIFEST_FILE).is_file());
        let again = ensure(&data, &[a.clone(), b]).unwrap().unwrap();
        assert_eq!(again, one);
        // another list is another folder, and the first stays for the chat that holds it
        let two = ensure(&data, &[a]).unwrap().unwrap();
        assert_ne!(two.path(), one.path());
        assert!(one.path().is_dir());
        // nothing was written into the folders the links point at
        assert_eq!(fs::read_dir(&src).unwrap().count(), 2);
    }

    /// A server's umask is 0002 and its agent another user: what is made here has its modes
    /// whatever the umask is, and a skill's own files keep theirs (nothing is set through a link).
    #[test]
    fn the_folder_is_readable_by_all_and_writable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let t = tempfile::tempdir().unwrap();
        let d = t.path().join("d");
        fs::create_dir_all(parent(&d)).unwrap();
        fs::set_permissions(parent(&d), fs::Permissions::from_mode(0o775)).unwrap();
        let alpha = skill(&t.path().join("vault"), "alpha");
        fs::set_permissions(&alpha.dir, fs::Permissions::from_mode(0o700)).unwrap();
        let one = ensure(&d, std::slice::from_ref(&alpha)).unwrap().unwrap();
        let manifest = one.path().join(MANIFEST_FILE);
        for dir in [
            parent(&d).as_path(),
            one.path(),
            &one.skills_dir(),
            manifest.parent().unwrap(),
        ] {
            assert_eq!(mode(dir), 0o755, "{}", dir.display());
        }
        assert_eq!(mode(&manifest), 0o644);
        assert_eq!(mode(&alpha.dir), 0o700);
    }

    #[test]
    fn the_startup_sweeps_other_runs_and_leaves_this_runs_folders_and_the_bundle_alone() {
        let t = tempfile::tempdir().unwrap();
        let src = t.path().join("vault");
        let d = t.path().join("d");
        let one = ensure(&d, &[skill(&src, "alpha")]).unwrap().unwrap();
        fs::create_dir_all(parent(&d).join("writer-0badc0de")).unwrap();
        fs::create_dir_all(parent(&d).join(".user-1-1.tmp")).unwrap();
        fs::create_dir_all(parent(&d).join("user-0ldrun-0123456789ab/skills")).unwrap();
        // a chat that started before the sweep got to run holds `one`: the sweep leaves it
        sweep(&d);
        assert!(one.path().is_dir());
        assert!(!parent(&d).join("user-0ldrun-0123456789ab").exists());
        assert!(!parent(&d).join(".user-1-1.tmp").exists());
        assert!(parent(&d).join("writer-0badc0de").is_dir());
        // the source of a link is not followed or removed
        assert!(src.join("alpha/SKILL.md").is_file());
    }

    #[test]
    fn a_name_that_is_a_path_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let bad = UserSkillLink {
            name: "../x".into(),
            dir: t.path().into(),
        };
        assert!(ensure(t.path(), &[bad]).is_err());
    }
}
