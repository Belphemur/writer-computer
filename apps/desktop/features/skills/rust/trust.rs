//! Which skill runs need a card (ADR 2026-12-02, addendum "an enabled skill without secrets runs
//! without a card"). Tauri-free.
//!
//! A skill that uses no secret runs with no card, whatever its arguments and files, while its files
//! are exactly what the user last approved. What the user approved is a **grant with no secrets**
//! in the one store of allowances (`run_allow.rs`, the keychain document): the [`Manifest`] of the
//! files the user was shown (`SKILL.md` and `scripts/`, by path and digest) and the digest of it
//! ([`skills_run::content_hash`]), never the arguments or the files a run reads. There is no second
//! store, and nothing the agent's shell can write decides trust.
//!
//! [`needs_card`] (a skill with no secret) and `write::standing` (one that names secrets or folders,
//! through [`approves`]) are the one decision, asked by `skill_run` and, through it, by a `run_python` call
//! that is a skill's script (`script.rs` hands that call to the same `run_checked`). Trust is
//! recorded:
//!
//! - **by a card's approval**, from what the card showed: a run's card lists every covered file,
//!   and its grant is minted when the card is made, from those bytes (`write::handle_run`); a write's
//!   card mints the manifest the skill will have after the write (`write::handle_write`). Nothing is
//!   hashed again from the disk after the fact;
//! - when the user saves a file of a skill in Writer ([`resave`]): only when the skill was trusted,
//!   every other file is still what was trusted and the saved file is the bytes the editor wrote;
//! - when the skill is switched on in Settings ([`switched`], which also drops it on off);
//! - once ([`seed_once`]).
//!
//! A skill that declares secrets or folders of the home folder is never trusted silently (a switch
//! or a save in Writer trusts nothing): its card names them, and only the user's approval of that
//! card, confirmed in a native dialog, remembers it (ADR 2026-12-08). What is remembered is the
//! same hash of the skill's files as above, never the run's arguments or files. It is honoured on
//! every route, the shell's included (ADR 2026-12-09, which reverses D4's "no standing approval on
//! the shell" for skills at the maintainer's choice). On every route the card also offers "Allow for
//! this chat": the same record, held in memory by the chat's session until it ends, never stored
//! (ADR 2026-12-13, which extends ADR 2026-12-09's shell-only chat allowance to the agent routes).

use super::run_allow::{self, Allowances};
use super::write::listed;
use crate::agent::skills::{DiskSkill, AGENTS_DIR};
use crate::plugin_secrets::SkillRun;
use crate::skills_run::{self, Manifest};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Why a run shows a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum CardReason {
    /// The skill uses no secret and the user never approved it.
    Unapproved,
    /// The skill uses no secret and its files are not what the user last approved.
    Changed,
    /// The skill uses these secrets: the user approves the run, which remembers the skill until its files change.
    Secrets { names: Vec<String> },
    /// The skill uses no secret but declares folders of the home folder (`metadata.writer-files`,
    /// ADR 2026-12-04): the user approves the run, which remembers the skill, like a secret.
    Folders,
    /// The skill uses no secret and no folder of the home folder but the network, and a script
    /// reads the whole vault: it can send what it reads out (ADR 2026-12-11, 6), so the user
    /// approves the run.
    Vault,
    /// An approved run changed the skill's own `references/` and `assets/` and no yes to that is
    /// remembered: "Keep these changes?", asked in that same call before the copy-back (ADR
    /// 2026-12-12 addendum, decided with the maintainer).
    KeepData,
}

impl CardReason {
    /// The skill names secrets or folders: the run is approved by the user, never trusted silently.
    pub fn guarded(&self) -> bool {
        matches!(
            self,
            CardReason::Secrets { .. } | CardReason::Folders | CardReason::Vault
        )
    }
}

/// Does what the user approves for the skill in `folder` (a run's card, a create or update card
/// whose approval trusts the skill, the Settings switch) say that its runs can change its own
/// `references/` and `assets/`? Where it is so: a vault or project skill (`run_allow::opens_data`)
/// on a layer where write-back is on (`data_writes`, `Layer::writes_skill_data`). The one condition
/// for every such line (ADR 2026-12-12 addendum, decided with the maintainer, 6).
pub fn says_data_writes(data_writes: bool, folder: &str) -> bool {
    data_writes && run_allow::opens_data(folder)
}

/// What a run's card says about itself: why it is there and what approving it can remember.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct RunCard {
    pub reason: CardReason,
    /// Approving the card can be remembered for the skill's current files (the native dialog asks):
    /// "Allow once" is its alternative. The name is the wire's, from when it was a tick.
    pub always: bool,
    /// The one place a remembered answer can go, when only one can ("Keep these changes?" offers
    /// the place of the approval the run went on); `None`: this chat and this project.
    pub only: Option<super::run_allow::Origin>,
}

impl RunCard {
    /// A remembered approval is offered for a skill that uses secrets or folders of the home
    /// folder and whose files can be hashed whole, on every route. An unapproved or changed
    /// no-secret skill has nothing to choose: approving the card is what trusts it.
    pub fn new(reason: CardReason, content: Option<&str>) -> RunCard {
        RunCard {
            always: reason.guarded() && content.is_some(),
            reason,
            only: None,
        }
    }

    /// The card offers "Allow for this chat": the same remembered approval as the project's,
    /// held by the chat instead of the keychain, on every route (ADR 2026-12-13).
    pub fn for_chat(&self) -> bool {
        self.always && self.only != Some(super::run_allow::Origin::Project)
    }

    /// The card offers "Allow for this project" (the keychain's entry, behind the native dialog).
    pub fn for_project(&self) -> bool {
        self.always && self.only != Some(super::run_allow::Origin::Chat)
    }
}

/// Does `entry` approve a run of a skill whose files hash to `hash` and that declares `secrets`
/// (and folders, `has_folders`)? An approval is of those very secrets: a plain trust entry (no
/// secrets, no folders, however it matches the hash) approves nothing that names some. The folders
/// are held to the record by `write::standing`, which is the one place that picks the record a
/// guarded run is approved by (the keychain's entry or the chat's allowance).
pub fn approves(entry: &SkillRun, hash: &str, secrets: &[String], has_folders: bool) -> bool {
    let (mut a, mut b) = (entry.secrets.clone(), secrets.to_vec());
    a.sort();
    b.sort();
    !hash.is_empty() && entry.hash == hash && a == b && (has_folders || entry.folders.is_empty())
}

/// What the store says about a run of a skill that names NO secret and no folder: the reason a
/// card is needed, or the remembered approval (`SkillRun`) the run goes on. Both facts come from
/// one read of `runs()`, so a record revoked or replaced between two reads cannot approve a run as
/// one record and go on as another (approved → `(None, Some(record))`; else
/// `(Some(reason), None)`). `content` is [`skills_run::content_hash`] of the skill (`None`: the
/// folder cannot be read whole, so nothing is trusted). The arguments and the files a run reads
/// are never part of it, and neither is the route.
pub fn trust_of(
    allow: &dyn Allowances,
    key: &str,
    content: Option<&str>,
) -> (Option<CardReason>, Option<SkillRun>) {
    let read = allow.runs();
    let had_record = read.as_ref().is_ok_and(|r| r.contains_key(key));
    let record = read.ok().and_then(|mut r| r.remove(key));
    let approved = content
        .filter(|h| !h.is_empty())
        .is_some_and(|h| record.as_ref().is_some_and(|r| r.hash == h));
    if approved {
        (None, record)
    } else {
        let reason = if had_record {
            CardReason::Changed
        } else {
            CardReason::Unapproved
        };
        (Some(reason), None)
    }
}

/// Does a run of a skill that names NO secret and no folder need the user's card, and why. A
/// guarded skill is decided by `write::standing` (it is never trusted silently). See [`trust_of`]
/// for `content`.
#[allow(dead_code)] // the verdict-only view; a run uses trust_of for the card and the approval
pub fn needs_card(allow: &dyn Allowances, key: &str, content: Option<&str>) -> Option<CardReason> {
    trust_of(allow, key, content).0
}

/// A skill row's trust in Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum Trust {
    Trusted,
    /// Its files differ from what the user approved: the next run asks.
    Changed,
    /// The user never approved it: the next run asks.
    Unapproved,
}

/// The one rule of the whole-vault row (ADR 2026-12-11, 6), read by the run (`write::handle_run`)
/// and by the Settings label alike: on a vault with a layer, a run with a way out (secrets or the
/// network) reads the whole vault, so only the user's approval covers it, never a trust of its files.
pub fn reads_vault_out(layered: bool, has_secrets: bool, online: bool) -> bool {
    layered && (has_secrets || online)
}

/// The trust of a skill that can run a script and uses no secret, `None` for any other row (a run
/// that [`reads_vault_out`] is one: it is approved by the user, so no file trust is shown). `runs`
/// is one read of the store for the whole page; `layered` is the engine's decision for the vault.
pub fn status(
    runs: &BTreeMap<String, SkillRun>,
    root: &Path,
    skill: &DiskSkill,
    layered: bool,
) -> Option<Trust> {
    if !skill.handed() || skill.guarded() {
        return None;
    }
    let target = skill.target.as_deref()?;
    if !target.join("scripts").is_dir() {
        return None;
    }
    let covered = skills_run::covered_files(target);
    let online = covered
        .as_ref()
        .and_then(|c| c.first())
        .filter(|(rel, _)| rel == "SKILL.md")
        .and_then(|(_, bytes)| std::str::from_utf8(bytes).ok())
        .is_some_and(|md| skills_run::skill_declares_online(&skill.name, md));
    if reads_vault_out(layered, false, online) {
        return None;
    }
    let now = covered
        .as_ref()
        .map(|c| skills_run::content_hash(&skills_run::manifest_of(c)));
    Some(match runs.get(&run_allow::key(root, &skill.dir)) {
        None => Trust::Unapproved,
        Some(e) if now.as_deref() == Some(e.hash.as_str()) => Trust::Trusted,
        Some(_) => Trust::Changed,
    })
}

/// Trusts the skill as it is on disk now: the switch in Settings and the one-time seed, where the
/// user approves what they see. Nothing for a skill that is off, invalid, uses secrets or cannot be
/// read whole.
fn record(allow: &dyn Allowances, root: &Path, skill: &DiskSkill) -> Result<(), String> {
    if !skill.handed() || skill.guarded() {
        return Ok(());
    }
    let Some(files) = skill.target.as_deref().and_then(skills_run::covered_files) else {
        return Ok(());
    };
    allow.allow(&run_allow::trust_grant(
        root,
        &skill.dir,
        &skills_run::manifest_of(&files),
    ))
}

/// [`record`] for the skills of `skills` in `folders` (`None`: every one), the one place the
/// switch and the seed trust a skill. A failure is a warning without a path; the skill then asks.
pub fn record_folders(
    allow: &dyn Allowances,
    root: &Path,
    skills: &[DiskSkill],
    folders: Option<&[String]>,
) {
    for skill in skills
        .iter()
        .filter(|s| folders.is_none_or(|f| f.contains(&s.dir)))
    {
        if let Err(e) = record(allow, root, skill) {
            log::warn!("skills: a skill could not be trusted: {e}");
        }
    }
}

/// A skill was switched, in Settings: on, the user approves what they see; off, its trust goes,
/// an "Always allow" of a skill with secrets with it. A global skill is the same folder in every
/// vault, so its entries go from all of them; a skill of the vault goes from this one.
pub fn switched(
    allow: &dyn Allowances,
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
    dir: &str,
    global: bool,
    on: bool,
) {
    if on {
        if let Ok(all) = listed(root, data_dir, home) {
            record_folders(allow, root, &all, Some(&[dir.to_string()]));
        }
        return;
    }
    let dropped = if global {
        allow.revoke_folder(dir)
    } else {
        allow.revoke_allowance(&run_allow::key(root, dir))
    };
    if dropped.is_err() {
        log::warn!("skills: a skill's trust could not be dropped");
    }
}

/// The one-time trust of the skills that are on: when the keychain document existed before no-secret
/// trust shipped without its marker (a missing document is a fresh install and carries the marker,
/// `PluginSecrets`), the skills of the first vault opened afterwards are trusted and the marker is
/// set. A vault opened later is not seeded: its skills ask.
pub fn seed_once(allow: &dyn Allowances, root: &Path, skills: &[DiskSkill]) {
    if allow.trust_seeded() {
        return;
    }
    record_folders(allow, root, skills, None);
    if allow.mark_trust_seeded().is_err() {
        log::warn!("skills: the one-time trust could not be marked done");
    }
}

/// A file Writer's own save wrote in a skill folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    /// The skill's folder, vault-relative.
    pub folder: String,
    /// The file under the folder.
    pub rel: String,
    /// What the editor recorded of the save (`watcher::own_write`), if it did: the digest of the
    /// bytes it wrote and the digest of the file it replaced (`None`: there was none).
    pub write: Option<OwnWrite>,
}

pub use crate::watcher::OwnWrite;

/// The folder (vault-relative) of the Writer-stored skill that the vault-relative file `rel` is in,
/// and the file's path under it; `None` for any other path.
pub fn skill_folder_of(rel: &str) -> Option<(String, String)> {
    let (head, rest) = match rel.strip_prefix(&format!("{AGENTS_DIR}/")) {
        Some(rest) => ("", rest),
        None => {
            let marker = format!("/{AGENTS_DIR}/");
            let at = rel.find(&marker)?;
            (&rel[..=at], &rel[at + marker.len()..])
        }
    };
    let (name, tail) = rest.split_once('/')?;
    (!name.is_empty() && !tail.is_empty())
        .then(|| (format!("{head}{AGENTS_DIR}/{name}"), tail.to_string()))
}

/// The skill files that Writer's own saves wrote: `own` is the part of a watcher batch that Writer
/// wrote itself a moment ago (`watcher::observe_paths`), `digest_of` what the editor recorded of
/// each (`watcher::own_write`).
pub fn own_saves(
    root: &Path,
    own: &[PathBuf],
    written: impl Fn(&Path) -> Option<OwnWrite>,
) -> Vec<Save> {
    own.iter()
        .filter_map(|p| {
            let (folder, rel) = skill_folder_of(&crate::vault_events::rel_of(root, p)?)?;
            Some(Save {
                folder,
                rel,
                write: written(p),
            })
        })
        .collect()
}

/// What the user's saves in one skill folder trust. Only a skill that was trusted can be re-trusted
/// by a save, and only when what Writer wrote is all that changed: every covered file Writer did not
/// write is still what was trusted, and each it wrote is on disk as the editor wrote it, so an
/// outside change (the agent's tools, the shell, another program, a plugin's edit) before, between
/// or racing the save leaves the skill as it was. A skill that was never trusted becomes trusted by
/// a card or the switch only.
fn resave(
    allow: &dyn Allowances,
    root: &Path,
    skill: &DiskSkill,
    saves: &[&Save],
) -> Result<(), String> {
    if !skill.handed() || skill.guarded() {
        return Ok(());
    }
    // the manifest narrows: it is the one the keychain's hash stands for, or none
    let entry = allow.runs()?.remove(&run_allow::key(root, &skill.dir));
    let trusted = entry
        .and_then(|e| allow.manifest(&run_allow::key(root, &skill.dir), &e.hash))
        .unwrap_or_default();
    let Some(files) = skill.target.as_deref().and_then(skills_run::covered_files) else {
        return Ok(());
    };
    let disk = skills_run::manifest_of(&files);
    let wrote: Vec<&Save> = saves
        .iter()
        .copied()
        .filter(|s| skills_run::is_covered(&s.rel))
        .collect();
    if trusted.is_empty() || wrote.is_empty() {
        return Ok(());
    }
    // each file Writer wrote is on disk as the editor wrote it, and replaced the file that was
    // trusted (or none, for a file the trusted skill did not have): an outside change before the
    // save, or racing it, is not Writer's
    if wrote.iter().any(|s| match &s.write {
        None => true,
        Some(w) => disk.get(&s.rel) != Some(&w.written) || w.before.as_ref() != trusted.get(&s.rel),
    }) {
        return Ok(());
    }
    let others = |m: &Manifest| -> Manifest {
        m.iter()
            .filter(|(k, _)| !wrote.iter().any(|s| &s.rel == *k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };
    if others(&disk) != others(&trusted) {
        return Ok(());
    }
    allow.allow(&run_allow::trust_grant(root, &skill.dir, &disk))
}

/// What the trust thread does.
pub enum Job {
    /// Writer saved these skill files.
    Resave { root: PathBuf, saves: Vec<Save> },
    /// A vault opened: the one-time trust of what is on, if it has not been done.
    Seed { root: PathBuf },
}

/// One job, on the trust thread (a plain function so it is tested without one).
pub fn run_job(allow: &dyn Allowances, data_dir: Option<&Path>, home: Option<&Path>, job: &Job) {
    let (root, saves) = match job {
        Job::Resave { root, saves } => (root, Some(saves)),
        Job::Seed { root } => (root, None),
    };
    let Ok(skills) = listed(root, data_dir, home) else {
        return;
    };
    let Some(saves) = saves else {
        return seed_once(allow, root, &skills);
    };
    for skill in &skills {
        let mine: Vec<&Save> = saves.iter().filter(|s| s.folder == skill.dir).collect();
        if mine.is_empty() {
            continue;
        }
        if let Err(e) = resave(allow, root, skill, &mine) {
            log::warn!("skills: a save could not be trusted: {e}");
        }
    }
}

/// The queue to the trust thread, managed state of the app: the watcher's observer must only hand
/// off, and the keychain and the folders are read on the thread.
#[derive(Default)]
pub struct Jobs(std::sync::Mutex<Option<std::sync::mpsc::Sender<Job>>>);

impl Jobs {
    pub fn start(&self, tx: std::sync::mpsc::Sender<Job>) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = Some(tx);
    }

    pub fn send(&self, job: Job) {
        if let Some(tx) = self.0.lock().unwrap_or_else(|p| p.into_inner()).as_ref() {
            let _ = tx.send(job);
        }
    }

    /// The feature stopped: the queue reaches no thread (the sender goes, like the claude
    /// folder queue's), instead of sitting in app state until exit feeding a dead channel.
    pub fn stop(&self) {
        *self.0.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

/// The body of the trust thread: runs each job until every sender is dropped or `cancelled`.
pub fn work(rx: std::sync::mpsc::Receiver<Job>, cancelled: impl Fn() -> bool, run: impl Fn(Job)) {
    use std::sync::mpsc::RecvTimeoutError;
    while !cancelled() {
        match rx.recv_timeout(std::time::Duration::from_millis(500)) {
            Ok(job) => run(job),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::manifests::WithManifests;
    use super::*;
    use crate::plugin_secrets::{MemoryBackend, PluginSecrets, SecretBackend};
    use crate::plugin_store::digest32;
    use crate::pysandbox::testkit::Keychain;
    use std::fs;

    type Store = WithManifests<PluginSecrets>;

    /// The allowances, with the manifests kept in a folder that lives for the process.
    fn store() -> Store {
        WithManifests::new(
            PluginSecrets::new(Box::new(Keychain::default())),
            Some(tempfile::tempdir().unwrap().keep()),
        )
    }

    fn names(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    const SKILL_MD: &str =
        "---\nname: tool\ndescription: Does a thing. Use when asked.\n---\n\nbody\n";

    /// A vault with the skill `tool` (a script and a second one), and its folder's name.
    fn vault() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let d = root.join(".agents/skills/tool/scripts");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("../SKILL.md"), SKILL_MD).unwrap();
        fs::write(d.join("run.py"), "print(1)\n").unwrap();
        fs::write(d.join("b.py"), "print(2)\n").unwrap();
        (t, root)
    }

    const DIR: &str = ".agents/skills/tool";

    fn skills(root: &Path) -> Vec<DiskSkill> {
        listed(root, None, None).unwrap()
    }

    fn status_of(s: &dyn Allowances, root: &Path) -> Option<Trust> {
        let runs = s.runs().unwrap();
        status(&runs, root, &skills(root)[0], false)
    }

    /// The Settings label and the run read one rule: on a vault with a layer an online skill (or one
    /// with secrets) reads the whole vault, so no file trust is shown for it; offline, or with no
    /// layer, the label is as it was.
    #[test]
    fn the_row_shows_no_file_trust_where_a_run_of_it_would_ask() {
        assert!(reads_vault_out(true, false, true));
        assert!(reads_vault_out(true, true, false));
        assert!(!reads_vault_out(true, false, false));
        assert!(!reads_vault_out(false, true, true));
        let (_t, root) = vault();
        let store = store();
        trust_now(&store, &root);
        let runs = store.runs().unwrap();
        let one = || skills(&root).remove(0);
        assert_eq!(status(&runs, &root, &one(), true), Some(Trust::Trusted));
        let md = root.join(DIR).join("SKILL.md");
        fs::write(
            &md,
            SKILL_MD.replace(
                "---\n\nbody",
                "metadata:\n  writer-network: \"online\"\n---\n\nbody",
            ),
        )
        .unwrap();
        assert_eq!(status(&runs, &root, &one(), true), None);
        assert_eq!(status(&runs, &root, &one(), false), Some(Trust::Changed));
    }

    fn trust_now(s: &dyn Allowances, root: &Path) {
        record_folders(s, root, &skills(root), None);
    }

    /// Writer's save of `rel`, which replaced `before` (`None`: there was no such file).
    fn save_over(rel: &str, before: Option<&str>, written: &str) -> Save {
        Save {
            folder: DIR.into(),
            rel: rel.into(),
            write: Some(OwnWrite {
                written: digest32(written.as_bytes()),
                before: before.map(|b| digest32(b.as_bytes())),
            }),
        }
    }

    fn job(s: &dyn Allowances, root: &Path, saves: Vec<Save>) {
        run_job(
            s,
            None,
            None,
            &Job::Resave {
                root: root.to_path_buf(),
                saves,
            },
        );
    }

    #[test]
    fn a_skill_without_secrets_asks_unapproved_then_changed_and_never_after_its_approval() {
        let s = store();
        let root = Path::new("/v");
        let key = run_allow::key(root, DIR);
        assert_eq!(
            needs_card(&s, &key, Some("c1")),
            Some(CardReason::Unapproved)
        );
        let m: Manifest = [("SKILL.md".to_string(), "d".to_string())].into();
        let g = run_allow::trust_grant(root, DIR, &m);
        s.allow(&g).unwrap();
        let ok = skills_run::content_hash(&m);
        assert_eq!(needs_card(&s, &key, Some(&ok)), None);
        // one lookup gives the approval itself as well as the no-card verdict
        let (card, record) = trust_of(&s, &key, Some(&ok));
        assert_eq!(card, None);
        assert_eq!(record.map(|r| r.hash), Some(ok.clone()));
        assert_eq!(
            trust_of(&s, &key, Some("c2")),
            (Some(CardReason::Changed), None)
        );
        assert_eq!(trust_of(&s, &key, None), (Some(CardReason::Changed), None));
        // edited, or a folder that cannot be read whole
        for now in [Some("c2"), None] {
            assert_eq!(needs_card(&s, &key, now), Some(CardReason::Changed));
        }
        // an entry of another hash (an earlier Writer's whole-run allowance) is not a trust of the files: one card, then trusted
        let t = store();
        t.allow(&run_allow::grant(root, DIR, "r1", &[])).unwrap();
        assert_eq!(needs_card(&t, &key, Some("c1")), Some(CardReason::Changed));
    }

    #[test]
    fn a_record_approves_a_skill_with_secrets_only_for_its_hash_secrets_and_folders() {
        let root = Path::new("/v");
        let secrets = names(&["A", "B"]);
        let rec = run_allow::grant(root, DIR, "c1", &secrets).run;
        // the same files and the same secrets, in any order
        assert!(approves(&rec, "c1", &names(&["B", "A"]), false));
        // the files changed, none can be read whole, other or fewer secrets
        assert!(!approves(&rec, "c2", &secrets, false));
        assert!(!approves(&rec, "", &secrets, false));
        assert!(!approves(&rec, "c1", &names(&["A"]), false));
        assert!(!approves(&rec, "c1", &names(&["A", "B", "C"]), false));
        // a plain trust entry (no secrets) approves nothing that names some, whatever its hash
        let plain = run_allow::grant(root, DIR, "c1", &[]).run;
        assert!(!approves(&plain, "c1", &secrets, false));
        // an entry with folders approves only a skill that declares folders
        let mut with_folders = rec.clone();
        with_folders.folders = names(&["~/.aws"]);
        assert!(approves(&with_folders, "c1", &secrets, true));
        assert!(!approves(&with_folders, "c1", &secrets, false));
    }

    #[test]
    fn approving_is_offered_as_remembered_and_for_the_chat_on_every_route() {
        let secrets = CardReason::Secrets {
            names: names(&["A"]),
        };
        assert!(RunCard::new(secrets.clone(), Some("h")).always);
        assert!(RunCard::new(CardReason::Folders, Some("h")).always);
        assert!(!RunCard::new(secrets.clone(), None).always);
        for r in [CardReason::Changed, CardReason::Unapproved] {
            let card = RunCard::new(r, Some("h"));
            assert!(!card.always && !card.for_chat());
        }
        assert!(RunCard::new(secrets.clone(), Some("h")).for_chat());
        assert!(!RunCard::new(secrets, None).for_chat());
    }

    #[test]
    fn a_save_is_found_in_the_skill_folder_it_is_in() {
        let f = |p: &str| skill_folder_of(p).map(|(a, b)| format!("{a}|{b}"));
        assert_eq!(
            f(".agents/skills/x/scripts/run.py").as_deref(),
            Some(".agents/skills/x|scripts/run.py")
        );
        assert_eq!(
            f("P/Q/.agents/skills/x/SKILL.md").as_deref(),
            Some("P/Q/.agents/skills/x|SKILL.md")
        );
        for none in [
            ".agents/skills/x",
            ".agents/skills/x/",
            ".agents/skills",
            "notes/a.md",
            ".claude/skills/x/SKILL.md",
            "P/.agents/other/x/SKILL.md",
        ] {
            assert_eq!(f(none), None, "{none}");
        }
    }

    #[test]
    fn only_the_apps_own_saves_name_a_skill_file_with_the_digest_the_editor_recorded() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let own = [
            root.join(".agents/skills/a/SKILL.md"),
            root.join(".agents/skills/a/scripts/run.py"),
            root.join("notes/n.md"),
            PathBuf::from("/elsewhere/.agents/skills/z/SKILL.md"),
        ];
        let w = OwnWrite {
            written: "d1".into(),
            before: None,
        };
        let saves = own_saves(&root, &own, |p| p.ends_with("SKILL.md").then(|| w.clone()));
        assert_eq!(
            saves,
            [
                Save {
                    folder: ".agents/skills/a".into(),
                    rel: "SKILL.md".into(),
                    write: Some(w)
                },
                Save {
                    folder: ".agents/skills/a".into(),
                    rel: "scripts/run.py".into(),
                    write: None
                },
            ]
        );
        assert!(own_saves(&root, &[], |_| None).is_empty());
    }

    #[test]
    fn the_switch_trusts_what_is_shown_and_off_drops_it() {
        let (_t, root) = vault();
        let s = store();
        assert_eq!(status_of(&s, &root), Some(Trust::Unapproved));
        switched(&s, &root, None, None, DIR, false, true);
        assert_eq!(status_of(&s, &root), Some(Trust::Trusted));
        fs::write(root.join(DIR).join("scripts/run.py"), "print(9)\n").unwrap();
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        switched(&s, &root, None, None, DIR, false, false);
        assert_eq!(status_of(&s, &root), Some(Trust::Unapproved));
        // on again records what is on disk now
        switched(&s, &root, None, None, DIR, false, true);
        assert_eq!(status_of(&s, &root), Some(Trust::Trusted));
        // a vault skill goes from this vault only; a global skill's folder goes from every vault
        let other = Path::new("/another");
        s.allow(&run_allow::grant(other, DIR, "h", &[])).unwrap();
        switched(&s, &root, None, None, DIR, false, false);
        assert!(s.allowed(&run_allow::key(other, DIR), "h"));
        s.allow(&run_allow::grant(&root, "/h/.agents/skills/g", "h", &[]))
            .unwrap();
        s.allow(&run_allow::grant(other, "/h/.agents/skills/g", "h", &[]))
            .unwrap();
        switched(&s, &root, None, None, "/h/.agents/skills/g", true, false);
        assert!(!s.allowed(&run_allow::key(&root, "/h/.agents/skills/g"), "h"));
        assert!(!s.allowed(&run_allow::key(other, "/h/.agents/skills/g"), "h"));
        assert!(s.allowed(&run_allow::key(other, DIR), "h"));
    }

    #[test]
    fn a_skill_with_secrets_is_never_trusted_by_the_switch() {
        let (_t, root) = vault();
        fs::write(
            root.join(DIR).join("SKILL.md"),
            "---\nname: tool\ndescription: Does a thing. Use when asked.\nmetadata:\n  writer-secrets: API_KEY\n---\n",
        )
        .unwrap();
        let s = store();
        switched(&s, &root, None, None, DIR, false, true);
        assert!(s.runs().unwrap().is_empty());
        assert_eq!(status_of(&s, &root), None);
    }

    #[test]
    fn a_save_re_trusts_only_what_writer_wrote_and_only_a_trusted_skill() {
        let (_t, root) = vault();
        let md = root.join(DIR).join("SKILL.md");
        let run = root.join(DIR).join("scripts/run.py");
        let s = store();
        // never trusted: a save trusts nothing (a card or the switch does)
        let edited = format!("{SKILL_MD}more\n");
        fs::write(&md, &edited).unwrap();
        job(
            &s,
            &root,
            vec![save_over("SKILL.md", Some(SKILL_MD), &edited)],
        );
        assert_eq!(status_of(&s, &root), Some(Trust::Unapproved));
        // trusted, then the user saves SKILL.md in Writer: still trusted
        trust_now(&s, &root);
        let edited2 = format!("{edited}and more\n");
        fs::write(&md, &edited2).unwrap();
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        job(
            &s,
            &root,
            vec![save_over("SKILL.md", Some(&edited), &edited2)],
        );
        assert_eq!(status_of(&s, &root), Some(Trust::Trusted));
        // an outside change to run.py, then an own-save of SKILL.md: still changed
        fs::write(&run, "print('outside')\n").unwrap();
        let edited3 = format!("{edited2}x\n");
        fs::write(&md, &edited3).unwrap();
        job(
            &s,
            &root,
            vec![save_over("SKILL.md", Some(&edited2), &edited3)],
        );
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
    }

    #[test]
    fn an_outside_write_racing_a_save_or_a_save_nobody_recorded_trusts_nothing() {
        let (_t, root) = vault();
        let md = root.join(DIR).join("SKILL.md");
        let s = store();
        trust_now(&s, &root);
        // Writer wrote one text, an outside program replaced it inside the window
        fs::write(&md, format!("{SKILL_MD}by writer\n")).unwrap();
        let wrote = save_over(
            "SKILL.md",
            Some(SKILL_MD),
            &format!("{SKILL_MD}by writer\n"),
        );
        fs::write(&md, format!("{SKILL_MD}by an outsider\n")).unwrap();
        job(&s, &root, vec![wrote]);
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        // a write with no digest (a plugin's vault edit, any unattributed change)
        let mut unrecorded = save_over(
            "SKILL.md",
            Some(SKILL_MD),
            &format!("{SKILL_MD}by an outsider\n"),
        );
        unrecorded.write = None;
        job(&s, &root, vec![unrecorded]);
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
    }

    #[test]
    fn an_own_write_of_a_file_that_is_no_script_next_to_an_untrusted_script_trusts_nothing() {
        let (_t, root) = vault();
        let s = store();
        trust_now(&s, &root);
        // the agent edits the script; Writer then saves a drawing in the skill folder
        fs::write(root.join(DIR).join("scripts/run.py"), "print('agent')\n").unwrap();
        fs::create_dir_all(root.join(DIR).join("references")).unwrap();
        fs::write(root.join(DIR).join("references/d.excalidraw.md"), "drawing").unwrap();
        job(
            &s,
            &root,
            vec![save_over("references/d.excalidraw.md", None, "drawing")],
        );
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        // and in a folder never trusted
        let (_t2, root2) = vault();
        let s2 = store();
        fs::create_dir_all(root2.join(DIR).join("references")).unwrap();
        job(&s2, &root2, vec![save_over("references/d.md", None, "x")]);
        assert_eq!(status_of(&s2, &root2), Some(Trust::Unapproved));
    }

    /// The save has to replace the file that was trusted: an outside write to the file Writer then
    /// saves is no Writer change, even when the bytes the editor wrote are what is on disk.
    #[test]
    fn a_save_over_an_outside_write_of_the_same_file_trusts_nothing() {
        let (_t, root) = vault();
        let run = root.join(DIR).join("scripts/run.py");
        let s = store();
        trust_now(&s, &root);
        fs::write(&run, "print('outside')\n").unwrap();
        // the editor, open on its own copy, saves run.py: it replaced the outsider's bytes
        fs::write(&run, "print('mine')\n").unwrap();
        job(
            &s,
            &root,
            vec![save_over(
                "scripts/run.py",
                Some("print('outside')\n"),
                "print('mine')\n",
            )],
        );
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        // the same save over the trusted bytes is the user's own edit
        let (_t2, root2) = vault();
        let s2 = store();
        trust_now(&s2, &root2);
        fs::write(root2.join(DIR).join("scripts/run.py"), "print('mine')\n").unwrap();
        job(
            &s2,
            &root2,
            vec![save_over(
                "scripts/run.py",
                Some("print(1)\n"),
                "print('mine')\n",
            )],
        );
        assert_eq!(status_of(&s2, &root2), Some(Trust::Trusted));
        // a new script the user creates in Writer: it replaced nothing, and the trusted skill had none
        fs::write(root2.join(DIR).join("scripts/new.py"), "x\n").unwrap();
        job(&s2, &root2, vec![save_over("scripts/new.py", None, "x\n")]);
        assert_eq!(status_of(&s2, &root2), Some(Trust::Trusted));
    }

    /// A manifest file the shell wrote cannot widen what a save re-trusts.
    #[test]
    fn a_forged_manifest_file_never_lets_a_save_trust_more() {
        let (_t, root) = vault();
        let data = tempfile::tempdir().unwrap();
        let s = WithManifests::new(
            PluginSecrets::new(Box::new(Keychain::default())),
            Some(data.path().to_path_buf()),
        );
        trust_now(&s, &root);
        let dir = root.join(DIR);
        fs::write(dir.join("scripts/run.py"), "print('agent')\n").unwrap();
        // forge the trusted manifest so that it names the agent's script, whatever the hash
        let key = run_allow::key(&root, DIR);
        let forged = skills_run::manifest_of(&skills_run::covered_files(&dir).unwrap());
        let doc = serde_json::json!({"version":1,"entries":{key.clone():{
            "hash": s.runs().unwrap()[&key].hash, "files": forged}}});
        let path = data.path().join("skills/trust-manifests.json");
        fs::write(&path, doc.to_string()).unwrap();
        let md = format!("{SKILL_MD}edit\n");
        fs::write(dir.join("SKILL.md"), &md).unwrap();
        job(&s, &root, vec![save_over("SKILL.md", Some(SKILL_MD), &md)]);
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
        // a deleted manifest: no re-trust either, and the skill is still not trusted
        fs::remove_file(&path).unwrap();
        job(&s, &root, vec![save_over("SKILL.md", Some(SKILL_MD), &md)]);
        assert_eq!(status_of(&s, &root), Some(Trust::Changed));
    }

    #[test]
    fn the_one_time_trust_needs_a_document_that_had_no_marker() {
        let (_t, root) = vault();
        // a fresh install has no document: the marker is set, nothing is trusted
        let fresh = store();
        assert!(fresh.trust_seeded());
        seed_once(&fresh, &root, &skills(&root));
        assert_eq!(status_of(&fresh, &root), Some(Trust::Unapproved));
        // a document written before this shipped has none: the skills that are on are trusted, once
        let backend = MemoryBackend::default();
        backend
            .set("secrets:v2", r#"{"version":2,"secrets":{}}"#)
            .unwrap();
        let old = PluginSecrets::new(Box::new(backend));
        assert!(!old.trust_seeded());
        seed_once(&old, &root, &skills(&root));
        assert_eq!(status_of(&old, &root), Some(Trust::Trusted));
        assert!(old.trust_seeded());
        // a skill that arrives later is not covered
        let d = root.join(".agents/skills/later");
        fs::create_dir_all(d.join("scripts")).unwrap();
        fs::write(
            d.join("SKILL.md"),
            "---\nname: later\ndescription: Does a thing. Use when asked.\n---\n",
        )
        .unwrap();
        seed_once(&old, &root, &skills(&root));
        let later = skills(&root)
            .into_iter()
            .find(|s| s.name == "later")
            .unwrap();
        assert_eq!(
            status(&old.runs().unwrap(), &root, &later, false),
            Some(Trust::Unapproved)
        );
    }
}
