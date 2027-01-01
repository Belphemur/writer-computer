//! The logic behind the skills feature's Tauri commands, Tauri-free so it is tested without an
//! app: the inventory Settings shows, the live check of the New skill form, and Create with its
//! secrets. The glue (window, vault root, `blocking`) is `commands.rs`.

use super::run_allow::Allowances;
use super::trust::Trust;
use crate::agent::skills::{self, BundleSource, DiskSkill};
use crate::managed_skills::Bundle;
use crate::secret_confirm::Confirm;
use crate::skills_spec::{self, Finding};
use crate::skills_state;
use crate::skills_store::{self, Draft, Place, StoreError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// One row of Settings > Skills: the skill and, for one of Writer's, the feature that owns it.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct SkillRow {
    pub skill: DiskSkill,
    /// The name of the feature a bundled skill follows (`Python sandbox`); `None` for the core's.
    pub owner: Option<String>,
    /// A skill that can run a script and uses no secret: whether its files are what the user
    /// approved (`trust.rs`); `None` for any other row.
    pub trust: Option<Trust>,
    /// The user said yes to "Runs can change references/ and assets/" for this skill (its
    /// remembered approval holds it): the row says so in the card's words
    /// ([`Inventory::say_data_writes`]).
    #[serde(default)]
    pub writes_data: bool,
}

#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct Inventory {
    pub rows: Vec<SkillRow>,
    /// The vault-relative folders of the projects, for the form's "Where" and the groups.
    pub projects: Vec<String>,
}

fn project_folders(root: &Path) -> Vec<String> {
    crate::agent::project::list(root, false)
        .map(|v| v.into_iter().map(|p| p.info.path).collect())
        .unwrap_or_default()
}

/// Every skill the scan finds, before the rows are paired: the one listing the inventory and
/// [`locate`] both read.
fn listed(
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
    bundle: Option<&Bundle>,
) -> Result<Vec<DiskSkill>, String> {
    let switches = skills_state::read_switches(root, data_dir);
    let source = bundle.map(|b| BundleSource {
        path: b.path(),
        names: None,
    });
    skills::inventory(
        root,
        &project_folders(root),
        home,
        source.as_ref(),
        &switches,
    )
    .map_err(|e| e.to_string())
}

/// The folder (or its `SKILL.md`) of the listed skill `dir` of `scope`, as the OS needs it: the
/// scan's own canonical target, never a path the page built. A global or Writer row is found the
/// same way, so one listed skill can be shown in the file manager and nothing else can.
pub fn locate(
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
    bundle: Option<&Bundle>,
    scope: &str,
    dir: &str,
    file: bool,
) -> Result<PathBuf, String> {
    let all = listed(root, data_dir, home, bundle)?;
    let skill = all
        .iter()
        .find(|s| s.scope == scope && s.dir == dir)
        .ok_or_else(|| "that is not a listed skill".to_string())?;
    // a Writer skill has no scan target: its folder is listed by its absolute path
    let folder = skill
        .target
        .clone()
        .unwrap_or_else(|| PathBuf::from(&skill.dir));
    Ok(if file {
        folder.join("SKILL.md")
    } else {
        folder
    })
}

/// Everything Settings lists. `owners` maps a bundled skill's name to its feature's name;
/// `refusals` is the active backend's (`SkillsAdapter::refusals`), whose held-back names the rows say.
pub fn inventory(
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
    bundle: Option<&Bundle>,
    owners: &dyn Fn(&str) -> Option<String>,
    refusals: &dyn Fn(&[DiskSkill], &[String]) -> skills::Refusals,
    trust: &dyn Fn(&DiskSkill) -> Option<Trust>,
) -> Result<Inventory, String> {
    let projects = project_folders(root);
    // Settings shows one row per skill: a `.agents` skill takes its `.claude` twin's place
    let mut all = listed(root, data_dir, home, bundle)?;
    // what a launch refuses by name because of a native copy, said on the rows it holds back
    let bundled: Vec<String> = bundle.map(|b| b.skills().to_vec()).unwrap_or_default();
    let refused = refusals(&all, &bundled);
    skills::fill_held_back(&mut all, &refused);
    let found = skills::pair_claude(all);
    let rows = found
        .into_iter()
        .map(|skill| SkillRow {
            owner: (skill.scope == "writer")
                .then(|| owners(&skill.name))
                .flatten(),
            trust: trust(&skill),
            writes_data: false,
            skill,
        })
        .collect();
    Ok(Inventory { rows, projects })
}

impl Inventory {
    /// Marks the rows of skills whose remembered approval (`runs`, by key) holds a yes to their
    /// runs changing their own `references/` and `assets/`.
    pub fn say_data_writes(
        mut self,
        runs: &std::collections::BTreeMap<String, crate::plugin_secrets::SkillRun>,
        root: &Path,
    ) -> Self {
        for row in &mut self.rows {
            row.writes_data = runs
                .get(&super::run_allow::key(root, &row.skill.dir))
                .is_some_and(|r| r.data_writes);
        }
        self
    }
}

/// What the New skill form holds, for the live check and for Create: a secret is a name here,
/// never a value. A value is typed in the secret-entry window and goes from there to the keyring
/// (`secret_entry`), so nothing this form sends can carry one.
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
    /// The folders of the home folder the script reads, one line each (`~/.aws`,
    /// `~/.aws/sso/cache rw`), as typed.
    #[serde(default)]
    pub folders: Vec<String>,
    /// The real folders (as `form_folders` shows them) the user made read-only: only a line that
    /// asked to write counts, so this can only make the skill stricter.
    #[serde(default)]
    pub read_only: Vec<String>,
}

/// The lines of a `metadata.writer-files`, resolved on disk now with every rule of
/// `pysandbox::grants` (the user's choices included): the rows a card or the New skill form shows.
/// The first line that breaks a rule or leads nowhere is the error.
pub fn resolve_lines(
    root: &Path,
    home: Option<&Path>,
    data_dir: Option<&Path>,
    choices: &crate::pysandbox::grants::Choices,
    lines: &[String],
    layered: bool,
) -> Result<Vec<crate::pysandbox::grants::Folder>, String> {
    use crate::pysandbox::grants;
    if lines.is_empty() {
        return Ok(Vec::new());
    }
    // a vault ` rw` line is a no-op where a script has a copy-on-write vault (ADR 2026-12-11): no row
    let (parsed, _) = grants::drop_vault_lines(
        grants::parse_lines(lines.iter().map(String::as_str))?,
        layered,
    );
    let home = home.ok_or_else(|| "Writer could not find the home folder".to_string())?;
    grants::Resolver::new(home, data_dir, root, choices)
        .and_then(|r| r.resolve_all(&parsed))
        .map(|resolved| grants::folders(&resolved))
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
            paths: self
                .folders
                .iter()
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty())
                .collect(),
            online: false,
            timeout: None,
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

/// Create: validates, then writes the files. A finding writes no skill. The skill is on (a new
/// skill has no switch entry). The secrets it names are names only: their values are entered in
/// the entry window, before or after.
pub fn create(
    root: &Path,
    form: &CheckDraft,
    rows: &[crate::pysandbox::grants::Folder],
) -> Result<Created, String> {
    use crate::pysandbox::grants;
    let mut draft = form.draft();
    // what the user left of the lines they typed: a stricter mode only, never a wider one
    let chosen = grants::chosen_read_only(rows, &form.read_only);
    if !chosen.is_empty() {
        draft.paths = grants::downgraded_lines(&draft.paths, rows, &chosen)?;
    }
    let plan = skills_store::plan_create(root, &draft).map_err(|e| e.to_string())?;
    let done = skills_store::apply(&plan).map_err(|e| e.to_string())?;
    log::info!(
        "skill created from the form: {} secret(s) named, {} folder(s) declared",
        plan.secrets.len(),
        plan.folders.len()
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
    /// The approval of a run is to be remembered for the skill's current files (the native dialog
    /// asks); `false` is "Allow once".
    pub always: bool,
    /// "Allow for this chat" on a run's card, on every route (ADR 2026-12-13): the approval
    /// is held in memory by the chat's session until it ends, never stored (the native dialog
    /// asks). Ignored when the card did not offer it, and when `always` is set.
    #[serde(default)]
    pub for_chat: bool,
    /// The real folders the user made read-only on a run's card, stricter than the skill declares
    /// (anything that is not a folder of the card that asked to write is ignored).
    #[serde(default)]
    pub read_only: Vec<String>,
    /// The user refused the network a skill write asked for: the skill is written without it
    /// (ignored on a card that did not ask, and on a run).
    #[serde(default)]
    pub offline: bool,
}

/// What `skills_review_answer` tells the card.
#[derive(Debug, Clone, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ReviewAnswered {
    /// The approval was remembered (declined in the dialog: approved once).
    pub recorded: bool,
    /// The user asked to remember it and the allowance could not be saved (the store is full or the
    /// write failed): the run is approved once, and the card says so.
    pub not_saved: bool,
    /// The approval is held for this chat (declined in the dialog: approved once, `false`).
    pub for_chat: bool,
    /// The agent of the chat was told what the user chose; `false` when the chat is gone (or the
    /// answer named none), and the user then tells the agent themselves.
    pub told: bool,
}

/// Tells the chat's agent what the user chose on the card `card` (`AgentSessions::review_closed`):
/// a call that waits on it takes the answer, else the agent hears a note. `false`
/// with the agent feature off, an answer that names no chat, or a chat that ended.
pub fn tell_agent(
    sessions: Option<&crate::agent::session::AgentSessions>,
    label: &str,
    chat: Option<&str>,
    card: &str,
    note: &crate::agent::card_note::CardNote,
    reviews: &super::review::Reviews,
) -> bool {
    use crate::agent::card_note::Told;
    let told = match (sessions, chat) {
        (Some(s), Some(chat)) => s.review_told(label, chat, card, note),
        _ => Told::Gone,
    };
    // the ticket the answer minted is held for the call that took the answer; with none, it is
    // the agent's own retry's
    if told != Told::Waiter {
        reviews.release(card);
    }
    told != Told::Gone
}

/// Hands an answer's "Allow for this chat" to the chat's live session, before the agent is told (the
/// call that takes the answer, or its retry, then already finds it). `false` when the answer made
/// none, or the chat is not live (the run is approved this once).
pub fn hold_for_chat(
    sessions: Option<&crate::agent::session::AgentSessions>,
    label: &str,
    chat: Option<&str>,
    answered: &Answered,
) -> bool {
    match (&answered.chat_grant, &answered.chat_keep, sessions, chat) {
        (Some(grant), _, Some(s), Some(chat)) => {
            s.allow_skill_for_chat(label, chat, &grant.key, &grant.run)
        }
        (None, Some(flag), Some(s), Some(chat)) => {
            s.keep_skill_data_for_chat(label, chat, &flag.key, &flag.approving.run)
        }
        _ => false,
    }
}

/// What answering a card did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answered {
    /// "Always allow" was recorded (declined in the dialog: approved once, `false`).
    pub recorded: bool,
    /// Remembering was confirmed and failed to save (see [`ReviewAnswered::not_saved`]).
    pub not_saved: bool,
    /// "Allow for this chat" was confirmed: the allowance for the chat's session to hold (the
    /// caller hands it over with [`hold_for_chat`]; nothing is stored).
    pub chat_grant: Option<super::run_allow::Grant>,
    /// "Keep these changes?" answered for this chat: the flag the chat's session sets on its
    /// allowance, only if that is still the approval the run went on ([`hold_for_chat`]).
    pub chat_keep: Option<super::review::KeepFlag>,
    /// What the agent is told: the tool (`skill_update`) and the skill's name, with the outcome.
    pub note: crate::agent::card_note::CardNote,
}

/// Why a card could not be answered: the review itself (gone, another vault's or chat's), told
/// apart so the card settles only on that.
#[derive(Debug, PartialEq, Eq)]
pub enum AnswerError {
    Review(super::review::ReviewError),
}

impl From<super::review::ReviewError> for AnswerError {
    fn from(e: super::review::ReviewError) -> Self {
        AnswerError::Review(e)
    }
}

impl std::fmt::Display for AnswerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AnswerError::Review(e) => e.fmt(f),
        }
    }
}

/// What a skill's allowance says about the agent's shell, one sentence per scope, from
/// `shared/skill-allow-notes.json`: the native dialogs below say it, and the web card says it
/// under the same choice (`web/lib/allow-notes.ts` reads the file). The file is the one source.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct AllowNotes {
    chat: String,
    project: String,
    data_writes: String,
}

/// The line a card says when its approval lets the skill's runs change their own files.
pub fn data_writes_line() -> &'static str {
    &ALLOW_NOTES.data_writes
}

static ALLOW_NOTES: std::sync::LazyLock<AllowNotes> = std::sync::LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../shared/skill-allow-notes.json"))
        .expect("shared/skill-allow-notes.json")
});

/// What the native dialog asks before a skill's approval is remembered: the skill and what it
/// reaches (`secret_confirm::reach`), for every run until its files change (ADR 2026-12-08). Always
/// says the shell can use it: the allowance is honoured on every route (ADR 2026-12-09), however it
/// was made.
fn remember_text(name: &str, reach: &str, online: bool) -> String {
    format!(
        "Allow \"{name}\" to {} on every run, with any arguments and any vault files, until it changes?{} {}",
        if reach.is_empty() { "run" } else { reach },
        if online { " It uses the network." } else { "" },
        ALLOW_NOTES.project,
    )
}

/// What the native dialog asks before a skill is allowed for this chat: until the chat ends,
/// nothing stored (ADR 2026-12-13).
fn chat_text(name: &str, reach: &str, online: bool) -> String {
    format!(
        "Allow \"{name}\" to {} on every run in this chat, with any arguments and any vault files, until the chat ends?{} {}",
        if reach.is_empty() { "run" } else { reach },
        if online { " It uses the network." } else { "" },
        ALLOW_NOTES.chat,
    )
}

/// What the native dialog asks before a yes on "Keep these changes?" is remembered, for this chat
/// (`chat`) or this project: the runs of the skill then keep what they change in its own
/// `references/` and `assets/` with no card.
fn keep_text(name: &str, chat: bool) -> String {
    format!(
        "Let \"{name}\" keep what its runs change in its references/ and assets/ {}, with no card?",
        if chat {
            "in this chat"
        } else {
            "in this project"
        },
    )
}

/// The user's answer to a card, from wherever it was given: the review is answered, the chat holds
/// what was allowed for it, and the agent hears what the user chose. The one path of the pane's
/// command and of an answer from a room or a following desktop.
pub fn answer_and_tell(
    reviews: &super::review::Reviews,
    confirm: &dyn Confirm,
    allow: &dyn Allowances,
    sessions: Option<&crate::agent::session::AgentSessions>,
    root: &Path,
    label: &str,
    a: &ReviewAnswer,
) -> Result<ReviewAnswered, AnswerError> {
    let answered = answer_review(reviews, confirm, allow, root, a, std::time::Instant::now())?;
    let chat = a.chat.as_deref();
    // "Allow for this chat": the chat's session holds it before the agent hears the answer, so the
    // call that takes it (or its retry) already finds it. A chat that ended holds nothing: the run
    // is approved this once
    let for_chat = hold_for_chat(sessions, label, chat, &answered);
    // the card is closed: the agent is told what the user chose, and an automatic reload that waited
    // for the card runs before that message is written (with the agent off, nobody to tell)
    let told = tell_agent(sessions, label, chat, &a.id, &answered.note, reviews);
    Ok(ReviewAnswered {
        recorded: answered.recorded,
        not_saved: answered.not_saved,
        for_chat,
        told,
    })
}

/// Answers a card: on Approve the one-shot ticket is minted; a run's approval is remembered when
/// the card asked for it and the native dialog confirms.
/// The answer carries no value: a secret the card names is entered in the entry window.
pub fn answer_review(
    reviews: &super::review::Reviews,
    confirm: &dyn Confirm,
    allow: &dyn Allowances,
    root: &Path,
    a: &ReviewAnswer,
    now: std::time::Instant,
) -> Result<Answered, AnswerError> {
    let shown = reviews.get(&a.id, root, a.chat.as_deref(), now)?;
    // the dialog names the folders as the user chose them
    let read_only = crate::pysandbox::grants::chosen_read_only(&shown.folders, &a.read_only);
    let sockets_now =
        crate::pysandbox::grants::sockets_among(&allow.folder_choices(), &shown.folders);
    let chosen = crate::pysandbox::grants::with_sockets(
        &crate::pysandbox::grants::with_read_only(&shown.folders, &read_only),
        &sockets_now,
    );
    // a remembered approval outlives the card, and a plugin in the same webview can call this
    // command, so it is confirmed in the native dialog a plugin cannot press (`secret_confirm`);
    // declined, the run is still approved this once
    let reach = crate::secret_confirm::reach(&shown.secrets, &chosen).join(" and ");
    let card = shown.run.as_ref();
    let keep = shown.kind == "keep";
    // the keep card offers only the place of the approval its run went on (`RunCard::only`)
    let always = a.allow
        && a.always
        && (shown.kind == "run" || (keep && card.is_some_and(|c| c.for_project())))
        && confirm.confirm(
            "Writer skills",
            &if keep {
                keep_text(&shown.name, false)
            } else {
                remember_text(&shown.name, &reach, shown.online)
            },
            crate::secret_confirm::ALLOW,
        );
    // "Allow for this chat": only a card that offered it (a guarded run, on every route), and
    // never together with the keychain's; the same native dialog, the allowance held in memory
    let for_chat = a.allow
        && a.for_chat
        && !a.always
        && card.is_some_and(|c| c.for_chat())
        && confirm.confirm(
            "Writer skills",
            &if keep {
                keep_text(&shown.name, true)
            } else {
                chat_text(&shown.name, &reach, shown.online)
            },
            crate::secret_confirm::ALLOW,
        );
    // the folders that have unix sockets allowed now, read after the user's native choice of "Allow
    // sockets" (so Allow sockets then Approve is one card): what this approval covers
    let sockets = sockets_now;
    // "Keep these changes?": a yes for that place sets the flag on the approval the run went on,
    // after the answer is taken (a card taken back meanwhile records nothing), never an insert
    if keep {
        let flag = reviews.keep_flag(&a.id);
        reviews.answer_with(
            &a.id,
            root,
            a.chat.clone(),
            a.allow,
            false,
            now,
            &[],
            &[],
            false,
        )?;
        let mut answered = Answered {
            recorded: false,
            not_saved: false,
            chat_grant: None,
            chat_keep: None,
            // its own note: a yes heard as a note (no waiter) never asks to call again
            note: crate::agent::card_note::CardNote::Keep {
                name: shown.name,
                kept: a.allow,
            },
        };
        match flag {
            Some(f) if always && f.approving.origin == super::run_allow::Origin::Project => {
                match allow.set_data_writes(&f.key, &f.approving.run) {
                    Ok(set) => answered.recorded = set,
                    Err(_) => {
                        log::warn!("skills: the yes to a skill's data changes could not be saved");
                        answered.not_saved = true;
                    }
                }
            }
            Some(f) if for_chat && f.approving.origin == super::run_allow::Origin::Chat => {
                answered.chat_keep = Some(f);
            }
            _ => {}
        }
        return Ok(answered);
    }
    let recorded = reviews.answer_with(
        &a.id,
        root,
        a.chat.clone(),
        a.allow,
        always || for_chat,
        now,
        &read_only,
        &sockets,
        a.offline,
    )?;
    // whether "Always allow" was recorded, for the card to say "Allowed once" when it was not
    let mut not_saved = false;
    let mut chat_grant = None;
    let recorded = match recorded {
        // held by the chat's session, never in the keychain
        Some(grant) if for_chat => {
            chat_grant = Some(grant);
            false
        }
        // the trust an approval records is no choice of the user's: if it cannot be kept (the
        // store is full), the run was still approved and the skill asks once more
        Some(grant) if grant.on_approval => {
            if allow.allow(&grant).is_err() {
                log::warn!("skills: the approval of a skill could not be remembered");
            }
            false
        }
        // the user confirmed remembering: if it cannot be saved the approval is not lost, it
        // completes as a one-time run (the ticket is minted, the waiting call is told) and the
        // card says that nothing was saved
        Some(grant) => match allow.allow(&grant) {
            Ok(()) => true,
            Err(_) => {
                log::warn!("skills: the approval of a skill could not be saved");
                not_saved = true;
                false
            }
        },
        None => false,
    };
    Ok(Answered {
        recorded,
        not_saved,
        chat_grant,
        chat_keep: None,
        note: crate::agent::card_note::CardNote::Review {
            tool: shown.tool,
            name: shown.name,
            outcome: if a.allow {
                crate::agent::card_note::ReviewOutcome::Approved
            } else {
                crate::agent::card_note::ReviewOutcome::Denied
            },
        },
    })
}

/// The secret a review card may open the entry window for: a name the card itself shows (a
/// declared secret of the skill under review), in the shape of a secret name. Nothing else can be
/// asked for through a card, so a card cannot be used to prompt for an arbitrary name.
pub fn review_secret(
    reviews: &super::review::Reviews,
    root: &Path,
    review_id: &str,
    name: &str,
    chat: Option<&str>,
    now: std::time::Instant,
) -> Result<String, String> {
    let shown = reviews
        .get(review_id, root, chat, now)
        .map_err(|e| e.to_string())?;
    if !shown.secrets.iter().any(|s| s == name) || !skills_spec::is_secret_name(name) {
        return Err(format!("{name} is not a secret of this skill"));
    }
    Ok(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Dialog(bool, std::sync::Mutex<Vec<String>>);
    impl Confirm for Dialog {
        fn confirm(&self, _: &str, m: &str, _: &str) -> bool {
            self.1.lock().unwrap().push(m.to_string());
            self.0
        }
    }
    fn dialog(yes: bool) -> Dialog {
        Dialog(yes, std::sync::Mutex::default())
    }

    const SENTINEL: &str = "s3cr3t-SENTINEL-value";

    fn write_skill(dir: &Path) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {}\ndescription: Use when testing.\n---\n\nbody\n",
                dir.file_name().unwrap().to_string_lossy()
            ),
        )
        .unwrap();
    }

    #[test]
    fn locate_answers_only_a_listed_skill_and_its_own_target() {
        let t = tempfile::tempdir().unwrap();
        let base = t.path().canonicalize().unwrap();
        let (root, home) = (base.join("vault"), base.join("home"));
        write_skill(&root.join(".agents/skills/plain"));
        write_skill(&home.join(".claude/skills/glob"));
        fs::create_dir_all(home.join("secret")).unwrap();
        let find = |scope: &str, dir: &str, file: bool| {
            locate(&root, None, Some(&home), None, scope, dir, file)
        };
        assert_eq!(
            find("vault", ".agents/skills/plain", false).unwrap(),
            root.join(".agents/skills/plain")
        );
        assert_eq!(
            find("vault", ".agents/skills/plain", true).unwrap(),
            root.join(".agents/skills/plain/SKILL.md")
        );
        // a global skill is listed by its absolute folder, and accepted
        let glob = home
            .join(".claude/skills/glob")
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            find("global", &glob, false).unwrap(),
            home.join(".claude/skills/glob")
        );
        // a home path nothing lists, a listed dir under the wrong scope, a `..` walk: refused
        let other = home.join("secret").to_string_lossy().into_owned();
        assert!(find("global", &other, false).is_err());
        assert!(find("vault", &glob, false).is_err());
        assert!(find("vault", ".agents/skills/../../..", false).is_err());
    }

    /// A Settings row says "Runs can change references/ and assets/" only for a skill whose
    /// remembered approval holds that yes.
    #[test]
    fn a_row_says_data_writes_only_for_a_skill_with_that_yes() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        write_skill(&root.join(".agents/skills/mine"));
        write_skill(&root.join(".agents/skills/other"));
        let inv = inventory(
            &root,
            None,
            None,
            None,
            &|_| None,
            &|_, _| crate::agent::skills::Refusals::default(),
            &|_| Some(super::super::trust::Trust::Trusted),
        )
        .unwrap();
        let record = |dir: &str, yes: bool| crate::plugin_secrets::SkillRun {
            hash: "h".into(),
            vault: String::new(),
            project: String::new(),
            folder: dir.into(),
            secrets: Vec::new(),
            folders: Vec::new(),
            data_writes: yes,
        };
        let runs = [
            (".agents/skills/mine", true),
            (".agents/skills/other", false),
        ]
        .into_iter()
        .map(|(d, yes)| (super::super::run_allow::key(&root, d), record(d, yes)))
        .collect();
        let inv = inv.say_data_writes(&runs, &root);
        let says = |dir: &str| {
            inv.rows
                .iter()
                .find(|r| r.skill.dir == dir)
                .unwrap()
                .writes_data
        };
        assert!(says(".agents/skills/mine"));
        assert!(!says(".agents/skills/other"));
    }

    /// The shape the TS tests build their linked rows from (`tests/fixtures/linked-row.json`):
    /// what the scan really sends for a vault whose `.agents/skills` is a link into the vault.
    #[cfg(unix)]
    #[test]
    fn a_folder_linked_row_has_the_shape_the_web_fixture_holds() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        write_skill(&root.join("Store/skills/viaclaude"));
        fs::create_dir(root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", root.join(".agents/skills")).unwrap();
        let inv = inventory(
            &root,
            None,
            None,
            None,
            &|_| None,
            &|_, _| crate::agent::skills::Refusals::default(),
            &|_| None,
        )
        .unwrap();
        let rows: Vec<_> = inv
            .rows
            .iter()
            .filter(|r| r.skill.scope == "vault")
            .collect();
        assert_eq!(rows.len(), 1, "one row per real folder");
        let got = serde_json::to_value(&rows[0].skill).unwrap();
        let fixture: serde_json::Value = serde_json::from_str(
            &fs::read_to_string(
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("../features/skills/tests/fixtures/linked-row.json"),
            )
            .unwrap(),
        )
        .unwrap();
        for (key, want) in fixture["skill"].as_object().unwrap() {
            assert_eq!(&got[key], want, "field {key}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn locate_gives_the_real_folder_of_a_skill_listed_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        write_skill(&root.join("Store/skills/x"));
        fs::create_dir(root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", root.join(".agents/skills")).unwrap();
        let got = locate(&root, None, None, None, "vault", ".agents/skills/x", false).unwrap();
        assert_eq!(got, root.join("Store/skills/x"));
        let md = locate(&root, None, None, None, "vault", ".agents/skills/x", true).unwrap();
        assert!(md.is_file(), "{}", md.display());
    }

    fn form(name: &str) -> CheckDraft {
        CheckDraft {
            name: name.into(),
            description: "Moves tickets. Use when asked.".into(),
            place: String::new(),
            instructions: "## Steps\n1. Run it.".into(),
            scripts: true,
            references: false,
            assets: false,
            secrets: vec!["JIRA_TOKEN".into(), "JIRA_SITE".into()],
            folders: vec![],
            read_only: vec![],
        }
    }

    /// Every file under `dir`, as text, to look for a value in.
    fn all_text(dir: &Path) -> String {
        let mut out = String::new();
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                out += all_text(&p).as_str();
            } else {
                out += fs::read_to_string(&p).unwrap_or_default().as_str();
            }
        }
        out
    }

    #[test]
    fn create_writes_the_names_and_the_form_has_no_place_for_a_value() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let made = create(&root, &form("jira-sprint"), &[]).unwrap();
        assert_eq!(made.path, ".agents/skills/jira-sprint/SKILL.md");
        // both names are in the skill and nothing else about them is
        let md = fs::read_to_string(root.join(&made.path)).unwrap();
        assert!(md.contains("JIRA_TOKEN JIRA_SITE"));
        assert!(!all_text(&root).contains(SENTINEL));
        // the wire type has only names: a value sent in the secrets list is refused, not dropped
        let with_value = serde_json::json!({
            "name": "x", "description": "d", "place": "", "instructions": "i",
            "scripts": true, "references": false, "assets": false,
            "secrets": [{"name": "JIRA_TOKEN", "value": SENTINEL}],
        });
        assert!(serde_json::from_value::<CheckDraft>(with_value).is_err());
    }

    /// The form's folders: the rows are the real folders, Read-only is what the user leaves a line
    /// that asked to write, and only that is written. Synthetic home, never the user's.
    #[test]
    fn the_form_writes_the_folders_the_user_left_and_never_a_wider_mode() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let home = tempfile::tempdir().unwrap();
        let h = home.path().canonicalize().unwrap();
        for d in [".aws/sso/cache", ".kube"] {
            fs::create_dir_all(h.join(d)).unwrap();
        }
        let choices = crate::pysandbox::grants::Choices::default();
        let lines = vec!["~/.aws/sso/cache rw".to_string(), "~/.kube".to_string()];
        let rows = resolve_lines(&root, Some(&h), None, &choices, &lines, false).unwrap();
        assert_eq!(rows.len(), 2);
        let mut f = form("aws-report");
        f.secrets = vec![];
        f.folders = lines.clone();
        // the user makes the cache read-only; `.kube` was read-only, a stray name is ignored
        f.read_only = vec![
            "~/.aws/sso/cache".into(),
            "~/.kube".into(),
            "~/elsewhere".into(),
        ];
        let made = create(&root, &f, &rows).unwrap();
        let md = fs::read_to_string(root.join(&made.path)).unwrap();
        let parsed = skills_spec::check("aws-report", &md, true).parsed.unwrap();
        assert_eq!(parsed.folders(), ["~/.aws/sso/cache", "~/.kube"], "{md}");
        // untouched, the line stays as typed
        let mut g = form("aws-kept");
        g.secrets = vec![];
        g.folders = lines;
        let made = create(&root, &g, &rows).unwrap();
        let md = fs::read_to_string(root.join(&made.path)).unwrap();
        let parsed = skills_spec::check("aws-kept", &md, true).parsed.unwrap();
        assert!(
            parsed
                .folders()
                .contains(&"~/.aws/sso/cache rw".to_string()),
            "{md}"
        );
        // a line the rules refuse, or one that is not there, is the error the form shows
        for bad in ["~/.ssh", "~/missing"] {
            assert!(resolve_lines(&root, Some(&h), None, &choices, &[bad.into()], false).is_err());
        }
        // a chat's saved tool results are its own runs', never a skill's: refused even where they
        // are on disk
        let results = ".claude/projects/-h-V/0b5f4c1e-6e7b-4c1a-9d2e-3f4a5b6c7d8e/tool-results";
        fs::create_dir_all(h.join(results)).unwrap();
        let line = format!("~/{results}");
        assert_eq!(
            resolve_lines(&root, Some(&h), None, &choices, std::slice::from_ref(&line), false).unwrap_err(),
            format!(
                "{line} is never granted: it holds keys or settings Writer never shares with a script"
            )
        );
    }

    #[test]
    fn a_finding_leaves_no_skill() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        assert!(create(&root, &form("Bad_Name"), &[]).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn the_live_check_says_what_the_validator_says_and_writes_nothing() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let run = |f: &CheckDraft| check(&root, f);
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
    fn an_answer_carries_no_value_and_only_approve_mints_the_ticket() {
        use super::super::review::{Preview, Reviews};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let allow = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::pysandbox::testkit::Keychain::default(),
        ));
        let reviews = Reviews::default();
        let now = std::time::Instant::now();
        let preview = Preview {
            kind: "create".into(),
            tool: "skill_create".into(),
            name: "x".into(),
            place: "vault".into(),
            folder: ".agents/skills/x".into(),
            files: vec![],
            secrets: vec!["JIRA_TOKEN".into()],
            folders: Vec::new(),
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            was_online: false,
            info: Vec::new(),
            online_blocked: None,
            user_written: false,
            writes_data: false,
            timeout_secs: None,
            was_timeout_secs: None,
            run: None,
            script: None,
        };
        let answer = |id: &str, allow: bool| ReviewAnswer {
            id: id.into(),
            chat: Some("c1".into()),
            allow,
            always: false,
            for_chat: false,
            read_only: vec![],
            offline: false,
        };
        // the answer type has no place for a value
        assert!(serde_json::from_value::<ReviewAnswer>(serde_json::json!({
            "id": "i", "chat": null, "allow": true, "always": false,
            "secrets": [{"name": "JIRA_TOKEN", "value": SENTINEL}],
        }))
        .is_ok_and(|a| !format!("{a:?}").contains(SENTINEL)));
        // Deny mints nothing
        let id = reviews.submit(&root, "c1", "aaaa0000", preview.clone(), None, now);
        answer_review(
            &reviews,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, false),
            now,
        )
        .unwrap();
        assert!(reviews.consume(&root, "aaaa0000", None, now).is_none());
        // Approve mints the ticket
        let id = reviews.submit(&root, "c1", "bbbb0000", preview.clone(), None, now);
        answer_review(
            &reviews,
            &dialog(true),
            &allow,
            &root,
            &answer(&id, true),
            now,
        )
        .unwrap();
        assert!(reviews
            .consume(&root, "bbbb0000", Some("c1"), now)
            .is_some());
        // another window's vault cannot answer it
        let id = reviews.submit(&root, "c1", "cccc0000", preview, None, now);
        let other = tempfile::tempdir().unwrap();
        assert!(answer_review(
            &reviews,
            &dialog(true),
            &allow,
            other.path(),
            &answer(&id, true),
            now
        )
        .is_err());
        // an id nobody holds (answered, expired, never made) is the typed "gone", not a message
        let gone = answer_review(
            &reviews,
            &dialog(true),
            &allow,
            &root,
            &answer("nosuchid", true),
            now,
        );
        assert_eq!(
            gone.err(),
            Some(AnswerError::Review(super::super::review::ReviewError::Gone))
        );
    }

    /// A review card can open the entry window only for a name the card itself shows.
    #[test]
    fn a_review_card_opens_the_entry_window_only_for_a_secret_it_shows() {
        use super::super::review::{Preview, Reviews};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let reviews = Reviews::default();
        let now = std::time::Instant::now();
        let preview = Preview {
            kind: "create".into(),
            tool: "skill_create".into(),
            name: "x".into(),
            place: "vault".into(),
            folder: ".agents/skills/x".into(),
            files: vec![],
            secrets: vec!["JIRA_TOKEN".into()],
            folders: Vec::new(),
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            was_online: false,
            info: Vec::new(),
            online_blocked: None,
            user_written: false,
            writes_data: false,
            timeout_secs: None,
            was_timeout_secs: None,
            run: None,
            script: None,
        };
        let id = reviews.submit(&root, "c1", "aaaa0000", preview, None, now);
        assert_eq!(
            review_secret(&reviews, &root, &id, "JIRA_TOKEN", Some("c1"), now).unwrap(),
            "JIRA_TOKEN"
        );
        let e = review_secret(&reviews, &root, &id, "OTHER_KEY", Some("c1"), now).unwrap_err();
        assert!(e.contains("OTHER_KEY"));
        assert!(review_secret(
            &reviews,
            &root,
            "no-such-review",
            "JIRA_TOKEN",
            Some("c1"),
            now
        )
        .is_err());
        let other = tempfile::tempdir().unwrap();
        assert!(review_secret(&reviews, other.path(), &id, "JIRA_TOKEN", Some("c1"), now).is_err());
    }

    #[test]
    fn an_answer_names_the_tool_the_skill_and_what_the_user_chose() {
        use crate::agent::card_note::{CardNote, ReviewOutcome};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let allow = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::pysandbox::testkit::Keychain::default(),
        ));
        let reviews = super::super::review::Reviews::default();
        let now = std::time::Instant::now();
        for (tool, allow_it, want) in [
            ("skill_update", true, ReviewOutcome::Approved),
            ("skill_run", false, ReviewOutcome::Denied),
        ] {
            let preview = super::super::review::Preview {
                kind: tool.trim_start_matches("skill_").into(),
                tool: tool.into(),
                name: "jira-api".into(),
                place: "vault".into(),
                folder: ".agents/skills/jira-api".into(),
                files: vec![],
                secrets: vec![],
                folders: Vec::new(),
                hints: vec![],
                args: vec![],
                reads: vec![],
                online: false,
                was_online: false,
                info: Vec::new(),
                online_blocked: None,
                user_written: false,
                writes_data: false,
                timeout_secs: None,
                was_timeout_secs: None,
                run: None,
                script: None,
            };
            let id = reviews.submit(&root, "c1", tool, preview, None, now);
            let a = ReviewAnswer {
                id,
                chat: Some("c1".into()),
                allow: allow_it,
                always: false,
                for_chat: false,
                read_only: vec![],
                offline: false,
            };
            let got = answer_review(&reviews, &dialog(true), &allow, &root, &a, now).unwrap();
            assert_eq!(
                got.note,
                CardNote::Review {
                    tool: tool.into(),
                    name: "jira-api".into(),
                    outcome: want
                }
            );
        }
    }

    #[test]
    fn the_agent_is_told_only_with_the_feature_on_and_a_chat_named() {
        let note = crate::agent::card_note::CardNote::Secrets {
            added: vec!["K".into()],
            updated: vec![],
            not_added: vec![],
            not_updated: vec![],
            muted: false,
        };
        let none = super::super::review::Reviews::default();
        assert!(
            !tell_agent(None, "w", Some("c1"), "r1", &note, &none),
            "agent off"
        );
        // an answer that names no chat tells nobody, with or without the agent
        assert!(!tell_agent(None, "w", None, "r1", &note, &none));
    }

    #[test]
    fn an_approval_is_remembered_only_after_the_native_dialog_and_a_decline_still_approves_once() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let allow = crate::plugin_secrets::PluginSecrets::new(Box::new(
            crate::pysandbox::testkit::Keychain::default(),
        ));
        let reviews = super::super::review::Reviews::default();
        let now = std::time::Instant::now();
        let key = super::super::run_allow::key(&root, ".agents/skills/jira-sprint");
        let run = |digest: &str| {
            let preview = super::super::review::Preview {
                kind: "run".into(),
                tool: "skill_run".into(),
                name: "jira-sprint".into(),
                place: "vault".into(),
                folder: ".agents/skills/jira-sprint".into(),
                files: vec![],
                secrets: vec!["JIRA_TOKEN".into()],
                folders: Vec::new(),
                hints: vec![],
                args: vec![],
                reads: vec![],
                online: true,
                was_online: false,
                info: Vec::new(),
                online_blocked: None,
                user_written: false,
                writes_data: false,
                timeout_secs: None,
                was_timeout_secs: None,
                run: None,
                script: None,
            };
            let always = Some(super::super::run_allow::grant(
                &root,
                ".agents/skills/jira-sprint",
                "hash-1",
                &[],
            ));
            reviews.submit(&root, "c1", digest, preview, always, now)
        };
        let answer = |id: &str| ReviewAnswer {
            id: id.into(),
            chat: Some("c1".into()),
            allow: true,
            always: true,
            for_chat: false,
            read_only: vec![],
            offline: false,
        };
        // declined: the run is approved this once, nothing is remembered
        let no = dialog(false);
        let id = run("aaaa1111");
        assert!(
            !answer_review(&reviews, &no, &allow, &root, &answer(&id), now)
                .unwrap()
                .recorded
        );
        assert!(reviews
            .consume(&root, "aaaa1111", Some("c1"), now)
            .is_some());
        assert!(super::super::trust::trust_of(&allow, &key, Some("hash-1"))
            .0
            .is_some());
        // confirmed: remembered, and the dialog said the skill uses the network
        let yes = dialog(true);
        let id = run("bbbb2222");
        assert!(
            answer_review(&reviews, &yes, &allow, &root, &answer(&id), now)
                .unwrap()
                .recorded
        );
        assert!(super::super::trust::trust_of(&allow, &key, Some("hash-1"))
            .0
            .is_none());
        let said = yes.1.lock().unwrap()[0].clone();
        assert!(said.contains("network"), "{said}");
        assert!(
            said.starts_with(
                "Allow \"jira-sprint\" to use \"JIRA_TOKEN\" on every run, with any arguments and any vault files, until it changes?"
            ),
            "{said}"
        );
    }

    /// The whole path of a secret a skill's review card names: the card opens the window for a
    /// name it shows, the value is saved for the chat's project P, and a run in another project Q
    /// (or one with no known project) is refused it, by the same lookup the runs use.
    #[test]
    fn a_secret_saved_from_a_skill_review_in_chat_p_is_refused_in_project_q() {
        use super::super::review::{Preview, Reviews};
        use crate::plugin_secrets::PluginSecrets;
        use crate::pysandbox::secrets::CONSUMER;
        use crate::pysandbox::testkit::Keychain;
        use crate::secret_entry::{Ctx, Entries, Purpose, Request};
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        let reviews = Reviews::default();
        let now = std::time::Instant::now();
        let preview = Preview {
            kind: "create".into(),
            tool: "skill_create".into(),
            name: "x".into(),
            place: "vault".into(),
            folder: ".agents/skills/x".into(),
            files: vec![],
            secrets: vec!["JIRA_TOKEN".into()],
            folders: Vec::new(),
            hints: vec![],
            args: vec![],
            reads: vec![],
            online: false,
            was_online: false,
            info: Vec::new(),
            online_blocked: None,
            user_written: false,
            writes_data: false,
            timeout_secs: None,
            was_timeout_secs: None,
            run: None,
            script: None,
        };
        let id = reviews.submit(&root, "c1", "aaaa0000", preview, None, now);
        let name = review_secret(&reviews, &root, &id, "JIRA_TOKEN", Some("c1"), now).unwrap();
        // what `skills_open_secret_entry` registers: the chat's project, not every project
        let (p, q) = ("/vault/P", "/vault/Q");
        let entries = Entries::default();
        entries.register(
            "secret-entry-1".into(),
            Request {
                name: Some(name),
                suggested: None,
                purpose: Purpose::Agent {
                    project: Some(p.into()),
                },
                opener: "main".into(),
                prefill: None,
                done: Box::new(|_| {}),
            },
        );
        let store = PluginSecrets::new(Box::new(Keychain::default()));
        let yes = dialog(true);
        let ctx = Ctx {
            store: &store,
            confirm: &yes,
            agent: Some(&CONSUMER),
            feature_set: &|_, _, _| Err("not a feature".into()),
            failed: &|_, _| {},
        };
        entries
            .submit("secret-entry-1", None, Some(SENTINEL.into()), &ctx)
            .unwrap();
        let names = vec!["JIRA_TOKEN".to_string()];
        let refused = |project: Option<&str>| {
            store
                .values_for(&CONSUMER, project, &names)
                .unwrap()
                .refused
        };
        assert!(refused(Some(p)).is_empty());
        assert_eq!(refused(Some(q)), names, "another project is refused");
        assert_eq!(refused(None), names, "an unknown project is refused");
        assert_eq!(
            store.names_granted_in(&CONSUMER, Some(q)).unwrap(),
            Vec::<String>::new()
        );
        // the dialog named the project's folder and no value
        let asked = yes.1.lock().unwrap()[0].clone();
        assert!(
            asked.contains("in \"P\"") && !asked.contains(SENTINEL),
            "{asked}"
        );
    }
}
