//! Paired desktops (`SPECs/server-mode-spec.md` §4.1): `<data-dir>/control/devices.json` (0600,
//! atomic, no symlink) holds `{ "devices": [ { "deviceId", "name", "tokenHash", "createdAt" } ] }`.
//! Only the lowercase hex SHA-256 of each 64-character hex device token (32 bytes from two
//! UUIDv4 draws, 244 random bits) is stored; the plaintext token is returned once in `PairIssued`
//! and never written on the host. A record also keeps the ids its token stood for before the
//! desktop's host name changed (`replacedIds`): the chats and questions of an old id stay the
//! device's.

use super::identity::ensure_control_dir;
use super::sha256_hex;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEVICES_FILE: &str = "devices.json";
/// The most paired desktops one host accepts.
pub const MAX_DEVICES: usize = 64;
/// The refusal when the store is already at [`MAX_DEVICES`].
pub const CAP_ERROR: &str = "too many paired devices";

static DEVICES_LOCK: Mutex<()> = Mutex::new(());

/// One paired desktop as stored on the host (token hash only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeviceRecord {
    pub device_id: String,
    pub name: String,
    pub token_hash: String,
    pub created_at: u64,
    /// The ids this device was paired under before, newest first: each was the record's id when
    /// this same token presented the next one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced_ids: Vec<String>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DevicesDoc {
    #[serde(default)]
    devices: Vec<DeviceRecord>,
}

pub fn devices_path(data_dir: &Path) -> PathBuf {
    super::identity::control_dir(data_dir).join(DEVICES_FILE)
}

/// The lowercase hex SHA-256 of a device token (the canonical 64-char hex token string).
pub fn token_hash(token: &str) -> String {
    sha256_hex(token.as_bytes())
}

/// A fresh device token: 32 bytes hex-encoded as 64 lowercase hex characters (two UUIDv4 values
/// supply 256 OS-RNG bits; their twelve fixed version/variant bits leave 244 random bits, ample
/// for a bearer token).
pub fn new_token() -> String {
    let mut out = String::with_capacity(64);
    for _ in 0..2 {
        let bytes = uuid::Uuid::new_v4().into_bytes();
        for byte in bytes {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
        }
    }
    out
}

fn load_doc(data_dir: &Path) -> Result<DevicesDoc, String> {
    let dir = super::identity::control_dir(data_dir);
    crate::plugins::require_plain_dir(&dir)
        .map_err(|_| "the control directory is not a plain directory".to_string())?;
    let path = devices_path(data_dir);
    match crate::plugins::plain_file_present(&path) {
        Ok(false) => return Ok(DevicesDoc::default()),
        Ok(true) => {}
        Err(_) => return Err("the paired devices file is not a plain file".into()),
    }
    let raw =
        std::fs::read(&path).map_err(|_| "the paired devices file is unreadable".to_string())?;
    serde_json::from_slice(&raw).map_err(|_| "the paired devices file is unreadable".to_string())
}

fn store_doc(data_dir: &Path, doc: &DevicesDoc) -> Result<(), String> {
    let dir = ensure_control_dir(data_dir)?;
    let path = devices_path(data_dir);
    crate::plugins::plain_file_present(&path)
        .map_err(|_| "the paired devices file is not a plain file".to_string())?;
    let bytes = serde_json::to_vec(doc).map_err(|_| "the paired devices could not be encoded")?;
    crate::plugins::write_atomic_private(&dir, DEVICES_FILE, &bytes, 0o600)
}

/// Every paired device, in stored order. A missing file is an empty list; a malformed file or
/// symlink is an error (never silently reset).
pub fn list(data_dir: &Path) -> Result<Vec<DeviceRecord>, String> {
    let _guard = DEVICES_LOCK.lock();
    Ok(load_doc(data_dir)?.devices)
}

/// Authenticate a device token: the record whose stored hash matches (constant-time compare), or
/// `None`. Every stored hash is compared so a hit does not short-circuit visibly.
pub fn authenticate(data_dir: &Path, token: &str) -> Result<Option<DeviceRecord>, String> {
    let _guard = DEVICES_LOCK.lock();
    let doc = load_doc(data_dir)?;
    Ok(position_of_token(&doc, token).map(|i| doc.devices[i].clone()))
}

fn position_of_token(doc: &DevicesDoc, token: &str) -> Option<usize> {
    let computed = token_hash(token);
    let mut matched = None;
    for (i, record) in doc.devices.iter().enumerate() {
        if crate::ipc::protocol::token_matches(&record.token_hash, &computed) {
            matched = Some(i);
        }
    }
    matched
}

/// Authenticate the device that presents `token` as `device_id`: its record, or `None`.
///
/// A desktop whose host name changed goes by a new id and names the old ones in `claimed`. The
/// token is the proof: when the record it opens is stored under one of them, the record moves to
/// the new id. Refused, with nothing changed: an id that is not valid, this host's own, or
/// another record's (one paired desktop never takes the place of another).
pub fn authenticate_as(
    data_dir: &Path,
    token: &str,
    device_id: &str,
    claimed: &[String],
) -> Result<Option<DeviceRecord>, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let Some(at) = position_of_token(&doc, token) else {
        return Ok(None);
    };
    if doc.devices[at].device_id == device_id {
        return Ok(Some(doc.devices[at].clone()));
    }
    let old = doc.devices[at].device_id.clone();
    let taken = doc.devices.iter().any(|r| r.device_id == device_id)
        || crate::device::existing_id(data_dir).is_some_and(|host| host == device_id);
    if !claimed.contains(&old) || !crate::device::valid_id(device_id) || taken {
        return Ok(None);
    }
    let record = &mut doc.devices[at];
    record.device_id = device_id.to_string();
    record.replaced_ids.retain(|id| id != device_id);
    record.replaced_ids.insert(0, old.clone());
    record
        .replaced_ids
        .truncate(super::protocol::MAX_REPLACED_IDS);
    let record = record.clone();
    store_doc(data_dir, &doc)?;
    // the sessions still open under the old id end; the desktop connects again as the new one
    notify_revoked(data_dir, &old);
    Ok(Some(record))
}

/// The ids the paired device `device_id` had before (see [`DeviceRecord::replaced_ids`]).
pub fn replaced_ids(data_dir: &Path, device_id: &str) -> Result<Vec<String>, String> {
    let _guard = DEVICES_LOCK.lock();
    Ok(load_doc(data_dir)?
        .devices
        .into_iter()
        .find(|r| r.device_id == device_id)
        .map(|r| r.replaced_ids)
        .unwrap_or_default())
}

/// The id the device that a note calls `id` is paired under now: `id` itself unless a record
/// replaced it.
pub fn current_id(data_dir: &Path, id: &str) -> Result<String, String> {
    let _guard = DEVICES_LOCK.lock();
    let doc = load_doc(data_dir)?;
    if doc.devices.iter().any(|r| r.device_id == id) {
        return Ok(id.to_string());
    }
    Ok(doc
        .devices
        .into_iter()
        .find(|r| r.replaced_ids.iter().any(|old| old == id))
        .map_or_else(|| id.to_string(), |r| r.device_id))
}

/// Live-session watches: a revocation closes the device's authenticated sessions promptly, even
/// one that stopped reading (the write deadline bounds it too).
type WatchKey = (PathBuf, String);
type WatchSender = tokio::sync::watch::Sender<bool>;
type Watchers = Mutex<HashMap<WatchKey, Vec<(u64, WatchSender)>>>;
static WATCHERS: std::sync::OnceLock<Watchers> = std::sync::OnceLock::new();
static NEXT_WATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn watchers() -> &'static Watchers {
    WATCHERS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn notify_revoked(data_dir: &Path, device_id: &str) {
    let key = (data_dir.to_path_buf(), device_id.to_string());
    let removed = watchers().lock().remove(&key);
    if let Some(list) = removed {
        for (_, tx) in list {
            let _ = tx.send(true);
        }
    }
}

/// Watch one device's live session: `changed()` resolves (and `is_revoked()` becomes true) once
/// the device is revoked.
pub struct DeviceWatch {
    key: WatchKey,
    id: u64,
    rx: tokio::sync::watch::Receiver<bool>,
}

impl DeviceWatch {
    pub fn is_revoked(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn changed(&mut self) {
        let _ = self.rx.changed().await;
    }
}

impl Drop for DeviceWatch {
    fn drop(&mut self) {
        let mut guard = watchers().lock();
        if let Some(list) = guard.get_mut(&self.key) {
            list.retain(|(id, _)| *id != self.id);
            if list.is_empty() {
                guard.remove(&self.key);
            }
        }
    }
}

/// Register a live session for `device_id` so [`revoke`] closes it.
pub fn watch(data_dir: &Path, device_id: &str) -> DeviceWatch {
    let key = (data_dir.to_path_buf(), device_id.to_string());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let id = NEXT_WATCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut guard = watchers().lock();
    let list = guard.entry(key.clone()).or_default();
    list.retain(|(_, tx)| tx.receiver_count() > 0);
    list.push((id, tx));
    DeviceWatch { key, id, rx }
}

/// Whether `device_id` is still paired with exactly `token_hash` (the live-session check): a
/// revoke, or a revoke and re-pair with a fresh token, both fail. A missing file is no devices;
/// a malformed or symlinked file is an error.
pub fn device_matches(data_dir: &Path, device_id: &str, token_hash: &str) -> Result<bool, String> {
    let _guard = DEVICES_LOCK.lock();
    let doc = load_doc(data_dir)?;
    Ok(doc.devices.iter().any(|r| {
        r.device_id == device_id && crate::ipc::protocol::token_matches(&r.token_hash, token_hash)
    }))
}

/// Store a newly paired desktop (or replace the record of an already-paired device id with its
/// fresh token and name). Capped at [`MAX_DEVICES`]; refuses to grow past the cap. The sessions
/// the replaced token opened end at once. Answers the record it replaced, for [`undo_add`].
pub fn add(
    data_dir: &Path,
    device_id: &str,
    name: &str,
    token: &str,
    created_at: u64,
) -> Result<Option<DeviceRecord>, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let mut record = DeviceRecord {
        device_id: device_id.to_string(),
        name: name.to_string(),
        token_hash: token_hash(token),
        created_at,
        replaced_ids: Vec::new(),
    };
    let previous = if let Some(existing) = doc
        .devices
        .iter_mut()
        .find(|r| r.device_id == record.device_id)
    {
        record.replaced_ids = existing.replaced_ids.clone();
        Some(std::mem::replace(existing, record))
    } else {
        if doc.devices.len() >= MAX_DEVICES {
            return Err(CAP_ERROR.into());
        }
        doc.devices.push(record);
        None
    };
    store_doc(data_dir, &doc)?;
    if previous.is_some() {
        notify_revoked(data_dir, device_id);
    }
    Ok(previous)
}

/// Take back an [`add`] whose token never reached the desktop: the record it replaced is there
/// again, or the new one is gone. Nothing happens when the record has moved on since.
pub fn undo_add(
    data_dir: &Path,
    device_id: &str,
    token_hash: &str,
    previous: Option<DeviceRecord>,
) -> Result<(), String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let Some(at) = doc
        .devices
        .iter()
        .position(|r| r.device_id == device_id && r.token_hash == token_hash)
    else {
        return Ok(());
    };
    match previous {
        Some(previous) => doc.devices[at] = previous,
        None => {
            doc.devices.remove(at);
        }
    }
    store_doc(data_dir, &doc)
}

/// Remove the paired device `device_id`; `true` when it was there. Idempotent: revoking an
/// already-revoked device writes nothing and returns `false`.
pub fn revoke(data_dir: &Path, device_id: &str) -> Result<bool, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let before = doc.devices.len();
    doc.devices.retain(|r| r.device_id != device_id);
    if doc.devices.len() == before {
        return Ok(false);
    }
    store_doc(data_dir, &doc)?;
    notify_revoked(data_dir, device_id);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_32_bytes_hex_with_244_random_bits_and_only_hashes_are_stored() {
        let token = new_token();
        assert_eq!(token.len(), 64);
        assert!(token
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)));
        assert_ne!(token, new_token());
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), "d1", "Desk", &token, 100).unwrap();
        let raw = std::fs::read(devices_path(dir.path())).unwrap();
        let text = String::from_utf8(raw).unwrap();
        assert!(!text.contains(&token), "the token is never stored");
        assert!(text.contains(&token_hash(&token)));
        let doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        let rec = &doc["devices"][0];
        assert_eq!(rec["deviceId"], "d1");
        assert_eq!(rec["name"], "Desk");
        assert_eq!(rec["createdAt"], 100);
        assert_eq!(rec["tokenHash"], token_hash(&token));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(devices_path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        assert_eq!(
            authenticate(dir.path(), &token).unwrap().unwrap().device_id,
            "d1"
        );
        assert!(list(dir.path())
            .unwrap()
            .iter()
            .any(|r| r.device_id == "d1"));
        assert!(!list(dir.path())
            .unwrap()
            .iter()
            .any(|r| r.device_id == "nope"));
        let hash = token_hash(&token);
        assert!(device_matches(dir.path(), "d1", &hash).unwrap());
        assert!(!device_matches(dir.path(), "d1", &token_hash("other")).unwrap());
        assert!(!device_matches(dir.path(), "nope", &hash).unwrap());
        assert!(authenticate(dir.path(), "wrong").unwrap().is_none());
        assert!(authenticate(dir.path(), &token_hash(&token))
            .unwrap()
            .is_none());
        // re-pairing the same device id replaces its record (fresh token only)
        let token2 = new_token();
        add(dir.path(), "d1", "Desk 2", &token2, 200).unwrap();
        assert_eq!(list(dir.path()).unwrap().len(), 1);
        assert!(authenticate(dir.path(), &token).unwrap().is_none());
        assert!(
            !device_matches(dir.path(), "d1", &hash).unwrap(),
            "re-pairing with a fresh token invalidates the old session hash"
        );
        assert!(device_matches(dir.path(), "d1", &token_hash(&token2)).unwrap());
        assert_eq!(
            authenticate(dir.path(), &token2).unwrap().unwrap().name,
            "Desk 2"
        );
        assert!(revoke(dir.path(), "d1").unwrap());
        assert!(!revoke(dir.path(), "d1").unwrap());
        assert!(list(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn a_pairing_whose_token_never_arrived_is_taken_back() {
        let dir = tempfile::tempdir().unwrap();
        assert!(add(dir.path(), "d1", "Desk", "first", 1).unwrap().is_none());
        let before = list(dir.path()).unwrap();
        // a new device goes away again
        add(dir.path(), "d2", "Other", "lost", 2).unwrap();
        undo_add(dir.path(), "d2", &token_hash("lost"), None).unwrap();
        assert_eq!(list(dir.path()).unwrap(), before);
        // a desktop that pairs again keeps the token it has
        let previous = add(dir.path(), "d1", "Desk", "lost", 3).unwrap();
        undo_add(dir.path(), "d1", &token_hash("lost"), previous).unwrap();
        assert!(authenticate(dir.path(), "first").unwrap().is_some());
        // a record that moved on is left alone
        undo_add(dir.path(), "d1", &token_hash("lost"), None).unwrap();
        assert_eq!(list(dir.path()).unwrap(), before);
    }

    #[test]
    fn malformed_and_symlinked_files_fail_closed_and_the_cap_holds() {
        let dir = tempfile::tempdir().unwrap();
        let control = dir.path().join("control");
        std::fs::create_dir_all(&control).unwrap();
        std::fs::write(devices_path(dir.path()), b"{bad").unwrap();
        assert!(list(dir.path()).is_err());
        assert!(authenticate(dir.path(), "x").is_err());
        assert!(device_matches(dir.path(), "d", "hash").is_err());
        assert!(add(dir.path(), "d", "n", "tok", 1).is_err());
        assert_eq!(std::fs::read(devices_path(dir.path())).unwrap(), b"{bad");
        std::fs::remove_file(devices_path(dir.path())).unwrap();
        for i in 0..MAX_DEVICES {
            add(
                dir.path(),
                &format!("d{i}"),
                "n",
                &format!("tok{i}"),
                i as u64,
            )
            .unwrap();
        }
        let err = add(dir.path(), "overflow", "n", "tok", 0).unwrap_err();
        assert!(err.contains("too many"));
        assert_eq!(list(dir.path()).unwrap().len(), MAX_DEVICES);
        // replacing an existing device at the cap is still allowed
        add(dir.path(), "d0", "n", "fresh", 0).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.path().join("outside.json");
            std::fs::write(&outside, b"{}").unwrap();
            std::fs::remove_file(devices_path(dir.path())).unwrap();
            symlink(&outside, devices_path(dir.path())).unwrap();
            assert!(list(dir.path()).is_err());
            assert!(add(dir.path(), "x", "n", "t", 1).is_err());
            assert_eq!(std::fs::read(&outside).unwrap(), b"{}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_control_directory_is_refused_on_read() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        add(outside.path(), "d1", "Desk", "tok", 1).unwrap();
        let outside_control = outside.path().join("control");
        let real_control = dir.path().join("control");
        symlink(&outside_control, &real_control).unwrap();
        assert!(list(dir.path()).is_err());
        assert!(authenticate(dir.path(), "tok").is_err());
        assert!(list(dir.path()).is_err());
        assert!(outside_control.join(DEVICES_FILE).exists());
    }
}
