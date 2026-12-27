//! Which skills are switched off (ADR 2026-12-02, spec `SPECs/agent-skills-spec.md` "On and off").
//! Tauri-free. SKILL.md is never edited for a switch.
//!
//! - A skill of the vault or of a project: `.writer/skills.json`,
//!   `{"version":1,"off":["<vault-relative skill folder>"]}`, written atomically through
//!   [`set_vault`], the one write path. It syncs with the vault. A missing file is "every skill
//!   is on", and a new skill is on.
//! - A global skill (the home's `.agents/skills`): `skills/global-off.json` in the app data folder,
//!   same shape, entries are skill names, per device (the home is not in the vault).

use crate::vault_ops;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const VERSION: u32 = 1;
pub const VAULT_FILE: &str = ".writer/skills.json";
const GLOBAL_DIR: &str = "skills";
const GLOBAL_FILE: &str = "global-off.json";

/// Every read-modify-write of a switch file holds this, process-wide: two switches flipped at
/// once (the Settings list and an agent turn, two windows) must both land, never one lost to the
/// other's older read. The files are small and the writes rare, so one lock for both is enough.
static WRITE: Mutex<()> = Mutex::new(());

fn locked() -> std::sync::MutexGuard<'static, ()> {
    WRITE.lock().unwrap_or_else(|p| p.into_inner())
}

#[derive(Debug, Serialize, Deserialize)]
struct File {
    version: u32,
    off: Vec<String>,
}

/// The switched-off entries of one file; `unknown` for one that is there and cannot be read: then
/// every skill of it is off, as nobody can tell which the user switched off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Off {
    entries: BTreeSet<String>,
    unknown: bool,
}

impl Off {
    pub fn contains(&self, key: &str) -> bool {
        self.unknown || self.entries.contains(key)
    }

    pub fn is_empty(&self) -> bool {
        !self.unknown && self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(String::as_str)
    }

    /// Switches `key` off or on; whether the set changed.
    fn set(&mut self, key: &str, on: bool) -> bool {
        if on {
            self.entries.remove(key)
        } else {
            self.entries.insert(key.to_string())
        }
    }
}

/// What the loader reads to decide what a chat is handed: both switch files. The skills feature
/// answers it from its point (`agent.user-skills`) while it is live.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Switches {
    pub vault: Off,
    pub global: Off,
}

/// The entries of the file `name`. One of another version is as unknown as one that does not read.
fn entries(name: &str, file: File) -> Result<Off, String> {
    if file.version != VERSION {
        return Err(format!("{name} is of another version of Writer"));
    }
    Ok(Off {
        entries: file.off.into_iter().collect(),
        unknown: false,
    })
}

/// What a chat is handed of the switch file at `path`: every skill off when it cannot be read. (Read
/// at every shell call of an agent.)
fn or_all_off(path: &Path, read: Result<Off, String>) -> Off {
    static TOLD: crate::told_once::ToldOnce = crate::told_once::ToldOnce::new();
    TOLD.read(path, read, |e| {
        log::warn!("skills: a switch file cannot be read, its skills are off: {e}");
    })
    .unwrap_or_else(|_| Off {
        entries: BTreeSet::new(),
        unknown: true,
    })
}

fn render(off: &Off) -> Result<String, String> {
    let body = serde_json::to_string_pretty(&File {
        version: VERSION,
        off: off.entries.iter().cloned().collect(),
    })
    .map_err(|e| e.to_string())?;
    Ok(body + "\n")
}

/// The one write of a vault's file.
fn write_vault(root: &Path, off: &Off) -> Result<(), String> {
    crate::property_types::writer_dir(root).map_err(|e| e.to_string())?;
    vault_ops::write_settings(root, VAULT_FILE, render(off)?.as_bytes()).map_err(|e| e.to_string())
}

/// A real folder (never a link) of `parent`, created when missing.
fn ensure_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    let dir = parent.join(name);
    match fs::symlink_metadata(&dir) {
        Ok(m) if m.is_dir() && !m.file_type().is_symlink() => Ok(dir),
        Ok(_) => Err(format!("{name} is not a plain folder")),
        Err(_) => fs::create_dir(&dir)
            .map(|()| dir)
            .map_err(|e| format!("{name}: {e}")),
    }
}

pub fn read_vault(root: &Path) -> Off {
    or_all_off(&root.join(VAULT_FILE), load_vault(root))
}

/// The vault's switches for a write of them: an error for a file that cannot be read or is not one,
/// which is never replaced.
fn load_vault(root: &Path) -> Result<Off, String> {
    match vault_ops::read_json_settings(root, VAULT_FILE, u64::MAX) {
        Ok(Some(file)) => entries(VAULT_FILE, file),
        Ok(None) => Ok(Off::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// Switches the skill whose folder is `rel_dir` (vault-relative, forward slashes) on or off.
pub fn set_vault(root: &Path, rel_dir: &str, on: bool) -> Result<(), String> {
    let _guard = locked();
    let mut off = load_vault(root)?;
    if !off.set(rel_dir, on) {
        return Ok(());
    }
    write_vault(root, &off)
}

pub fn read_global(data_dir: &Path) -> Off {
    or_all_off(&global_file(data_dir), load_global(data_dir))
}

fn global_file(data_dir: &Path) -> PathBuf {
    data_dir.join(GLOBAL_DIR).join(GLOBAL_FILE)
}

/// [`load_vault`] of the global switches.
fn load_global(data_dir: &Path) -> Result<Off, String> {
    match fs::read_to_string(global_file(data_dir)) {
        Ok(text) => serde_json::from_str(&text)
            .map_err(|_| format!("{GLOBAL_FILE} is not valid JSON"))
            .and_then(|file| entries(GLOBAL_FILE, file)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Off::default()),
        Err(e) => Err(format!("{GLOBAL_FILE}: {e}")),
    }
}

/// Switches the global skill `name` on or off.
pub fn set_global(data_dir: &Path, name: &str, on: bool) -> Result<(), String> {
    let _guard = locked();
    let mut off = load_global(data_dir)?;
    if !off.set(name, on) {
        return Ok(());
    }
    let dir = ensure_dir(data_dir, GLOBAL_DIR)?;
    crate::plugins::write_atomic(&dir, GLOBAL_FILE, render(&off)?.as_bytes())
}

/// A skill's folder (or a project that holds skills) moved from `from` to `to`, vault-relative:
/// its entries follow, so a moved skill stays as switched and a moved project does not turn its
/// switched-off skills back on. Called by `vault_events::moved`, the one place every per-path
/// store is re-keyed from. Nothing is written when no entry is under `from`.
pub fn on_move(root: &Path, from: &str, to: &str) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    let _guard = locked();
    let mut off = load_vault(root)?;
    let moving: Vec<(String, String)> = off
        .iter()
        .filter_map(|k| crate::vault_events::moved_key(k, from, to).map(|n| (k.to_string(), n)))
        .collect();
    if moving.is_empty() {
        return Ok(());
    }
    for (old, new) in moving {
        off.entries.remove(&old);
        off.entries.insert(new);
    }
    write_vault(root, &off)
}

/// A file or folder at `rel` was deleted: its entries are dropped, so a later skill of the same
/// path starts on.
pub fn on_delete(root: &Path, rel: &str) -> Result<(), String> {
    let _guard = locked();
    let mut off = load_vault(root)?;
    let gone: Vec<String> = off
        .iter()
        .filter(|k| crate::vault_events::moved_key(k, rel, rel).is_some())
        .map(str::to_string)
        .collect();
    if gone.is_empty() {
        return Ok(());
    }
    for k in gone {
        off.entries.remove(&k);
    }
    write_vault(root, &off)
}

/// Both files, for the loader.
pub fn read_switches(root: &Path, data_dir: Option<&Path>) -> Switches {
    Switches {
        vault: read_vault(root),
        global: data_dir.map(read_global).unwrap_or_default(),
    }
}

/// Forgets a skill's entry when its folder is deleted or moved, so a later skill of the same path
/// starts on.
pub fn forget_vault(root: &Path, rel_dir: &str) -> Result<(), String> {
    on_delete(root, rel_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_file_is_everything_on_and_a_switch_writes_only_the_vault_file() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        assert!(read_vault(root).is_empty());
        set_vault(root, ".agents/skills/a", false).unwrap();
        set_vault(root, "P/.agents/skills/b", false).unwrap();
        let off = read_vault(root);
        assert!(off.contains(".agents/skills/a") && off.contains("P/.agents/skills/b"));
        assert_eq!(
            fs::read_to_string(root.join(VAULT_FILE)).unwrap(),
            "{\n  \"version\": 1,\n  \"off\": [\n    \".agents/skills/a\",\n    \"P/.agents/skills/b\"\n  ]\n}\n"
        );
        // nothing else was written: only the .writer folder with its one file
        let mut all: Vec<_> = fs::read_dir(root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        all.sort();
        assert_eq!(all, [".writer"]);
        assert_eq!(fs::read_dir(root.join(".writer")).unwrap().count(), 1);
        set_vault(root, ".agents/skills/a", true).unwrap();
        assert!(!read_vault(root).contains(".agents/skills/a"));
    }

    #[test]
    fn a_bad_file_keeps_every_skill_off_and_is_not_replaced() {
        let (t, data) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        fs::create_dir(t.path().join(".writer")).unwrap();
        fs::create_dir(data.path().join(GLOBAL_DIR)).unwrap();
        let vault = t.path().join(VAULT_FILE);
        let global = data.path().join(GLOBAL_DIR).join(GLOBAL_FILE);
        for bad in ["not json", r#"{"off":["a"]}"#, r#"{"version":2,"off":[]}"#] {
            fs::write(&vault, bad).unwrap();
            fs::write(&global, bad).unwrap();
            assert!(read_vault(t.path()).contains("x"), "{bad}");
            assert!(read_global(data.path()).contains("x"), "{bad}");
            let e = set_vault(t.path(), "x", true).unwrap_err();
            assert!(e.contains(VAULT_FILE), "{e}");
            let e = set_global(data.path(), "x", true).unwrap_err();
            assert!(e.contains(GLOBAL_FILE), "{e}");
            assert_eq!(fs::read_to_string(&vault).unwrap(), bad);
            assert_eq!(fs::read_to_string(&global).unwrap(), bad);
        }
    }

    #[test]
    fn global_switches_live_in_the_app_data_folder() {
        let data = tempfile::tempdir().unwrap();
        set_global(data.path(), "g", false).unwrap();
        assert!(read_global(data.path()).contains("g"));
        assert!(data.path().join("skills/global-off.json").is_file());
        let both = read_switches(Path::new("/nowhere"), Some(data.path()));
        assert!(both.global.contains("g") && both.vault.is_empty());
    }

    #[test]
    fn sixteen_threads_switching_at_once_lose_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().to_path_buf();
        let data = tempfile::tempdir().unwrap();
        let handles: Vec<_> = (0..16)
            .map(|i| {
                let (root, data) = (root.clone(), data.path().to_path_buf());
                std::thread::spawn(move || {
                    set_vault(&root, &format!(".agents/skills/s{i}"), false).unwrap();
                    set_global(&data, &format!("g{i}"), false).unwrap();
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let (v, g) = (read_vault(&root), read_global(data.path()));
        for i in 0..16 {
            assert!(v.contains(&format!(".agents/skills/s{i}")), "vault {i}");
            assert!(g.contains(&format!("g{i}")), "global {i}");
        }
    }

    #[test]
    fn a_moved_or_deleted_folder_takes_its_entries_along() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path();
        set_vault(root, "Proj/.agents/skills/a", false).unwrap();
        set_vault(root, "Proj2/.agents/skills/b", false).unwrap();
        set_vault(root, ".agents/skills/c", false).unwrap();
        // a project folder renamed: its skills stay off at the new path
        on_move(root, "Proj", "Renamed/Proj").unwrap();
        let off = read_vault(root);
        assert!(off.contains("Renamed/Proj/.agents/skills/a"));
        assert!(!off.contains("Proj/.agents/skills/a"));
        // a name that only starts the same is not under it
        assert!(off.contains("Proj2/.agents/skills/b") && off.contains(".agents/skills/c"));
        // a skill folder renamed
        on_move(root, ".agents/skills/c", ".agents/skills/d").unwrap();
        assert!(read_vault(root).contains(".agents/skills/d"));
        on_delete(root, "Renamed").unwrap();
        let off = read_vault(root);
        assert!(
            !off.contains("Renamed/Proj/.agents/skills/a")
                && off.contains("Proj2/.agents/skills/b")
        );
        // nothing under the path: nothing is written (no file appears)
        let fresh = tempfile::tempdir().unwrap();
        on_move(fresh.path(), "a", "b").unwrap();
        on_delete(fresh.path(), "a").unwrap();
        assert!(!fresh.path().join(".writer").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_switch_file_that_links_out_of_the_vault_is_followed_on_the_desktop_only() {
        let (t, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let theirs = out.path().join("skills.json");
        let text = r#"{"version":1,"off":["a"]}"#;
        fs::write(&theirs, text).unwrap();
        fs::create_dir(t.path().join(".writer")).unwrap();
        std::os::unix::fs::symlink(&theirs, t.path().join(VAULT_FILE)).unwrap();
        let host = crate::features::HostGuard::host();
        // not read, and not taken for "every skill is on": a skill the user switched off stays off
        let off = read_vault(t.path());
        assert!(off.contains("a") && off.contains("anything") && !off.is_empty());
        for refused in [
            set_vault(t.path(), "b", false),
            on_move(t.path(), "a", "c"),
            on_delete(t.path(), "a"),
        ] {
            assert_eq!(
                refused.unwrap_err(),
                ".writer/skills.json is a link that leads out of the vault"
            );
        }
        assert_eq!(fs::read_to_string(&theirs).unwrap(), text);
        drop(host);
        let off = read_vault(t.path());
        assert!(off.contains("a") && !off.contains("b"));
        set_vault(t.path(), "b", false).unwrap();
        assert!(fs::read_to_string(&theirs).unwrap().contains("\"b\""));
        assert!(t.path().join(VAULT_FILE).is_symlink());
    }

    /// Security review R5, on both: a file that is there and cannot be read is not replaced.
    #[test]
    fn a_switch_file_that_cannot_be_read_turns_no_skill_on_and_is_not_replaced() {
        let t = tempfile::tempdir().unwrap();
        fs::create_dir(t.path().join(".writer")).unwrap();
        fs::write(t.path().join(VAULT_FILE), b"\xff\xfe").unwrap();
        assert!(read_vault(t.path()).contains("a"));
        assert!(set_vault(t.path(), "a", true).is_err());
        assert_eq!(fs::read(t.path().join(VAULT_FILE)).unwrap(), b"\xff\xfe");
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_writer_folder_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(out.path(), t.path().join(".writer")).unwrap();
        assert!(set_vault(t.path(), "x", false).is_err());
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
    }
}
