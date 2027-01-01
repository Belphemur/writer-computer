//! A server's plain secret files, taken into its encrypted store (SPECs/server-mode-spec.md §5.4,
//! ADR 2026-12-31 "Keep a server's secrets in `pass`"): `secrets.json`, then the files of
//! `host_secret::ALL`. Runs at every start with `--secret-store keyring`, before anything reads a
//! secret, and does nothing when there is no file.
//!
//! The files stay until this server is known to work ([`Removal`]): an update that fails goes back to
//! the old image, which knows only the files and does not start without them. Until then
//! `secrets-moved.json` says which files were taken and what was in them (a digest):
//!
//! - a file that is as it was taken is left alone, unless the store has nothing of it: the store may
//!   be newer;
//! - a file that has changed since was written by the old image after such a return, so it is taken
//!   again, and what it no longer has goes from the store too;
//! - a file that was never taken while the store has something else: nobody can say which is right.
//!   The store wins, the file stays, and a warning says so.
//!
//! Each step can be cut short: the store is written and read back before the record is, and a value
//! that is in the store already counts as taken.

use crate::hash::sha256_hex;
use crate::host_secret;
use crate::plugin_secrets::{SecretBackend, DOC_ACCOUNT};
use crate::serve::secrets::SECRETS_FILE;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

const RECORD: &str = "secrets-moved.json";
/// A server whose desktop never says that it keeps it removes the files this long after the move:
/// the time to go back to the old image, also for a user who updates by hand.
const KEEP_MS: u64 = 24 * 60 * 60 * 1000;

/// What a start says when the store cannot be read. It is asked first, so nothing has changed.
pub const NO_ANSWER: &str = "the secret store does not answer";

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    /// When a file was last taken.
    at: u64,
    /// The files as they were taken, by their path below the data dir.
    files: BTreeMap<String, Taken>,
}

#[derive(Serialize, Deserialize)]
struct Taken {
    /// The SHA-256 of the file.
    digest: String,
    /// The accounts it had, which are in the store under the same names.
    accounts: Vec<String>,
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

/// Opens the store afresh: what was written is read back from it, not from a cache.
type Open<'a> = &'a dyn Fn() -> Box<dyn SecretBackend>;

/// Takes the plain files of `data_dir` into the store. Removes none. `Err`: this server must not
/// start.
pub fn take_files(data_dir: &Path, open: Open, now_ms: u64) -> Result<(), String> {
    open().get(DOC_ACCOUNT).map_err(|e| {
        log::error!(target: "serve", "{NO_ANSWER}: {e}");
        NO_ANSWER.to_string()
    })?;
    let mut record = Record::read(data_dir);
    if let Some(raw) = plain(data_dir, SECRETS_FILE)? {
        let accounts: BTreeMap<String, String> = serde_json::from_slice(&raw)
            .map_err(|_| format!("{SECRETS_FILE} is not readable; nothing was moved"))?;
        take(
            data_dir,
            &mut record,
            SECRETS_FILE,
            &raw,
            accounts,
            open,
            now_ms,
        )?;
    }
    for place in host_secret::ALL {
        if let Some(raw) = plain(data_dir, place.file)? {
            let value = String::from_utf8(raw.clone())
                .map_err(|_| format!("{} is not readable; it was not moved", place.what))?;
            let values = BTreeMap::from([(place.key.to_string(), value)]);
            take(
                data_dir,
                &mut record,
                place.file,
                &raw,
                values,
                open,
                now_ms,
            )?;
        }
    }
    Ok(())
}

/// A file of the data dir, never through a link: what a linked folder holds is not this server's to
/// take, nor to remove.
fn plain(data_dir: &Path, rel: &str) -> Result<Option<Vec<u8>>, String> {
    let path = data_dir.join(rel);
    let folders = path.ancestors().skip(1).take_while(|dir| *dir != data_dir);
    for folder in folders {
        crate::plugins::require_plain_dir(folder)
            .map_err(|_| format!("the folder of {rel} is not a plain folder"))?;
    }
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
    now_ms: u64,
) -> Result<(), String> {
    let digest = sha256_hex(raw);
    let before = record.files.get(rel);
    let as_taken = before.is_some_and(|t| t.digest == digest);
    let changed_since = before.is_some() && !as_taken;
    let mut differs = false;
    for (key, value) in &values {
        match open().get(key)? {
            Some(there) if as_taken || there == *value => continue,
            // only this one: what else the file has may be nowhere else
            Some(_) if !changed_since => {
                differs = true;
                continue;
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
    if differs {
        log::warn!(
            target: "serve",
            "{rel} and the secret store have different secrets; the store is used and the file is left as it is"
        );
        return Ok(());
    }
    if as_taken {
        return Ok(());
    }
    // the old image removed these after a return: they must not come back
    for gone in before.iter().flat_map(|t| &t.accounts) {
        if !values.contains_key(gone) {
            open().delete(gone)?;
        }
    }
    let accounts = values.into_keys().collect();
    let taken = Taken { digest, accounts };
    record.files.insert(rel.to_string(), taken);
    record.at = now_ms;
    record.write(data_dir)?;
    log::info!(
        target: "serve",
        "{rel} was moved into the secret store; the file stays until this version is known to work"
    );
    Ok(())
}

/// When the files that were taken go: once the vault is open, and then as soon as the desktop has
/// said that it keeps this server ([`Removal::accept`], `host.accept`), or [`KEEP_MS`] after the
/// move. A desktop that only connects proves nothing: its update may still fail and go back.
pub struct Removal {
    data_dir: PathBuf,
    /// When the files were taken; `None`: there are none.
    taken: Option<u64>,
    accepted: AtomicBool,
    done: AtomicBool,
}

impl Removal {
    /// After [`take_files`], which has put everything in the store again that was not there.
    pub fn of(data_dir: &Path) -> Self {
        let record = Record::read(data_dir);
        Self {
            data_dir: data_dir.to_path_buf(),
            taken: (!record.files.is_empty()).then_some(record.at),
            accepted: AtomicBool::new(false),
            done: AtomicBool::new(false),
        }
    }

    pub fn accept(&self) {
        self.accepted.store(true, Ordering::SeqCst);
    }

    /// Looks whether it is time. Cheap: asked all the time while the server runs.
    pub fn look(&self, vault_open: bool, now_ms: u64) {
        let Some(taken) = self.taken.filter(|_| vault_open) else {
            return;
        };
        let due = self.accepted.load(Ordering::SeqCst) || now_ms.saturating_sub(taken) > KEEP_MS;
        if due && !self.done.swap(true, Ordering::SeqCst) {
            remove_files(&self.data_dir);
        }
    }
}

/// Removes the files that were taken. One that changed since stays, and so does what the record says
/// of it: the next start takes it again.
fn remove_files(data_dir: &Path) {
    let mut record = Record::read(data_dir);
    record.files.retain(|rel, taken| match plain(data_dir, rel) {
        Ok(None) => false,
        Ok(Some(raw)) if sha256_hex(&raw) == taken.digest => {
            match std::fs::remove_file(data_dir.join(rel)) {
                Ok(()) => {
                    log::info!(target: "serve", "{rel} is only in the secret store now");
                    false
                }
                Err(e) => {
                    log::warn!(target: "serve", "{rel} was moved but not removed ({})", e.kind());
                    true
                }
            }
        }
        _ => {
            log::warn!(target: "serve", "{rel} changed after it was moved; it was left");
            true
        }
    });
    let written = if record.files.is_empty() {
        std::fs::remove_file(data_dir.join(RECORD)).map_err(|e| e.kind().to_string())
    } else {
        record.write(data_dir)
    };
    if let Err(e) = written {
        log::warn!(target: "serve", "{RECORD} was not brought up to date ({e})");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::{MemoryBackend, PluginSecrets};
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
            assert_eq!(secrets.host_entry(place.key).unwrap(), Some(want));
        }
    }

    #[test]
    fn the_files_go_in_and_are_removed_only_when_the_desktop_keeps_the_server() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        assert_has_all(&store, "one");
        assert_eq!(files(tmp.path()), [true; 3], "the old image may come back");
        // starts before that change nothing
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

    /// The old image does not start without its files, so nothing but an update that is over, or a
    /// day, removes them, and neither does while the vault is not open: that is a failed update.
    #[test]
    fn the_files_stay_until_the_vault_is_open_and_the_desktop_or_a_day_says_so() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 10).unwrap();
        let later = 11 + KEEP_MS;
        let removal = Removal::of(tmp.path());
        removal.look(true, 10 + KEEP_MS);
        removal.look(false, later);
        assert_eq!(files(tmp.path()), [true; 3]);
        removal.accept();
        removal.look(false, 11);
        assert_eq!(files(tmp.path()), [true; 3], "the vault did not open");
        removal.look(true, 11);
        assert_eq!(files(tmp.path()), [false; 3]);

        let tmp = old_server();
        start(tmp.path(), &Store::new(), 10).unwrap();
        Removal::of(tmp.path()).look(true, later);
        assert_eq!(files(tmp.path()), [false; 3], "a day later");
        assert_has_all(&store, "one");
    }

    /// A day later the store may be another, empty one, or the old image may have written: a start
    /// takes what is there first, and the day begins again.
    #[test]
    fn an_old_move_is_looked_at_again_before_its_files_go() {
        let tmp = old_server();
        start(tmp.path(), &Store::new(), 10).unwrap();
        let later = 11 + KEEP_MS;
        let other = Store::new();
        start(tmp.path(), &other, later).unwrap();
        assert_has_all(&other, "one");
        old_writer(tmp.path()).feature_set(TOKEN, "two").unwrap();
        start(tmp.path(), &other, later).unwrap();
        assert_has_all(&other, "two");
        Removal::of(tmp.path()).look(true, later);
        assert_eq!(files(tmp.path()), [true; 3]);
        Removal::of(tmp.path()).look(true, later + later);
        assert_eq!(files(tmp.path()), [false; 3]);
        assert_has_all(&other, "two");
    }

    /// Written between the last start and the removal: left, and known at the next start as the old
    /// image's.
    #[test]
    fn a_file_that_changed_after_the_move_is_left_and_taken_at_the_next_start() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        old_writer(tmp.path()).feature_set(TOKEN, "two").unwrap();
        remove_files(tmp.path());
        assert_eq!(files(tmp.path()), [true, false, false]);
        start(tmp.path(), &store, 2).unwrap();
        assert_has_all(&store, "two");
    }

    #[test]
    fn what_the_old_image_deleted_after_a_return_does_not_come_back() {
        let tmp = old_server();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        old_writer(tmp.path()).feature_delete(TOKEN).unwrap();
        start(tmp.path(), &store, 2).unwrap();
        assert_eq!(store.secrets().feature_get(TOKEN).unwrap(), None);
        let key = store.secrets().host_entry(host_secret::TLS_KEY.key);
        assert!(
            key.unwrap().is_some(),
            "the server's own are not the document's"
        );
    }

    #[test]
    fn one_secret_that_differs_does_not_keep_the_others_out() {
        let tmp = tempfile::tempdir().unwrap();
        let file = FileBackend::new(tmp.path().join(SECRETS_FILE));
        file.set("a", "of the file").unwrap();
        file.set("b", "of the file").unwrap();
        let store = Store::new();
        store.inside.set("a", "of the store").unwrap();
        start(tmp.path(), &store, 1).unwrap();
        let at = |key: &str| store.inside.get(key).unwrap().unwrap();
        assert_eq!([at("a"), at("b")], ["of the store", "of the file"]);
        remove_files(tmp.path());
        assert!(tmp.path().join(SECRETS_FILE).exists());
    }

    /// The gateway refuses such a folder too. What it leads to is somebody else's.
    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_neither_read_nor_emptied() {
        let tmp = old_server();
        let elsewhere = tempfile::tempdir().unwrap();
        let matrix = tmp.path().join("gateway/matrix");
        std::fs::rename(&matrix, elsewhere.path().join("m")).unwrap();
        std::os::unix::fs::symlink(elsewhere.path().join("m"), &matrix).unwrap();
        let store = Store::new();
        let why = start(tmp.path(), &store, 1).unwrap_err();
        assert!(why.contains("not a plain folder"), "{why}");
        let session = host_secret::MATRIX_SESSION;
        assert_eq!(store.secrets().host_entry(session.key).unwrap(), None);
        // also when the link came after the move
        let taken = Taken {
            digest: sha256_hex(format!("plain {}", session.key).as_bytes()),
            accounts: vec![session.key.into()],
        };
        let mut record = Record::read(tmp.path());
        record.files.insert(session.file.into(), taken);
        record.write(tmp.path()).unwrap();
        remove_files(tmp.path());
        assert!(elsewhere.path().join("m/session.json").exists());
    }

    /// A Matrix session longer than a user's secret may be, beside a document that is full.
    #[test]
    fn a_long_session_and_a_full_document_are_moved() {
        let tmp = old_server();
        let old = old_writer(tmp.path());
        for n in 0..255 {
            old.feature_set(&format!("features.git.t{n}"), "x").unwrap();
        }
        let session = tmp.path().join(host_secret::MATRIX_SESSION.file);
        std::fs::write(session, "s".repeat(20_000)).unwrap();
        let store = Store::new();
        start(tmp.path(), &store, 1).unwrap();
        let moved = store.secrets().host_entry(host_secret::MATRIX_SESSION.key);
        assert_eq!(moved.unwrap().unwrap().len(), 20_000);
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
            start(tmp.path(), &store, 1).unwrap();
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
