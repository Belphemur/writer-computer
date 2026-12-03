//! The logic behind the skills feature's Tauri commands, Tauri-free so it is tested without an
//! app: the inventory Settings shows, the live check of the New skill form, and Create with its
//! secrets. The glue (window, vault root, `blocking`) is `commands.rs`.

use super::run_allow::Allowances;
use super::secrets::AgentSecrets;
use crate::agent::skills::{self, BundleSource, DiskSkill};
use crate::managed_skills::Bundle;
use crate::secret_confirm::Confirm;
use crate::skills_spec::{self, Finding};
use crate::skills_state;
use crate::skills_store::{self, Draft, Place, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// One row of Settings > Skills: the skill and, for one of Writer's, the feature that owns it.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SkillRow {
    pub skill: DiskSkill,
    /// The name of the feature a bundled skill follows (`Python sandbox`); `None` for the core's.
    pub owner: Option<String>,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub rows: Vec<SkillRow>,
    /// The vault-relative folders of the projects, for the form's "Where" and the groups.
    pub projects: Vec<String>,
}

/// Everything Settings lists. `owners` maps a bundled skill's name to its feature's name.
pub fn inventory(
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
    bundle: Option<&Bundle>,
    owners: &dyn Fn(&str) -> Option<String>,
) -> Result<Inventory, String> {
    let projects: Vec<String> = crate::agent::project::list(root, false)
        .map(|v| v.into_iter().map(|p| p.info.path).collect())
        .unwrap_or_default();
    let switches = skills_state::read_switches(root, data_dir);
    let source = bundle.map(|b| BundleSource {
        path: b.path(),
        names: None,
    });
    // Settings shows one row per skill: a `.agents` skill takes its `.claude` twin's place
    let found = skills::pair_claude(
        skills::inventory(root, &projects, home, source.as_ref(), &switches)
            .map_err(|e| e.to_string())?,
    );
    let rows = found
        .into_iter()
        .map(|skill| SkillRow {
            owner: (skill.scope == "writer")
                .then(|| owners(&skill.name))
                .flatten(),
            skill,
        })
        .collect();
    Ok(Inventory { rows, projects })
}

/// What the live check of the form is given: the form without any value. A secret is a name
/// here, so what the page sends on every keystroke can never carry one (`skills_check`).
#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct CheckDraft {
    pub name: String,
    pub description: String,
    /// `""` or `vault`: the vault; else a project folder.
    pub place: String,
    pub instructions: String,
    pub scripts: bool,
    pub references: bool,
    pub assets: bool,
    pub secrets: Vec<String>,
}

/// What the New skill form holds: the check's fields, and a secret's typed value beside its name.
#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct FormDraft {
    pub name: String,
    pub description: String,
    pub place: String,
    pub instructions: String,
    pub scripts: bool,
    pub references: bool,
    pub assets: bool,
    pub secrets: Vec<SecretInput>,
}

/// A secret the script needs: its name, and the value typed when it is not stored yet. The value
/// goes to [`AgentSecrets::store`] and nowhere else.
#[derive(Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SecretInput {
    pub name: String,
    pub value: Option<String>,
}

// a value never reaches a log line by accident
impl std::fmt::Debug for SecretInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecretInput")
            .field("name", &self.name)
            .field("value", &self.value.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

impl FormDraft {
    /// The same form without its values.
    pub fn without_values(&self) -> CheckDraft {
        CheckDraft {
            name: self.name.clone(),
            description: self.description.clone(),
            place: self.place.clone(),
            instructions: self.instructions.clone(),
            scripts: self.scripts,
            references: self.references,
            assets: self.assets,
            secrets: self.secrets.iter().map(|s| s.name.clone()).collect(),
        }
    }
}

impl CheckDraft {
    fn draft(&self) -> Draft {
        let mut files = BTreeMap::new();
        if self.scripts {
            files.insert(
                "scripts/run.py".into(),
                skills_store::starter_script(&self.name),
            );
        }
        if self.references {
            files.insert("references/README.md".into(), "# References\n".into());
        }
        if self.assets {
            files.insert(
                "assets/README.md".into(),
                "Templates and files the skill uses.\n".into(),
            );
        }
        let mut secrets: Vec<String> = Vec::new();
        for name in &self.secrets {
            if !secrets.contains(name) {
                secrets.push(name.clone());
            }
        }
        Draft {
            place: Place::parse(&self.place),
            name: self.name.clone(),
            description: self.description.clone(),
            body: self.instructions.clone(),
            files,
            secrets,
            agent_made: false,
        }
    }
}

/// The length limits the form shows, from the validator: the form counts characters against
/// these, so no number is written in TypeScript.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Limits {
    pub name: usize,
    pub description: usize,
}

/// What the live check answers.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Checked {
    pub findings: Vec<Finding>,
    pub limits: Limits,
}

/// The findings of a form as it stands, for the live check: the validator's, plus a place or file
/// problem as one error. Writes nothing, and holds no value.
pub fn check(root: &Path, form: &CheckDraft) -> Checked {
    let findings = match skills_store::plan_create(root, &form.draft()) {
        Ok(plan) => plan.hints,
        Err(StoreError::Findings(f)) => f,
        Err(e) => vec![Finding {
            severity: skills_spec::Severity::Error,
            code: "place",
            field: Some("place"),
            message: e.to_string(),
        }],
    };
    Checked {
        findings,
        limits: Limits {
            name: skills_spec::MAX_NAME_CHARS,
            description: skills_spec::MAX_DESCRIPTION_CHARS,
        },
    }
}

/// What Create did.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Created {
    /// Vault-relative path of the new `SKILL.md`, which the form opens.
    pub path: String,
    pub dir: String,
}

/// Create: validates, stores the typed secret values, then writes the files. A finding or a
/// failed store writes no skill. The skill is on (a new skill has no switch entry).
pub fn create(
    root: &Path,
    secrets: &dyn AgentSecrets,
    form: &FormDraft,
) -> Result<Created, String> {
    let plan = skills_store::plan_create(root, &form.without_values().draft())
        .map_err(|e| e.to_string())?;
    for s in &form.secrets {
        if let Some(value) = s.value.as_deref().filter(|v| !v.is_empty()) {
            if !skills_spec::is_secret_name(&s.name) {
                return Err(format!("{} is not a secret name", s.name));
            }
            secrets.store(&s.name, value)?;
        }
    }
    let done = skills_store::apply(&plan).map_err(|e| e.to_string())?;
    log::info!(
        "skill created from the form: {} secret(s) named",
        plan.secrets.len()
    );
    Ok(Created {
        path: done.skill_md_rel,
        dir: done.dir_rel,
    })
}

/// The user's answer on a card.
#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAnswer {
    pub id: String,
    /// The chat the card is in, kept with the approval (a retried call that knows its chat must
    /// match it).
    pub chat: Option<String>,
    pub allow: bool,
    /// A run's "Always allow" for the skill's current content.
    pub always: bool,
    /// A secret the card names and the user typed a value for.
    pub secrets: Vec<SecretInput>,
}

/// Answers a card: on Approve the typed values go to the store (only for names the card showed),
/// then the one-shot ticket is minted; "Always allow" is recorded for a run and answers `true` when it was (declined in the dialog: approved once, `false`). A value that could
/// not be stored leaves the card open and says which name, never the value.
pub fn answer_review(
    reviews: &super::review::Reviews,
    secrets: &dyn AgentSecrets,
    confirm: &dyn Confirm,
    allow: &dyn Allowances,
    root: &Path,
    a: &ReviewAnswer,
    now: std::time::Instant,
) -> Result<bool, String> {
    let shown = reviews.get(&a.id, root, now).map_err(|e| e.to_string())?;
    if a.allow {
        for s in &a.secrets {
            let Some(value) = s.value.as_deref().filter(|v| !v.is_empty()) else {
                continue;
            };
            if !shown.secrets.contains(&s.name) || !skills_spec::is_secret_name(&s.name) {
                return Err(format!("{} is not a secret of this skill", s.name));
            }
            secrets.store(&s.name, value)?;
        }
    }
    // "Always allow" outlives the card, and a plugin in the same webview can call this command, so
    // it is confirmed in the native dialog a plugin cannot press (`secret_confirm`); declined, the
    // run is still approved this once
    let always = a.allow
        && a.always
        && shown.kind == "run"
        && confirm.confirm(
            "Writer skills",
            &format!(
                "Always allow the skill \"{}\", with any arguments, to run its scripts here until it changes?{}",
                shown.name,
                if shown.online {
                    " It uses the network."
                } else {
                    ""
                }
            ),
        );
    let recorded = reviews
        .answer(&a.id, root, a.chat.clone(), a.allow, always, now)
        .map_err(|e| e.to_string())?;
    // whether "Always allow" was recorded, for the card to say "Allowed once" when it was not
    match recorded {
        Some(grant) => {
            allow.allow(&grant)?;
            Ok(true)
        }
        None => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    use super::super::secrets::fake::Recording;
    use super::*;
    use std::fs;

    struct Dialog(bool, std::sync::Mutex<Vec<String>>);
    impl Confirm for Dialog {
        fn confirm(&self, _: &str, m: &str) -> bool {
            self.1.lock().unwrap().push(m.to_string());
            self.0
        }
    }
    fn dialog(yes: bool) -> Dialog {
        Dialog(yes, std::sync::Mutex::default())
    }

    const SENTINEL: &str = "s3cr3t-SENTINEL-value";

    fn form(name: &str) -> FormDraft {
        FormDraft {
            name: name.into(),
            description: "Moves tickets. Use when asked.".into(),
            place: String::new(),
            instructions: "## Steps\n1. Run it.".into(),
            scripts: true,
            references: false,
            assets: false,
            secrets: vec![
                SecretInput {
                    name: "JIRA_TOKEN".into(),
                    value: Some(SENTINEL.into()),
                },
                SecretInput {
                    name: "JIRA_SITE".into(),
                    value: None,
                },
            ],
        }
    }

    /// Every file under `dir`, as text, to look for a value in.
    fn all_text(dir: &Path) -> String {
        let mut out = String::new();
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out += &all_text(&p);
            } else {
                out += &fs::read_to_string(&p).unwrap_or_default();
            }
        }
        out
    }

    #[test]
    fn a_typed_value_reaches_the_store_and_nothing_else() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let store = Recording::default();
        let made = create(&root, &store, &form("jira-sprint")).unwrap();
        assert_eq!(made.path, ".agents/skills/jira-sprint/SKILL.md");
        // only the typed one was stored, under its name
        assert_eq!(
            *store.stored.lock().unwrap(),
            [("JIRA_TOKEN".to_string(), SENTINEL.to_string())]
        );
        // both names are in the skill, no value is in any file of the vault
        let md = fs::read_to_string(root.join(&made.path)).unwrap();
        assert!(md.contains("JIRA_TOKEN JIRA_SITE"));
        assert!(!all_text(&root).contains(SENTINEL));
        // the value is not in the Debug text of the input either
        assert!(!format!("{:?}", form("x")).contains(SENTINEL));
    }

    #[test]
    fn a_finding_or_a_failed_store_leaves_no_skill() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let store = Recording::default();
        assert!(create(&root, &store, &form("Bad_Name")).is_err());
        assert!(store.stored.lock().unwrap().is_empty());
        let failing = Recording {
            fail: true,
            ..Default::default()
        };
        let err = create(&root, &failing, &form("ok-name")).unwrap_err();
        assert!(!err.contains(SENTINEL));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        // the unwired seam refuses a typed value rather than dropping it
        let err = create(&root, &super::super::secrets::Unwired, &form("ok-name")).unwrap_err();
        assert!(err.contains("JIRA_TOKEN") && !err.contains(SENTINEL));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn the_check_draft_has_no_place_for_a_value() {
        // what the page sends on every keystroke is the form without values: names only
        let with_value = form("fine");
        let sent = serde_json::to_string(
            &serde_json::json!({"name": with_value.without_values().name, "secrets": with_value.without_values().secrets}),
        )
        .unwrap();
        assert!(!sent.contains(SENTINEL));
        assert_eq!(
            with_value.without_values().secrets,
            ["JIRA_TOKEN", "JIRA_SITE"]
        );
    }

    #[test]
    fn the_live_check_says_what_the_validator_says_and_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let run = |f: &FormDraft| check(&root, &f.without_values());
        let ok = run(&form("fine"));
        assert!(ok.findings.is_empty(), "{:?}", ok.findings);
        assert_eq!((ok.limits.name, ok.limits.description), (64, 1024));
        let bad = run(&form("Bad Name"));
        assert_eq!(bad.findings[0].code, "name-chars");
        let mut no_script = form("fine");
        no_script.scripts = false;
        assert_eq!(run(&no_script).findings[0].code, "no-script");
        let mut elsewhere = form("fine");
        elsewhere.place = "Nope".into();
        assert_eq!(run(&elsewhere).findings[0].code, "place");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn an_answer_stores_only_what_the_card_named_and_only_on_approve() {
        use super::super::review::{Preview, Reviews};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let allow = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::pysandbox::testkit::Keychain::default(),
        ));
        let reviews = Reviews::default();
        let store = Recording::default();
        let now = std::time::Instant::now();
        let preview = Preview {
            kind: "create".into(),
            name: "x".into(),
            place: "vault".into(),
            folder: ".agents/skills/x".into(),
            files: vec![],
            secrets: vec!["JIRA_TOKEN".into()],
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            user_written: false,
        };
        let base = preview.clone();
        let typed = |name: &str| SecretInput {
            name: name.into(),
            value: Some(SENTINEL.into()),
        };
        let answer = |id: &str, allow: bool, secrets: Vec<SecretInput>| ReviewAnswer {
            id: id.into(),
            chat: Some("c1".into()),
            allow,
            always: false,
            secrets,
        };
        // a name the card did not show is refused, nothing stored, the card stays open
        let id = reviews.submit(&root, "aaaa0000", preview.clone(), None, now);
        let e = answer_review(
            &reviews,
            &store,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, true, vec![typed("OTHER_KEY")]),
            now,
        )
        .unwrap_err();
        assert!(e.contains("OTHER_KEY") && !e.contains(SENTINEL));
        assert!(store.stored.lock().unwrap().is_empty());
        // a failing store leaves it open too
        let failing = Recording {
            fail: true,
            ..Default::default()
        };
        let e = answer_review(
            &reviews,
            &failing,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, true, vec![typed("JIRA_TOKEN")]),
            now,
        )
        .unwrap_err();
        assert!(!e.contains(SENTINEL));
        assert!(reviews.get(&id, &root, now).is_ok());
        // Deny stores nothing, even a typed value
        answer_review(
            &reviews,
            &store,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, false, vec![typed("JIRA_TOKEN")]),
            now,
        )
        .unwrap();
        assert!(store.stored.lock().unwrap().is_empty());
        assert!(!reviews.consume(&root, "aaaa0000", None, now));
        // Approve stores the named value and mints the ticket
        let id = reviews.submit(&root, "bbbb0000", preview, None, now);
        answer_review(
            &reviews,
            &store,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, true, vec![typed("JIRA_TOKEN")]),
            now,
        )
        .unwrap();
        assert_eq!(store.stored.lock().unwrap().len(), 1);
        assert!(reviews.consume(&root, "bbbb0000", Some("c1"), now));
        // another window's vault cannot answer it
        let id = reviews.submit(
            &root,
            "cccc0000",
            Preview {
                secrets: vec![],
                ..base
            },
            None,
            now,
        );
        let other = tempfile::tempdir().unwrap();
        assert!(answer_review(
            &reviews,
            &store,
            &dialog(true),
            &allow,
            other.path(),
            &answer(&id, true, vec![]),
            now
        )
        .is_err());
    }

    #[test]
    fn always_allow_is_recorded_only_after_the_native_dialog_and_a_decline_still_approves_once() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let allow = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::pysandbox::testkit::Keychain::default(),
        ));
        let reviews = super::super::review::Reviews::default();
        let store = Recording::default();
        let now = std::time::Instant::now();
        let key = super::super::run_allow::key(&root, ".agents/skills/jira-sprint");
        let run = |digest: &str| {
            let preview = super::super::review::Preview {
                kind: "run".into(),
                name: "jira-sprint".into(),
                place: "vault".into(),
                folder: ".agents/skills/jira-sprint".into(),
                files: vec![],
                secrets: vec![],
                hints: vec![],
                args: vec![],
                reads: vec![],
                online: true,
                user_written: false,
            };
            let always = Some(super::super::run_allow::grant(
                &root,
                ".agents/skills/jira-sprint",
                "hash-1",
                &[],
            ));
            reviews.submit(&root, digest, preview, always, now)
        };
        let answer = |id: &str| ReviewAnswer {
            id: id.into(),
            chat: Some("c1".into()),
            allow: true,
            always: true,
            secrets: vec![],
        };
        // declined: the run is approved this once, nothing is remembered
        let no = dialog(false);
        let id = run("aaaa1111");
        assert!(!answer_review(&reviews, &store, &no, &allow, &root, &answer(&id), now).unwrap());
        assert!(reviews.consume(&root, "aaaa1111", Some("c1"), now));
        assert!(!allow.allowed(&key, "hash-1"));
        // confirmed: remembered, and the dialog said the skill uses the network
        let yes = dialog(true);
        let id = run("bbbb2222");
        assert!(answer_review(&reviews, &store, &yes, &allow, &root, &answer(&id), now).unwrap());
        assert!(allow.allowed(&key, "hash-1"));
        assert!(yes.1.lock().unwrap()[0].contains("network"));
    }
}
