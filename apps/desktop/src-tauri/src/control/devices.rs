//! Paired desktops (`SPECs/server-mode-spec.md` §4.1): `<data-dir>/control/devices.json` (0600,
//! atomic, no symlink) holds `{ "devices": [ { "deviceId", "name", "tokenHash", "createdAt" } ] }`.
//! Only the lowercase hex SHA-256 of each 64-character hex device token (32 bytes from two
//! UUIDv4 draws, 244 random bits) is stored; the plaintext token is returned once in `PairIssued`
//! and never written on the host. A record also keeps the ids its token stood for before the
//! desktop's host name changed (`replacedIds`): the chats and questions of an old id stay the
//! device's. An id belongs to one record at most, as its current id or as one of these.

use super::identity::ensure_control_dir;
use super::sha256_hex;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const DEVICES_FILE: &str = "devices.json";
/// The most paired desktops one host accepts.
pub const MAX_DEVICES: usize = 64;
/// The most tokens of one desktop that wait for a newer one to be used.
const MAX_EARLIER_TOKENS: usize = 8;
/// The refusal when the store is already at [`MAX_DEVICES`].
pub const CAP_ERROR: &str = "too many paired devices";
/// The refusal of a device that pairs under this host's own id.
pub const HOST_ID_ERROR: &str = "the device id is the host's own";

static DEVICES_LOCK: Mutex<()> = Mutex::new(());

/// Test seam: hold the store's lock to keep a pairing between its verified code and its stored
/// device while other connections come in.
#[cfg(test)]
pub(crate) fn lock_devices_for_test() -> parking_lot::MutexGuard<'static, ()> {
    DEVICES_LOCK.lock()
}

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
    /// The hashes of the tokens this one replaced, oldest first, until this one is first used: a
    /// desktop that never got its new token goes on with the one it has.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub earlier_tokens: Vec<String>,
}

impl DeviceRecord {
    /// Whether the token with the hash `hash` opens this record.
    fn opened_by(&self, hash: &str) -> bool {
        self.earlier_tokens
            .iter()
            .chain([&self.token_hash])
            .any(|known| crate::ipc::protocol::token_matches(known, hash))
    }

    /// The tokens to keep when a pairing replaces this record's. Past the cap the oldest stays,
    /// which is the one the desktop has used, and the next oldest goes.
    fn tokens_so_far(&self) -> Vec<String> {
        let mut hashes = self.earlier_tokens.clone();
        hashes.push(self.token_hash.clone());
        if hashes.len() > MAX_EARLIER_TOKENS {
            hashes.remove(1);
        }
        hashes
    }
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

/// What the user calls a paired desktop.
pub fn name_of(data_dir: &Path, device_id: &str) -> String {
    list(data_dir)
        .ok()
        .and_then(|all| all.into_iter().find(|d| d.device_id == device_id))
        .map(|d| d.name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "a desktop".into())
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
        if record.opened_by(&computed) {
            matched = Some(i);
        }
    }
    matched
}

/// Whose a device id is (see [`id_of`]); the numbers are places in [`DevicesDoc::devices`].
enum IdOf {
    /// A record's id now.
    Current(usize),
    /// An id a record had before.
    Replaced(usize),
    /// This host's own id.
    Host,
    Nobody,
}

/// The one answer to "whose id is this": everything here that is given a device id asks it, so an
/// id a desktop had before is as much that desktop's as the one it has now.
fn id_of(data_dir: &Path, doc: &DevicesDoc, id: &str) -> IdOf {
    let position = |has: &dyn Fn(&DeviceRecord) -> bool| doc.devices.iter().position(has);
    if let Some(at) = position(&|r| r.device_id == id) {
        IdOf::Current(at)
    } else if let Some(at) = position(&|r| r.replaced_ids.iter().any(|old| old == id)) {
        IdOf::Replaced(at)
    } else if crate::device::existing_id(data_dir).is_some_and(|host| host == id) {
        IdOf::Host
    } else {
        IdOf::Nobody
    }
}

/// Authenticate the device that presents `token` as `device_id`: its record, or `None`.
///
/// A desktop whose host name changed goes by a new id and names the old ones in `claimed`. The
/// token is the proof: when the record it opens is stored under one of them, the record moves to
/// the new id. Refused, with nothing changed: an id that is not valid, this host's own, or
/// another record's now or before (one paired desktop never takes the place of another).
///
/// The first use of a record's current token ends the tokens it replaced, and their sessions.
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
    let old = doc.devices[at].device_id.clone();
    let renamed = old != device_id;
    if renamed {
        if !claimed.contains(&old) || !crate::device::valid_id(device_id) {
            return Ok(None);
        }
        match id_of(data_dir, &doc, device_id) {
            IdOf::Nobody => {}
            // a desktop that goes back to an id it had
            IdOf::Replaced(its) if its == at => {}
            _ => return Ok(None),
        }
    }
    let record = &mut doc.devices[at];
    let arrived = !record.earlier_tokens.is_empty()
        && crate::ipc::protocol::token_matches(&record.token_hash, &token_hash(token));
    if !renamed && !arrived {
        return Ok(Some(record.clone()));
    }
    if arrived {
        record.earlier_tokens.clear();
    }
    if renamed {
        record.device_id = device_id.to_string();
        record.replaced_ids.retain(|id| id != device_id);
        record.replaced_ids.insert(0, old.clone());
        record
            .replaced_ids
            .truncate(super::protocol::MAX_REPLACED_IDS);
    }
    let record = record.clone();
    store_doc(data_dir, &doc)?;
    // the sessions still open under the old id end (the desktop connects again as the new one), or
    // those of the replaced tokens
    let goes_on = (!renamed).then_some(record.token_hash.as_str());
    end_sessions(data_dir, &old, goes_on);
    Ok(Some(record))
}

/// The ids the paired device `device_id` had before (see [`DeviceRecord::replaced_ids`]).
pub fn replaced_ids(data_dir: &Path, device_id: &str) -> Result<Vec<String>, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    Ok(match id_of(data_dir, &doc, device_id) {
        IdOf::Current(at) => doc.devices.swap_remove(at).replaced_ids,
        _ => Vec::new(),
    })
}

/// Is the device that had `id` when it connected still paired, under that id or a newer one?
pub fn is_paired(data_dir: &Path, id: &str) -> Result<bool, String> {
    let _guard = DEVICES_LOCK.lock();
    let doc = load_doc(data_dir)?;
    let whose = id_of(data_dir, &doc, id);
    Ok(matches!(whose, IdOf::Current(_) | IdOf::Replaced(_)))
}

/// The id the device that a note calls `id` is paired under now: `id` itself unless a record
/// replaced it.
pub fn current_id(data_dir: &Path, id: &str) -> Result<String, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    Ok(match id_of(data_dir, &doc, id) {
        IdOf::Replaced(at) => doc.devices.swap_remove(at).device_id,
        _ => id.to_string(),
    })
}

/// Live-session watches: a revocation closes the device's authenticated sessions promptly, even
/// one that stopped reading (the write deadline bounds it too).
type WatchKey = (PathBuf, String);
struct Watcher {
    id: u64,
    /// The hash of the token that opened the session.
    token_hash: String,
    tx: tokio::sync::watch::Sender<bool>,
}
type Watchers = Mutex<HashMap<WatchKey, Vec<Watcher>>>;
static WATCHERS: std::sync::OnceLock<Watchers> = std::sync::OnceLock::new();
static NEXT_WATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn watchers() -> &'static Watchers {
    WATCHERS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Ends the live sessions of `device_id`, except those the token with the hash `goes_on` opened.
fn end_sessions(data_dir: &Path, device_id: &str, goes_on: Option<&str>) {
    let key = (data_dir.to_path_buf(), device_id.to_string());
    let mut guard = watchers().lock();
    let Some(list) = guard.get_mut(&key) else {
        return;
    };
    list.retain(|w| {
        let keep = goes_on == Some(w.token_hash.as_str());
        if !keep {
            let _ = w.tx.send(true);
        }
        keep
    });
    if list.is_empty() {
        guard.remove(&key);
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
            list.retain(|w| w.id != self.id);
            if list.is_empty() {
                guard.remove(&self.key);
            }
        }
    }
}

/// Register a live session of `device_id`, opened by the token with the hash `token_hash`, so that
/// [`revoke`], and the first use of a newer token, close it.
pub fn watch(data_dir: &Path, device_id: &str, token_hash: &str) -> DeviceWatch {
    let key = (data_dir.to_path_buf(), device_id.to_string());
    let (tx, rx) = tokio::sync::watch::channel(false);
    let id = NEXT_WATCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let mut guard = watchers().lock();
    let list = guard.entry(key.clone()).or_default();
    list.retain(|w| w.tx.receiver_count() > 0);
    list.push(Watcher {
        id,
        token_hash: token_hash.to_string(),
        tx,
    });
    DeviceWatch { key, id, rx }
}

/// Whether the token with the hash `token_hash` still opens `device_id` (the live-session check): it
/// does not after a revoke, nor once a token that replaced it was used. A missing file is no
/// devices; a malformed or symlinked file is an error.
pub fn device_matches(data_dir: &Path, device_id: &str, token_hash: &str) -> Result<bool, String> {
    let _guard = DEVICES_LOCK.lock();
    let doc = load_doc(data_dir)?;
    Ok(doc
        .devices
        .iter()
        .any(|r| r.device_id == device_id && r.opened_by(token_hash)))
}

/// What an [`add`] did to the store, for [`undo_add`].
#[derive(Debug)]
pub struct Added {
    device_id: String,
    token_hash: String,
    /// The record of the same id it replaced.
    previous: Option<DeviceRecord>,
    /// The record that had the id before (its current id), and the id's place in its list.
    taken_from: Option<(String, usize)>,
}

/// Store a newly paired desktop (or replace the record of an already-paired device id with its
/// fresh token and name). Capped at [`MAX_DEVICES`]; refuses to grow past the cap, and refuses the
/// host's own id. A replaced token, and the sessions it opened, go on until the new one is used
/// ([`authenticate_as`]): only then is it known that the desktop has it.
///
/// The one-time code is the owner's word for the id: one that another record had before (a copied
/// or restored app-data folder) moves to the new record, so one record still answers for it.
pub fn add(
    data_dir: &Path,
    device_id: &str,
    name: &str,
    token: &str,
    created_at: u64,
) -> Result<Added, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let mut record = DeviceRecord {
        device_id: device_id.to_string(),
        name: name.to_string(),
        token_hash: token_hash(token),
        created_at,
        replaced_ids: Vec::new(),
        earlier_tokens: Vec::new(),
    };
    let mut added = Added {
        device_id: record.device_id.clone(),
        token_hash: record.token_hash.clone(),
        previous: None,
        taken_from: None,
    };
    match id_of(data_dir, &doc, device_id) {
        IdOf::Host => return Err(HOST_ID_ERROR.into()),
        IdOf::Current(at) => {
            let existing = &mut doc.devices[at];
            record.replaced_ids = existing.replaced_ids.clone();
            record.earlier_tokens = existing.tokens_so_far();
            added.previous = Some(std::mem::replace(existing, record));
        }
        whose => {
            if doc.devices.len() >= MAX_DEVICES {
                return Err(CAP_ERROR.into());
            }
            if let IdOf::Replaced(at) = whose {
                let had = &mut doc.devices[at];
                if let Some(place) = had.replaced_ids.iter().position(|old| old == device_id) {
                    had.replaced_ids.remove(place);
                    added.taken_from = Some((had.device_id.clone(), place));
                }
            }
            doc.devices.push(record);
        }
    }
    store_doc(data_dir, &doc)?;
    Ok(added)
}

/// Take back an [`add`] whose token never reached the desktop: the record it replaced is there
/// again, or the new one is gone and its id is back with the record that had it. Nothing happens
/// when the record has moved on since.
pub fn undo_add(data_dir: &Path, added: Added) -> Result<(), String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let Some(at) = doc
        .devices
        .iter()
        .position(|r| r.device_id == added.device_id && r.token_hash == added.token_hash)
    else {
        return Ok(());
    };
    match added.previous {
        Some(previous) => doc.devices[at] = previous,
        None => {
            doc.devices.remove(at);
        }
    }
    if let Some((from, place)) = added.taken_from {
        if let IdOf::Current(at) | IdOf::Replaced(at) = id_of(data_dir, &doc, &from) {
            let ids = &mut doc.devices[at].replaced_ids;
            ids.insert(place.min(ids.len()), added.device_id);
        }
    }
    store_doc(data_dir, &doc)
}

/// Remove the paired device `device_id` (its id now, or one it had when the caller listed it);
/// `true` when it was there. Idempotent: revoking an already-revoked device writes nothing and
/// returns `false`.
pub fn revoke(data_dir: &Path, device_id: &str) -> Result<bool, String> {
    let _guard = DEVICES_LOCK.lock();
    let mut doc = load_doc(data_dir)?;
    let (IdOf::Current(at) | IdOf::Replaced(at)) = id_of(data_dir, &doc, device_id) else {
        return Ok(false);
    };
    let revoked = doc.devices.remove(at);
    store_doc(data_dir, &doc)?;
    end_sessions(data_dir, &revoked.device_id, None);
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
        authenticate_as(dir.path(), &token2, "d1", &[])
            .unwrap()
            .unwrap();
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
        add(dir.path(), "d0", "Desk", "first", 1).unwrap();
        let claimed = ["d0".to_string()];
        authenticate_as(dir.path(), "first", "d1", &claimed)
            .unwrap()
            .expect("re-keyed");
        let before = list(dir.path()).unwrap();
        // a new device goes away again; a desktop that pairs again keeps the token it has; an id
        // the desktop had before is its own again
        for id in ["d2", "d1", "d0"] {
            let added = add(dir.path(), id, "Other", "lost", 2).unwrap();
            assert_ne!(list(dir.path()).unwrap(), before);
            undo_add(dir.path(), added).unwrap();
            assert_eq!(list(dir.path()).unwrap(), before, "{id}");
        }
        assert!(authenticate(dir.path(), "first").unwrap().is_some());
        // a record that moved on is left alone
        let lost = add(dir.path(), "d1", "Desk", "lost", 3).unwrap();
        add(dir.path(), "d1", "Desk", "second", 4).unwrap();
        let moved_on = list(dir.path()).unwrap();
        undo_add(dir.path(), lost).unwrap();
        assert_eq!(list(dir.path()).unwrap(), moved_on);
    }

    /// A desktop that pairs again and never gets the answer has only its old token: it works, with
    /// its sessions, until a newer one is used, which is the end of every one before it.
    #[test]
    fn a_token_that_was_replaced_works_until_the_new_one_is_used() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let opens = |token: &str| {
            authenticate_as(data, token, "d1", &[]).unwrap().is_some()
                && device_matches(data, "d1", &token_hash(token)).unwrap()
        };
        add(data, "d1", "Desk", "first", 1).unwrap();
        let session = watch(data, "d1", &token_hash("first"));
        // lost more often than hashes are kept: the one the desktop has is never the one dropped
        for i in 0..2 * MAX_EARLIER_TOKENS {
            add(data, "d1", "Desk", &format!("lost{i}"), 2).unwrap();
        }
        let kept = |data: &Path| list(data).unwrap()[0].earlier_tokens.len();
        assert_eq!(kept(data), MAX_EARLIER_TOKENS);
        assert!(opens("first") && opens("first") && !session.is_revoked());
        add(data, "d1", "Desk", "last", 3).unwrap();
        let pairing = watch(data, "d1", &token_hash("last"));
        assert!(opens("last"));
        assert!(session.is_revoked() && !pairing.is_revoked());
        assert!(!opens("first") && !opens("lost0") && opens("last"));
        assert_eq!(kept(data), 0);
        // a revoke ends all of them
        add(data, "d1", "Desk", "again", 4).unwrap();
        assert!(revoke(data, "d1").unwrap());
        assert!(pairing.is_revoked() && !opens("last") && !opens("again"));
    }

    #[test]
    fn one_record_answers_for_an_id_however_it_is_paired() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        let host = {
            let _g = crate::device::lock_globals();
            crate::device::identity_pinned(data).unwrap().id
        };
        let ids = |data: &Path| -> Vec<(String, Vec<String>)> {
            let of = |r: DeviceRecord| (r.device_id, r.replaced_ids);
            list(data).unwrap().into_iter().map(of).collect()
        };
        add(data, "a1", "A", "tok-a", 1).unwrap();
        authenticate_as(data, "tok-a", "a2", &["a1".into()])
            .unwrap()
            .unwrap();
        // the host's own id is nobody's to pair
        let before = ids(data);
        assert_eq!(
            add(data, &host, "X", "tok-x", 2).unwrap_err(),
            HOST_ID_ERROR
        );
        assert_eq!(ids(data), before);
        // pairing again under the id it has keeps the ids it had
        add(data, "a2", "A", "tok-a", 2).unwrap();
        assert_eq!(ids(data), before);
        // an id another record had moves with the code: one record has it afterwards
        add(data, "a1", "A's copy", "tok-c", 3).unwrap();
        assert_eq!(
            ids(data),
            [("a2".to_string(), vec![]), ("a1".to_string(), vec![])]
        );
        assert_eq!(current_id(data, "a1").unwrap(), "a1");
        assert!(authenticate_as(data, "tok-a", "a1", &["a2".into()])
            .unwrap()
            .is_none());
        // revoking by an id the device had when it was listed removes that device
        authenticate_as(data, "tok-c", "c2", &["a1".into()])
            .unwrap()
            .unwrap();
        let watch = watch(data, "c2", &token_hash("tok-c"));
        assert!(revoke(data, "a1").unwrap());
        assert!(watch.is_revoked());
        assert_eq!(ids(data), [("a2".to_string(), vec![])]);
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
