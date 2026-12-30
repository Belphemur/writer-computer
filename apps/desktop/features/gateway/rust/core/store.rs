//! Host-local gateway files under `<data-dir>/gateway/` (0700; files 0600, atomic writes):
//! `pairing.json` (one outstanding pairing code's SHA-256 + expiry) and `state.json` (room
//! bindings). Neither lives in the vault, Git or a log. Never stores message text or secrets.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PairingStore {
    /// Lowercase hex SHA-256 of the normalised pairing code.
    pub code_hash: String,
    pub expires_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuedPairingCode {
    /// The one-time code (returned once to `gateway.pairing.code`, never stored in plaintext).
    pub code: String,
    pub expires_at_ms: u64,
}

fn unix_private_dir(path: &Path) -> Result<(), String> {
    std::fs::create_dir_all(path)
        .map_err(|e| format!("the gateway folder could not be created ({})", e.kind()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("the gateway folder is unreadable ({})", e.kind()))?;
        if !meta.file_type().is_dir() || meta.file_type().is_symlink() {
            return Err("the gateway folder is not a plain directory".into());
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("the gateway folder could not be restricted ({})", e.kind()))?;
    }
    Ok(())
}

/// Refuse a symlink at `path` (a missing file is fine): gateway state files are plain files and
/// are never read or written through a link.
pub fn refuse_symlink(path: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("the gateway file must not be a symlink".to_string())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("the gateway file is unreadable ({})", e.kind())),
    }
}

/// Write `bytes` atomically with mode 0600 through the app's one atomic-write helper (unique
/// temp file + fsync + rename), after the gateway folder and target symlink checks.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path
        .parent()
        .ok_or_else(|| "the gateway file has no folder".to_string())?;
    unix_private_dir(dir)?;
    refuse_symlink(path)?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "the gateway file name is invalid".to_string())?;
    crate::plugins::write_atomic_private(dir, name, bytes, 0o600)
        .map_err(|e| format!("the gateway file could not be written: {e}"))
}

/// The pairing file's path in the gateway folder.
pub fn pairing_path(gateway_dir: &Path) -> PathBuf {
    gateway_dir.join("pairing.json")
}

/// The binding state file's path.
pub fn state_path(gateway_dir: &Path) -> PathBuf {
    gateway_dir.join("state.json")
}

pub fn ensure_gateway_dir(gateway_dir: &Path) -> Result<(), String> {
    unix_private_dir(gateway_dir)
}

/// Load the pairing store: `None` when absent. A corrupt file is an explicit error (never
/// silently replaced).
pub fn load_pairing(gateway_dir: &Path) -> Result<Option<PairingStore>, String> {
    let path = pairing_path(gateway_dir);
    refuse_symlink(&path)?;
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("the pairing store is unreadable ({})", e.kind())),
    };
    serde_json::from_str(&raw)
        .map(Some)
        .map_err(|_| "the pairing store is corrupt".to_string())
}

pub fn save_pairing(gateway_dir: &Path, store: &PairingStore) -> Result<(), String> {
    let bytes = serde_json::to_vec(store).map_err(|_| "the pairing store could not be encoded")?;
    write_private(&pairing_path(gateway_dir), &bytes)
}

pub fn clear_pairing(gateway_dir: &Path) -> Result<(), String> {
    match std::fs::remove_file(pairing_path(gateway_dir)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!(
            "the pairing store could not be cleared ({})",
            e.kind()
        )),
    }
}

/// Generate an 8-character base32 code from 5 random bytes (40 bits).
pub fn generate_pairing_code() -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let bytes = uuid::Uuid::new_v4();
    let entropy = &bytes.as_bytes()[..5];
    let mut out = String::with_capacity(8);
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for b in entropy {
        buffer = (buffer << 8) | u32::from(*b);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            let idx = ((buffer >> bits) & 0x1f) as usize;
            out.push(ALPHABET[idx] as char);
        }
    }
    out
}

/// Issue a new one-time pairing code (10 min), replacing any outstanding one. Only the SHA-256 of
/// the normalised code is stored.
pub fn issue_pairing(gateway_dir: &Path, now_ms: u64) -> Result<IssuedPairingCode, String> {
    ensure_gateway_dir(gateway_dir)?;
    let code = generate_pairing_code();
    let expires_at_ms =
        now_ms.saturating_add(crate::features::gateway::core::policy::PAIRING_TTL_MS);
    let store = PairingStore {
        code_hash: crate::hash::sha256_hex(code.as_bytes()),
        expires_at_ms,
    };
    save_pairing(gateway_dir, &store)?;
    Ok(IssuedPairingCode {
        code,
        expires_at_ms,
    })
}

/// The outstanding pairing code if present and unexpired (an expired store is removed).
pub fn outstanding_pairing(
    gateway_dir: &Path,
    now_ms: u64,
) -> Result<Option<PairingStore>, String> {
    let Some(store) = load_pairing(gateway_dir)? else {
        return Ok(None);
    };
    if now_ms >= store.expires_at_ms {
        clear_pairing(gateway_dir)?;
        return Ok(None);
    }
    Ok(Some(store))
}

/// Validate a pairing code without consuming it. A wrong or malformed/expired code leaves the
/// store as it is (unless expired, which is cleared) and returns `Ok(false)`.
pub fn verify_pairing(gateway_dir: &Path, code: &str, now_ms: u64) -> Result<bool, String> {
    let Some(store) = load_pairing(gateway_dir)? else {
        return Ok(false);
    };
    if now_ms >= store.expires_at_ms {
        clear_pairing(gateway_dir)?;
        return Ok(false);
    }
    let normalized = crate::features::gateway::core::policy::normalize_pairing_code(code);
    if !crate::features::gateway::core::policy::is_pairing_code_shape(&normalized) {
        return Ok(false);
    }
    let submitted = crate::hash::sha256_hex(normalized.as_bytes());
    Ok(crate::hash::constant_time_eq(
        submitted.as_bytes(),
        store.code_hash.as_bytes(),
    ))
}

/// Validate and consume a pairing code. A wrong or malformed/expired code leaves the store as it
/// is (unless expired, which is cleared) and returns `Ok(false)`.
#[cfg(test)]
pub fn consume_pairing(gateway_dir: &Path, code: &str, now_ms: u64) -> Result<bool, String> {
    if !verify_pairing(gateway_dir, code, now_ms)? {
        return Ok(false);
    }
    clear_pairing(gateway_dir)?;
    Ok(true)
}

// ---------------------------------------------------------------------------------------------
// Binding state (`state.json`)

#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ChatBinding {
    #[serde(default)]
    pub active_room: Option<String>,
    #[serde(default)]
    pub archived_rooms: Vec<String>,
    /// The allowlisted Matrix user this chat was opened for (issue #121 G9: output stops when
    /// that user leaves the allowlist). `None` only in a state older than this field: nothing is
    /// sent to the room until its user writes there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    /// A message of this chat was taken and its turn has not ended: after a restart the turn is
    /// gone and the room is told.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub running: bool,
    /// `(room, event id)` of the cards that still look live: closed after a restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub open_cards: Vec<(String, String)>,
    /// A finished answer is not in the room yet: after a restart the room is told where it is.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unsent_answer: bool,
}

/// Whether a paired device has been given the bot's room keys.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PairTrust {
    /// Not yet: tried again by the next start.
    #[default]
    Waiting,
    Given,
    /// It could not be: it cannot read the bot until the user pairs again.
    Failed,
}

/// The device a user sent the valid `/pair` code from: it is given the bot's room keys before it
/// is verified, also after a login that began a new crypto store.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PairedDevice {
    pub device_id: String,
    /// The device's own key, from the message that carried the code. A homeserver could offer
    /// another device under the same id, so only this key is ever trusted; a record without one
    /// (written before the key was taken from the message) is not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed25519: Option<String>,
    #[serde(default)]
    pub trust: PairTrust,
}

/// `chat_id -> binds`, `user_id -> control room`, and the reverse `room_id -> chat_id` for chat
/// rooms (control rooms are found by scanning `users`, which is tiny).
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct GatewayState {
    #[serde(default)]
    pub chats: BTreeMap<String, ChatBinding>,
    #[serde(default)]
    pub users: BTreeMap<String, String>,
    #[serde(default)]
    pub rooms: BTreeMap<String, String>,
    /// Every pairing room the bot joined, or is joining, and has not left (issue #121 G21), until
    /// its own leave succeeds or it becomes a control room: the bot never stays in an orphaned
    /// one, and says nothing in it. `pairing_room` with one id is the form of earlier builds.
    #[serde(
        default,
        alias = "pairing_room",
        deserialize_with = "one_or_many",
        skip_serializing_if = "BTreeSet::is_empty"
    )]
    pub pairing_rooms: BTreeSet<String>,
    /// `user_id -> the device they paired with`, dropped when the user leaves the allowlist.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub paired_devices: BTreeMap<String, PairedDevice>,
    /// `(user, device)` whose pairing trust is still to be taken back: kept until it is.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub forget_devices: BTreeSet<(String, String)>,
}

fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeSet<String>, D::Error> {
    #[derive(serde::Deserialize)]
    #[serde(untagged)]
    enum Rooms {
        One(Option<String>),
        Many(BTreeSet<String>),
    }
    Ok(match serde::Deserialize::deserialize(d)? {
        Rooms::One(room) => room.into_iter().collect(),
        Rooms::Many(rooms) => rooms,
    })
}

impl GatewayState {
    pub fn load(gateway_dir: &Path) -> Result<Self, String> {
        let path = state_path(gateway_dir);
        refuse_symlink(&path)?;
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("the gateway state is unreadable ({})", e.kind())),
        };
        serde_json::from_str(&raw).map_err(|_| "the gateway state is corrupt".to_string())
    }

    pub fn save(&self, gateway_dir: &Path) -> Result<(), String> {
        let bytes =
            serde_json::to_vec(self).map_err(|_| "the gateway state could not be encoded")?;
        write_private(&state_path(gateway_dir), &bytes)
    }

    pub fn active_room_of(&self, chat_id: &str) -> Option<&str> {
        self.chats.get(chat_id)?.active_room.as_deref()
    }

    pub fn chat_of_room(&self, room_id: &str) -> Option<&str> {
        self.rooms.get(room_id).map(String::as_str)
    }

    pub fn control_user_of(&self, room_id: &str) -> Option<&str> {
        self.users
            .iter()
            .find(|(_, room)| room.as_str() == room_id)
            .map(|(user, _)| user.as_str())
    }

    /// The user a bound room is for: its control user, or the one its chat was opened for.
    pub fn user_of_room(&self, room_id: &str) -> Option<&str> {
        self.control_user_of(room_id).or_else(|| {
            let chat = self.chat_of_room(room_id)?;
            self.chats.get(chat)?.user_id.as_deref()
        })
    }

    pub fn control_room_of(&self, user_id: &str) -> Option<&str> {
        self.users.get(user_id).map(String::as_str)
    }

    /// Make `room_id` the chat's room, for `user_id`: a chat room never exists without its user.
    pub fn bind_chat(&mut self, chat_id: &str, room_id: &str, user_id: &str) {
        if let Some(old) = self.chats.get(chat_id).and_then(|b| b.active_room.clone()) {
            if old != room_id {
                self.rooms.remove(&old);
            }
        }
        let entry = self.chats.entry(chat_id.to_string()).or_default();
        entry.active_room = Some(room_id.to_string());
        entry.user_id = Some(user_id.to_string());
        self.rooms.insert(room_id.to_string(), chat_id.to_string());
    }

    pub fn bind_control(&mut self, user_id: &str, room_id: &str) {
        self.users.insert(user_id.to_string(), room_id.to_string());
    }

    pub fn unbind_control(&mut self, user_id: &str) -> Option<String> {
        self.users.remove(user_id)
    }

    /// Detach the chat's active room without archiving it (allowlist removal, G9): notifications
    /// find no room and stop delivering there.
    pub fn detach_chat_room(&mut self, chat_id: &str) -> Option<String> {
        let binding = self.chats.get_mut(chat_id)?;
        let room = binding.active_room.take()?;
        self.rooms.remove(&room);
        Some(room)
    }

    /// Move the chat's active room to `archived_rooms` and drop the reverse binding.
    pub fn archive_active_room(&mut self, chat_id: &str) -> Option<String> {
        let entry = self.chats.get_mut(chat_id)?;
        let room = entry.active_room.take()?;
        if !entry.archived_rooms.contains(&room) {
            entry.archived_rooms.push(room.clone());
        }
        self.rooms.remove(&room);
        Some(room)
    }

    /// Remove the chat's binding and any active reverse map (a deleted chat).
    pub fn remove_chat(&mut self, chat_id: &str) {
        if let Some(binding) = self.chats.remove(chat_id) {
            if let Some(active) = binding.active_room {
                self.rooms.remove(&active);
            }
            for room in binding.archived_rooms {
                self.rooms.remove(&room);
            }
        }
        self.rooms.retain(|_, c| c != chat_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn pairing_code_is_requested_once_and_consumed_once() {
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        let issued = issue_pairing(&gw, 1_000).unwrap();
        assert_eq!(issued.code.len(), 8);
        assert_eq!(issued.expires_at_ms, 1_000 + 600_000);
        let mode = std::fs::metadata(pairing_path(&gw))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "pairing.json is 0600");
        let dir_mode = std::fs::metadata(&gw).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "gateway dir is 0700");
        // the file never holds the plaintext code
        let raw = std::fs::read_to_string(pairing_path(&gw)).unwrap();
        assert!(!raw.contains(&issued.code));

        // wrong code leaves the store untouched
        assert!(!consume_pairing(&gw, "WRONG234", 2_000).unwrap());
        assert!(outstanding_pairing(&gw, 2_000).unwrap().is_some());
        // valid code consumes once
        let lower = issued.code.to_ascii_lowercase();
        assert!(consume_pairing(&gw, &lower, 3_000).unwrap());
        assert!(!consume_pairing(&gw, &issued.code, 3_001).unwrap());
        assert!(outstanding_pairing(&gw, 3_002).unwrap().is_none());
    }

    #[test]
    fn an_expired_code_is_refused_and_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        let issued = issue_pairing(&gw, 0).unwrap();
        assert!(!consume_pairing(&gw, &issued.code, 600_000).unwrap());
        assert!(outstanding_pairing(&gw, 600_001).unwrap().is_none());
        assert!(!pairing_path(&gw).exists());
    }

    #[test]
    fn state_round_trips_bindings_and_archives() {
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        ensure_gateway_dir(&gw).unwrap();
        let mut s = GatewayState::default();
        s.bind_chat("chat-1", "!room1", "@a:m");
        s.bind_control("@a:m", "!ctrl");
        assert_eq!(s.chat_of_room("!room1"), Some("chat-1"));
        assert_eq!(s.control_user_of("!ctrl"), Some("@a:m"));
        assert_eq!(s.active_room_of("chat-1"), Some("!room1"));
        s.save(&gw).unwrap();
        let mode = std::fs::metadata(state_path(&gw))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let loaded = GatewayState::load(&gw).unwrap();
        assert_eq!(loaded, s);

        let mut a = loaded.clone();
        assert_eq!(a.archive_active_room("chat-1"), Some("!room1".into()));
        assert_eq!(a.active_room_of("chat-1"), None);
        assert_eq!(a.chats["chat-1"].archived_rooms, ["!room1"]);
        assert_eq!(a.chat_of_room("!room1"), None);
        a.bind_chat("chat-1", "!room2", "@b:m");
        assert_eq!(a.active_room_of("chat-1"), Some("!room2"));
        assert_eq!(a.user_of_room("!room2"), Some("@b:m"));
        assert_eq!(a.user_of_room("!room1"), None);
        assert_eq!(a.chats["chat-1"].archived_rooms, ["!room1"]);
        a.remove_chat("chat-1");
        assert!(!a.chats.contains_key("chat-1"));
        assert_eq!(a.chat_of_room("!room2"), None);
    }

    #[test]
    fn corrupt_files_are_explicit_errors() {
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        ensure_gateway_dir(&gw).unwrap();
        std::fs::write(pairing_path(&gw), "not json").unwrap();
        assert!(load_pairing(&gw).is_err());
        std::fs::write(state_path(&gw), "{bad").unwrap();
        assert!(GatewayState::load(&gw).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_state_files_are_refused_and_not_followed() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        ensure_gateway_dir(&gw).unwrap();
        let outside = dir.path().join("outside.json");
        std::fs::write(&outside, "{\"code_hash\":\"x\",\"expires_at_ms\":0}").unwrap();
        symlink(&outside, pairing_path(&gw)).unwrap();
        assert!(
            load_pairing(&gw).is_err(),
            "a symlinked pairing.json is refused"
        );
        // writing a symlinked pairing file is refused too and the target stays untouched
        assert!(save_pairing(
            &gw,
            &PairingStore {
                code_hash: "y".into(),
                expires_at_ms: 1
            }
        )
        .is_err());
        assert!(std::fs::read_to_string(&outside).unwrap().contains("\"x\""));
        // state.json through a symlink is refused
        symlink(&outside, state_path(&gw)).unwrap();
        assert!(GatewayState::load(&gw).is_err());
    }

    #[test]
    fn concurrent_gateway_writes_use_unique_temps_and_leave_whole_json() {
        let dir = tempfile::tempdir().unwrap();
        let gw = dir.path().join("gateway");
        ensure_gateway_dir(&gw).unwrap();
        let path = pairing_path(&gw);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));
        let mut handles = Vec::new();
        for i in 0..8u64 {
            let barrier = std::sync::Arc::clone(&barrier);
            let gw = gw.clone();
            handles.push(std::thread::spawn(move || {
                let store = PairingStore {
                    code_hash: format!("hash-{i}"),
                    expires_at_ms: i + 1,
                };
                for _ in 0..10 {
                    barrier.wait();
                    save_pairing(&gw, &store).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let loaded = load_pairing(&gw)
            .unwrap()
            .expect("a whole document remains");
        assert!(loaded.code_hash.starts_with("hash-"));
        assert!(loaded.expires_at_ms >= 1 && loaded.expires_at_ms <= 8);
        // the shared helper leaves no temp file behind
        let leftovers: Vec<String> = std::fs::read_dir(&gw)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned()))
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[test]
    fn generated_codes_are_unique_base32() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..100 {
            let code = generate_pairing_code();
            assert!(crate::features::gateway::core::policy::is_pairing_code_shape(&code));
            seen.insert(code);
        }
        assert!(seen.len() > 90);
    }
}
