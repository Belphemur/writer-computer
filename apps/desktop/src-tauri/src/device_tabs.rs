//! Open tabs per device (spec `SPECs/device-tabs-spec.md`, ADR
//! `docs/decisions/2026-11-30-keep-each-devices-open-tabs-in-its-own-file-in-the-vault.md`).
//!
//! Each device writes only its own list, `.writer/sessions/<device-id>.json`: the device name, the
//! time of its last change (to the list, the name or the active tab) and the open tabs
//! (vault-relative paths, titles, which one is active, pinned), never note contents. One writer per
//! file means a synced vault (Git, iCloud, Syncthing) never conflicts. The device's id and name are
//! `crate::device`'s.
//!
//! Tauri-free. The gate and the name are `crate::device`'s process-wide state, fed from the
//! settings: with sharing off ([`device::sharing_open_tabs`] false) [`publish`] and [`list`] return
//! before any IO: nothing is written, read or created. Every other device is listed, whatever its age; its file is pruned by
//! the next device that publishes only once both its `updated_at` and its local mtime are older than [`prune_secs`]. Files written by other devices are untrusted input:
//! ids, names, titles and paths are re-validated on read, a file that does not parse is skipped and
//! counted (and logged without its path), never an error for the rest. The folder is reached in one
//! place ([`dir`]) that refuses any symlink on the way.

use crate::device;
use crate::open_folder;
use crate::vault_ops;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The folder in the vault, vault-relative with forward slashes; one `<device-id>.json` per device.
/// Every path here is derived from it.
pub const REL_DIR: &str = ".writer/sessions";
const VERSION: u32 = 1;

/// The timing of the lists (`shared/device-tabs.json`).
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Timing {
    prune_secs: u64,
}

fn timing() -> &'static Timing {
    static TIMING: std::sync::LazyLock<Timing> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("../../shared/device-tabs.json"))
            .expect("shared/device-tabs.json parses")
    });
    &TIMING
}

/// Deleting another device's file is destructive: it needs `updated_at` older than this (a clock
/// that is behind must not delete a live device's file) AND a file this device has not touched for
/// as long (the local mtime, which a Git pull that brought a copy moves).
pub fn prune_secs() -> u64 {
    timing().prune_secs
}

/// The one writer at a time: [`publish`] and [`remove_own`] both hold it, so turning sharing off
/// can never be followed by the write of a publish that started before it.
static WRITE: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
/// A device file larger than this is a mistake, not a tab list.
const MAX_BYTES: u64 = 512 * 1024;
const MAX_TABS: usize = 200;
const MAX_TITLE_CHARS: usize = 200;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeviceTabsError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(String),
}

fn io(e: std::io::Error) -> DeviceTabsError {
    DeviceTabsError::Io(e.to_string())
}

/// One open tab: a path inside the vault and what to call it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tab {
    /// Vault-relative, forward slashes.
    pub path: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

/// The shape of `.writer/sessions/<device-id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct DeviceFile {
    version: u32,
    device_id: String,
    device_name: String,
    /// Unix seconds of the last change to the list (a write that changes nothing is skipped, so
    /// this is not the time of the last write).
    updated_at: u64,
    /// Index into `tabs`.
    #[serde(default)]
    active: Option<usize>,
    #[serde(default)]
    tabs: Vec<Tab>,
}

/// A tab of another device, as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TabRow {
    pub path: String,
    pub title: String,
    pub pinned: bool,
    /// The file is in this vault right now (false: greyed out).
    pub exists: bool,
}

/// Another device and its tabs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Device {
    pub device_id: String,
    pub device_name: String,
    pub updated_at: u64,
    pub active: Option<usize>,
    pub tabs: Vec<TabRow>,
}

/// The other devices, newest first, and how many files could not be read.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
pub struct Listing {
    pub devices: Vec<Device>,
    pub skipped: usize,
}

/// Is `rel` (vault-relative, forward slashes) in the folder the devices write to? The one rule
/// other parts ask (the Git cadence does not start from these files, the commit names them).
pub fn is_session_path(rel: &str) -> bool {
    rel.strip_prefix(REL_DIR)
        .is_some_and(|rest| rest.starts_with('/'))
}

/// Is `path` (absolute, as the watcher reports it) another device's list in the vault `root`:
/// inside the folder, a `<valid id>.json`, not `own_id`'s (temp files and other names are not).
pub fn is_other_device_file(root: &Path, path: &Path, own_id: &str) -> bool {
    path.parent() == Some(root.join(REL_DIR).as_path())
        && device_id_of(path).is_some_and(|id| id != own_id)
}

// -- write ------------------------------------------------------------------

/// `<root>/.writer/sessions`, the one way into the folder: every step must be a plain directory
/// (a symlinked `.writer` or `sessions`, in or out of the vault, is refused). A folder that is not
/// there is made when `create`, else `None`.
/// The answer has its links resolved, and what is read, written or removed in it goes through
/// `open_folder`: a link put there since is not followed.
fn dir(root: &Path, create: bool) -> Result<Option<PathBuf>, DeviceTabsError> {
    let mut path = root.canonicalize().map_err(io)?;
    for part in REL_DIR.split('/') {
        path.push(part);
        match std::fs::symlink_metadata(&path) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                return Err(DeviceTabsError::Invalid(format!(
                    "{REL_DIR} must be a folder inside the vault"
                )))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(None);
                }
                open_folder::create_dir(&path).map_err(io)?;
            }
            Err(e) => return Err(io(e)),
        }
    }
    Ok(Some(path))
}

fn cap(text: &str, chars: usize) -> String {
    text.chars()
        .filter(|c| !c.is_control())
        .take(chars)
        .collect()
}

/// Keeps the tabs a vault may hold (a lexical check: a path from another machine, or a bug, never
/// names a place outside the vault), at most [`MAX_TABS`]; returns the tabs and where `active`
/// moved to among them.
fn clean_tabs(tabs: Vec<Tab>, active: Option<usize>) -> (Vec<Tab>, Option<usize>) {
    let mut kept = Vec::new();
    let mut new_active = None;
    for (i, tab) in tabs.into_iter().enumerate() {
        if kept.len() >= MAX_TABS || !vault_ops::rel_allowed(&tab.path, &[]) {
            continue;
        }
        if active == Some(i) {
            new_active = Some(kept.len());
        }
        kept.push(Tab {
            title: cap(&tab.title, MAX_TITLE_CHARS),
            ..tab
        });
    }
    (kept, new_active)
}

/// Writes this device's list into the vault and prunes the devices gone for [`prune_secs`].
/// `Ok(true)` when the file was written; `Ok(false)` when sharing is off, or the list, the name and
/// the active tab are what the file already says (no write, whatever the file's age: `updated_at`
/// is the time of the last change). `now` is unix seconds.
pub fn publish(
    root: &Path,
    app_dir: &Path,
    tabs: Vec<Tab>,
    active: Option<usize>,
    now: u64,
) -> Result<bool, DeviceTabsError> {
    if !device::sharing_open_tabs() {
        return Ok(false);
    }
    let _write = WRITE.lock();
    // asked again under the lock: sharing may have been turned off while this waited
    if !device::sharing_open_tabs() {
        return Ok(false);
    }
    let id = device::id(app_dir).map_err(io)?;
    let name = device::name();
    let (tabs, active) = clean_tabs(tabs, active);
    let Some(dir) = dir(root, true)? else {
        return Ok(false);
    };
    prune(&dir, &id, now);
    let file_name = format!("{id}.json");
    if let Some(old) = read_file(&dir.join(&file_name)) {
        if old.version == VERSION
            && old.device_name == name
            && old.active == active
            && old.tabs == tabs
        {
            return Ok(false);
        }
    }
    let file = DeviceFile {
        version: VERSION,
        device_id: id,
        device_name: name,
        updated_at: now,
        active,
        tabs,
    };
    let mut text =
        serde_json::to_string_pretty(&file).map_err(|e| DeviceTabsError::Io(e.to_string()))?;
    text.push('\n');
    vault_ops::write_bytes(&dir.join(&file_name), text.as_bytes())
        .map_err(|e| DeviceTabsError::Io(e.to_string()))?;
    Ok(true)
}

/// The device id a file in the folder is named after (`<valid id>.json`), `None` for any other
/// name (a temp file, another extension). The one reader of that naming.
fn device_id_of(path: &Path) -> Option<&str> {
    path.file_name()?
        .to_str()?
        .strip_suffix(".json")
        .filter(|id| device::valid_id(id))
}

/// Deletes the other devices' files that are both `updated_at` more than [`prune_secs`] ago and
/// untouched on this disk for as long (clock skew, and a copy that rode in with a Git pull, never
/// delete a live device's file). A device that comes back writes its file again; in Git
/// the delete against that new edit resolves to the edit, as for every file (no conflict). A file
/// that does not parse is left alone (it may be mid-sync).
fn prune(dir: &Path, own_id: &str, now: u64) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if device_id_of(&path).is_none_or(|id| id == own_id) {
            continue;
        }
        let touched = std::fs::symlink_metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(now, |d| d.as_secs());
        let old_content =
            read_file(&path).is_some_and(|f| now.saturating_sub(f.updated_at) > prune_secs());
        if old_content && now.saturating_sub(touched) > prune_secs() {
            if let Err(e) = open_folder::remove(&path) {
                log::debug!("device tabs: could not prune a stale device file: {e}");
            }
        }
    }
}

/// Turning sharing off: deletes this device's own file, only if there is one, and never creates
/// anything (no id, no folder). Returns whether a file was removed.
pub fn remove_own(root: &Path, app_dir: &Path) -> Result<bool, DeviceTabsError> {
    let _write = WRITE.lock();
    let Some(id) = device::existing_id(app_dir) else {
        return Ok(false);
    };
    let Some(dir) = dir(root, false)? else {
        return Ok(false);
    };
    let file = dir.join(format!("{id}.json"));
    match std::fs::symlink_metadata(&file) {
        Ok(m) if m.is_file() => open_folder::remove(&file).map(|()| true).map_err(io),
        _ => Ok(false),
    }
}

// -- read -------------------------------------------------------------------

/// A device file, `None` when it is missing, too big, not a plain file or not valid.
fn read_file(path: &Path) -> Option<DeviceFile> {
    let file = open_folder::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_BYTES {
        return None;
    }
    serde_json::from_reader(std::io::BufReader::new(file)).ok()
}

/// One entry of the folder as a device: `Ok(None)` for a file that is not a device file (a temp
/// file, another extension), `Err` for a device file that cannot be used. `root` is canonical.
fn read_device(root: &Path, entry: &Path) -> Result<Option<Device>, ()> {
    let Some(id) = device_id_of(entry) else {
        return Ok(None);
    };
    let file = read_file(entry).ok_or(())?;
    if file.version != VERSION || file.device_id != id {
        return Err(());
    }
    let (tabs, active) = clean_tabs(file.tabs, file.active);
    let tabs = tabs
        .into_iter()
        .map(|t| TabRow {
            // confined: a link inside the vault that leads out of it is not a file of this vault
            exists: vault_ops::confine(root, &t.path).is_ok_and(|c| c.abs.is_file()),
            path: t.path,
            title: t.title,
            pinned: t.pinned,
        })
        .collect();
    let name = device::clean_name(&file.device_name);
    Ok(Some(Device {
        device_id: file.device_id,
        device_name: if name.is_empty() {
            "Other device".into()
        } else {
            name
        },
        updated_at: file.updated_at,
        active,
        tabs,
    }))
}

static LAST_SKIPPED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The other devices' lists, every valid one whatever its age, newest first. Sharing off: empty,
/// nothing read. This device's own file is left out; a file that cannot be read is skipped,
/// counted, and logged (never its path) when the count changes.
pub fn list(root: &Path, app_dir: &Path) -> Result<Listing, DeviceTabsError> {
    if !device::sharing_open_tabs() {
        return Ok(Listing::default());
    }
    let Some(folder) = dir(root, false)? else {
        return Ok(Listing::default());
    };
    let entries = std::fs::read_dir(&folder).map_err(io)?;
    let canonical = root.canonicalize().map_err(io)?;
    // a read never makes an id: a device that never published has no file of its own to leave out
    let identity = device::existing_identity(app_dir);
    let ours = |id: &str| {
        identity
            .as_ref()
            .is_some_and(|i| i.id == id || i.previous.iter().any(|p| p == id))
    };
    let mut listing = Listing::default();
    for entry in entries.flatten() {
        match read_device(&canonical, &entry.path()) {
            Ok(Some(d)) if !ours(&d.device_id) => listing.devices.push(d),
            Ok(_) => {}
            Err(()) => listing.skipped += 1,
        }
    }
    let before = LAST_SKIPPED.swap(listing.skipped, std::sync::atomic::Ordering::Relaxed);
    if listing.skipped != before {
        log::warn!(
            "device tabs: skipped {} unreadable device file(s)",
            listing.skipped
        );
    }
    listing.devices.sort_by(|a, b| {
        b.updated_at
            .cmp(&a.updated_at)
            .then(a.device_id.cmp(&b.device_id))
    });
    Ok(listing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn tab(path: &str) -> Tab {
        Tab {
            path: path.into(),
            title: path.trim_end_matches(".md").into(),
            pinned: false,
        }
    }

    /// Two devices share one vault: `a` and `b` are their app data dirs. The rig holds the lock
    /// of the process-wide gate and name for the whole test, and starts with sharing on as
    /// "Laptop".
    struct Rig {
        vault: TempDir,
        a: TempDir,
        b: TempDir,
        _globals: device::GlobalsGuard,
    }

    fn rig() -> Rig {
        let globals = device::GlobalsGuard::new();
        device::set_sharing(true);
        device::set_configured("Laptop");
        Rig {
            vault: TempDir::new().unwrap(),
            a: TempDir::new().unwrap(),
            b: TempDir::new().unwrap(),
            _globals: globals,
        }
    }

    /// The unix time now, for the tests that look at a file's real mtime.
    fn unix_now() -> u64 {
        crate::commands::recents::now_secs()
    }

    fn set_mtime(path: &Path, secs_ago: u64) {
        let when = std::time::SystemTime::now() - std::time::Duration::from_secs(secs_ago);
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(when)
            .unwrap();
    }

    fn id(app: &TempDir) -> String {
        device::id(app.path()).unwrap()
    }

    fn file_of(r: &Rig, app: &TempDir) -> PathBuf {
        r.vault.path().join(format!("{REL_DIR}/{}.json", id(app)))
    }

    fn entries(dir: &Path) -> usize {
        std::fs::read_dir(dir).map(|d| d.count()).unwrap_or(0)
    }

    fn list_now(r: &Rig, app: &TempDir) -> Listing {
        list(r.vault.path(), app.path()).unwrap()
    }

    #[test]
    fn a_published_list_is_read_by_the_other_device_with_its_flags() {
        let r = rig();
        std::fs::write(r.vault.path().join("here.md"), "x").unwrap();
        let tabs = vec![
            tab("here.md"),
            Tab {
                pinned: true,
                ..tab("gone.md")
            },
        ];
        assert!(publish(r.vault.path(), r.a.path(), tabs, Some(1), 100).unwrap());

        let listing = list_now(&r, &r.b);
        assert_eq!(listing.skipped, 0);
        let [d] = listing.devices.as_slice() else {
            panic!("one device")
        };
        assert_eq!(d.device_name, "Laptop");
        assert_eq!(d.updated_at, 100);
        assert_eq!(d.active, Some(1));
        assert_eq!(d.device_id, id(&r.a));
        assert!(d.tabs[0].exists && !d.tabs[0].pinned);
        assert!(!d.tabs[1].exists && d.tabs[1].pinned);
    }

    #[test]
    fn the_own_file_is_left_out() {
        let r = rig();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap();
        assert!(list_now(&r, &r.a).devices.is_empty());
    }

    #[test]
    fn devices_are_listed_newest_first() {
        let r = rig();
        let c = TempDir::new().unwrap();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 10).unwrap();
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, 30).unwrap();
        let times: Vec<u64> = list_now(&r, &r.b)
            .devices
            .iter()
            .map(|d| d.updated_at)
            .collect();
        assert_eq!(times, vec![30, 10]);
    }

    #[test]
    fn a_write_that_changes_nothing_leaves_the_file_alone_however_old_it_is() {
        let r = rig();
        let tabs = || vec![tab("a.md"), tab("b.md")];
        assert!(publish(r.vault.path(), r.a.path(), tabs(), Some(0), 5).unwrap());
        let file = file_of(&r, &r.a);
        let before = std::fs::read(&file).unwrap();

        // Soon after, same list: no write.
        assert!(!publish(r.vault.path(), r.a.path(), tabs(), Some(0), 99).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), before);

        // A different active tab is a change.
        assert!(publish(r.vault.path(), r.a.path(), tabs(), Some(1), 100).unwrap());
        let changed = std::fs::read(&file).unwrap();
        assert_ne!(changed, before);

        // The same list days later: still nothing to write, `updated_at` stays the last change.
        let days = 100 + 5 * 86_400;
        assert!(!publish(r.vault.path(), r.a.path(), tabs(), Some(1), days).unwrap());
        assert_eq!(std::fs::read(&file).unwrap(), changed);
        assert_eq!(list_now(&r, &r.b).devices[0].updated_at, 100);

        // A change days later rewrites it with the new time.
        assert!(publish(r.vault.path(), r.a.path(), tabs(), Some(0), days).unwrap());
        assert_eq!(list_now(&r, &r.b).devices[0].updated_at, days);
    }

    #[test]
    fn the_file_holds_no_note_contents_and_no_stray_files() {
        let r = rig();
        std::fs::write(r.vault.path().join("a.md"), "SECRET BODY").unwrap();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], Some(0), 1).unwrap();
        assert_eq!(entries(&r.vault.path().join(REL_DIR)), 1);
        let text = std::fs::read_to_string(file_of(&r, &r.a)).unwrap();
        assert!(!text.contains("SECRET"));
    }

    #[test]
    fn off_means_no_io_at_all() {
        let r = rig();
        // the gate is the process-wide one, fed from the settings
        let cfg = TempDir::new().unwrap();
        let mut settings = crate::config::Settings::new(cfg.path().to_path_buf()).unwrap();
        settings
            .set_global(
                device::SHARE_TABS_KEY,
                crate::config::ConfigValue::Bool(false),
            )
            .unwrap();
        device::apply_settings(&settings);
        assert!(!publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap());
        assert_eq!(
            list(r.vault.path(), r.a.path()).unwrap(),
            Listing::default()
        );
        assert_eq!(entries(r.vault.path()), 0, "no .writer folder made");
        assert_eq!(entries(r.a.path()), 0, "no device id made");
    }

    #[test]
    fn a_corrupt_or_foreign_file_is_skipped_and_counted() {
        let r = rig();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap();
        let dir = r.vault.path().join(REL_DIR);
        std::fs::write(dir.join("broken.json"), "{ not json").unwrap();
        // A well-formed file whose inner id does not match its name is not trusted.
        std::fs::write(
            dir.join("liar.json"),
            r#"{"version":1,"device_id":"someone-else","device_name":"x","updated_at":1}"#,
        )
        .unwrap();
        // Not device files at all: ignored without a count.
        std::fs::write(dir.join("notes.txt"), "hi").unwrap();
        std::fs::write(dir.join(".hidden.json.tmp"), "hi").unwrap();

        let listing = list_now(&r, &r.b);
        assert_eq!(listing.devices.len(), 1, "the good file still lists");
        assert_eq!(listing.skipped, 2);
    }

    #[test]
    fn paths_that_leave_the_vault_are_dropped_on_read_and_write() {
        let r = rig();
        let evil = "evil-device";
        let dir = r.vault.path().join(REL_DIR);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join(format!("{evil}.json")),
            format!(
                r#"{{"version":1,"device_id":"{evil}","device_name":"E","updated_at":1,"active":1,
                "tabs":[{{"path":"../../etc/passwd","title":"x"}},{{"path":"/abs.md","title":"y"}},
                {{"path":"ok.md","title":"z"}}]}}"#
            ),
        )
        .unwrap();
        let listing = list_now(&r, &r.b);
        let tabs = &listing.devices[0].tabs;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].path, "ok.md");
        assert_eq!(
            listing.devices[0].active, None,
            "active pointed at a dropped tab"
        );

        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("../x.md"), tab("/y.md"), tab("fine.md")],
            Some(2),
            1,
        )
        .unwrap();
        let mine = list_now(&r, &r.b);
        let mine = mine
            .devices
            .iter()
            .find(|d| d.device_id == id(&r.a))
            .unwrap();
        assert_eq!(mine.tabs.len(), 1);
        assert_eq!(mine.active, Some(0), "active follows its tab");
    }

    #[test]
    fn a_renamed_device_rewrites_its_file() {
        let r = rig();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap();
        device::set_configured("Desk");
        assert!(publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 2).unwrap());
        assert_eq!(list_now(&r, &r.b).devices[0].device_name, "Desk");
    }

    #[test]
    fn a_device_two_days_old_is_listed_and_kept() {
        let r = rig();
        let now = unix_now();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("a.md")],
            None,
            now - 2 * 86_400,
        )
        .unwrap();
        assert_eq!(list_now(&r, &r.b).devices.len(), 1);
        publish(r.vault.path(), r.b.path(), vec![tab("b.md")], None, now).unwrap();
        assert!(file_of(&r, &r.a).exists());
    }

    #[test]
    fn a_clock_ahead_is_still_listed() {
        let r = rig();
        let now = unix_now();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("a.md")],
            None,
            now + 10 * 3600,
        )
        .unwrap();
        assert_eq!(list_now(&r, &r.b).devices.len(), 1);
    }

    #[test]
    fn a_file_is_pruned_only_when_old_in_content_and_untouched_on_this_disk() {
        let r = rig();
        let c = TempDir::new().unwrap();
        let now = unix_now();
        let old = now - prune_secs() - 3600;
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, old).unwrap();
        let file = file_of(&r, &r.a);

        // old inside, but this disk touched it a moment ago (a Git pull): kept
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, now).unwrap();
        assert!(file.exists(), "a fresh mtime protects it");

        // untouched here for a while, but not past the prune age: kept
        set_mtime(&file, prune_secs() / 2);
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, now + 1).unwrap();
        assert!(file.exists(), "a recent mtime alone protects it");

        // untouched here for as long as well: pruned, and the publisher's own file never
        set_mtime(&file, prune_secs() + 3600);
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, now + 2).unwrap();
        assert!(!file.exists());
        assert!(file_of(&r, &c).exists());
    }

    #[test]
    fn a_file_recent_in_content_is_kept_even_when_untouched_on_this_disk() {
        let r = rig();
        let c = TempDir::new().unwrap();
        let now = unix_now();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("a.md")],
            None,
            now - prune_secs() / 2,
        )
        .unwrap();
        set_mtime(&file_of(&r, &r.a), prune_secs() + 3600);
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, now).unwrap();
        assert!(
            file_of(&r, &r.a).exists(),
            "a recent updated_at alone protects it"
        );
    }

    #[test]
    fn the_own_file_is_never_pruned() {
        let r = rig();
        let now = unix_now();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("a.md")],
            None,
            now - prune_secs() - 3600,
        )
        .unwrap();
        set_mtime(&file_of(&r, &r.a), prune_secs() + 3600);
        // an unchanged list writes nothing, but the prune pass runs and must spare the own file
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, now).unwrap();
        assert!(file_of(&r, &r.a).exists());
    }

    #[test]
    fn pruning_leaves_a_file_it_cannot_read_and_a_recent_one() {
        let r = rig();
        let c = TempDir::new().unwrap();
        let now = unix_now();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("a.md")],
            None,
            now - prune_secs() / 2,
        )
        .unwrap();
        set_mtime(&file_of(&r, &r.a), 3 * prune_secs());
        let dir = r.vault.path().join(REL_DIR);
        std::fs::write(dir.join("half-synced.json"), "{ ").unwrap();
        set_mtime(&dir.join("half-synced.json"), 3 * prune_secs());
        publish(r.vault.path(), c.path(), vec![tab("c.md")], None, now).unwrap();
        assert!(file_of(&r, &r.a).exists(), "under 30 days inside: kept");
        assert!(dir.join("half-synced.json").exists());
    }

    /// The host name the id was made on is no longer this one: the next `publish` makes a new id.
    fn change_host(app: &TempDir) -> String {
        let old = id_of_file(app);
        std::fs::write(
            app.path().join(device::ID_FILE),
            format!("{old}\nother-host\n"),
        )
        .unwrap();
        old
    }

    fn id_of_file(app: &TempDir) -> String {
        device::existing_id(app.path()).unwrap()
    }

    #[test]
    fn a_host_name_change_leaves_the_old_id_to_the_prune_rule_in_every_vault() {
        let r = rig();
        let v2 = TempDir::new().unwrap();
        let long_ago = unix_now() - prune_secs() - 3600;
        for vault in [r.vault.path(), v2.path()] {
            publish(vault, r.a.path(), vec![tab("a.md")], None, long_ago).unwrap();
        }
        let old = change_host(&r.a);
        let old_file = |vault: &Path| vault.join(format!("{REL_DIR}/{old}.json"));
        for vault in [r.vault.path(), v2.path()] {
            set_mtime(&old_file(vault), prune_secs() + 60);
        }
        // a read first: it never makes the id (the id file is as it was) and lists no one
        let before = std::fs::read(r.a.path().join(device::ID_FILE)).unwrap();
        assert!(list(r.vault.path(), r.a.path()).unwrap().devices.is_empty());
        assert_eq!(
            std::fs::read(r.a.path().join(device::ID_FILE)).unwrap(),
            before
        );

        // then a publish in each vault: the new id's file is written and the old one pruned
        for vault in [r.vault.path(), v2.path()] {
            publish(vault, r.a.path(), vec![tab("a.md")], None, unix_now()).unwrap();
            assert!(!old_file(vault).exists(), "pruned by the one rule");
            assert!(vault.join(format!("{REL_DIR}/{}.json", id(&r.a))).exists());
        }
        assert_ne!(id(&r.a), old);
    }

    #[test]
    fn an_old_id_file_that_is_current_is_kept_but_never_listed_to_its_own_device() {
        let r = rig();
        let now = unix_now();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, now).unwrap();
        let old = change_host(&r.a);
        // a copied app dir: the old id is another machine's live file
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, now).unwrap();
        let old_file = r.vault.path().join(format!("{REL_DIR}/{old}.json"));
        assert!(old_file.exists(), "updated now: kept");
        let from_a: Vec<_> = list_now(&r, &r.a).devices;
        assert!(
            from_a.iter().all(|d| d.device_id != old),
            "the previous id is not another device"
        );
        let from_b: Vec<_> = list_now(&r, &r.b).devices;
        assert!(
            from_b.iter().any(|d| d.device_id == old),
            "another device still sees it"
        );
    }

    #[test]
    fn a_publish_waiting_when_sharing_goes_off_writes_nothing() {
        let r = rig();
        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap();
        let file = file_of(&r, &r.a);
        assert!(file.exists());
        let (vault, app) = (r.vault.path().to_path_buf(), r.a.path().to_path_buf());
        let hold = WRITE.lock();
        let pending =
            std::thread::spawn(move || publish(&vault, &app, vec![tab("later.md")], None, 2));
        std::thread::sleep(std::time::Duration::from_millis(150));
        // off arrives while the publish waits; its removal comes after the publish's turn
        device::set_sharing(false);
        drop(hold);
        assert!(
            !pending.join().unwrap().unwrap(),
            "the waiting publish found sharing off"
        );
        remove_own(r.vault.path(), r.a.path()).unwrap();
        assert!(!file.exists(), "no file is left");
        assert_eq!(entries(&r.vault.path().join(REL_DIR)), 0);
    }

    #[test]
    fn remove_own_deletes_only_this_devices_file_and_makes_nothing() {
        let r = rig();
        // never shared: nothing to remove, nothing made
        assert!(!remove_own(r.vault.path(), r.a.path()).unwrap());
        assert_eq!(entries(r.vault.path()), 0);
        assert_eq!(entries(r.a.path()), 0);

        publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).unwrap();
        publish(r.vault.path(), r.b.path(), vec![tab("b.md")], None, 1).unwrap();
        assert!(remove_own(r.vault.path(), r.a.path()).unwrap());
        assert!(!file_of(&r, &r.a).exists());
        assert!(file_of(&r, &r.b).exists(), "another device's file stays");
        assert!(
            !remove_own(r.vault.path(), r.a.path()).unwrap(),
            "already gone"
        );
    }

    /// The folder was plain when it was looked at and is a link when it is used.
    #[cfg(unix)]
    #[test]
    fn a_sessions_folder_swapped_after_it_was_checked_leads_nowhere() {
        let (vault, out) = (TempDir::new().unwrap(), TempDir::new().unwrap());
        let name = "x-device.json";
        let text = r#"{"version":1,"device_id":"x-device","device_name":"X","updated_at":1}"#;
        std::fs::write(out.path().join(name), text).unwrap();
        let folder = dir(vault.path(), true).unwrap().unwrap();
        std::fs::write(folder.join(name), text).unwrap();
        assert!(read_file(&folder.join(name)).is_some());
        std::fs::remove_dir_all(&folder).unwrap();
        std::os::unix::fs::symlink(out.path(), &folder).unwrap();
        assert!(read_file(&folder.join(name)).is_none());
        prune(&folder, "own-device", u64::MAX);
        assert_eq!(
            std::fs::read_to_string(out.path().join(name)).unwrap(),
            text
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_sessions_folder_is_never_written_or_read_through() {
        let r = rig();
        let outside = TempDir::new().unwrap();
        std::fs::write(
            outside.path().join("x-device.json"),
            r#"{"version":1,"device_id":"x-device","device_name":"X","updated_at":1}"#,
        )
        .unwrap();
        std::fs::create_dir(r.vault.path().join(".writer")).unwrap();
        std::os::unix::fs::symlink(outside.path(), r.vault.path().join(REL_DIR)).unwrap();

        let err = publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1);
        assert!(matches!(err, Err(DeviceTabsError::Invalid(_))));
        assert_eq!(entries(outside.path()), 1, "nothing written outside");
        assert!(matches!(
            list(r.vault.path(), r.b.path()),
            Err(DeviceTabsError::Invalid(_))
        ));
        assert!(remove_own(r.vault.path(), r.a.path()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_writer_folder_is_refused_and_a_link_out_is_not_an_existing_tab() {
        let r = rig();
        let outside = TempDir::new().unwrap();
        std::os::unix::fs::symlink(outside.path(), r.vault.path().join(".writer")).unwrap();
        assert!(publish(r.vault.path(), r.a.path(), vec![tab("a.md")], None, 1).is_err());
        assert_eq!(entries(outside.path()), 0);

        // fresh folders, the same lock (a second `rig()` would wait for the first)
        let r = Rig {
            vault: TempDir::new().unwrap(),
            a: TempDir::new().unwrap(),
            b: TempDir::new().unwrap(),
            _globals: r._globals,
        };
        std::fs::write(outside.path().join("secret.md"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), r.vault.path().join("out")).unwrap();
        publish(
            r.vault.path(),
            r.a.path(),
            vec![tab("out/secret.md")],
            None,
            1,
        )
        .unwrap();
        let listing = list_now(&r, &r.b);
        assert!(!listing.devices[0].tabs[0].exists, "it leaves the vault");
    }

    #[test]
    fn the_watcher_filter_names_only_other_devices_files() {
        let root = Path::new("/vault");
        let p = |rel: &str| root.join(rel);
        assert!(is_other_device_file(
            root,
            &p(".writer/sessions/dev-b.json"),
            "dev-a"
        ));
        assert!(!is_other_device_file(
            root,
            &p(".writer/sessions/dev-a.json"),
            "dev-a"
        ));
        assert!(!is_other_device_file(
            root,
            &p(".writer/sessions/.dev-b.json.1234.tmp"),
            "dev-a"
        ));
        assert!(!is_other_device_file(
            root,
            &p(".writer/sessions/notes.txt"),
            "dev-a"
        ));
        assert!(!is_other_device_file(root, &p(".writer/config"), "dev-a"));
        assert!(!is_other_device_file(
            root,
            &p("Notes/sessions/dev-b.json"),
            "dev-a"
        ));
        assert!(is_session_path(".writer/sessions/x.json"));
        assert!(!is_session_path(".writer/config"));
    }
}
