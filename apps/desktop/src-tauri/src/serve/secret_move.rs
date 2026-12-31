//! A server's plain secret files, taken into its encrypted store (SPECs/server-mode-spec.md §5.4,
//! ADR 2026-12-31 "Keep a server's secrets in `pass`"): `secrets.json`, then the files of
//! `host_secret::ALL`. Runs at every start with `--secret-store keyring`, before anything reads a
//! secret, and does nothing when there is no file.
//!
//! The files stay until this server has answered a desktop ([`remove_files`]): an update that does
//! not answer goes back to the old image, which knows only the files. Until then
//! `secrets-moved.json` says which files were taken and what was in them (a digest):
//!
//! - a file that is as it was taken is left alone, unless the store has nothing of it: the store may
//!   be newer;
//! - a file that has changed since was written by the old image after such a return, so it is taken
//!   again;
//! - a file that was never taken while the store has something else: nobody can say which is right.
//!   The store wins, the file stays, and a warning says so.
//!
//! Each step can be cut short: the store is written and read back before the record is, and a value
//! that is in the store already counts as taken.

use crate::hash::sha256_hex;
use crate::host_secret;
use crate::plugin_secrets::{PluginSecrets, SecretBackend, DOC_ACCOUNT};
use crate::serve::secrets::SECRETS_FILE;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const RECORD: &str = "secrets-moved.json";
/// A server that no desktop asked removes the files at the first start after this long: the time to
/// go back to the old image, also for a user who updates by hand.
const KEEP_MS: u64 = 24 * 60 * 60 * 1000;

/// What a start says when the store cannot be read. It is asked first, so nothing has changed.
pub const NO_ANSWER: &str = "the secret store does not answer";

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    /// When the first file was taken.
    at: u64,
    /// The SHA-256 of each file as it was taken, by its path below the data dir.
    files: BTreeMap<String, String>,
}

impl Record {
    fn read(data_dir: &Path) -> Self {
        std::fs::read(data_dir.join(RECORD))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn write(&self, data_dir: &Path) -> Result<(), String> {
        let raw = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        crate::plugins::write_atomic_private(data_dir, RECORD, &raw, 0o600)
    }
}

/// The entries of the store's document as a store of their own.
struct InTheDocument(PluginSecrets);

impl SecretBackend for InTheDocument {
    fn get(&self, key: &str) -> Result<Option<String>, String> {
        self.0.feature_get(key)
    }
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        self.0.feature_set(key, value)
    }
    fn delete(&self, key: &str) -> Result<(), String> {
        self.0.feature_delete(key)
    }
}

/// Opens the store afresh: what was written is read back from it, not from a cache.
type Open<'a> = &'a dyn Fn() -> Box<dyn SecretBackend>;

/// Takes the plain files of `data_dir` into the store. `Err`: this server must not start.
pub fn take_files(data_dir: &Path, open: Open, now_ms: u64) -> Result<(), String> {
    open().get(DOC_ACCOUNT).map_err(|e| {
        log::error!(target: "serve", "{NO_ANSWER}: {e}");
        NO_ANSWER.to_string()
    })?;
    let mut record = Record::read(data_dir);
    if !record.files.is_empty() && now_ms.saturating_sub(record.at) > KEEP_MS {
        remove_files(data_dir);
        record = Record::read(data_dir);
    }
    if record.files.is_empty() {
        record.at = now_ms;
    }
    if let Some(raw) = plain(data_dir, SECRETS_FILE)? {
        let accounts: BTreeMap<String, String> = serde_json::from_slice(&raw)
            .map_err(|_| format!("{SECRETS_FILE} is not readable; nothing was moved"))?;
        take(data_dir, &mut record, SECRETS_FILE, &raw, accounts, open)?;
    }
    for place in host_secret::ALL {
        if let Some(raw) = plain(data_dir, place.file)? {
            let value = String::from_utf8(raw.clone())
                .map_err(|_| format!("{} is not readable; it was not moved", place.what))?;
            let values = BTreeMap::from([(place.key.to_string(), value)]);
            take(data_dir, &mut record, place.file, &raw, values, &|| {
                Box::new(InTheDocument(PluginSecrets::new(open())))
            })?;
        }
    }
    Ok(())
}

fn plain(data_dir: &Path, rel: &str) -> Result<Option<Vec<u8>>, String> {
    let path = data_dir.join(rel);
    match crate::plugins::plain_file_present(&path) {
        Ok(false) => Ok(None),
        Ok(true) => std::fs::read(&path)
            .map(Some)
            .map_err(|e| format!("{rel} could not be read ({})", e.kind())),
        Err(_) => Err(format!("{rel} is not a plain file")),
    }
}

fn take(
    data_dir: &Path,
    record: &mut Record,
    rel: &str,
    raw: &[u8],
    values: BTreeMap<String, String>,
    open: Open,
) -> Result<(), String> {
    let digest = sha256_hex(raw);
    let taken = record.files.get(rel);
    let as_taken = taken == Some(&digest);
    let changed_since = taken.is_some() && !as_taken;
    for (key, value) in &values {
        match open().get(key)? {
            Some(there) if as_taken || there == *value => continue,
            Some(_) if !changed_since => {
                log::warn!(
                    target: "serve",
                    "{rel} and the secret store have different secrets; the store is used and the file is left as it is"
                );
                return Ok(());
            }
            _ => {}
        }
        open().set(key, value)?;
        if open().get(key)?.as_deref() != Some(value) {
            return Err(format!(
                "{rel} did not come back whole from the secret store"
            ));
        }
    }
    if as_taken {
        return Ok(());
    }
    record.files.insert(rel.to_string(), digest);
    record.write(data_dir)?;
    log::info!(
        target: "serve",
        "{rel} was moved into the secret store; the file goes when a desktop has connected"
    );
    Ok(())
}

/// Removes the files that were taken: this server has answered. Does nothing when none was. A file
/// that changed since it was taken stays.
pub fn remove_files(data_dir: &Path) {
    let record = Record::read(data_dir);
    if record.files.is_empty() {
        return;
    }
    for (rel, digest) in &record.files {
        match plain(data_dir, rel) {
            Ok(None) => {}
            Ok(Some(raw)) if sha256_hex(&raw) == *digest => {
                if let Err(e) = std::fs::remove_file(data_dir.join(rel)) {
                    log::warn!(target: "serve", "{rel} was moved but not removed ({})", e.kind());
                    return; // the record stays, so the next start tries again
                }
                log::info!(target: "serve", "{rel} is only in the secret store now");
            }
            _ => log::warn!(target: "serve", "{rel} changed after it was moved; it was left"),
        }
    }
    if let Err(e) = std::fs::remove_file(data_dir.join(RECORD)) {
        log::warn!(target: "serve", "{RECORD} was not removed ({})", e.kind());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::MemoryBackend;
    use crate::serve::secrets::FileBackend;
    use std::sync::atomic::{AtomicIsize, Ordering::SeqCst};
    use std::sync::Arc;

    /// The store of a test: `left` more calls work, then every one fails (a cut at any point).
    #[derive(Clone)]
    struct Store {
        inside: MemoryBackend,
        left: Arc<AtomicIsize>,
    }

    impl Store {
        fn new() -> Self {
            Self {
                inside: MemoryBackend::default(),
                left: Arc::new(AtomicIsize::new(isize::MAX)),
            }
        }
        fn step(&self) -> Result<(), String> {
            match self.left.fetch_sub(1, SeqCst) > 0 {
                true => Ok(()),
                false => Err("cut".into()),
            }
        }
        fn secrets(&self) -> PluginSecrets {
            PluginSecrets::new(Box::new(self.inside.clone()))
        }
    }

    impl SecretBackend for Store {
        fn get(&self, a: &str) -> Result<Option<String>, String> {
            self.step()?;
            self.inside.get(a)
        }
        fn set(&self, a: &str, v: &str) -> Result<(), String> {
            self.step()?;
            self.inside.set(a, v)
        }
        fn delete(&self, a: &str) -> Result<(), String> {
            self.step()?;
            self.inside.delete(a)
        }
    }

    fn start(data: &Path, store: &Store, now: u64) -> Result<(), String> {
        take_files(data, &|| Box::new(store.clone()), now)
    }

    const TOKEN: &str = "features.git.token";

    /// A data dir as the released image leaves it.
    fn old_server() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        for place in host_secret::ALL {
            let file = tmp.path().join(place.file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, format!("plain {}", place.key)).unwrap();
        }
        old_writer(tmp.path()).feature_set(TOKEN, "one").unwrap();
        tmp
    }

    /// What the old image does with its secrets.
    fn old_writer(data: &Path) -> PluginSecrets {
        PluginSecrets::new(Box::new(FileBackend::new(data.join(SECRETS_FILE))))
    }

    fn files(data: &Path) -> Vec<bool> {
        std::iter::once(SECRETS_FILE)
            .chain(host_secret::ALL.map(|p| p.file))
            .map(|f| data.join(f).exists())
            .collect()
    }

    fn assert_has_all(store: &Store, token: &str) {
        let secrets = store.secrets();
        assert_eq!(secrets.feature_get(TOKEN).unwrap().as_deref(), Some(token));
        for place in host_secret::ALL {
            let want = format!("plain {}", place.key);
            assert_eq!(secrets.feature_get(place.key).unwrap(), Some(want));
        }
    }

    #[test]
    fn the_files_go_in_and_are_removed_only_when_the_server_has_answered() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        assert_has_all(&store, "one");
        assert_eq!(files(tmp.path()), [true; 3], "the old image may come back");
        // starts before a desktop has connected change nothing
        store.secrets().feature_set(TOKEN, "newer").unwrap();
        start(tmp.path(), &store, 2).unwrap();
        assert_has_all(&store, "newer");
        assert_eq!(files(tmp.path()), [true; 3]);
        remove_files(tmp.path());
        assert_eq!(files(tmp.path()), [false; 3]);
        assert!(!tmp.path().join(RECORD).exists());
        remove_files(tmp.path());
        start(tmp.path(), &store, 3).unwrap();
        assert_has_all(&store, "newer");
    }

    #[test]
    fn a_server_nobody_asks_removes_the_files_a_day_later() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 10).unwrap();
        start(tmp.path(), &store, 10 + KEEP_MS).unwrap();
        assert_eq!(files(tmp.path()), [true; 3]);
        start(tmp.path(), &store, 11 + KEEP_MS).unwrap();
        assert_eq!(files(tmp.path()), [false; 3]);
        assert_has_all(&store, "one");
    }

    /// The store fails after each number of calls in turn, as a kill at that point would leave it.
    /// Whatever was done, the old image still has its files, and the next start finishes.
    #[test]
    fn a_move_that_is_cut_at_any_point_is_finished_by_the_next_start() {
        let mut cuts = 0;
        for left in 0.. {
            let tmp = old_server();
            let store = Store::new();
            store.left.store(left, SeqCst);
            let cut = start(tmp.path(), &store, 1);
            assert_eq!(files(tmp.path()), [true; 3], "after {left} calls");
            assert_eq!(
                old_writer(tmp.path()).feature_get(TOKEN).unwrap().unwrap(),
                "one"
            );
            if left == 0 {
                assert_eq!(cut, Err(NO_ANSWER.into()));
            }
            store.left.store(isize::MAX, SeqCst);
            start(tmp.path(), &store, 2).unwrap();
            assert_has_all(&store, "one");
            remove_files(tmp.path());
            assert_eq!(files(tmp.path()), [false; 3], "after {left} calls");
            if cut.is_ok() {
                break;
            }
            cuts += 1;
        }
        assert!(cuts > 6, "{cuts}");
    }

    /// The process dies between the store's write and the record's, and in the middle of the
    /// removal.
    #[test]
    fn a_kill_beside_the_record_leaves_nothing_behind() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        let kept = std::fs::read(tmp.path().join(RECORD)).unwrap();
        for rel in [host_secret::TLS_KEY.file, host_secret::MATRIX_SESSION.file] {
            let mut record = Record::read(tmp.path());
            record.files.remove(rel);
            record.write(tmp.path()).unwrap();
            start(tmp.path(), &store, 2).unwrap();
            assert_eq!(std::fs::read(tmp.path().join(RECORD)).unwrap(), kept);
        }
        std::fs::remove_file(tmp.path().join(SECRETS_FILE)).unwrap();
        start(tmp.path(), &store, 3).unwrap();
        remove_files(tmp.path());
        assert_eq!(files(tmp.path()), [false; 3]);
        assert_has_all(&store, "one");
    }

    #[test]
    fn what_the_old_image_wrote_after_a_return_is_taken_at_the_next_update() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        old_writer(tmp.path()).feature_set(TOKEN, "two").unwrap();
        start(tmp.path(), &store, 2).unwrap();
        assert_has_all(&store, "two");
        remove_files(tmp.path());
        assert_eq!(files(tmp.path()), [false; 3]);
    }

    #[test]
    fn a_store_with_other_secrets_wins_and_the_file_stays() {
        let tmp = old_server();
        let store = Store::new();
        store.secrets().feature_set(TOKEN, "of the store").unwrap();
        start(tmp.path(), &store, 1).unwrap();
        assert_has_all(&store, "of the store");
        remove_files(tmp.path());
        assert_eq!(files(tmp.path()), [true, false, false]);
    }

    #[test]
    fn a_file_that_cannot_be_read_stops_the_start_and_changes_nothing() {
        let tmp = old_server();
        let store = Store::new();
        std::fs::write(tmp.path().join(SECRETS_FILE), "{bad").unwrap();
        let why = start(tmp.path(), &store, 1).unwrap_err();
        assert!(why.contains(SECRETS_FILE) && !why.contains("{bad"), "{why}");
        assert!(store.inside.documents().is_empty());
        assert_eq!(files(tmp.path()), [true; 3]);
    }

    #[test]
    fn a_new_server_has_nothing_to_move() {
        let tmp = tempfile::tempdir().unwrap();
        start(tmp.path(), &Store::new(), 1).unwrap();
        assert!(!tmp.path().join(RECORD).exists());
    }
}
