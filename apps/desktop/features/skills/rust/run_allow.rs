//! A skill's remembered approval (ADR 2026-12-02 Addendum point 2, ADR 2026-12-08): per skill, bound
//! to the hash of its files (`skills_run::content_hash`: `SKILL.md` and `scripts/`, the run file
//! among them), so editing any of them asks again. The arguments and the files a run reads are not
//! in it: a skill's arguments legitimately change from run to run. Tauri-free.
//!
//! An allowance lets a run start without the user, so it must not be a file the agent's shell can
//! write: it lives in the secrets document of the system keychain, as a typed field of its own
//! (`skill_runs`, `plugin_secrets::SkillRun`), written through the document's one commit with its
//! own cap. It is listed and revoked in Settings, follows a skill's move and delete
//! (`vault_events`), and nothing in the app data folder is read for it. The key is a hash of the
//! vault and the skill's folder, so no path is in a log or a key.

use crate::plugin_secrets::{PluginSecrets, SkillRun};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// What a card's remembered approval records for a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub key: String,
    pub run: SkillRun,
    /// Recorded by any approval of the card it was made for, with no tick and no dialog: the trust
    /// of a skill without secrets, minted from what the card showed (`trust_grant`). An "Always
    /// allow" is only recorded when the user ticks it.
    pub on_approval: bool,
    /// The files the trust covers, by path and digest, for `manifests.rs` (never in the keychain:
    /// the entry keeps only their hash).
    pub manifest: Option<crate::skills_run::Manifest>,
}

/// One entry as Settings lists it: the skill and its project, never a hash.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Allowance {
    pub key: String,
    /// The skill's name (its folder's name).
    pub skill: String,
    /// The project's folder, empty for the vault's own skills.
    pub project: String,
    pub folder: String,
    /// The secrets the skill declared when it was approved: empty for a skill that is trusted
    /// because it uses none (`trust.rs`), which Settings does not list as an "Always allow".
    pub secrets: Vec<String>,
    /// The real folders of the home folder it was approved with (the folder and its mode): empty
    /// for a skill that declared none.
    pub folders: Vec<crate::pysandbox::grants::Folder>,
    /// The skill's folder is gone (moved or deleted outside Writer, which no event saw): the entry
    /// is still in the keychain, so Settings lists it as Missing with Revoke, never hides it.
    pub missing: bool,
    /// The skill's files are no longer what the entry was approved with (an edit, or an entry
    /// recorded before ADR 2026-12-08 hashed the staged files too): it allows nothing and the next
    /// run asks. Revoke stays.
    pub changed: bool,
}

/// What the callers know of the allowances: the keychain's (`PluginSecrets`), or a fake.
/// Where the remembered approval a run went on is held: the chat's allowance or the keychain's
/// entry ("this project"). A yes on "Keep these changes?" is offered, and recorded, there only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum Origin {
    Chat,
    Project,
}

/// The remembered approval a run went on, and where it is held: picked once (`write::standing`,
/// or the trust entry of a skill without secrets), never read again by key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approving {
    pub run: SkillRun,
    pub origin: Origin,
}

pub trait Allowances: Send + Sync {
    /// Allows a skill, replacing its earlier entry.
    fn allow(&self, grant: &Grant) -> Result<(), String>;
    /// A yes on "Keep these changes?" for this project: sets `data_writes` on the entry at `key`
    /// only if it is still `approving` (`SkillRun::add_data_writes`); never inserts one. `false`:
    /// the entry changed or went meanwhile, nothing was written.
    fn set_data_writes(&self, key: &str, approving: &SkillRun) -> Result<bool, String>;
    /// The entries of the vault at `root`, one whose skill folder is gone included
    /// ([`Allowance::missing`]).
    fn list(&self, root: &Path) -> Result<Vec<Allowance>, String>;
    /// The files the trust of `key` covers, when they are the ones `hash` stands for (`manifests.rs`):
    /// `None` for a store that keeps none, a missing or unreadable record, or one that does not match.
    fn manifest(&self, _key: &str, _hash: &str) -> Option<crate::skills_run::Manifest> {
        None
    }
    /// Every entry, by key: one read for a caller that asks about many skills (a Settings page).
    fn runs(&self) -> Result<std::collections::BTreeMap<String, SkillRun>, String>;
    /// Forgets one entry (Settings' Revoke).
    fn revoke_allowance(&self, key: &str) -> Result<(), String>;
    /// A file or folder of the vault moved: the entries of skills under it follow.
    fn follow_move(&self, root: &Path, from: &str, to: &str) -> Result<(), String>;
    /// A file or folder of the vault was deleted: the entries of skills under it go.
    fn follow_delete(&self, root: &Path, rel: &str) -> Result<(), String>;
    /// Forgets the entries of every vault for a skill folder (a global skill is the same folder in
    /// each: switching it off drops them all).
    fn revoke_folder(&self, folder: &str) -> Result<(), String>;
    /// Has the one-time trust of the skills that were on been done (`trust::seed_once`)?
    fn trust_seeded(&self) -> bool;
    fn mark_trust_seeded(&self) -> Result<(), String>;
    /// The user's folder choices (writable beyond the table, sockets), which a skill's folders
    /// are resolved with. A store that cannot be read has none: the strictest answer.
    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        crate::pysandbox::grants::Choices::default()
    }
}

fn digest(text: &str) -> String {
    crate::plugin_store::sha256_hex(text.as_bytes())
}

/// A hash of the vault's root: the vault of an entry, with no path.
pub fn vault_id(root: &Path) -> String {
    digest(&root.to_string_lossy())[..16].to_string()
}

/// The key of a skill in a vault: a hash of the vault's root and the skill's folder.
pub fn key(vault: &Path, folder: &str) -> String {
    digest(&format!("{}\0{folder}", vault.to_string_lossy()))[..32].to_string()
}

/// Is the skill in `folder` a vault or project skill, one whose runs may change its own
/// `references/` and `assets/` where the layer allows it (`Layer::writes_skill_data`): its folder
/// is vault-relative; a global or Writer skill lives outside the vault. The one definition
/// (`write::vault_dir_of`, `trust::says_data_writes`).
pub fn opens_data(folder: &str) -> bool {
    !folder.is_empty() && !Path::new(folder).is_absolute()
}

/// The project folder a skill folder (`<project>/.agents/skills/<name>`) is in; empty for the vault's.
pub fn project_of(folder: &str) -> String {
    folder
        .split_once("/.agents/skills/")
        .map(|(p, _)| p.to_string())
        .unwrap_or_default()
}

/// The grant for a skill: what its card records when the user approves it and confirms in the native dialog.
pub fn grant(vault: &Path, folder: &str, hash: &str, secrets: &[String]) -> Grant {
    guarded_grant(vault, folder, hash, secrets, &[])
}

/// [`grant`] for a skill that also declares folders of the home folder (`folders`: the keys of the
/// real folders the card showed, `grants::keys`): what the skill's card records when it names
/// secrets, folders, or both.
pub fn guarded_grant(
    vault: &Path,
    folder: &str,
    hash: &str,
    secrets: &[String],
    folders: &[String],
) -> Grant {
    Grant {
        key: key(vault, folder),
        run: SkillRun {
            hash: hash.to_string(),
            vault: vault_id(vault),
            project: project_of(folder),
            folder: folder.to_string(),
            secrets: secrets.to_vec(),
            folders: folders.to_vec(),
            data_writes: false,
        },
        on_approval: false,
        manifest: None,
    }
}

/// The trust of a skill without secrets: the files the user was shown (`skills_run::Manifest`),
/// with their digest as the hash. `on_approval`: the card's approval records it.
pub fn trust_grant(vault: &Path, folder: &str, files: &crate::skills_run::Manifest) -> Grant {
    let mut g = grant(vault, folder, &crate::skills_run::content_hash(files), &[]);
    g.manifest = Some(files.clone());
    g.on_approval = true;
    g
}

impl Allowances for PluginSecrets {
    fn allow(&self, grant: &Grant) -> Result<(), String> {
        if grant.run.hash.is_empty() {
            return Err("EINVAL: not a skill allowance".into());
        }
        let g = grant.clone();
        self.skill_runs_edit(move |m| {
            // a yes to "Runs can change references/ and assets/" outlives the record made again over
            // the same files (a save); a record of other files is a new approval, which carries its
            // own yes (its card showed the line) and never a stale one's
            let mut run = g.run;
            run.data_writes |= m
                .get(&g.key)
                .is_some_and(|r| r.data_writes && r.hash == run.hash);
            m.insert(g.key, run);
        })
    }

    fn set_data_writes(&self, key: &str, approving: &SkillRun) -> Result<bool, String> {
        let mut hit = false;
        self.skill_runs_edit(|m| {
            if let Some(r) = m.get_mut(key) {
                hit = r.add_data_writes(approving);
            }
        })?;
        Ok(hit)
    }

    fn list(&self, root: &Path) -> Result<Vec<Allowance>, String> {
        let vault = vault_id(root);
        Ok(self
            .skill_runs()?
            .into_iter()
            .filter(|(_, r)| r.vault == vault)
            .map(|(key, r)| Allowance {
                key,
                skill: r.skill_name().to_string(),
                project: r.project,
                missing: !root.join(&r.folder).join("SKILL.md").is_file(),
                // a skill that cannot be read whole has no hash: nothing matches it
                changed: crate::skills_run::covered_files(&root.join(&r.folder))
                    .map(|c| crate::skills_run::content_hash(&crate::skills_run::manifest_of(&c)))
                    .is_none_or(|now| now != r.hash),
                folder: r.folder,
                secrets: r.secrets,
                folders: r
                    .folders
                    .iter()
                    .map(|k| crate::pysandbox::grants::Folder::from_key(k))
                    .collect(),
            })
            .collect())
    }

    fn runs(&self) -> Result<std::collections::BTreeMap<String, SkillRun>, String> {
        self.skill_runs()
    }

    fn revoke_folder(&self, folder: &str) -> Result<(), String> {
        let folder = folder.to_string();
        self.skill_runs_edit(move |m| m.retain(|_, r| r.folder != folder))
    }

    fn revoke_allowance(&self, key: &str) -> Result<(), String> {
        let key = key.to_string();
        self.skill_runs_edit(move |m| {
            m.remove(&key);
        })
    }

    fn follow_move(&self, root: &Path, from: &str, to: &str) -> Result<(), String> {
        let vault = vault_id(root);
        let root = root.to_path_buf();
        self.skill_runs_edit(move |m| {
            let moved: Vec<(String, String)> = m
                .iter()
                .filter(|(_, r)| r.vault == vault)
                .filter_map(|(k, r)| {
                    crate::vault_events::moved_key(&r.folder, from, to).map(|n| (k.clone(), n))
                })
                .collect();
            for (old, folder) in moved {
                if let Some(mut r) = m.remove(&old) {
                    r.project = project_of(&folder);
                    r.folder = folder.clone();
                    m.insert(key(&root, &folder), r);
                }
            }
        })
    }

    fn follow_delete(&self, root: &Path, rel: &str) -> Result<(), String> {
        let vault = vault_id(root);
        self.skill_runs_edit(move |m| {
            m.retain(|_, r| {
                r.vault != vault || crate::vault_events::moved_key(&r.folder, rel, rel).is_none()
            });
        })
    }

    fn trust_seeded(&self) -> bool {
        // a store that cannot be read says "done": nothing is trusted on a guess
        self.skill_trust_seeded().unwrap_or(true)
    }

    fn mark_trust_seeded(&self) -> Result<(), String> {
        self.set_skill_trust_seeded()
    }

    fn folder_choices(&self) -> crate::pysandbox::grants::Choices {
        PluginSecrets::folder_choices(self).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::trust;
    use super::*;
    use crate::pysandbox::testkit::Keychain;

    fn store() -> PluginSecrets {
        PluginSecrets::new(Box::new(Keychain::default()))
    }

    fn skill(root: &Path, folder: &str) {
        std::fs::create_dir_all(root.join(folder)).unwrap();
        std::fs::write(root.join(folder).join("SKILL.md"), "x").unwrap();
    }

    /// The yes to the data line stays with a record made again over the same files, and goes with
    /// a record of other files: a stale approval's flag never carries over.
    #[test]
    fn a_record_made_again_keeps_the_data_yes_only_for_the_same_files() {
        let s = store();
        let root = Path::new("/vault");
        let mut g = grant(root, ".agents/skills/x", "h1", &[]);
        g.run.data_writes = true;
        s.allow(&g).unwrap();
        let same = grant(root, ".agents/skills/x", "h1", &[]);
        s.allow(&same).unwrap();
        assert!(s.runs().unwrap()[&same.key].data_writes, "same files: kept");
        let other = grant(root, ".agents/skills/x", "h2", &[]);
        s.allow(&other).unwrap();
        assert!(
            !s.runs().unwrap()[&other.key].data_writes,
            "other files: gone"
        );
    }

    #[test]
    fn an_allowance_is_for_one_skill_and_one_content() {
        let s = store();
        let root = Path::new("/v");
        let g = grant(root, ".agents/skills/x", "h1", &[]);
        assert!(trust::trust_of(&s, &g.key, Some("h1")).0.is_some());
        s.allow(&g).unwrap();
        assert!(trust::trust_of(&s, &g.key, Some("h1")).0.is_none());
        // the skill was edited: it asks again
        assert!(trust::trust_of(&s, &g.key, Some("h2")).0.is_some());
        // another skill, another vault, a project's skill
        for other in [
            key(root, ".agents/skills/y"),
            key(Path::new("/w"), ".agents/skills/x"),
            key(root, "P/.agents/skills/x"),
        ] {
            assert!(trust::trust_of(&s, &other, Some("h1")).0.is_some());
        }
        // allowing the edited content replaces the old one
        s.allow(&grant(root, ".agents/skills/x", "h2", &[]))
            .unwrap();
        assert!(
            trust::trust_of(&s, &g.key, Some("h2")).0.is_none()
                && trust::trust_of(&s, &g.key, Some("h1")).0.is_some()
        );
        assert!(s.allow(&grant(root, ".agents/skills/x", "", &[])).is_err());
    }

    #[test]
    fn the_key_names_no_path_and_a_file_in_app_data_allows_nothing() {
        let k = key(Path::new("/Users/me/vault"), ".agents/skills/x");
        assert!(!k.contains("vault") && !k.contains("skills") && k.len() == 32);
        // the old store was `<app data>/skills/run-allow.json`, and the first keychain form was a
        // feature secret: neither is read
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("skills")).unwrap();
        std::fs::write(
            dir.path().join("skills/run-allow.json"),
            format!(r#"{{"version":1,"allow":[{{"key":"{k}","hash":"h"}}]}}"#),
        )
        .unwrap();
        let s = store();
        s.feature_set(&format!("features.skills.run-allow.{k}"), "h")
            .unwrap();
        assert!(trust::trust_of(&s, &k, Some("h")).0.is_some());
    }

    #[test]
    fn a_plugin_or_a_feature_secret_cannot_write_an_allowance() {
        let s = store();
        let root = Path::new("/v");
        let g = grant(root, ".agents/skills/x", "h1", &[]);
        // the plugin and feature-secret paths write values under ids, never the typed field
        s.set(&g.key, "h1").unwrap();
        s.feature_set(&format!("features.skills.{}", g.key), "h1")
            .unwrap();
        assert!(trust::trust_of(&s, &g.key, Some("h1")).0.is_some());
        assert!(s.skill_runs().unwrap().is_empty());
    }

    #[test]
    fn allowances_and_user_secrets_do_not_block_each_other() {
        let s = store();
        for i in 0..256 {
            s.user_set(&format!("SECRET_{i:03}"), "v").unwrap();
        }
        assert!(s.user_set("ONE_MORE", "v").is_err(), "the secrets' own cap");
        let root = Path::new("/v");
        for i in 0..crate::plugin_secrets::MAX_SKILL_RUNS {
            s.allow(&grant(root, &format!(".agents/skills/s{i}"), "h", &[]))
                .unwrap();
        }
        let e = s
            .allow(&grant(root, ".agents/skills/extra", "h", &[]))
            .unwrap_err();
        assert!(e.contains("at most"), "{e}");
        // full allowances do not stop a secret being replaced, nor a full secrets list an allowance
        s.user_set("SECRET_000", "w").unwrap();
        s.revoke_allowance(&key(root, ".agents/skills/s0")).unwrap();
        s.allow(&grant(root, ".agents/skills/extra", "h", &[]))
            .unwrap();
    }

    #[test]
    fn deleting_a_skill_drops_its_allowance_and_a_move_rekeys_it() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let s = store();
        let old = "Proj/.agents/skills/a";
        s.allow(&grant(&root, old, "h", &[])).unwrap();
        s.allow(&grant(&root, ".agents/skills/b", "h", &[]))
            .unwrap();
        // a project moves: its skill's allowance follows, hash kept
        s.follow_move(&root, "Proj", "Elsewhere/Proj").unwrap();
        let moved = "Elsewhere/Proj/.agents/skills/a";
        assert!(trust::trust_of(&s, &key(&root, moved), Some("h"))
            .0
            .is_none());
        assert!(trust::trust_of(&s, &key(&root, old), Some("h")).0.is_some());
        let all = s.skill_runs().unwrap();
        assert_eq!(all[&key(&root, moved)].project, "Elsewhere/Proj");
        // the vault's own skill is untouched, and deleting the folder drops the moved one
        s.follow_delete(&root, "Elsewhere").unwrap();
        assert!(trust::trust_of(&s, &key(&root, moved), Some("h"))
            .0
            .is_some());
        assert!(
            trust::trust_of(&s, &key(&root, ".agents/skills/b"), Some("h"))
                .0
                .is_none()
        );
        // another vault's entry with the same folder is never touched
        let other = Path::new("/another");
        s.allow(&grant(other, ".agents/skills/b", "h", &[]))
            .unwrap();
        s.follow_delete(&root, ".agents").unwrap();
        assert!(
            trust::trust_of(&s, &key(other, ".agents/skills/b"), Some("h"))
                .0
                .is_none()
        );
        assert!(
            trust::trust_of(&s, &key(&root, ".agents/skills/b"), Some("h"))
                .0
                .is_some()
        );
    }

    #[test]
    fn settings_lists_the_skills_of_this_vault_and_revokes_one() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        skill(&root, "Proj/.agents/skills/a");
        skill(&root, ".agents/skills/b");
        let s = store();
        s.allow(&grant(&root, "Proj/.agents/skills/a", "h", &[]))
            .unwrap();
        s.allow(&grant(&root, ".agents/skills/b", "h", &[]))
            .unwrap();
        // another vault's is not listed
        s.allow(&grant(Path::new("/another"), ".agents/skills/b", "h", &[]))
            .unwrap();
        let mut rows = s.list(&root).unwrap();
        rows.sort_by(|a, b| a.skill.cmp(&b.skill));
        assert_eq!(
            rows.iter()
                .map(|r| (r.skill.as_str(), r.project.as_str(), r.missing))
                .collect::<Vec<_>>(),
            [("a", "Proj", false), ("b", "", false)]
        );
        s.revoke_allowance(&rows[0].key).unwrap();
        assert_eq!(s.list(&root).unwrap().len(), 1);
        assert!(trust::trust_of(&s, &rows[0].key, Some("h")).0.is_some());
    }

    /// A skill folder moved or deleted outside Writer leaves its entry in the keychain: it is
    /// listed as missing (so the user can revoke it), not hidden, and revoking removes it.
    #[test]
    fn an_allowance_whose_skill_vanished_outside_writer_is_listed_as_missing_and_revocable() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        skill(&root, ".agents/skills/kept");
        let s = store();
        s.allow(&grant(&root, ".agents/skills/kept", "h", &[]))
            .unwrap();
        s.allow(&grant(&root, ".agents/skills/gone", "h", &[]))
            .unwrap();
        let mut rows = s.list(&root).unwrap();
        rows.sort_by(|a, b| a.skill.cmp(&b.skill));
        assert_eq!(
            rows.iter()
                .map(|r| (r.skill.as_str(), r.missing))
                .collect::<Vec<_>>(),
            [("gone", true), ("kept", false)]
        );
        s.revoke_allowance(&rows[0].key).unwrap();
        let left = s.list(&root).unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].skill, "kept");
    }

    #[test]
    fn turning_agent_off_for_a_declared_secret_drops_the_allowance() {
        let s = store();
        let root = Path::new("/v");
        s.user_set("JIRA_TOKEN", "sentinel-12345678").unwrap();
        let agent = &crate::pysandbox::secrets::CONSUMER;
        s.set_access("JIRA_TOKEN", agent, true).unwrap();
        let with = grant(root, ".agents/skills/jira", "h", &["JIRA_TOKEN".into()]);
        let without = grant(root, ".agents/skills/plain", "h", &[]);
        s.allow(&with).unwrap();
        s.allow(&without).unwrap();
        s.set_access("JIRA_TOKEN", agent, false).unwrap();
        assert!(trust::trust_of(&s, &with.key, Some("h")).0.is_some());
        assert!(trust::trust_of(&s, &without.key, Some("h")).0.is_none());
        // deleting the secret drops them too
        s.set_access("JIRA_TOKEN", agent, true).unwrap();
        s.allow(&with).unwrap();
        s.user_delete("JIRA_TOKEN").unwrap();
        assert!(trust::trust_of(&s, &with.key, Some("h")).0.is_some());
    }
}
