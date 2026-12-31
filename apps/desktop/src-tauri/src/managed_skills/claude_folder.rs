//! `<vault or project>/.claude/skills` as a folder of per-skill links, for Claude Code run outside
//! Writer (ADR 2026-12-02 Addendum (3) point 3, spec `SPECs/agent-skills-spec.md`). Opt-in
//! (`workspace.claude-skills-folder`, off by default): for Claude Code run outside Writer. In a
//! Writer chat Claude loads these links natively, so Writer does not hand the same skills a
//! second time (`agent::skills::native_refusals`).
//!
//! The one exception to "Writer writes nothing into another tool's folder", so it is narrow:
//!
//! - what Writer owns is only what it created: symlinks `<name> -> ../../.agents/skills/<name>`
//!   listed in the marker `.claude/skills/.writer-managed`, and the marker itself;
//! - a real file or folder, or a link that is not exactly Writer's, is never removed or changed:
//!   a skill of that name is simply not linked (counted in `skipped`);
//! - nothing is written or removed through a link: `.claude` and `.claude/skills` must be plain
//!   folders (or absent), the one exception being a `.claude/skills` that is itself a link to this
//!   folder's `.agents/skills`, which is replaced by the managed folder, and only when the caller
//!   says the user confirmed it (the link goes, no file is lost: it pointed at the real folder);
//! - turned off, [`clear`] removes the listed links and the marker, then the folders Writer made
//!   when they are empty.
//!
//! Unix only (links); Tauri-free. The glue that decides what is wanted (the switches, the
//! projects) is `features/skills/rust/claude_folder.rs`.

use super::bundle_dir::is_real_dir;
use crate::agent::skills::{AGENTS_DIR, CLAUDE_DIR};
use crate::open_folder;
use crate::vault_ops;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The app-wide setting (global scope, default off) that turns the folder on.
pub const SETTING_KEY: &str = "workspace.claude-skills-folder";

/// Is the folder on, as the global config file says right now (the schema's default, off, when
/// the user never set it). The one reader: a refresh reads it right before it acts, so the last
/// setting wins.
pub fn setting_on(data_dir: &Path) -> bool {
    crate::config::read_global_bool(data_dir, SETTING_KEY).unwrap_or_else(|| {
        crate::config::default_settings()
            .get(SETTING_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    })
}

/// The marker file inside `.claude/skills`.
pub const MARKER: &str = ".writer-managed";

/// Serialises the changes of this folder inside one process.
static LOCK: Mutex<()> = Mutex::new(());

/// What Writer says it made, in the marker (JSON, version 1).
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Marker {
    version: u32,
    /// The names of the links Writer created.
    links: Vec<String>,
    /// Writer made `.claude/skills` (a fresh folder, or in place of the link it replaced).
    #[serde(default)]
    created_skills: bool,
    /// Writer made `.claude`.
    #[serde(default)]
    created_claude: bool,
}

/// What one pass over a base did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Report {
    /// The links Writer's marker lists after the pass (sorted).
    pub linked: Vec<String>,
    /// Something on disk changed.
    pub changed: bool,
    /// `.claude/skills` is a link to `.agents/skills` and was left, because the user has not
    /// confirmed replacing it.
    pub pending_replace: bool,
    /// Wanted names that were not linked because something else is there.
    pub skipped: usize,
}

/// What `.claude/skills` is.
enum State {
    Absent,
    Folder,
    /// A link that resolves to this folder's own `.agents/skills`.
    LinkToAgents,
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// The absolute folder of `base` (vault-relative; empty for the vault root). `root` is canonical.
fn base_abs(root: &Path, base: &str) -> Result<PathBuf, String> {
    if base.is_empty() {
        return Ok(root.to_path_buf());
    }
    vault_ops::confine(root, base)
        .map(|c| c.abs)
        // the reason may name the folder: it reaches the log, which carries no path
        .map_err(|_| "the folder is outside the vault or not usable".to_string())
}

/// The one builder of `<base>/.claude/skills`.
fn skills_dir(base: &Path) -> PathBuf {
    base.join(CLAUDE_DIR)
}

/// `<base>/.claude`, the folder above it.
fn claude_dir(skills: &Path) -> &Path {
    skills.parent().unwrap_or(skills)
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn is_symlink(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn skills_state(base: &Path) -> Result<State, String> {
    let skills = skills_dir(base);
    let claude = claude_dir(&skills);
    if exists(claude) && !is_real_dir(claude) {
        return Err(".claude is not a plain folder: Writer does not write through it".into());
    }
    match fs::symlink_metadata(&skills) {
        Err(_) => Ok(State::Absent),
        Ok(m) if m.file_type().is_symlink() => {
            match (skills.canonicalize(), base.join(AGENTS_DIR).canonicalize()) {
                (Ok(a), Ok(b)) if a == b => Ok(State::LinkToAgents),
                _ => Err(
                    ".claude/skills is a link that is not to .agents/skills: left as it is".into(),
                ),
            }
        }
        Ok(m) if m.is_dir() => Ok(State::Folder),
        Ok(_) => Err(".claude/skills is not a folder".into()),
    }
}

/// Is `rel` a plain skill name (a single folder name)?
fn is_name(rel: &str) -> bool {
    !rel.is_empty()
        && rel != MARKER
        && !rel.contains(['/', '\\', '\0'])
        && rel != "."
        && rel != ".."
}

/// The marker as written, read as untrusted: a name that could leave the folder is dropped.
fn read_marker(skills: &Path) -> Option<Marker> {
    let text = vault_ops::read_text(&skills.join(MARKER)).ok()?;
    let mut marker: Marker = serde_json::from_str(&text).ok()?;
    marker.links.retain(|n| is_name(n));
    marker.links.sort();
    marker.links.dedup();
    Some(marker)
}

fn write_marker(skills: &Path, marker: &Marker) -> Result<(), String> {
    let body = serde_json::to_vec_pretty(marker).map_err(|e| e.to_string())?;
    vault_ops::write_bytes(&skills.join(MARKER), &body).map_err(|e| e.to_string())
}

/// The target every link has, relative to its own folder.
fn target_of(name: &str) -> PathBuf {
    Path::new("../..").join(AGENTS_DIR).join(name)
}

/// Is `<skills>/<name>` exactly the link Writer makes? Only such an entry is ever removed.
fn is_ours(skills: &Path, name: &str) -> bool {
    let at = skills.join(name);
    is_symlink(&at) && fs::read_link(&at).is_ok_and(|t| t == target_of(name))
}

/// Would [`sync`] replace a whole-folder link in `base` (it asks the user first)?
pub fn would_replace(root: &Path, base: &str) -> bool {
    base_abs(root, base)
        .ok()
        .is_some_and(|b| matches!(skills_state(&b), Ok(State::LinkToAgents)))
}

/// Has Writer a marker in `base`'s `.claude/skills` (a plain folder)? What a clear can act on.
pub fn has_marker(root: &Path, base: &str) -> bool {
    base_abs(root, base).ok().is_some_and(|b| {
        let skills = skills_dir(&b);
        is_real_dir(claude_dir(&skills)) && is_real_dir(&skills) && read_marker(&skills).is_some()
    })
}

/// Where `base`'s `.agents/skills` really is, when that is not where it is listed (a link to a
/// folder of the vault): changes there are changes of its skills, and the watcher reports them
/// under that path.
pub fn agents_target(root: &Path, base: &str) -> Option<PathBuf> {
    let listed = base_abs(root, base).ok()?.join(AGENTS_DIR);
    let real = listed.canonicalize().ok()?;
    (real != listed && real.starts_with(root)).then_some(real)
}

/// Makes `base`'s `.claude/skills` hold exactly the links to `wanted` (names of skills in its
/// `.agents/skills`) among what Writer owns. `allow_replace`: the user confirmed replacing a
/// `.claude/skills` link to `.agents/skills`.
#[cfg(unix)]
pub fn sync(
    root: &Path,
    base: &str,
    wanted: &[String],
    allow_replace: bool,
) -> Result<Report, String> {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = base_abs(root, base)?;
    let state = skills_state(&base)?;
    let skills = skills_dir(&base);
    let claude = claude_dir(&skills).to_path_buf();
    let mut out = Report::default();
    let mut marker = Marker {
        version: 1,
        ..Marker::default()
    };
    match state {
        State::LinkToAgents => {
            if !allow_replace {
                out.pending_replace = true;
                return Ok(out);
            }
            // the link entry itself goes (never a file behind it), then a plain folder is made
            open_folder::remove(&skills).map_err(io)?;
            open_folder::create_dir(&skills).map_err(io)?;
            marker.created_skills = true;
            out.changed = true;
        }
        State::Absent => {
            if wanted.is_empty() {
                return Ok(out);
            }
            marker.created_claude = !exists(&claude);
            open_folder::Folder::make(&skills).map_err(io)?;
            marker.created_skills = true;
            out.changed = true;
        }
        State::Folder => {
            if let Some(m) = read_marker(&skills) {
                marker = m;
            } else if wanted.is_empty() {
                return Ok(out);
            }
        }
    }
    let before = marker.clone();
    // links Writer made that are no longer wanted: an entry goes only when it is exactly the
    // link Writer makes; any other is not Writer's any more and is only forgotten
    let keep: Vec<&String> = wanted.iter().filter(|w| is_name(w)).collect();
    let mut still = Vec::new();
    for name in std::mem::take(&mut marker.links) {
        if keep.iter().any(|w| **w == name) {
            still.push(name);
        } else if is_ours(&skills, &name) {
            open_folder::remove(&skills.join(&name)).map_err(io)?;
            out.changed = true;
        }
    }
    marker.links = still;
    for name in keep {
        let at = skills.join(name);
        if !exists(&at) {
            #[cfg(test)]
            tests::before_link();
            open_folder::symlink(&target_of(name), &at).map_err(io)?;
            marker.links.push(name.clone());
            out.changed = true;
        } else if is_ours(&skills, name) {
            if !marker.links.contains(name) {
                marker.links.push(name.clone());
            }
        } else {
            marker.links.retain(|n| n != name);
            out.skipped += 1;
        }
    }
    marker.links.sort();
    marker.links.dedup();
    if marker != before || read_marker(&skills).is_none() {
        write_marker(&skills, &marker)?;
        out.changed = true;
    }
    out.linked = marker.links;
    Ok(out)
}

#[cfg(not(unix))]
pub fn sync(_: &Path, _: &str, _: &[String], _: bool) -> Result<Report, String> {
    Err("links are not available on this system".into())
}

/// Removes what Writer made in `base`'s `.claude/skills` (the setting is off): the links its
/// marker lists that are still exactly Writer's, the marker, and the folders it created when
/// empty. Nothing else, and nothing when `.claude/skills` is not a plain folder with a marker.
pub fn clear(root: &Path, base: &str) -> Result<Report, String> {
    let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let base = base_abs(root, base)?;
    let skills = skills_dir(&base);
    let claude = claude_dir(&skills);
    let mut out = Report::default();
    if !is_real_dir(claude) || !is_real_dir(&skills) {
        return Ok(out);
    }
    let Some(marker) = read_marker(&skills) else {
        return Ok(out);
    };
    for name in marker.links.iter().filter(|n| is_ours(&skills, n)) {
        open_folder::remove(&skills.join(name)).map_err(io)?;
    }
    open_folder::remove(&skills.join(MARKER)).map_err(io)?;
    out.changed = true;
    let empty = |d: &Path| fs::read_dir(d).is_ok_and(|mut r| r.next().is_none());
    if marker.created_skills && empty(&skills) {
        let _ = open_folder::remove_dir(&skills);
        if marker.created_claude && empty(claude) {
            let _ = open_folder::remove_dir(claude);
        }
    }
    Ok(out)
}

/// The vault-relative paths the links and the marker of `base` have, for the git ignore block.
/// Whether git can write them as lines is its own rule (`git::ignore::set_skill_links`).
pub fn ignore_paths(base: &str, links: &[String]) -> Vec<String> {
    let prefix = if base.is_empty() {
        String::new()
    } else {
        format!("{}/", base.trim_matches('/'))
    };
    links
        .iter()
        .map(String::as_str)
        .chain([MARKER])
        .map(|n| format!("{prefix}{CLAUDE_DIR}/{n}"))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    thread_local! {
        static BEFORE_LINK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// What another program does between the look at a name and the link made there.
    pub(super) fn before_link() {
        if let Some(f) = BEFORE_LINK.take() {
            f();
        }
    }

    /// The folder swapped for a link right before Writer links into it: nothing is made behind it.
    #[test]
    fn a_folder_swapped_for_a_link_gets_no_link_behind_it() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        let (skills, private) = (root.join(".claude/skills"), root.join("private"));
        fs::create_dir(&private).unwrap();
        BEFORE_LINK.set(Some(Box::new({
            let private = private.clone();
            move || {
                fs::rename(&skills, skills.with_file_name("away")).unwrap();
                std::os::unix::fs::symlink(&private, &skills).unwrap();
            }
        })));
        assert!(sync(&root, "", &names(&["a"]), false).is_err());
        assert!(BEFORE_LINK.take().is_none(), "the swap happened");
        assert!(listing(&private).is_empty());
    }

    fn vault() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        (t, root)
    }

    fn skill(root: &Path, base: &str, name: &str) {
        let d = root.join(base).join(AGENTS_DIR).join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), format!("---\nname: {name}\n---\n")).unwrap();
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn listing(dir: &Path) -> BTreeMap<String, String> {
        let mut out = BTreeMap::new();
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let kind = if fs::symlink_metadata(&p).unwrap().file_type().is_symlink() {
                format!("-> {}", fs::read_link(&p).unwrap().display())
            } else if p.is_dir() {
                "dir".into()
            } else {
                "file".into()
            };
            out.insert(e.file_name().to_string_lossy().into_owned(), kind);
        }
        out
    }

    #[test]
    fn it_links_exactly_the_wanted_skills_and_follows_changes() {
        let (_t, root) = vault();
        for n in ["a", "b", "c"] {
            skill(&root, "", n);
        }
        let r = sync(&root, "", &names(&["a", "b"]), false).unwrap();
        assert_eq!((r.linked.clone(), r.changed), (names(&["a", "b"]), true));
        let dir = root.join(".claude/skills");
        let l = listing(&dir);
        assert_eq!(l["a"], "-> ../../.agents/skills/a");
        assert_eq!(l["b"], "-> ../../.agents/skills/b");
        assert!(l.contains_key(MARKER) && !l.contains_key("c"));
        // the link opens the skill
        assert!(dir.join("a/SKILL.md").is_file());
        // a switch change: b off, c on
        let r = sync(&root, "", &names(&["a", "c"]), false).unwrap();
        assert_eq!(r.linked, names(&["a", "c"]));
        let l = listing(&dir);
        assert!(!l.contains_key("b") && l.contains_key("c"));
        // nothing changed: nothing written
        assert!(!sync(&root, "", &names(&["a", "c"]), false).unwrap().changed);
        // the skills themselves are untouched
        assert!(root.join(".agents/skills/b/SKILL.md").is_file());
    }

    #[test]
    fn a_real_file_or_folder_or_foreign_link_is_never_touched() {
        let (_t, root) = vault();
        for n in ["a", "b", "c", "d"] {
            skill(&root, "", n);
        }
        let dir = root.join(".claude/skills");
        fs::create_dir_all(dir.join("a")).unwrap();
        fs::write(dir.join("a/SKILL.md"), "mine").unwrap();
        fs::write(dir.join("b"), "a file").unwrap();
        std::os::unix::fs::symlink("../../elsewhere", dir.join("c")).unwrap();
        fs::create_dir_all(dir.join("own")).unwrap();
        let r = sync(&root, "", &names(&["a", "b", "c", "d"]), false).unwrap();
        assert_eq!((r.linked.clone(), r.skipped), (names(&["d"]), 3));
        assert_eq!(fs::read_to_string(dir.join("a/SKILL.md")).unwrap(), "mine");
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "a file");
        assert_eq!(
            fs::read_link(dir.join("c")).unwrap(),
            Path::new("../../elsewhere")
        );
        // dropping every wanted name removes the one link it made and nothing else
        sync(&root, "", &[], false).unwrap();
        let l = listing(&dir);
        assert!(!l.contains_key("d") && l.contains_key("a") && l.contains_key("own"));
        // and clearing keeps what the user had
        clear(&root, "").unwrap();
        let l = listing(&dir);
        assert_eq!(
            l.keys().cloned().collect::<Vec<_>>(),
            ["a", "b", "c", "own"]
        );
    }

    #[test]
    fn a_whole_folder_link_is_replaced_only_after_confirmation_and_no_file_is_lost() {
        let (_t, root) = vault();
        for n in ["a", "b"] {
            skill(&root, "", n);
        }
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
        assert!(would_replace(&root, ""));
        let r = sync(&root, "", &names(&["a"]), false).unwrap();
        assert!(r.pending_replace && !r.changed);
        assert!(fs::symlink_metadata(root.join(".claude/skills"))
            .unwrap()
            .file_type()
            .is_symlink());
        let r = sync(&root, "", &names(&["a"]), true).unwrap();
        assert_eq!(r.linked, names(&["a"]));
        let dir = root.join(".claude/skills");
        assert!(is_real_dir(&dir));
        assert!(!listing(&dir).contains_key("b"), "b is off: not linked");
        // every skill is still where the user keeps it
        for n in ["a", "b"] {
            assert!(root
                .join(".agents/skills")
                .join(n)
                .join("SKILL.md")
                .is_file());
        }
        // turned off: the folder Writer made goes with its links; `.claude` was the user's
        clear(&root, "").unwrap();
        assert!(fs::symlink_metadata(&dir).is_err());
        assert!(root.join(".claude").is_dir());
        assert!(root.join(".agents/skills/a/SKILL.md").is_file());
    }

    #[test]
    fn a_link_elsewhere_or_a_linked_claude_folder_is_refused_and_untouched() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        fs::create_dir_all(root.join("Other/skills")).unwrap();
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../Other/skills", root.join(".claude/skills")).unwrap();
        assert!(sync(&root, "", &names(&["a"]), true).is_err());
        assert!(listing(&root.join("Other/skills")).is_empty());
        let (_t2, root2) = vault();
        skill(&root2, "", "a");
        fs::create_dir_all(root2.join("Shared/c")).unwrap();
        std::os::unix::fs::symlink("Shared/c", root2.join(".claude")).unwrap();
        assert!(sync(&root2, "", &names(&["a"]), true).is_err());
        assert!(clear(&root2, "").unwrap() == Report::default());
        assert!(listing(&root2.join("Shared/c")).is_empty());
    }

    #[test]
    fn it_makes_nothing_for_an_empty_list_and_clear_removes_what_it_created_only() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        assert_eq!(sync(&root, "", &[], false).unwrap(), Report::default());
        assert!(!root.join(".claude").exists());
        sync(&root, "", &names(&["a"]), false).unwrap();
        assert!(root.join(".claude/skills").is_dir());
        clear(&root, "").unwrap();
        assert!(!root.join(".claude").exists(), "the folders it made go");
        // a second clear is a no-op
        assert_eq!(clear(&root, "").unwrap(), Report::default());
    }

    #[test]
    fn a_project_has_its_own_folder_and_paths_are_confined() {
        let (_t, root) = vault();
        skill(&root, "P", "x");
        let r = sync(&root, "P", &names(&["x"]), false).unwrap();
        assert_eq!(r.linked, names(&["x"]));
        assert!(root.join("P/.claude/skills/x/SKILL.md").is_file());
        assert!(!root.join(".claude").exists());
        assert!(sync(&root, "../out", &names(&["x"]), false).is_err());
        assert_eq!(
            ignore_paths("P", &names(&["x"])),
            ["P/.claude/skills/x", "P/.claude/skills/.writer-managed"]
        );
        assert_eq!(
            ignore_paths("", &names(&["x"])),
            [".claude/skills/x", ".claude/skills/.writer-managed"]
        );
    }

    #[test]
    fn a_name_that_could_leave_the_folder_is_never_linked() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        let r = sync(
            &root,
            "",
            &names(&["../a", "a/b", ".writer-managed", "a"]),
            false,
        )
        .unwrap();
        assert_eq!(r.linked, names(&["a"]));
        assert_eq!(
            listing(&root.join(".claude/skills"))
                .keys()
                .cloned()
                .collect::<Vec<_>>(),
            [".writer-managed", "a"]
        );
    }

    /// The marker is read as untrusted (a synced vault, another tool): names that leave the folder
    /// are dropped, and an entry goes only when it is exactly Writer's link.
    #[test]
    fn a_forged_marker_never_removes_anything_outside_or_not_writers() {
        let (_t, root) = vault();
        skill(&root, "", "good");
        fs::write(root.join("victim"), "mine").unwrap();
        std::os::unix::fs::symlink("victim", root.join("victim-link")).unwrap();
        let dir = root.join(".claude/skills");
        fs::create_dir_all(&dir).unwrap();
        // a foreign link with a name the marker lists, a real folder too
        std::os::unix::fs::symlink("../../elsewhere", dir.join("good")).unwrap();
        fs::create_dir_all(dir.join("real")).unwrap();
        fs::write(dir.join("real/f"), "x").unwrap();
        let abs = root.join("victim-link").to_string_lossy().into_owned();
        let forged = serde_json::json!({
            "version": 1,
            "links": ["../../victim-link", abs, "a/b", "real", "good", ".."],
            "created_skills": true,
            "created_claude": true,
        });
        fs::write(dir.join(MARKER), forged.to_string()).unwrap();
        let m = read_marker(&dir).unwrap();
        assert_eq!(m.links, ["good", "real"], "only plain names survive");
        sync(&root, "", &[], false).unwrap();
        let after = |d: &Path| {
            (
                d.join("good").symlink_metadata().is_ok(),
                d.join("real/f").is_file(),
            )
        };
        assert_eq!(after(&dir), (true, true));
        // a clear removes the marker and nothing else, whatever it listed
        fs::write(dir.join(MARKER), forged.to_string()).unwrap();
        clear(&root, "").unwrap();
        assert_eq!(after(&dir), (true, true));
        assert_eq!(
            fs::read_link(dir.join("good")).unwrap(),
            Path::new("../../elsewhere")
        );
        assert!(
            root.join("victim").is_file() && root.join("victim-link").symlink_metadata().is_ok()
        );
        assert!(!dir.join(MARKER).exists());
    }

    #[test]
    fn a_link_that_stopped_being_writers_is_forgotten_not_removed() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        sync(&root, "", &names(&["a"]), false).unwrap();
        let at = root.join(".claude/skills/a");
        fs::remove_file(&at).unwrap();
        std::os::unix::fs::symlink("../../elsewhere", &at).unwrap();
        // still wanted: skipped and no longer listed; not wanted: left alone
        let r = sync(&root, "", &names(&["a"]), false).unwrap();
        assert_eq!((r.skipped, r.linked), (1, Vec::<String>::new()));
        sync(&root, "", &[], false).unwrap();
        assert_eq!(fs::read_link(&at).unwrap(), Path::new("../../elsewhere"));
    }

    #[test]
    fn has_marker_and_the_real_place_of_a_linked_agents_folder() {
        let (_t, root) = vault();
        skill(&root, "", "a");
        assert!(!has_marker(&root, "") && agents_target(&root, "").is_none());
        sync(&root, "", &names(&["a"]), false).unwrap();
        assert!(has_marker(&root, ""));
        // `.agents/skills` itself a link into the vault: its target is where changes show up
        let (_t2, r2) = vault();
        fs::create_dir_all(r2.join("Store/skills/x")).unwrap();
        fs::create_dir_all(r2.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", r2.join(".agents/skills")).unwrap();
        assert_eq!(agents_target(&r2, ""), Some(r2.join("Store/skills")));
    }
}
