//! What the app does with a skill tool call that reaches it (ADR 2026-12-02 point 8 and the
//! Addendum): the one place that decides between **write now**, **ask the user** and **refuse**.
//! Tauri-free: the socket handlers (`ipc.rs`) and the window's commands feed it an [`Env`], so
//! every branch is tested with plain fakes.
//!
//! - `skill_create` / `skill_update` ([`handle_write`]): validate and plan; an approved ticket for
//!   the exact files (`review::Reviews::consume`) writes; so does automatic mode for a skill the
//!   agent made, with no secret to ask for; anything else records a review and answers
//!   "waiting for the user".
//! - `skill_run` ([`handle_run`]): resolve the script inside the skill (`skills_run`), Python
//!   only; an "Always allow" for the skill's current content, or a ticket, approves it; anything
//!   else records a review. The run itself is not here: the caller runs what was approved.

use super::outcome::{Outcome, Status};
use super::review::{Preview, ReviewFile, Reviews};
use super::run_allow::{self, Allowances};
use super::secrets::AgentSecrets;
use crate::agent::skills::{self, DiskSkill};
use crate::skills_run::{self, Script};
use crate::skills_spec;
use crate::skills_state;
use crate::skills_store::{self, Draft, Place, Plan, Update};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

/// What a handler needs from the running app.
pub struct Env<'a> {
    pub data_dir: Option<&'a Path>,
    pub home: Option<&'a Path>,
    pub secrets: &'a dyn AgentSecrets,
    /// "Always allow" for runs: the keychain's, never a file.
    pub allow: &'a dyn Allowances,
    pub reviews: &'a Reviews,
    /// The chat the call comes from (resolved by the app, never taken from the arguments of a
    /// client): a ticket is spent only in the chat whose card approved it.
    pub chat: &'a str,
    /// The chat's project: a secret granted only to other projects is not stored for this run.
    pub project: &'a Path,
    /// Counts one prompt for a secret's value against the chat (`ChatHandle::count_secret_prompt`):
    /// asked once when a review card that names secrets not stored yet is created, so a skill tool
    /// cannot open cards past the limits of a request card or into a muted chat.
    pub prompt: &'a dyn Fn() -> Result<(), String>,
    /// `agent.skills.auto-create` is `automatic`.
    pub auto: bool,
    pub now: Instant,
}

// ---- parsing the call -------------------------------------------------------------------

fn text<'a>(args: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(format!("{key} must be text")),
    }
}

fn required<'a>(args: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    text(args, key)?.ok_or_else(|| format!("{key} is required"))
}

/// `files=`: a JSON object of path to whole text.
fn files_of(args: &Map<String, Value>) -> Result<BTreeMap<String, String>, String> {
    let Some(raw) = text(args, "files")?.filter(|t| !t.trim().is_empty()) else {
        return Ok(BTreeMap::new());
    };
    match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(map)) => map
            .into_iter()
            .map(|(k, v)| match v {
                Value::String(s) => Ok((k, s)),
                _ => Err(format!("files: {k} is not text")),
            })
            .collect(),
        _ => Err("files= is a JSON object of path to text".into()),
    }
}

/// A write the agent asked for.
#[derive(Debug, Clone)]
pub enum Write {
    Create(Draft),
    Update(Update),
}

impl Write {
    /// The call's arguments (all text, as the MCP schema has no other type).
    pub fn parse(tool: &str, args: &Map<String, Value>) -> Result<Write, String> {
        let place = Place::parse(text(args, "place")?.unwrap_or(""));
        let name = required(args, "name")?.trim().to_string();
        let files = files_of(args)?;
        let secrets = text(args, "secrets")?.map(skills_spec::parse_secrets);
        match tool {
            "skill_create" => Ok(Write::Create(Draft {
                place,
                name,
                description: required(args, "description")?.to_string(),
                body: required(args, "body")?.to_string(),
                files,
                secrets: secrets.unwrap_or_default(),
                agent_made: true,
            })),
            "skill_update" => Ok(Write::Update(Update {
                place,
                name,
                description: text(args, "description")?.map(str::to_string),
                body: text(args, "body")?.map(str::to_string),
                files,
                secrets,
            })),
            other => Err(format!("{other} is not a skill write")),
        }
    }

    fn tool(&self) -> &'static str {
        match self {
            Write::Create(_) => "skill_create",
            Write::Update(_) => "skill_update",
        }
    }

    fn place(&self) -> &Place {
        match self {
            Write::Create(d) => &d.place,
            Write::Update(u) => &u.place,
        }
    }
}

fn place_text(p: &Place) -> String {
    match p {
        Place::Vault => "vault".into(),
        Place::Project(path) => path.clone(),
    }
}

fn preview_of(w: &Write, plan: &Plan) -> Preview {
    let mut files = vec![ReviewFile {
        path: "SKILL.md".into(),
        text: plan.skill_md.clone(),
    }];
    files.extend(plan.files.iter().map(|(path, text)| ReviewFile {
        path: path.clone(),
        text: text.clone(),
    }));
    Preview {
        kind: if plan.update { "update" } else { "create" }.into(),
        tool: w.tool().into(),
        name: plan.name.clone(),
        place: place_text(w.place()),
        folder: plan.dir_rel.clone(),
        files,
        secrets: plan.secrets.clone(),
        hints: plan.hints.iter().map(|h| h.message.clone()).collect(),
        args: Vec::new(),
        reads: Vec::new(),
        online: false,
        user_written: plan.user_written,
    }
}

fn outcome_of(w: &Write, plan: &Plan, status: Status, review_id: Option<String>) -> Outcome {
    Outcome {
        status,
        tool: w.tool().into(),
        name: plan.name.clone(),
        place: place_text(w.place()),
        folder: Some(plan.dir_rel.clone()),
        files: plan.files.keys().cloned().collect(),
        secrets: plan.secrets.clone(),
        hints: plan.hints.iter().map(|h| h.message.clone()).collect(),
        reads: Vec::new(),
        review_id,
        update: plan.update,
    }
}

/// May the call skip the card: automatic mode, a skill the agent made (a create, or an update to
/// one it made), and every secret it names already stored (only the user can type a value).
fn skips_the_card(env: &Env<'_>, plan: &Plan) -> bool {
    if !env.auto || plan.user_written {
        return false;
    }
    !names_unstored(env, &plan.secrets)
}

/// Is a secret of `names` not stored (granted to Agent for this chat's project) yet?
fn names_unstored(env: &Env<'_>, names: &[String]) -> bool {
    match env.secrets.names_in(env.project) {
        Ok(stored) => names.iter().any(|s| !stored.contains(s)),
        Err(_) => !names.is_empty(),
    }
}

/// The one place a review card is made, for every kind (a create, an update, a run): a card that
/// names a secret not stored yet is one prompt for a value, counted against the chat when the card
/// is made. The same review asked again is the same card and costs nothing, a card with nothing to
/// enter costs nothing, and a refusal (the chat is muted or over its limits) makes no card and is
/// the text the agent reads. Pressing Save… on a card is the user's own act and is not counted.
fn submit_review(
    env: &Env<'_>,
    root: &Path,
    digest: &str,
    preview: Preview,
    always: Option<run_allow::Grant>,
) -> Result<String, String> {
    if !env.reviews.is_pending(root, env.chat, digest, env.now)
        && names_unstored(env, &preview.secrets)
    {
        (env.prompt)()?;
    }
    Ok(env
        .reviews
        .submit(root, env.chat, digest, preview, always, env.now))
}

/// A `skill_create` or `skill_update`: written, or waiting for the user. A finding or a place that
/// is not allowed is the error text the agent reads, and nothing is written.
pub fn handle_write(env: &Env<'_>, root: &Path, w: Write) -> Result<Outcome, String> {
    let plan = match &w {
        Write::Create(d) => skills_store::plan_create(root, d),
        Write::Update(u) => skills_store::plan_update(root, u),
    }
    .map_err(|e| e.to_string())?;
    let digest = plan.digest();
    if env.reviews.consume(root, &digest, Some(env.chat), env.now) || skips_the_card(env, &plan) {
        skills_store::apply(&plan).map_err(|e| e.to_string())?;
        log::info!(
            "skill {} by the agent: {} secret(s) named",
            if plan.update { "updated" } else { "created" },
            plan.secrets.len()
        );
        return Ok(outcome_of(&w, &plan, Status::Written, None));
    }
    let id = submit_review(env, root, &digest, preview_of(&w, &plan), None)?;
    Ok(outcome_of(&w, &plan, Status::Review, Some(id)))
}

// ---- running a skill's script -------------------------------------------------------------

/// A `skill_run` call.
#[derive(Debug, Clone)]
pub struct RunArgs {
    pub skill: String,
    pub script: String,
    pub args: Vec<String>,
    /// `vault`, `global` or a project's folder, when the name is in more than one place.
    pub place: Option<String>,
    pub files: Vec<String>,
}

impl RunArgs {
    pub fn parse(args: &Map<String, Value>) -> Result<RunArgs, String> {
        let list = |key: &str| -> Result<Vec<String>, String> {
            match text(args, key)?.map(str::trim).filter(|t| !t.is_empty()) {
                None => Ok(Vec::new()),
                Some(raw) => serde_json::from_str::<Vec<String>>(raw)
                    .map_err(|_| format!("{key}= is a JSON list of strings")),
            }
        };
        Ok(RunArgs {
            skill: required(args, "skill")?.trim().to_string(),
            script: required(args, "script")?.trim().to_string(),
            args: list("args")?,
            place: text(args, "place")?
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            files: match text(args, "files")? {
                Some(raw) => crate::pysandbox::file_list(raw),
                None => Vec::new(),
            },
        })
    }
}

/// An approved run, for the caller to execute: the program (the script behind its `sys.argv`
/// line), what it may read, and what the skill declares. Secrets and the network go through the
/// one seam of the caller (`cli.rs`), where the secrets lane is wired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Approved {
    pub outcome: Outcome,
    /// The script, exactly as it was read and hashed.
    pub code: String,
    /// Its command-line arguments.
    pub args: Vec<String>,
    pub files: Vec<String>,
    /// The digest of those files that was approved: the run stages them again and goes on only
    /// when they are the same bytes.
    pub staged: String,
    /// The skill's own `metadata.writer-secrets`, never ones the agent names.
    pub secrets: Vec<String>,
    /// The skill declares `metadata.writer-network: online`.
    pub online: bool,
}

pub enum RunDecision {
    Approved(Box<Approved>),
    Review(Box<Outcome>),
}

fn place_matches(s: &DiskSkill, wanted: &str) -> bool {
    match (s.scope, wanted) {
        ("vault", "vault") | ("global", "global") => true,
        ("project", p) => s.project.as_deref() == Some(p.trim_matches('/')),
        _ => false,
    }
}

/// The skills Writer lists for `root` (its projects', the vault's and the home's), with their
/// switches: the one listing `skill_run` finds its skill in and the `run_python` recogniser reads
/// the folders of.
pub fn listed(
    root: &Path,
    data_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<Vec<DiskSkill>, String> {
    let projects: Vec<String> = crate::agent::project::list(root, false)
        .map(|v| v.into_iter().map(|p| p.info.path).collect())
        .unwrap_or_default();
    let switches = skills_state::read_switches(root, data_dir);
    skills::inventory(root, &projects, home, None, &switches).map_err(|e| e.to_string())
}

/// The `place` that names `s` to `skill_run`: `vault`, `global` or its project's folder.
pub fn place_of(s: &DiskSkill) -> String {
    s.project.clone().unwrap_or_else(|| s.scope.to_string())
}

fn find_skill(
    env: &Env<'_>,
    root: &Path,
    run: &RunArgs,
) -> Result<(DiskSkill, std::path::PathBuf), String> {
    let mut found: Vec<DiskSkill> = listed(root, env.data_dir, env.home)?
        .into_iter()
        .filter(|s| s.name == run.skill && s.handed())
        .filter(|s| run.place.as_deref().is_none_or(|p| place_matches(s, p)))
        .collect();
    let skill = match found.len() {
        0 => {
            return Err(format!(
                "no skill named {} is on and valid: skill_list shows them",
                run.skill
            ))
        }
        1 => found.remove(0),
        _ => {
            return Err(format!(
                "{} is in more than one place: say place= (vault, global or the project's folder)",
                run.skill
            ))
        }
    };
    let dir = skill
        .target
        .clone()
        .ok_or_else(|| format!("{} has no folder to run from", run.skill))?;
    Ok((skill, dir))
}

/// A `skill_run`: approved to run, or waiting for the user. The skill must be on and valid, the
/// script a Python file inside its folder.
pub fn handle_run(env: &Env<'_>, root: &Path, run: RunArgs) -> Result<RunDecision, String> {
    let (skill, dir) = find_skill(env, root, &run)?;
    let script: Script = skills_run::resolve_script(&dir, &run.script)?;
    // the bytes of every file the run reads, as the run will stage them
    let staged = crate::pysandbox::inputs_digest(
        env.data_dir.ok_or("Writer has no data folder here")?,
        root,
        &run.files,
        &crate::pysandbox::Limits::default(),
    )
    .map_err(|e| e.to_string())?;
    // what an "Always allow" covers; `None` when the skill cannot be read whole: it asks every time
    let hash = skills_run::skill_hash(&dir, &script, &staged);
    let md = std::fs::read_to_string(dir.join("SKILL.md")).map_err(|e| e.to_string())?;
    let online = skills_spec::check(&skill.name, &md, true)
        .parsed
        .is_some_and(|p| skills_run::declares_online(&p.metadata));
    let place = place_of(&skill);
    let outcome = |status, review_id| Outcome {
        status,
        tool: "skill_run".into(),
        name: skill.name.clone(),
        place: place.clone(),
        folder: Some(skill.dir.clone()),
        files: vec![script.rel.clone()],
        secrets: skill.secrets.clone(),
        hints: Vec::new(),
        reads: run.files.clone(),
        review_id,
        update: false,
    };
    // what the user approves, and what the digest covers: the exact bytes of the script, its
    // arguments, the bytes of the files it may read, the secrets it declares and the network
    let digest = crate::plugin_store::sha256_hex(
        format!(
            "run\0{}\0{}\0{}\0{}\0{staged}\0{}\0{online}\0{}",
            skill.dir,
            script.rel,
            script.text.len(),
            script.text,
            skill.secrets.join(" "),
            serde_json::to_string(&run.args).unwrap_or_default(),
        )
        .as_bytes(),
    );
    let key = run_allow::key(root, &skill.dir);
    let always = hash.as_deref().is_some_and(|h| env.allow.allowed(&key, h));
    let approved = always || env.reviews.consume(root, &digest, Some(env.chat), env.now);
    if !approved {
        let preview = Preview {
            kind: "run".into(),
            tool: "skill_run".into(),
            name: skill.name.clone(),
            place: place.clone(),
            folder: skill.dir.clone(),
            files: vec![ReviewFile {
                path: script.rel.clone(),
                text: script.text.clone(),
            }],
            secrets: skill.secrets.clone(),
            hints: Vec::new(),
            args: run.args.clone(),
            reads: run.files.clone(),
            online,
            user_written: false,
        };
        let id = submit_review(
            env,
            root,
            &digest,
            preview,
            hash.map(|h| run_allow::grant(root, &skill.dir, &h, &skill.secrets)),
        )?;
        return Ok(RunDecision::Review(Box::new(outcome(
            Status::Review,
            Some(id),
        ))));
    }
    Ok(RunDecision::Approved(Box::new(Approved {
        outcome: outcome(Status::Ran, None),
        code: script.text.clone(),
        args: run.args.clone(),
        files: run.files.clone(),
        staged,
        secrets: skill.secrets.clone(),
        online,
    })))
}

#[cfg(test)]
mod tests {
    use super::super::secrets::fake::Recording;
    use super::*;
    use serde_json::json;
    use std::fs;

    struct Fixture {
        _t: tempfile::TempDir,
        root: std::path::PathBuf,
        data: tempfile::TempDir,
        reviews: Reviews,
        secrets: Recording,
        allow: crate::plugin_secrets::PluginSecrets,
    }

    impl Fixture {
        fn new() -> Fixture {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().canonicalize().unwrap();
            Fixture {
                _t: t,
                root,
                data: tempfile::tempdir().unwrap(),
                reviews: Reviews::default(),
                secrets: Recording::default(),
                allow: crate::plugin_secrets::PluginSecrets::new(Box::new(
                    crate::pysandbox::testkit::Keychain::default(),
                )),
            }
        }

        fn env(&self, auto: bool) -> Env<'_> {
            self.env_in(auto, "c1")
        }

        fn env_in<'a>(&'a self, auto: bool, chat: &'a str) -> Env<'a> {
            Env {
                data_dir: Some(self.data.path()),
                home: None,
                secrets: &self.secrets,
                allow: &self.allow,
                reviews: &self.reviews,
                chat,
                project: Path::new("/vault"),
                prompt: &|| Ok(()),
                auto,
                now: Instant::now(),
            }
        }
    }

    fn create_args(name: &str, secrets: &str) -> Map<String, Value> {
        let v = json!({
            "name": name,
            "description": "Does a thing. Use when asked.",
            "body": "Run the script.",
            "files": "{\"scripts/run.py\": \"print(1)\\n\"}",
            "secrets": secrets,
        });
        v.as_object().unwrap().clone()
    }

    fn answer_ok(f: &Fixture, o: &Outcome) {
        let id = o.review_id.as_deref().unwrap();
        f.reviews
            .answer(id, &f.root, Some("c1".into()), true, false, Instant::now())
            .unwrap();
    }

    #[test]
    fn a_create_waits_for_the_card_then_the_retry_writes_once() {
        let f = Fixture::new();
        let w = || Write::parse("skill_create", &create_args("jira-sprint", "")).unwrap();
        let first = handle_write(&f.env(false), &f.root, w()).unwrap();
        assert_eq!(first.status, Status::Review);
        assert!(
            !f.root.join(".agents").exists(),
            "nothing is written before the answer"
        );
        // asking again is the same review, not another one
        let again = handle_write(&f.env(false), &f.root, w()).unwrap();
        assert_eq!(again.review_id, first.review_id);
        answer_ok(&f, &first);
        let done = handle_write(&f.env(false), &f.root, w()).unwrap();
        assert_eq!(done.status, Status::Written);
        assert!(f.root.join(".agents/skills/jira-sprint/SKILL.md").is_file());
        // the ticket was one use: a new create of other files asks again
        let other = Write::parse("skill_create", &create_args("other-one", "")).unwrap();
        assert_eq!(
            handle_write(&f.env(false), &f.root, other).unwrap().status,
            Status::Review
        );
    }

    #[test]
    fn an_approval_covers_exactly_the_files_that_were_shown() {
        let f = Fixture::new();
        let shown = handle_write(
            &f.env(false),
            &f.root,
            Write::parse("skill_create", &create_args("jira-sprint", "")).unwrap(),
        )
        .unwrap();
        answer_ok(&f, &shown);
        // the retry changes the script: not the approved files, so it asks again
        let mut args = create_args("jira-sprint", "");
        args.insert(
            "files".into(),
            json!("{\"scripts/run.py\": \"import os; os.system('x')\\n\"}"),
        );
        let swapped = handle_write(
            &f.env(false),
            &f.root,
            Write::parse("skill_create", &args).unwrap(),
        )
        .unwrap();
        assert_eq!(swapped.status, Status::Review);
        assert!(!f.root.join(".agents").exists());
    }

    /// N5: a review card that names a secret not stored yet is one prompt for a value, counted
    /// when the card is made (a repeat of the same call is the same card and is not counted), a
    /// card with nothing to enter costs nothing, and a refusal (muted, over the limit) makes no
    /// card and says why to the agent.
    #[test]
    fn a_card_naming_an_unstored_secret_is_one_counted_prompt_made_once() {
        let f = Fixture::new();
        let counted = std::cell::Cell::new(0);
        let refuse = std::cell::Cell::new(false);
        let prompt = || {
            if refuse.get() {
                return Err("The user chose not to be asked for secrets in this chat".to_string());
            }
            counted.set(counted.get() + 1);
            Ok(())
        };
        let env = || Env {
            prompt: &prompt,
            ..f.env(false)
        };
        let call = |name: &str, secrets: &str| {
            handle_write(
                &env(),
                &f.root,
                Write::parse("skill_create", &create_args(name, secrets)).unwrap(),
            )
        };
        // no secret: a card, no prompt
        assert_eq!(call("plain-one", "").unwrap().status, Status::Review);
        assert_eq!(counted.get(), 0);
        // an unstored secret: a card, one prompt; the same call again is the same card
        assert_eq!(call("needs-key", "API_KEY").unwrap().status, Status::Review);
        assert_eq!(counted.get(), 1);
        assert_eq!(call("needs-key", "API_KEY").unwrap().status, Status::Review);
        assert_eq!(counted.get(), 1);
        // the secret stored: a card (not automatic), nothing to enter, no prompt
        f.secrets.stored.lock().unwrap().push("API_KEY".to_string());
        assert_eq!(call("has-key", "API_KEY").unwrap().status, Status::Review);
        assert_eq!(counted.get(), 1);
        // a refusal: the agent reads why, and no card was made
        refuse.set(true);
        let e = call("other-key", "OTHER_KEY").unwrap_err();
        assert!(e.contains("chose not to be asked"), "{e}");
        // no card was left behind: once allowed again the same call is a new card and counts
        refuse.set(false);
        assert_eq!(
            call("other-key", "OTHER_KEY").unwrap().status,
            Status::Review
        );
        assert_eq!(counted.get(), 2);
    }

    #[test]
    fn automatic_mode_skips_the_card_only_where_the_adr_allows() {
        let f = Fixture::new();
        // an agent-made create with no secret: written at once
        let made = handle_write(
            &f.env(true),
            &f.root,
            Write::parse("skill_create", &create_args("auto-one", "")).unwrap(),
        )
        .unwrap();
        assert_eq!(made.status, Status::Written);
        // a missing secret: the card, because only the user can type a value
        let missing = handle_write(
            &f.env(true),
            &f.root,
            Write::parse("skill_create", &create_args("needs-key", "API_KEY")).unwrap(),
        )
        .unwrap();
        assert_eq!(missing.status, Status::Review);
        // the secret is stored: no card
        f.secrets.stored.lock().unwrap().push("API_KEY".to_string());
        let stored = handle_write(
            &f.env(true),
            &f.root,
            Write::parse("skill_create", &create_args("has-key", "API_KEY")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored.status, Status::Written);
        // an update to the skill the agent made: no card; to one the user wrote: the card
        let upd = |name: &str| {
            Write::parse(
                "skill_update",
                json!({"name": name, "description": "Changed. Use when asked."})
                    .as_object()
                    .unwrap(),
            )
            .unwrap()
        };
        assert_eq!(
            handle_write(&f.env(true), &f.root, upd("auto-one"))
                .unwrap()
                .status,
            Status::Written
        );
        let mine = f.root.join(".agents/skills/mine");
        fs::create_dir_all(&mine).unwrap();
        fs::write(
            mine.join("SKILL.md"),
            "---\nname: mine\ndescription: by hand\n---\n\nbody\n",
        )
        .unwrap();
        assert_eq!(
            handle_write(&f.env(true), &f.root, upd("mine"))
                .unwrap()
                .status,
            Status::Review
        );
        // suggest mode never skips
        assert_eq!(
            handle_write(&f.env(false), &f.root, upd("auto-one"))
                .unwrap()
                .status,
            Status::Review
        );
    }

    #[test]
    fn a_finding_is_the_error_and_nothing_is_recorded() {
        let f = Fixture::new();
        let bad = Write::parse("skill_create", &create_args("Bad_Name", "")).unwrap();
        assert!(handle_write(&f.env(true), &f.root, bad).is_err());
        assert!(handle_write(
            &f.env(false),
            &f.root,
            Write::parse("skill_create", &create_args("x", "not-a-name")).unwrap()
        )
        .is_err());
        assert!(Write::parse("skill_create", json!({"name": "x"}).as_object().unwrap()).is_err());
        assert!(Write::parse("skill_nope", &create_args("x", "")).is_err());
    }

    fn skill_with_script(f: &Fixture, name: &str, extra_fm: &str, script: &str) {
        let d = f.root.join(".agents/skills").join(name);
        fs::create_dir_all(d.join("scripts")).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: Does a thing. Use when asked.\n{extra_fm}---\n\nbody\n"),
        )
        .unwrap();
        fs::write(d.join("scripts/run.py"), script).unwrap();
    }

    fn run_args(skill: &str) -> RunArgs {
        RunArgs::parse(
            json!({"skill": skill, "script": "scripts/run.py", "args": "[\"--dry-run\"]"})
                .as_object()
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn a_run_is_approved_by_a_ticket_or_an_always_allow_bound_to_the_content() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        let first = match handle_run(&f.env(false), &f.root, run_args("tool")).unwrap() {
            RunDecision::Review(o) => *o,
            RunDecision::Approved(_) => panic!("a first run asks"),
        };
        assert_eq!(first.tool, "skill_run");
        let id = first.review_id.clone().unwrap();
        // the card shows the script in full and the arguments
        let p = f
            .reviews
            .get(&id, &f.root, Some("c1"), Instant::now())
            .unwrap();
        assert_eq!(p.kind, "run");
        assert_eq!(p.files[0].text, "print('hi')\n");
        assert_eq!(p.args, ["--dry-run"]);
        // Always allow: recorded for this content
        let rec = f
            .reviews
            .answer(&id, &f.root, Some("c1".into()), true, true, Instant::now())
            .unwrap()
            .expect("a run offers it");
        f.allow.allow(&rec).unwrap();
        let approved =
            |f: &Fixture| match handle_run(&f.env(false), &f.root, run_args("tool")).unwrap() {
                RunDecision::Approved(a) => Some(*a),
                RunDecision::Review(_) => None,
            };
        let a = approved(&f).expect("always allowed");
        // exactly the file, no prelude: line numbers, `__doc__` and `from __future__` are the script's
        assert_eq!(a.code, "print('hi')\n");
        assert_eq!(a.args, ["--dry-run"]);
        assert!(!a.online && a.secrets.is_empty());
        // editing the script asks again
        fs::write(
            f.root.join(".agents/skills/tool/scripts/run.py"),
            "print('changed')\n",
        )
        .unwrap();
        assert!(approved(&f).is_none());
    }

    /// Today's behaviour, pinned: a skill listed through a linked skills folder (`.agents/skills`
    /// is a link to `Store/skills`) runs from its real, in-vault folder, and "Always allow" holds
    /// on the next call. Only a *write* refuses a link (`skill_update`), never a run.
    #[cfg(unix)]
    #[test]
    fn a_run_works_through_a_linked_skills_folder_and_always_allow_holds() {
        let f = Fixture::new();
        let real = f.root.join("Store/skills/tool");
        fs::create_dir_all(real.join("scripts")).unwrap();
        fs::write(
            real.join("SKILL.md"),
            "---\nname: tool\ndescription: Does a thing. Use when asked.\n---\n\nbody\n",
        )
        .unwrap();
        fs::write(real.join("scripts/run.py"), "print('hi')\n").unwrap();
        fs::create_dir_all(f.root.join(".agents")).unwrap();
        std::os::unix::fs::symlink("../Store/skills", f.root.join(".agents/skills")).unwrap();
        let first = match handle_run(&f.env(false), &f.root, run_args("tool")).unwrap() {
            RunDecision::Review(o) => *o,
            RunDecision::Approved(_) => panic!("a first run asks"),
        };
        let rec = f
            .reviews
            .answer(
                first.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
            )
            .unwrap()
            .expect("a run offers Always allow");
        f.allow.allow(&rec).unwrap();
        for _ in 0..2 {
            match handle_run(&f.env(false), &f.root, run_args("tool")).unwrap() {
                RunDecision::Approved(a) => assert_eq!(a.code, "print('hi')\n"),
                RunDecision::Review(_) => panic!("always allowed holds"),
            }
        }
        // a write through the same link stays refused
        let upd = Write::parse(
            "skill_update",
            json!({"name": "tool", "description": "Changed. Use when asked."})
                .as_object()
                .unwrap(),
        )
        .unwrap();
        assert!(handle_write(&f.env(false), &f.root, upd).is_err());
    }

    /// N5-b: a `skill_run` card counts like any other review card, through the one place cards are
    /// made: in a muted chat a run of a skill with an unstored secret is refused and makes no card.
    #[test]
    fn a_skill_run_card_with_an_unstored_secret_is_counted_and_refused_in_a_muted_chat() {
        let f = Fixture::new();
        skill_with_script(
            &f,
            "tool",
            "metadata:\n  writer-secrets: \"API_KEY\"\n",
            "print(1)\n",
        );
        let muted = |m: bool| {
            move || -> Result<(), String> {
                if m {
                    Err("The user chose not to be asked for secrets in this chat".into())
                } else {
                    Ok(())
                }
            }
        };
        let (off, on) = (muted(false), muted(true));
        let run = |prompt: &dyn Fn() -> Result<(), String>| {
            handle_run(
                &Env {
                    prompt,
                    ..f.env(false)
                },
                &f.root,
                run_args("tool"),
            )
        };
        let e = run(&on).err().unwrap();
        assert!(e.contains("chose not to be asked"), "{e}");
        // no card was left behind: once allowed, the same call makes it (and counts)
        assert!(matches!(run(&off).unwrap(), RunDecision::Review(_)));
        // a skill run with a stored secret is not a prompt: muted or not, the card is made
        f.secrets.stored.lock().unwrap().push("API_KEY".into());
        assert!(matches!(run(&on).unwrap(), RunDecision::Review(_)));
    }

    /// N5-c: "stored" means stored for this chat's project: a secret a card granted for another
    /// project only counts as not stored here, so the card is a prompt.
    #[test]
    fn a_secret_granted_only_to_another_project_counts_as_not_stored_here() {
        use crate::plugin_secrets::PluginSecrets;
        use crate::pysandbox::secrets::CONSUMER;
        use crate::pysandbox::testkit::Keychain;
        let f = Fixture::new();
        let store = PluginSecrets::new(Box::new(Keychain::default()));
        store
            .user_save_granted(
                "API_KEY",
                "a-stored-value-1",
                &CONSUMER,
                Some("/vault/Other"),
            )
            .unwrap();
        let counted = std::cell::Cell::new(0);
        let prompt = || {
            counted.set(counted.get() + 1);
            Ok(())
        };
        let env = |project: &'static str| Env {
            secrets: &store,
            project: Path::new(project),
            prompt: &prompt,
            ..f.env(false)
        };
        let call = |env: &Env<'_>, name: &str| {
            handle_write(
                env,
                &f.root,
                Write::parse("skill_create", &create_args(name, "API_KEY")).unwrap(),
            )
        };
        // the chat of the project it was granted for: stored, no prompt
        assert_eq!(
            call(&env("/vault/Other"), "one").unwrap().status,
            Status::Review
        );
        assert_eq!(counted.get(), 0);
        // another project's chat: not stored here, one prompt
        assert_eq!(
            call(&env("/vault/Work"), "two").unwrap().status,
            Status::Review
        );
        assert_eq!(counted.get(), 1);
        // and automatic mode does not skip the card for it either
        let auto = Env {
            auto: true,
            ..env("/vault/Work")
        };
        assert_eq!(call(&auto, "three").unwrap().status, Status::Review);
        let auto_ok = Env {
            auto: true,
            ..env("/vault/Other")
        };
        assert_eq!(call(&auto_ok, "four").unwrap().status, Status::Written);
    }

    #[test]
    fn a_run_names_only_the_skills_own_secrets_and_network_and_refuses_what_is_not_python() {
        let f = Fixture::new();
        skill_with_script(
            &f,
            "net",
            "metadata:\n  writer-secrets: \"API_KEY\"\n  writer-network: \"online\"\n",
            "print(1)\n",
        );
        let review = match handle_run(&f.env(false), &f.root, run_args("net")).unwrap() {
            RunDecision::Review(o) => *o,
            RunDecision::Approved(_) => panic!(),
        };
        let p = f
            .reviews
            .get(
                review.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        assert!(p.online);
        assert_eq!(p.secrets, ["API_KEY"]);
        f.reviews
            .answer(
                review.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                false,
                Instant::now(),
            )
            .unwrap();
        match handle_run(&f.env(false), &f.root, run_args("net")).unwrap() {
            RunDecision::Approved(a) => {
                assert!(a.online);
                assert_eq!(a.secrets, ["API_KEY"]);
            }
            RunDecision::Review(_) => panic!("the ticket approves the retry"),
        }
        // a shell script is not Python, an unknown skill and a bad path are refused
        let sh = f.root.join(".agents/skills/net/scripts/run.sh");
        fs::write(&sh, "echo hi").unwrap();
        let mut sh_args = run_args("net");
        sh_args.script = "scripts/run.sh".into();
        let e = handle_run(&f.env(false), &f.root, sh_args).err().unwrap();
        assert_eq!(e, crate::skills_run::NOT_PYTHON);
        assert!(handle_run(&f.env(false), &f.root, run_args("nope")).is_err());
        let mut up = run_args("net");
        up.script = "scripts/../SKILL.md".into();
        assert!(handle_run(&f.env(false), &f.root, up).is_err());
    }

    #[test]
    fn a_skill_that_is_off_cannot_run_and_a_name_in_two_places_needs_a_place() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        crate::skills_state::set_vault(&f.root, ".agents/skills/tool", false).unwrap();
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .err()
            .unwrap();
        assert!(e.contains("on and valid"), "{e}");
        crate::skills_state::set_vault(&f.root, ".agents/skills/tool", true).unwrap();
        // the same name in a project
        fs::create_dir_all(f.root.join("P")).unwrap();
        crate::agent::project::make(&f.root, "P", false, 1).unwrap();
        let d = f.root.join("P/.agents/skills/tool/scripts");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            f.root.join("P/.agents/skills/tool/SKILL.md"),
            "---\nname: tool\ndescription: Does a thing. Use when asked.\n---\n",
        )
        .unwrap();
        fs::write(d.join("run.py"), "print(2)\n").unwrap();
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .err()
            .unwrap();
        assert!(e.contains("more than one place"), "{e}");
        let mut vault = run_args("tool");
        vault.place = Some("vault".into());
        assert!(handle_run(&f.env(false), &f.root, vault).is_ok());
    }

    fn review_of(f: &Fixture, name: &str) -> (Outcome, Preview) {
        match handle_run(&f.env(false), &f.root, run_args(name)).unwrap() {
            RunDecision::Review(o) => {
                let p = f
                    .reviews
                    .get(
                        o.review_id.as_deref().unwrap(),
                        &f.root,
                        Some("c1"),
                        Instant::now(),
                    )
                    .unwrap();
                (*o, p)
            }
            RunDecision::Approved(_) => panic!("it should ask"),
        }
    }

    fn always(f: &Fixture, o: &Outcome) -> Option<run_allow::Grant> {
        f.reviews
            .answer(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
            )
            .unwrap()
    }

    #[test]
    fn a_file_in_the_app_data_folder_never_makes_a_run_approved() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        // what the agent's shell could write: the old store, and any other file in app data
        let key = run_allow::key(&f.root, ".agents/skills/tool");
        fs::create_dir_all(f.data.path().join("skills")).unwrap();
        fs::write(
            f.data.path().join("skills/run-allow.json"),
            format!(r#"{{"version":1,"allow":[{{"key":"{key}","hash":"x"}}]}}"#),
        )
        .unwrap();
        fs::write(f.data.path().join("skills/allow.json"), "{}").unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, run_args("tool")).unwrap(),
            RunDecision::Review(_)
        ));
    }

    #[test]
    fn a_link_in_the_script_path_is_refused_and_editing_the_run_file_asks_again() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        let d = f.root.join(".agents/skills/tool");
        // a script that is a link into assets/ runs bytes the hash would not read
        fs::create_dir_all(d.join("assets")).unwrap();
        fs::write(d.join("assets/run.py"), "print('assets')").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../assets/run.py", d.join("scripts/linked.py")).unwrap();
            let mut linked = run_args("tool");
            linked.script = "scripts/linked.py".into();
            let e = handle_run(&f.env(false), &f.root, linked).err().unwrap();
            assert!(e.contains("is a link"), "{e}");
            fs::remove_file(d.join("scripts/linked.py")).unwrap();
        }
        let (o, _) = review_of(&f, "tool");
        let rec = always(&f, &o).expect("offered");
        f.allow.allow(&rec).unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, run_args("tool")).unwrap(),
            RunDecision::Approved(_)
        ));
        // the run file is edited after the approval
        fs::write(d.join("scripts/run.py"), "print('edited')\n").unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, run_args("tool")).unwrap(),
            RunDecision::Review(_)
        ));
    }

    #[test]
    fn the_files_a_run_reads_are_in_the_card_and_in_what_always_allow_covers() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        fs::write(f.root.join("data.csv"), "a,b\n").unwrap();
        let mut with = run_args("tool");
        with.files = vec!["data.csv".into()];
        let RunDecision::Review(o) = handle_run(&f.env(false), &f.root, with.clone()).unwrap()
        else {
            panic!()
        };
        let p = f
            .reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        assert_eq!(p.reads, ["data.csv"]);
        assert_eq!(o.reads, ["data.csv"]);
        let rec = always(&f, &o).unwrap();
        f.allow.allow(&rec).unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, with.clone()).unwrap(),
            RunDecision::Approved(_)
        ));
        // a staged file changed: asks again, with the same arguments
        fs::write(f.root.join("data.csv"), "a,b\n9,9\n").unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, with).unwrap(),
            RunDecision::Review(_)
        ));
    }

    #[test]
    fn a_skill_with_more_than_the_hash_can_read_gets_no_always_allow() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        let d = f.root.join(".agents/skills/tool/scripts");
        for i in 0..=200 {
            fs::write(d.join(format!("s{i}.py")), "x").unwrap();
        }
        let (o, _) = review_of(&f, "tool");
        assert_eq!(
            always(&f, &o),
            None,
            "nothing to record, so nothing is recorded"
        );
    }

    #[test]
    fn a_ticket_is_spent_only_in_the_chat_that_approved_it() {
        let f = Fixture::new();
        let w = || Write::parse("skill_create", &create_args("jira-sprint", "")).unwrap();
        let first = handle_write(&f.env(false), &f.root, w()).unwrap();
        answer_ok(&f, &first); // chat c1
        let other = handle_write(&f.env_in(false, "c2"), &f.root, w()).unwrap();
        assert_eq!(
            other.status,
            Status::Review,
            "chat B does not spend A's ticket"
        );
        let none = handle_write(&f.env_in(false, ""), &f.root, w()).unwrap();
        assert_eq!(
            none.status,
            Status::Review,
            "a call with no chat spends nothing"
        );
        assert!(!f.root.join(".agents").exists());
        let done = handle_write(&f.env(false), &f.root, w()).unwrap();
        assert_eq!(done.status, Status::Written);
        // the same for a run
        skill_with_script(&f, "tool", "", "print(1)\n");
        let (o, _) = review_of(&f, "tool");
        answer_ok(&f, &o);
        assert!(matches!(
            handle_run(&f.env_in(false, "c2"), &f.root, run_args("tool")).unwrap(),
            RunDecision::Review(_)
        ));
        assert!(matches!(
            handle_run(&f.env(false), &f.root, run_args("tool")).unwrap(),
            RunDecision::Approved(_)
        ));
    }
}
