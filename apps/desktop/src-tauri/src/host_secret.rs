//! The secrets a server has for itself, beside those of the user: the control channel's TLS key and
//! the Matrix session. On a server with an encrypted store (`writer serve --secret-store keyring`)
//! each is an entry of the store of its own; on one without, a private file as before. [`HostSecret`]
//! is the one reader and writer of such a secret, so its owner never asks which of the two it is.
//! `serve/secret_move.rs` takes the files of [`ALL`] into the store.

use crate::plugin_secrets::PluginSecrets;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where one secret is, in each kind of server.
#[derive(Debug, Clone, Copy)]
pub struct Place {
    /// Its account in the store, beside the document of the user's secrets.
    pub key: &'static str,
    /// Its file below the data dir.
    pub file: &'static str,
    /// Its name in an error.
    pub what: &'static str,
}

pub const TLS_KEY: Place = Place {
    key: "features.control.tls-key",
    file: "control/tls/key.pem",
    what: "the control key",
};

pub const MATRIX_SESSION: Place = Place {
    key: "features.gateway.matrix-session",
    file: "gateway/matrix/session.json",
    what: "the Matrix session",
};

pub const ALL: [Place; 2] = [TLS_KEY, MATRIX_SESSION];

#[derive(Clone)]
pub struct HostSecret {
    place: Place,
    path: PathBuf,
    store: Option<Arc<PluginSecrets>>,
}

impl HostSecret {
    /// `store`: the encrypted store of this server (`Host::encrypted_secrets`), `None` when its
    /// secrets are plain files.
    pub fn new(place: Place, data_dir: &Path, store: Option<Arc<PluginSecrets>>) -> Self {
        Self {
            place,
            path: data_dir.join(place.file),
            store,
        }
    }

    /// `Ok(None)`: there is none. A store or a file that cannot be read is an error, never "none".
    pub fn read(&self) -> Result<Option<String>, String> {
        let what = self.place.what;
        if let Some(store) = &self.store {
            return store
                .host_entry(self.place.key)
                .map_err(|e| format!("{what} is unreadable ({e})"));
        }
        match crate::plugins::plain_file_present(&self.path) {
            Ok(true) => std::fs::read_to_string(&self.path)
                .map(Some)
                .map_err(|_| format!("{what} is unreadable")),
            Ok(false) => Ok(None),
            Err(_) => Err(format!("{what} is not a plain file")),
        }
    }

    pub fn write(&self, value: &str) -> Result<(), String> {
        let what = self.place.what;
        if let Some(store) = &self.store {
            return store
                .set_host_entry(self.place.key, value)
                .map_err(|e| format!("{what} was not stored ({e})"));
        }
        let (Some(dir), Some(name)) = (
            self.path.parent(),
            self.path.file_name().and_then(|n| n.to_str()),
        ) else {
            return Err(format!("{what} has no folder"));
        };
        crate::plugins::write_atomic_private(dir, name, value.as_bytes(), 0o600)
    }

    pub fn remove(&self) -> Result<(), String> {
        if let Some(store) = &self.store {
            return store.delete_host_entry(self.place.key);
        }
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!(
                "{} was not removed ({})",
                self.place.what,
                e.kind()
            )),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;

    #[test]
    fn a_secret_is_in_the_store_or_in_its_file_never_in_both() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("control/tls")).unwrap();
        let file = tmp.path().join(TLS_KEY.file);
        let store = Arc::new(PluginSecrets::new(Box::new(MemoryBackend::default())));
        for (store, in_file) in [(None, true), (Some(store), false)] {
            let secret = HostSecret::new(TLS_KEY, tmp.path(), store.clone());
            assert_eq!(secret.read().unwrap(), None);
            secret.write("KEY").unwrap();
            assert_eq!(secret.read().unwrap().as_deref(), Some("KEY"));
            assert_eq!(file.exists(), in_file);
            if let Some(store) = store {
                assert_eq!(store.host_entry(TLS_KEY.key).unwrap().unwrap(), "KEY");
                assert!(store.feature_get(TLS_KEY.key).unwrap().is_none());
            }
            secret.remove().unwrap();
            secret.remove().unwrap();
            assert_eq!(secret.read().unwrap(), None);
        }
    }

    /// The limits are for what a user types: a Matrix session is as long as its server makes it.
    #[test]
    fn a_long_secret_of_the_servers_own_is_kept_and_leaves_the_users_limits_alone() {
        let store = PluginSecrets::new(Box::new(MemoryBackend::default()));
        let long = "s".repeat(crate::plugin_secrets::MAX_SECRET_BYTES * 8);
        assert!(store.feature_set("features.git.token", &long).is_err());
        let store = Arc::new(store);
        let secret = HostSecret::new(MATRIX_SESSION, Path::new("/none"), Some(store));
        secret.write(&long).unwrap();
        assert_eq!(secret.read().unwrap(), Some(long));
        let endless = "s".repeat(crate::plugin_secrets::MAX_HOST_ENTRY_BYTES + 1);
        assert!(secret.write(&endless).is_err());
    }
}
