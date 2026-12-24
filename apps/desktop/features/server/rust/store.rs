//! `<app data>/servers.json` and the keychain-backed host tokens (`SPECs/server-mode-spec.md`
//! §4.1, §5.2, §7): metadata only in the file (0600, atomic), tokens and certificate pins in the
//! OS keychain under the declared secret `features.server.host-tokens` as a JSON map
//! `hostId -> { token, pin }` (at most 10 hosts, and the whole value fits the keychain's 2048-byte
//! per-secret cap). Nothing here logs a token or pin.

use crate::plugin_secrets::PluginSecrets;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The file name under the app data dir.
pub const SERVERS_FILE: &str = "servers.json";
/// The declared keychain secret holding every host's `{ token, pin }`.
pub const HOST_TOKENS_KEY: &str = "features.server.host-tokens";
/// The declared keychain secrets holding Writer's forwarded login copies.
pub const CLAUDE_TOKEN_KEY: &str = "features.server.claude-token";
pub const OPENCODE_AUTH_KEY: &str = "features.server.opencode-auth";
pub const MAX_HOSTS: usize = 10;

/// One configured host record (metadata only, never the device token or the pin).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct HostRecord {
    pub id: String,
    pub name: String,
    pub address: String,
    pub host_id: String,
    pub device_id: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub last_seen: Option<f64>,
    /// Docker context used to start/stop this host (optional; absent for a manually added host).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<String>,
    /// Docker container name (defaults to `writer-server` when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// Named data volume (defaults to `writer-data`), for "Remove host" with volume deletion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_volume: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostsFile {
    #[serde(default)]
    pub hosts: Vec<HostRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSecret {
    pub token: String,
    pub pin: String,
}

pub type HostSecrets = std::collections::BTreeMap<String, HostSecret>;

pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(SERVERS_FILE)
}

pub fn load(data_dir: &Path) -> Result<Vec<HostRecord>, String> {
    crate::plugins::require_plain_dir(data_dir)
        .map_err(|_| "the app data folder is not a plain directory".to_string())?;
    match crate::plugins::plain_file_present(&path(data_dir)) {
        Ok(false) => Ok(Vec::new()),
        Ok(true) => {
            let raw = std::fs::read(path(data_dir))
                .map_err(|_| "servers.json is unreadable".to_string())?;
            let file: HostsFile = serde_json::from_slice(&raw)
                .map_err(|_| "servers.json is unreadable".to_string())?;
            Ok(file.hosts)
        }
        Err(_) => Err("servers.json is not a plain file".to_string()),
    }
}

pub fn save(data_dir: &Path, hosts: &[HostRecord]) -> Result<(), String> {
    if hosts.len() > MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} hosts are kept"));
    }
    crate::plugins::ensure_plain_dir(data_dir)
        .map_err(|_| "the app data folder is not a plain directory".to_string())?;
    crate::plugins::make_private_dir(data_dir)
        .map_err(|_| "the app data folder could not be restricted to its owner".to_string())?;
    crate::plugins::plain_file_present(&path(data_dir))
        .map_err(|_| "servers.json is not a plain file".to_string())?;
    let file = HostsFile {
        hosts: hosts.to_vec(),
    };
    let bytes =
        serde_json::to_vec(&file).map_err(|_| "servers.json could not be encoded".to_string())?;
    crate::plugins::write_atomic_private(data_dir, SERVERS_FILE, &bytes, 0o600)
}

pub fn upsert(data_dir: &Path, record: HostRecord) -> Result<HostRecord, String> {
    let mut hosts = load(data_dir)?;
    match hosts.iter_mut().find(|h| h.id == record.id) {
        Some(existing) => *existing = record.clone(),
        None => {
            if hosts.len() >= MAX_HOSTS {
                return Err(format!("at most {MAX_HOSTS} hosts are supported"));
            }
            hosts.push(record.clone());
        }
    }
    save(data_dir, &hosts)?;
    Ok(record)
}

pub fn remove(data_dir: &Path, id: &str) -> Result<(), String> {
    let mut hosts = load(data_dir)?;
    hosts.retain(|h| h.id != id);
    save(data_dir, &hosts)
}

pub fn find(data_dir: &Path, id: &str) -> Result<Option<HostRecord>, String> {
    Ok(load(data_dir)?.into_iter().find(|h| h.id == id))
}

/// The stored `{ token, pin }` map. A missing secret is an empty map; a malformed document is an
/// explicit error (never silently replaced by an empty map on the next write).
pub fn load_secrets(secrets: &PluginSecrets) -> Result<HostSecrets, String> {
    let Some(raw) = secrets
        .feature_get(HOST_TOKENS_KEY)
        .map_err(|_| "the stored host tokens could not be read".to_string())?
    else {
        return Ok(HostSecrets::new());
    };
    serde_json::from_str::<HostSecrets>(&raw)
        .map_err(|_| "the stored host tokens are unreadable".to_string())
}

pub fn host_secret(secrets: &PluginSecrets, host_id: &str) -> Result<HostSecret, String> {
    load_secrets(secrets)?
        .get(host_id)
        .cloned()
        .ok_or_else(|| "this host has no stored device token".to_string())
}

fn encode_secrets(map: &HostSecrets) -> Result<String, String> {
    let raw = serde_json::to_string(map)
        .map_err(|_| "the host token could not be encoded".to_string())?;
    if raw.len() > crate::plugin_secrets::MAX_SECRET_BYTES {
        return Err(format!(
            "the host tokens would exceed the keychain's {} byte secret limit; remove a host first",
            crate::plugin_secrets::MAX_SECRET_BYTES
        ));
    }
    Ok(raw)
}

pub fn store_host_secret(
    secrets: &PluginSecrets,
    host_id: &str,
    token: &str,
    pin: &str,
) -> Result<(), String> {
    let mut map = load_secrets(secrets)?;
    if !map.contains_key(host_id) && map.len() >= MAX_HOSTS {
        return Err(format!("at most {MAX_HOSTS} host tokens are kept"));
    }
    map.insert(
        host_id.to_string(),
        HostSecret {
            token: token.to_string(),
            pin: pin.to_string(),
        },
    );
    let raw = encode_secrets(&map)?;
    secrets
        .feature_set(HOST_TOKENS_KEY, &raw)
        .map_err(|_| "the host token could not be stored in the keychain".to_string())
}

pub fn remove_host_secret(secrets: &PluginSecrets, host_id: &str) -> Result<(), String> {
    let mut map = load_secrets(secrets)?;
    if map.remove(host_id).is_none() {
        return Ok(());
    }
    if map.is_empty() {
        secrets
            .feature_delete(HOST_TOKENS_KEY)
            .map_err(|_| "the host token could not be removed from the keychain".to_string())
    } else {
        let raw = encode_secrets(&map)?;
        secrets
            .feature_set(HOST_TOKENS_KEY, &raw)
            .map_err(|_| "the host token could not be stored in the keychain".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;

    fn record(id: &str) -> HostRecord {
        HostRecord {
            id: id.into(),
            name: "Studio".into(),
            address: "127.0.0.1:8443".into(),
            host_id: "h1".into(),
            device_id: "d1".into(),
            version: Some("0.16.0".into()),
            last_seen: Some(1.0),
            context: None,
            container: None,
            data_volume: None,
        }
    }

    #[test]
    fn servers_json_round_trips_private_and_never_holds_a_token() {
        let dir = tempfile::tempdir().unwrap();
        let rec = record("host-1");
        upsert(dir.path(), rec.clone()).unwrap();
        assert_eq!(load(dir.path()).unwrap(), vec![rec.clone()]);
        let raw = std::fs::read_to_string(path(dir.path())).unwrap();
        assert!(!raw.contains("token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(path(dir.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove(dir.path(), "host-1").unwrap();
        assert!(load(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn host_tokens_live_only_in_the_secret_store_as_host_id_map() {
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        store_host_secret(&secrets, "host-1", "tok-sentinel", "pin-1").unwrap();
        let got = host_secret(&secrets, "host-1").unwrap();
        assert_eq!(got.token, "tok-sentinel");
        assert_eq!(got.pin, "pin-1");
        let raw = secrets.feature_get(HOST_TOKENS_KEY).unwrap().unwrap();
        assert!(raw.contains("host-1"));
        remove_host_secret(&secrets, "host-1").unwrap();
        assert!(secrets.feature_get(HOST_TOKENS_KEY).unwrap().is_none());
    }
    #[test]
    fn real_sized_host_tokens_fit_ten_hosts_and_malformed_is_an_error() {
        let secrets = PluginSecrets::new(Box::new(MemoryBackend::default()));
        for i in 0..10u32 {
            let host_id = format!("{i:032x}");
            store_host_secret(&secrets, &host_id, &"a".repeat(64), &"b".repeat(64))
                .unwrap_or_else(|e| panic!("host {i}: {e}"));
        }
        let err = store_host_secret(&secrets, &"f".repeat(32), &"a".repeat(64), &"b".repeat(64))
            .unwrap_err();
        assert!(err.contains("at most 10 host tokens"), "{err}");
        // a value beyond the per-secret byte cap is refused before touching the store
        let small = PluginSecrets::new(Box::new(MemoryBackend::default()));
        for i in 0..4u32 {
            store_host_secret(
                &small,
                &format!("{i:032x}"),
                &"a".repeat(256),
                &"b".repeat(128),
            )
            .unwrap();
        }
        let err = store_host_secret(&small, &"f".repeat(32), &"a".repeat(256), &"b".repeat(128))
            .unwrap_err();
        assert!(err.contains("2048"), "{err}");
        assert_eq!(load_secrets(&small).unwrap().len(), 4);
        // a malformed stored map is an explicit error, never read as empty and overwritten
        let broken = PluginSecrets::new(Box::new(MemoryBackend::default()));
        broken.feature_set(HOST_TOKENS_KEY, "{not json").unwrap();
        assert!(load_secrets(&broken).is_err());
        assert!(host_secret(&broken, "h1").is_err());
        assert!(store_host_secret(&broken, "h1", "tok", "pin").is_err());
        assert_eq!(
            broken.feature_get(HOST_TOKENS_KEY).unwrap().as_deref(),
            Some("{not json")
        );
    }
}
