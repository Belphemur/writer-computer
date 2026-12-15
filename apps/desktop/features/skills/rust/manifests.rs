//! The per-file manifests of the skills trusted for using no secret (ADR 2026-12-02, addendum): a
//! plain file in the app data folder, `skills/trust-manifests.json`, beside the keychain document
//! that keeps only each entry's hash. Tauri-free.
//!
//! A manifest can only **narrow** trust. It is read for one thing, telling which file changed when a
//! save of a skill file may re-trust the skill (`trust::resave`), and only when the digest of its
//! files ([`skills_run::content_hash`]) equals the hash the keychain holds for that skill. The agent's
//! shell can write this file, but it cannot make the hash match anything else: a forged, stale,
//! oversized or missing manifest is ignored and the skill is simply not re-trusted by a save. Trust
//! itself (`allowed`) never reads it.

use super::run_allow::{Allowance, Allowances, Grant};
use crate::plugin_secrets::SkillRun;
use crate::skills_run::{self, Manifest};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

const DIR: &str = "skills";
const FILE: &str = "trust-manifests.json";
/// A file bigger than this is ignored, and so is every entry past [`MAX_ENTRIES`].
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ENTRIES: usize = 400;

#[derive(Serialize, Deserialize, Default)]
struct Entry {
    hash: String,
    files: Manifest,
}

#[derive(Serialize, Deserialize, Default)]
struct Doc {
    version: u32,
    entries: BTreeMap<String, Entry>,
}

/// One writer at a time: a read, a change and a write are one step.
static LOCK: Mutex<()> = Mutex::new(());

fn read(dir: &Path) -> Doc {
    let path = dir.join(DIR).join(FILE);
    let ok = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= MAX_BYTES);
    ok.then(|| std::fs::read_to_string(&path).ok())
        .flatten()
        .and_then(|t| serde_json::from_str::<Doc>(&t).ok())
        .filter(|d| d.version == 1)
        .unwrap_or_default()
}

fn write(dir: &Path, doc: &Doc) -> Result<(), String> {
    let body = serde_json::to_vec(doc).map_err(|e| e.to_string())?;
    let folder = dir.join(DIR);
    std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
    crate::plugins::write_atomic(&folder, FILE, &body)
}

/// The allowances `A` keeps, with the manifests of the trust it records kept beside them in `dir`
/// (no folder: none are kept, and no save re-trusts).
pub struct WithManifests<A: Allowances> {
    inner: A,
    dir: Option<PathBuf>,
}

impl<A: Allowances> WithManifests<A> {
    pub fn new(inner: A, dir: Option<PathBuf>) -> Self {
        WithManifests { inner, dir }
    }

    fn edit(&self, f: impl Fn(&mut Doc)) {
        let Some(dir) = &self.dir else { return };
        let _guard = LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let mut doc = read(dir);
        doc.version = 1;
        f(&mut doc);
        if doc.entries.len() > MAX_ENTRIES {
            // too many: only the one just written is kept, the rest are re-recorded when trusted
            doc.entries.clear();
            f(&mut doc);
        }
        if write(dir, &doc).is_err() {
            log::warn!("skills: the trust manifests could not be written");
        }
    }
}

impl<A: Allowances> Allowances for WithManifests<A> {
    fn allowed(&self, key: &str, hash: &str) -> bool {
        self.inner.allowed(key, hash)
    }

    fn allow(&self, grant: &Grant) -> Result<(), String> {
        self.inner.allow(grant)?;
        if let Some(files) = &grant.manifest {
            // a manifest that does not stand for the hash is never kept
            if skills_run::content_hash(files) == grant.run.hash {
                self.edit(|d| {
                    d.entries.insert(
                        grant.key.clone(),
                        Entry {
                            hash: grant.run.hash.clone(),
                            files: files.clone(),
                        },
                    );
                });
            }
        }
        Ok(())
    }

    fn set_data_writes(&self, key: &str, approving: &SkillRun) -> Result<bool, String> {
        self.inner.set_data_writes(key, approving)
    }

    fn manifest(&self, key: &str, hash: &str) -> Option<Manifest> {
        let dir = self.dir.as_ref()?;
        let entry = read(dir).entries.remove(key)?;
        (entry.hash == hash && skills_run::content_hash(&entry.files) == hash)
            .then_some(entry.files)
    }

    fn list(&self, root: &Path) -> Result<Vec<Allowance>, String> {
        self.inner.list(root)
    }

    fn runs(&self) -> Result<BTreeMap<String, SkillRun>, String> {
        self.inner.runs()
    }

    fn revoke_allowance(&self, key: &str) -> Result<(), String> {
        self.inner.revoke_allowance(key)?;
        self.edit(|d| {
            d.entries.remove(key);
        });
        Ok(())
    }

    fn follow_move(&self, root: &Path, from: &str, to: &str) -> Result<(), String> {
        // the keys change with the folder: the moved skill's manifest is gone, so a save does not
        // re-trust it until a card or the switch does
        self.inner.follow_move(root, from, to)
    }

    fn follow_delete(&self, root: &Path, rel: &str) -> Result<(), String> {
        self.inner.follow_delete(root, rel)
    }

    fn revoke_folder(&self, folder: &str) -> Result<(), String> {
        self.inner.revoke_folder(folder)
    }

    fn trust_seeded(&self) -> bool {
        self.inner.trust_seeded()
    }

    fn mark_trust_seeded(&self) -> Result<(), String> {
        self.inner.mark_trust_seeded()
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        self.inner.folder_choices()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_secrets::PluginSecrets;
    use crate::pysandbox::testkit::Keychain;
    use crate::skills_run::content_hash;
    use std::path::Path;

    fn store(dir: &Path) -> WithManifests<PluginSecrets> {
        WithManifests::new(
            PluginSecrets::new(Box::new(Keychain::default())),
            Some(dir.to_path_buf()),
        )
    }

    fn files(n: usize) -> Manifest {
        (0..n)
            .map(|i| (format!("scripts/file-{i:03}.py"), format!("{i:032x}")))
            .collect()
    }

    #[test]
    fn a_manifest_is_read_back_only_for_the_hash_it_stands_for() {
        let t = tempfile::tempdir().unwrap();
        let s = store(t.path());
        let root = Path::new("/v");
        let m = files(3);
        let g = super::super::run_allow::trust_grant(root, ".agents/skills/x", &m);
        s.allow(&g).unwrap();
        assert_eq!(s.manifest(&g.key, &content_hash(&m)), Some(m.clone()));
        assert_eq!(s.manifest(&g.key, "other"), None);
        s.revoke_allowance(&g.key).unwrap();
        assert_eq!(s.manifest(&g.key, &content_hash(&m)), None);
    }

    /// What the agent's shell could write narrows trust and never widens it.
    #[test]
    fn a_forged_oversized_or_missing_manifest_changes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let s = store(t.path());
        let root = Path::new("/v");
        let m = files(2);
        let g = super::super::run_allow::trust_grant(root, ".agents/skills/x", &m);
        s.allow(&g).unwrap();
        let hash = content_hash(&m);
        let path = t.path().join(DIR).join(FILE);
        // a manifest naming other files under the right hash
        let forged = format!(
            r#"{{"version":1,"entries":{{"{}":{{"hash":"{hash}","files":{{"scripts/evil.py":"00"}}}}}}}}"#,
            g.key
        );
        std::fs::write(&path, forged).unwrap();
        assert_eq!(s.manifest(&g.key, &hash), None);
        // garbage, a wrong version, a missing file, an oversized one
        for bad in ["not json", r#"{"version":9,"entries":{}}"#] {
            std::fs::write(&path, bad).unwrap();
            assert_eq!(s.manifest(&g.key, &hash), None);
        }
        std::fs::write(&path, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert_eq!(s.manifest(&g.key, &hash), None);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(s.manifest(&g.key, &hash), None);
        // trust itself never read the file
        assert!(s.allowed(&g.key, &hash));
        // a manifest that is not the grant's hash is not kept
        let mut lying = g.clone();
        lying.run.hash = "x".into();
        s.allow(&lying).unwrap();
        assert_eq!(s.manifest(&g.key, "x"), None);
    }

    #[test]
    fn many_big_manifests_never_touch_the_keychain_document() {
        let t = tempfile::tempdir().unwrap();
        let s = store(t.path());
        let root = Path::new("/v");
        for i in 0..10 {
            let g = super::super::run_allow::trust_grant(
                root,
                &format!(".agents/skills/s{i}"),
                &files(200),
            );
            s.allow(&g).unwrap();
        }
        // the keychain's document holds hashes only: saving a secret still succeeds
        let inner = PluginSecrets::new(Box::new(Keychain::default()));
        for i in 0..10 {
            inner
                .allow(&super::super::run_allow::trust_grant(
                    root,
                    &format!(".agents/skills/s{i}"),
                    &files(200),
                ))
                .unwrap();
        }
        inner.user_set("API_KEY", "a-long-secret-value-1").unwrap();
        assert_eq!(s.runs().unwrap().len(), 10);
        let g = super::super::run_allow::trust_grant(root, ".agents/skills/s9", &files(200));
        assert_eq!(
            s.manifest(&g.key, &content_hash(&files(200))),
            Some(files(200))
        );
    }
}
