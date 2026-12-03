//! Taking Writer's copies out of a vault (ADR 2026-12-01, point 4; spec
//! `SPECs/managed-vault-skills-spec.md` "Migration"). Writer's chats get the skills from the
//! session bundle, so the copies in `.agents/skills` and `.claude/skills` are only for agents
//! Writer does not start, which is the opt-in setting `workspace.managed-agent-skills`.
//!
//! [`remove_vault_copies`] is the one cleanup: the first open of a vault with this version runs
//! it through [`run_job`] with [`Job::Open`] (once per vault), and turning the setting off runs it
//! again ([`Job::Setting`]). Both read the setting inside the sync lock, right before they act. It removes
//! only what Writer can prove it wrote: a folder whose `SKILL.md` carries the marker (any
//! version), and in it the files the marker lists. A file that is exactly what this version
//! installs is deleted; an edited one, or one of an older version, goes to the Trash (and stays when
//! the Trash fails). Unmarked folders, adopted skills (marker removed), unlisted files and anything
//! behind a link that leaves the vault are never touched.
//! Nothing is removed or moved through a link (ADR 2026-12-02 (3) point 2): a folder is acted on
//! only by a path with no link in it, so a `.claude/skills` linked to `.agents/skills` never
//! reaches into the folder it points to, and a folder reachable only through a link stays (kept).
//! The one exception to leaving links alone is a dangling link entry to a folder just removed,
//! which goes itself (`remove_file` on a link never touches its target). Tauri-free.
//!
//! The record of the vaults already migrated is Writer's own file in the app data
//! (`agent-skills/migrated.json`, keyed by the vault's canonical path), never in the vault.

use super::{
    install_on, managed_folders, open_root, parse_marker, remove_marked_files, sync_locked,
    Disposal, Mode, RemoveError, SyncReport, Vault, SKILL_FILE, SYNC_LOCK,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

const RECORD_DIR: &str = "agent-skills";
const RECORD_FILE: &str = "migrated.json";

/// The record file: held across the check, the removal and the write of a migration, and by a
/// reader, so two migrations never both run and a record is never half written. Always taken
/// after `SYNC_LOCK`.
static RECORD_LOCK: Mutex<()> = Mutex::new(());

/// What a cleanup did, as counts only (a path is never logged or reported).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Cleanup {
    /// Managed skill folders taken out whole (each real folder once, a link to it not counted).
    pub removed: usize,
    /// Left in part or whole, for good: a listed path behind a link or out of the folder, a file
    /// the Trash would not take, a file the marker does not list. It would never succeed on a
    /// retry, so it does not hold a migration back.
    pub kept: usize,
    /// Could not be removed (an I/O error): the migration is not recorded and retries.
    pub failed: usize,
}

/// How a file that is not exactly what this version installs reaches the Trash.
pub type Trash<'a> = &'a dyn Fn(&Path) -> Result<(), String>;

/// The OS Trash.
pub fn system_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| e.to_string())
}

/// Remove every Writer-marked skill folder under the vault's two skills roots, whatever its
/// version (see the module doc for what stays). Errors are per folder, in the counts; the
/// function itself only fails when `root` is not an openable directory.
pub fn remove_vault_copies(root: &Path, trash: Trash<'_>) -> Result<Cleanup, String> {
    let root = open_root(root)?;
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Ok(cleanup_locked(root, trash))
}

/// [`remove_vault_copies`] with `SYNC_LOCK` held by the caller.
fn cleanup_locked(root: std::path::PathBuf, trash: Trash<'_>) -> Cleanup {
    // Only a folder reached by a path with no link in it is acted on (ADR 2026-12-02 (3) point 2):
    // `.claude/skills` linked to `.agents/skills` lists one folder twice, and the copy reached
    // through the link is never the one that is removed. A folder reachable only through a link
    // (a linked skills folder, a per-skill link) stays, counted as kept.
    let mut by_real: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut via_link: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for d in managed_folders(&root) {
        let direct = d.listed == d.real
            && crate::fs_entry::symlink_in_path(&root, Path::new(&d.listed)).is_none();
        if direct {
            by_real.entry(d.real).or_default();
        } else {
            via_link.entry(d.real).or_default().push(d.listed);
        }
    }
    let mut out = Cleanup::default();
    for (real, listed) in via_link {
        match by_real.get_mut(&real) {
            Some(links) => links.extend(listed),
            None => out.kept += 1,
        }
    }
    let v = Vault {
        root,
        mode: Mode::Apply,
    };
    let disposal = Disposal::TrashUnlessCurrent(trash);
    for (real, listed) in by_real {
        let step = v
            .confine(&real)
            .and_then(|abs| {
                let text =
                    std::fs::read_to_string(abs.join(SKILL_FILE)).map_err(|e| e.to_string())?;
                let marker = parse_marker(&text).ok_or("the marker is gone")?;
                Ok((abs, marker))
            })
            .map_err(RemoveError::Io)
            .and_then(|(abs, marker)| {
                remove_marked_files(&v, &real, &abs, &marker, &disposal)?;
                Ok(abs)
            });
        match step {
            Ok(abs) if std::fs::symlink_metadata(&abs).is_err() => {
                out.removed += 1;
                // a link to the folder now dangles: the link entry itself goes (only one whose
                // own folder has no link in its path), never anything behind it
                for l in &listed {
                    let at = v.root.join(l);
                    let parent_rel = Path::new(l).parent().unwrap_or(Path::new(""));
                    if crate::fs_entry::symlink_in_path(&v.root, parent_rel).is_none()
                        && std::fs::symlink_metadata(&at).is_ok_and(|m| m.file_type().is_symlink())
                    {
                        let _ = std::fs::remove_file(at);
                    }
                }
            }
            // an unlisted file keeps the folder, and so the links to it
            Ok(_) | Err(RemoveError::Kept(_)) => out.kept += 1,
            Err(RemoveError::Io(_)) => out.failed += 1,
        }
    }
    log::info!(
        "managed skills: vault cleanup removed {}, kept {}, failed {}",
        out.removed,
        out.kept,
        out.failed
    );
    out
}

/// What the first open of a vault did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migration {
    /// Recorded earlier: nothing to do.
    AlreadyDone,
    /// Cleaned and recorded.
    Done(Cleanup),
    /// A folder could not be removed: not recorded, the next open retries.
    Failed(Cleanup),
}

/// Why a job runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Job {
    /// A vault was opened: the sync when the install is on, else the once-per-vault migration.
    Open,
    /// The setting changed: the sync when it is on, else the cleanup (every time).
    Setting,
}

/// What a job did.
#[derive(Debug)]
pub enum Outcome {
    Synced(SyncReport),
    Migrated(Migration),
    Cleaned(Cleanup),
}

/// The one thing the app and the CLI run for the vault install: read the setting INSIDE the sync
/// lock, right before acting (`install_on`), so the last setting wins whichever window or thread
/// got here first, then sync (on) or clean (off). `held` are the skills of features that are off.
pub fn run_job(data_dir: &Path, root: &Path, held: &[&str], job: Job) -> Result<Outcome, String> {
    run_job_with(data_dir, root, held, job, &system_trash)
}

/// [`run_job`] with the Trash injected.
pub fn run_job_with(
    data_dir: &Path,
    root: &Path,
    held: &[&str],
    job: Job,
    trash: Trash<'_>,
) -> Result<Outcome, String> {
    let root = open_root(root)?;
    let key = key_of(&root)?;
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if install_on(data_dir) {
        return Ok(Outcome::Synced(sync_locked(root, Mode::Apply, held)));
    }
    match job {
        Job::Setting => Ok(Outcome::Cleaned(cleanup_locked(root, trash))),
        Job::Open => migrate_locked(data_dir, root, key, trash).map(Outcome::Migrated),
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Record {
    vaults: BTreeMap<String, Entry>,
}

/// One migrated vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub removed: usize,
}

fn key_of(root: &Path) -> Result<String, String> {
    root.canonicalize()
        .map(|p| p.to_string_lossy().into_owned())
        .map_err(|e| format!("cannot open the vault: {}", e.kind()))
}

fn read_record(dir: &Path) -> Record {
    match std::fs::read_to_string(dir.join(RECORD_FILE)) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|_| {
            // a damaged record migrates again, which only removes marked copies
            log::warn!("managed skills: the migration record is unreadable, starting over");
            Record::default()
        }),
        Err(_) => Record::default(),
    }
}

/// The record of the vault at `root`, `None` when it was not migrated (or the record is unreadable).
pub fn recorded(data_dir: &Path, root: &Path) -> Option<Entry> {
    let key = key_of(root).ok()?;
    let _guard = RECORD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    read_record(&data_dir.join(RECORD_DIR))
        .vaults
        .get(&key)
        .copied()
}

/// Adds `key` to the record; `RECORD_LOCK` is held by the caller.
fn write_record_locked(data_dir: &Path, key: String, entry: Entry) -> Result<(), String> {
    let dir = data_dir.join(RECORD_DIR);
    if std::fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_symlink()) {
        return Err("the agent-skills folder is a link".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create it: {}", e.kind()))?;
    let mut record = read_record(&dir);
    record.vaults.insert(key, entry);
    let body = serde_json::to_vec_pretty(&record).map_err(|e| e.to_string())?;
    crate::plugins::write_atomic(&dir, RECORD_FILE, &body)
}

/// The once-per-vault migration (the install is off). One lock holds the check, the removal and
/// the write; the vault is recorded only when no folder failed, so a failure retries next open.
fn migrate_locked(
    data_dir: &Path,
    root: std::path::PathBuf,
    key: String,
    trash: Trash<'_>,
) -> Result<Migration, String> {
    let _record = RECORD_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = data_dir.join(RECORD_DIR);
    if read_record(&dir).vaults.contains_key(&key) {
        return Ok(Migration::AlreadyDone);
    }
    let cleanup = cleanup_locked(root, trash);
    if cleanup.failed > 0 {
        return Ok(Migration::Failed(cleanup));
    }
    write_record_locked(
        data_dir,
        key,
        Entry {
            removed: cleanup.removed,
        },
    )?;
    Ok(Migration::Done(cleanup))
}
