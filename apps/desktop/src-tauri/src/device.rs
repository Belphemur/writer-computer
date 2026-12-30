//! This device's identity, the one place that knows it: the host name, the name the user gave the
//! device (`workspace.device-name`, blank means the host name) and a stable random id kept in the
//! app data dir. Used by the open tabs of the vault's devices (`device_tabs`) and by the
//! `Writer-Device:` trailer of the Git history (`git::device`), so a device has one name.
//!
//! Tauri-free. The configured name is process-wide state fed from the settings
//! ([`apply_settings`], at startup and after every global write, like the log level); the `writer`
//! CLI has no settings layer and falls back to the host name.

use crate::config::Settings;
use parking_lot::RwLock;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

/// `workspace.device-name` (global, blank means the host name).
pub const NAME_SETTING_KEY: &str = "workspace.device-name";
/// `workspace.sync-open-tabs` (global, default on): the gate of `device_tabs`.
pub const SHARE_TABS_KEY: &str = "workspace.sync-open-tabs";
/// The device id's file in the app data dir.
pub const ID_FILE: &str = "device-id";
const MAX_NAME_CHARS: usize = 64;
const MAX_ID_CHARS: usize = 64;

static CONFIGURED: RwLock<String> = RwLock::new(String::new());
static SHARING: AtomicBool = AtomicBool::new(true);
static HOST_MODE: AtomicBool = AtomicBool::new(false);

/// Marks this process as the pinned headless host (set once by `writer serve`): every identity
/// entry point then keeps the stored id across a host-name change (SPECs/server-mode-spec.md 2.1).
pub fn set_host_mode(on: bool) {
    HOST_MODE.store(on, Ordering::Relaxed);
}

/// Is this process the pinned headless host?
pub fn host_mode() -> bool {
    HOST_MODE.load(Ordering::Relaxed)
}

/// Feeds the configured name and the open-tabs gate from the settings (both global).
pub fn apply_settings(settings: &Settings) {
    let name = settings
        .get_global_or_default(NAME_SETTING_KEY)
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    set_configured(name);
    let sharing = settings
        .get_global_or_default(SHARE_TABS_KEY)
        .and_then(|v| v.as_bool())
        .unwrap_or(true);
    set_sharing(sharing);
}

/// Is this device sharing its open tabs? Rust's own gate, read by `device_tabs` on every call: off
/// means off in every window, whatever a window believes.
pub fn sharing_open_tabs() -> bool {
    SHARING.load(Ordering::Relaxed)
}

pub fn set_sharing(on: bool) {
    SHARING.store(on, Ordering::Relaxed);
}

/// Tests that read or set the process-wide name or gate hold this, so they do not interleave.
#[cfg(test)]
pub(crate) fn lock_globals() -> parking_lot::MutexGuard<'static, ()> {
    static LOCK: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    LOCK.lock()
}

/// The one test guard for the process-wide device globals: it holds the lock for the test's whole
/// body and restores `host_mode`, the configured name and the open-tabs gate to their defaults on
/// every exit path (including a panic). `Drop` runs before the lock field is released, so the
/// reset is serialized with every other test that touches these globals.
#[cfg(test)]
pub(crate) struct GlobalsGuard {
    _lock: parking_lot::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl GlobalsGuard {
    pub(crate) fn new() -> Self {
        let lock = lock_globals();
        set_host_mode(false);
        set_configured("");
        set_sharing(true);
        *RESOLVED.write() = None;
        Self { _lock: lock }
    }
}

#[cfg(test)]
impl Drop for GlobalsGuard {
    fn drop(&mut self) {
        set_host_mode(false);
        set_configured("");
        set_sharing(true);
        *RESOLVED.write() = None;
    }
}

pub fn set_configured(name: &str) {
    *CONFIGURED.write() = name.to_string();
}

/// The machine's host name, `None` when the system will not say.
#[cfg(unix)]
pub fn hostname() -> Option<String> {
    let mut buf = [0u8; 256];
    // SAFETY: `buf` is valid for `buf.len() - 1` bytes; gethostname NUL-terminates within it.
    let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len() - 1) };
    if rc != 0 {
        return None;
    }
    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
    let host = String::from_utf8_lossy(&buf[..end]).trim().to_string();
    (!host.is_empty()).then_some(host)
}

#[cfg(not(unix))]
pub fn hostname() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .map(|h| h.trim().to_string())
        .filter(|h| !h.is_empty())
}

/// A name fit to show: control characters dropped, trimmed, at most [`MAX_NAME_CHARS`].
pub fn clean_name(raw: &str) -> String {
    let text: String = raw.chars().filter(|c| !c.is_control()).collect();
    text.trim().chars().take(MAX_NAME_CHARS).collect()
}

/// The name for a configured value: it, else the host name, else "Unknown device".
pub fn name_from(configured: &str) -> String {
    let named = clean_name(configured);
    if !named.is_empty() {
        return named;
    }
    hostname()
        .map(|h| clean_name(&h))
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "Unknown device".to_string())
}

/// This device's name: the setting, else the host name.
pub fn name() -> String {
    name_from(&CONFIGURED.read())
}

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= MAX_ID_CHARS
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The id file: the id, the host name it was made on, and every id it replaced (one per line,
/// newest first). A mixed line order from older files is still read as "all the ids after the
/// host are mine".
fn read_id_file(app_dir: &Path) -> std::io::Result<Option<(Identity, String)>> {
    let text = match std::fs::read_to_string(app_dir.join(ID_FILE)) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        // a read error (permissions, IO) is never a reason to mint/rotate a new identity; keep
        // the file name (never the full path) and the OS cause for the startup error
        Err(e) => return Err(std::io::Error::new(e.kind(), format!("{ID_FILE}: {e}"))),
    };
    let mut lines = text.lines().map(str::trim);
    let id = lines.next().unwrap_or_default().to_string();
    if !valid_id(&id) {
        // corrupt/legacy content: repair by minting once (the existing behaviour)
        return Ok(None);
    }
    let host = lines.next().unwrap_or_default().to_string();
    let previous: Vec<String> = lines.filter(|p| valid_id(p)).map(str::to_string).collect();
    Ok(Some((Identity { id, previous }, host)))
}

/// This device's id and every id it replaced when the host name changed. A copied app-data
/// folder also claims the old chats (the epoch bump on claim is the fence).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub id: String,
    /// The ids this one replaced, newest first (the id file was made on another host name, or
    /// the app data dir was copied to another machine): the files named after them are this
    /// device's own.
    pub previous: Vec<String>,
}

/// This process's resolved identity (the last identity read), so the ownership checks that only
/// receive the current id string (the CLI and Tauri commands alike) still know every replaced id.
static RESOLVED: RwLock<Option<Identity>> = RwLock::new(None);

fn register(identity: &Identity) {
    *RESOLVED.write() = Some(identity.clone());
}

/// The one rule for "is `owner` one of this device's ids": its current id or any id it replaced.
pub(crate) fn is_own_replaced_id(current: &str, owner: &str) -> bool {
    if current == owner {
        return true;
    }
    RESOLVED
        .read()
        .as_ref()
        .is_some_and(|i| i.id == current && i.previous.iter().any(|p| p == owner))
}

/// The identity behind an id this device was given earlier: when it was replaced since (the host
/// name changed), the current id and every id before it. An id that is not this device's is
/// itself, with no history.
pub(crate) fn identity_of(id: &str) -> Identity {
    RESOLVED
        .read()
        .as_ref()
        .filter(|i| i.id == id || i.previous.iter().any(|p| p == id))
        .cloned()
        .unwrap_or_else(|| Identity {
            id: id.to_string(),
            previous: Vec::new(),
        })
}

/// This device's identity if it has one made, without making it (a read that must not write).
pub fn existing_identity(app_dir: &Path) -> Option<Identity> {
    let found = read_id_file(app_dir)
        .ok()
        .flatten()
        .map(|(identity, _)| identity);
    if let Some(identity) = &found {
        register(identity);
    }
    found
}

/// This device's id if it has one made, without making it.
pub fn existing_id(app_dir: &Path) -> Option<String> {
    existing_identity(app_dir).map(|i| i.id)
}

/// This device's stable random id, made (and kept) the first time. Not in the vault: a vault
/// synced to two machines must see two ids. The id file also holds the host name it was made on;
/// when the host name is not that any more a new id is made so two machines never share one, and
/// every old id stays known in `previous`. A host name that cannot be read (or an id-file read
/// error) never rotates it.
pub fn identity(app_dir: &Path) -> std::io::Result<Identity> {
    identity_with(app_dir, hostname().as_deref(), false)
}

/// [`identity`] for a given host name (the seam the tests use).
pub fn identity_on(app_dir: &Path, host: &str) -> std::io::Result<Identity> {
    identity_with(app_dir, Some(host), false)
}

/// The headless host's identity: keeps the stored id when the host name differs (one process,
/// one data dir, never copied between machines; a container recreate or image upgrade must not
/// rotate it, SPECs/server-mode-spec.md 2.1).
pub fn identity_pinned(app_dir: &Path) -> std::io::Result<Identity> {
    identity_with(app_dir, hostname().as_deref(), true)
}

/// [`identity_pinned`] for a given host name (the seam the tests use).
pub fn identity_pinned_on(app_dir: &Path, host: &str) -> std::io::Result<Identity> {
    identity_with(app_dir, Some(host), true)
}

fn identity_with(app_dir: &Path, host: Option<&str>, pinned: bool) -> std::io::Result<Identity> {
    let pinned = pinned || host_mode();
    let old = read_id_file(app_dir)?;
    if let Some((identity, made_on)) = &old {
        // pinned host, unknown host name, or the stored host name matching (an empty stored
        // host name means "made before a host name was known"): keep the id, never rotate
        if pinned || host.is_none() || made_on.is_empty() || host.is_some_and(|h| made_on == h) {
            register(identity);
            return Ok(identity.clone());
        }
    }
    std::fs::create_dir_all(app_dir)?;
    let id = uuid::Uuid::new_v4().to_string();
    let mut previous: Vec<String> = Vec::new();
    if let Some((old_identity, _)) = old {
        previous.push(old_identity.id);
        previous.extend(old_identity.previous);
    }
    let host_line = host.unwrap_or_default();
    let mut text = format!("{id}\n{host_line}\n");
    for prev in &previous {
        text.push_str(prev);
        text.push('\n');
    }
    crate::plugins::write_atomic(app_dir, ID_FILE, text.as_bytes())
        .map_err(std::io::Error::other)?;
    let identity = Identity { id, previous };
    register(&identity);
    Ok(identity)
}

/// [`identity`]'s id alone.
pub fn id(app_dir: &Path) -> std::io::Result<String> {
    identity(app_dir).map(|i| i.id)
}

/// The headless host's id: the pinned one, minted when there is none yet.
pub fn host_id(app_dir: &Path) -> Option<String> {
    existing_id(app_dir).or_else(|| id(app_dir).ok())
}

/// The desktop's identity: resolved once through [`id`] — minted on the first run and rotated
/// once when the stored host name is not this host (the pinned headless host keeps it). Every
/// desktop Tauri path (the agent commands, the desktop chat port, relocate/retitle) resolves its
/// id here so a note is claimed, fenced and written by the one id this device acts as. Read-only
/// consumers (the CLI, `device_tabs` reads and `remove_own`) and the host keep
/// [`existing_id`]/[`identity_pinned`].
pub(crate) fn desktop_id(app_dir: &Path) -> Option<String> {
    id(app_dir).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn the_name_is_the_setting_else_the_host_name() {
        assert_eq!(name_from("  Desk\u{7}top  "), "Desktop");
        assert_eq!(name_from(&"x".repeat(200)).chars().count(), MAX_NAME_CHARS);
        let fallback = name_from("   ");
        assert!(!fallback.is_empty());
        // the host name goes through the same cleaning (a CI runner's name is longer than the cap)
        let expected = hostname()
            .map(|h| clean_name(&h))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| "Unknown device".into());
        assert_eq!(fallback, expected);
    }

    #[test]
    fn the_settings_feed_the_one_name_the_git_trailer_uses() {
        let _g = GlobalsGuard::new();
        set_configured("Studio Mac");
        assert_eq!(name(), "Studio Mac");
        assert_eq!(crate::git::device::name(), "Studio Mac");
        set_configured("");
        assert_eq!(crate::git::device::name(), name_from(""));
    }

    #[test]
    fn an_earlier_id_finds_the_identity_that_replaced_it() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        let old = identity_on(app.path(), "host-a").unwrap();
        assert_eq!(identity_of(&old.id), old);
        let new = identity_on(app.path(), "host-b").unwrap();
        assert_eq!(identity_of(&old.id), new);
        assert_eq!(identity_of(&new.id), new);
        assert_eq!(new.previous, [old.id]);
        let other = identity_of("someone-else");
        assert_eq!(
            (other.id.as_str(), other.previous.len()),
            ("someone-else", 0)
        );
    }

    #[test]
    fn the_id_is_stable_and_repaired() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        assert_eq!(existing_id(app.path()), None, "reading makes nothing");
        assert_eq!(std::fs::read_dir(app.path()).unwrap().count(), 0);
        let first = id(app.path()).unwrap();
        assert_eq!(id(app.path()).unwrap(), first);
        assert_eq!(existing_id(app.path()), Some(first));
        std::fs::write(app.path().join(ID_FILE), "../../bad id").unwrap();
        let repaired = id(app.path()).unwrap();
        assert!(valid_id(&repaired));
    }

    #[test]
    fn an_id_made_on_another_host_is_replaced_and_the_old_one_kept_as_previous() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        std::fs::write(app.path().join(ID_FILE), "cloned-id\nsome-other-host\n").unwrap();
        let made = identity_on(app.path(), "this-host").unwrap();
        assert_ne!(made.id, "cloned-id");
        assert_eq!(made.previous, ["cloned-id"]);
        // then it is stable, and the previous id stays known
        assert_eq!(identity_on(app.path(), "this-host").unwrap(), made);
        assert_eq!(existing_identity(app.path()), Some(made));
        // a first run replaced nothing
        let fresh = TempDir::new().unwrap();
        assert!(identity_on(fresh.path(), "h").unwrap().previous.is_empty());
    }

    #[test]
    fn the_host_identity_mode_keeps_the_stored_id_across_a_different_host_name() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        std::fs::write(app.path().join(ID_FILE), "host-id-1\nwriter-server\n").unwrap();
        let kept = identity_pinned_on(app.path(), "another-host").unwrap();
        assert_eq!(kept.id, "host-id-1");
        assert!(kept.previous.is_empty());
        // a first run makes one, then keeps it across host names too
        let fresh = TempDir::new().unwrap();
        let first = identity_pinned_on(fresh.path(), "host-a").unwrap();
        assert_eq!(identity_pinned_on(fresh.path(), "host-b").unwrap(), first);
    }

    #[test]
    fn host_mode_pins_every_identity_entry_and_desktop_still_rotates() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        let other_host = format!("other-host-{}", hostname().unwrap_or_default());
        std::fs::write(
            app.path().join(ID_FILE),
            format!("host-id-1\n{other_host}\n"),
        )
        .unwrap();
        set_host_mode(true);
        assert!(host_mode());
        assert_eq!(id(app.path()).unwrap(), "host-id-1");
        assert_eq!(existing_id(app.path()).as_deref(), Some("host-id-1"));
        set_host_mode(false);
        let rotated = identity_on(app.path(), "a-different-host").unwrap();
        assert_ne!(rotated.id, "host-id-1");
        assert_eq!(rotated.previous, ["host-id-1"]);
    }

    #[test]
    fn the_desktop_identity_resolves_and_rotates_once() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        let other_host = format!("other-host-{}", hostname().unwrap_or_default());
        let old = identity_on(app.path(), &other_host).unwrap();
        let resolved = desktop_id(app.path()).expect("the desktop resolves an identity");
        assert_ne!(resolved, old.id, "a different host rotates once");
        assert_eq!(existing_id(app.path()), Some(resolved.clone()));
        assert_eq!(desktop_id(app.path()), Some(resolved.clone()));
        // an id kept on this host is stable
        let stable = identity_on(app.path(), &hostname().unwrap_or_default()).unwrap();
        assert_eq!(stable.id, resolved);
        // the replaced id is kept in the full previous list, and a second rotation keeps both
        let first = existing_identity(app.path()).unwrap();
        assert_eq!(first.previous, vec![old.id.clone()]);
        let second = identity_on(app.path(), "a-third-host").unwrap();
        assert_eq!(second.previous, vec![first.id.clone(), old.id.clone()]);
        assert!(is_own_replaced_id(&second.id, &old.id));
        assert!(is_own_replaced_id(&second.id, &first.id));
        // a fresh app data folder mints one
        let fresh = TempDir::new().unwrap();
        let minted = desktop_id(fresh.path()).expect("minted");
        assert!(valid_id(&minted));
        assert_eq!(existing_id(fresh.path()), Some(minted));
    }

    #[test]
    fn an_unknown_host_name_or_an_id_file_read_error_never_rotates_the_id() {
        let _g = GlobalsGuard::new();
        let app = TempDir::new().unwrap();
        let made = identity_with(app.path(), Some("host-a"), false).unwrap();
        // host name unavailable (None): keep the stored identity
        let kept = identity_with(app.path(), None, false).unwrap();
        assert_eq!(kept, made);
        assert_eq!(existing_identity(app.path()), Some(made.clone()));
        // an id file that cannot be read as a file (a directory there): Err, never a new id
        let broken = TempDir::new().unwrap();
        std::fs::create_dir_all(broken.path().join(ID_FILE)).unwrap();
        assert!(identity_with(broken.path(), Some("host-b"), false).is_err());
        assert_eq!(existing_identity(broken.path()), None);
    }

    #[test]
    fn the_open_tabs_gate_follows_the_settings() {
        let _g = GlobalsGuard::new();
        let dir = TempDir::new().unwrap();
        let mut settings = Settings::new(dir.path().to_path_buf()).unwrap();
        apply_settings(&settings);
        assert!(sharing_open_tabs(), "on by default");
        settings
            .set_global(SHARE_TABS_KEY, crate::config::ConfigValue::Bool(false))
            .unwrap();
        apply_settings(&settings);
        assert!(!sharing_open_tabs());
        set_sharing(true);
    }
}
