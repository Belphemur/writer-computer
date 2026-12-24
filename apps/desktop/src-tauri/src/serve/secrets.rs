//! The host's file-backed secret store (`SPECs/server-mode-spec.md` §5.4): a Linux container has
//! no OS keychain, so `ServeHost` backs `PluginSecrets` with `<data-dir>/secrets.json` (0600,
//! folder 0700, atomic temp+rename in the same folder, never through a symlink).
//!
//! The file is one JSON object mapping account names to values (`{ "<account>": "<value>" }`);
//! `PluginSecrets` uses one account, `secrets:v2`, whose value is its whole JSON document.
//! Read-modify-write is serialised in-process (one serving process owns the data dir). A missing
//! file is an empty store; a malformed file or a symlink is an explicit error and is never
//! overwritten. Nothing here logs a value or puts one in an error.

use crate::plugin_secrets::SecretBackend;
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The file under the host data dir.
pub const SECRETS_FILE: &str = "secrets.json";

static FILE_STORE_LOCK: Mutex<()> = Mutex::new(());

type Store = BTreeMap<String, String>;

/// `<data-dir>/secrets.json` as a [`SecretBackend`].
pub struct FileBackend {
    path: PathBuf,
}

impl FileBackend {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load(&self) -> Result<Store, String> {
        let dir = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "the host secret store has no folder".to_string())?;
        crate::plugins::require_plain_dir(dir)
            .map_err(|_| "the host secret store folder is not a plain directory".to_string())?;
        match crate::plugins::plain_file_present(&self.path) {
            Ok(false) => Ok(Store::new()),
            Ok(true) => {
                let raw = std::fs::read(&self.path)
                    .map_err(|_| "the host secret store is unreadable".to_string())?;
                serde_json::from_slice::<Store>(&raw)
                    .map_err(|_| "the host secret store is unreadable".to_string())
            }
            Err(_) => Err("the host secret store is not a plain file".into()),
        }
    }

    fn store(&self, map: &Store) -> Result<(), String> {
        let dir = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| "the host secret store has no folder".to_string())?;
        crate::plugins::ensure_plain_dir(dir)
            .map_err(|_| "the host secret store folder is not a plain directory".to_string())?;
        crate::plugins::make_private_dir(dir).map_err(|e| {
            format!(
                "the host secret store folder could not be restricted to its owner ({})",
                e.kind()
            )
        })?;
        crate::plugins::plain_file_present(&self.path)
            .map_err(|_| "the host secret store is not a plain file".to_string())?;
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| "the host secret store path is invalid".to_string())?;
        let bytes = serde_json::to_vec(map)
            .map_err(|_| "the host secret store could not be encoded".to_string())?;
        crate::plugins::write_atomic_private(dir, name, &bytes, 0o600)
    }
}

impl SecretBackend for FileBackend {
    fn get(&self, account: &str) -> Result<Option<String>, String> {
        let _guard = FILE_STORE_LOCK.lock();
        Ok(self.load()?.get(account).cloned())
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        let _guard = FILE_STORE_LOCK.lock();
        let mut map = self.load()?;
        map.insert(account.to_string(), value.to_string());
        self.store(&map)
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let _guard = FILE_STORE_LOCK.lock();
        let mut map = self.load()?;
        if map.remove(account).is_none() {
            return Ok(());
        }
        self.store(&map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_a_private_atomic_json_map() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SECRETS_FILE);
        let backend = FileBackend::new(path.clone());
        assert_eq!(
            backend.get("secrets:v2").unwrap(),
            None,
            "missing file is empty"
        );
        assert!(!path.exists(), "a read creates nothing");
        backend
            .set("secrets:v2", "{\"value\":\"sentinel-Zq93\"}")
            .unwrap();
        assert_eq!(
            backend.get("secrets:v2").unwrap().as_deref(),
            Some("{\"value\":\"sentinel-Zq93\"}")
        );
        backend.set("another", "two").unwrap();
        let doc: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(doc["another"], "two");
        assert_eq!(doc["secrets:v2"], "{\"value\":\"sentinel-Zq93\"}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        backend.delete("another").unwrap();
        assert_eq!(backend.get("another").unwrap(), None);
        assert!(backend.get("secrets:v2").unwrap().is_some());
        backend.delete("missing").unwrap();
    }

    #[test]
    fn a_corrupt_or_symlinked_store_fails_closed_and_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SECRETS_FILE);
        std::fs::write(&path, b"{not json").unwrap();
        let backend = FileBackend::new(path.clone());
        let err = backend.get("x").unwrap_err();
        assert!(!err.contains("{not json"), "{err}");
        assert!(backend.set("x", "secret-value").is_err());
        assert!(backend.delete("x").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"{not json");

        std::fs::remove_file(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = dir.path().join("outside.json");
            std::fs::write(&outside, b"{}").unwrap();
            symlink(&outside, &path).unwrap();
            assert!(backend.get("x").is_err());
            assert!(backend.set("x", "secret-value").is_err());
            assert!(backend.delete("x").is_err());
            assert_eq!(std::fs::read(&outside).unwrap(), b"{}");
        }
    }

    #[test]
    fn plugin_secrets_round_trip_feature_secrets_through_the_file_backend() {
        let dir = tempfile::tempdir().unwrap();
        let backend = FileBackend::new(dir.path().join(SECRETS_FILE));
        let secrets = crate::plugin_secrets::PluginSecrets::new(Box::new(backend));
        secrets
            .feature_set("features.test.token", "sentinel-value")
            .unwrap();
        assert_eq!(
            secrets
                .feature_get("features.test.token")
                .unwrap()
                .as_deref(),
            Some("sentinel-value")
        );
        // a second process/store reads the same file
        let again = crate::plugin_secrets::PluginSecrets::new(Box::new(FileBackend::new(
            dir.path().join(SECRETS_FILE),
        )));
        assert_eq!(
            again.feature_get("features.test.token").unwrap().as_deref(),
            Some("sentinel-value")
        );
        secrets.feature_delete("features.test.token").unwrap();
        let after = crate::plugin_secrets::PluginSecrets::new(Box::new(FileBackend::new(
            dir.path().join(SECRETS_FILE),
        )));
        assert_eq!(after.feature_get("features.test.token").unwrap(), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_store_directory_is_refused_on_read() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_backend = FileBackend::new(outside.path().join(SECRETS_FILE));
        outside_backend.set("acct", "value").unwrap();
        let linked = root.path().join("data");
        symlink(outside.path(), &linked).unwrap();
        let backend = FileBackend::new(linked.join(SECRETS_FILE));
        let err = backend.get("acct").unwrap_err();
        assert!(err.contains("not a plain directory"), "{err}");
        assert_eq!(
            outside_backend.get("acct").unwrap().as_deref(),
            Some("value")
        );
    }
}
