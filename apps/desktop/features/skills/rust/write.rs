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

use super::ipc::{SkillRunArgs, WriteArgs};
use super::outcome::{Outcome, Status};
use super::review::{FileChange, Preview, ReviewFile, Reviews};
use super::run_allow::{self, Allowances};
use super::secrets::AgentSecrets;
use super::trust;
use crate::agent::skills::{self, DiskSkill};
use crate::plugin_secrets::SkillRun;
use crate::pysandbox::grants;
use crate::skills_run::{self, Script};
use crate::skills_spec;
use crate::skills_state;
use crate::skills_store::{self, Draft, Place, Plan, Update};
use serde::{Deserialize, Serialize};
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
    /// The allowance the chat's session holds for the skill at a key ("Allow for this chat", ADR
    /// 2026-12-09): in memory, never stored, gone with the chat (`ChatHandle::skill_chat_allowance`).
    pub chat_run: &'a dyn Fn(&str) -> Option<crate::plugin_secrets::SkillRun>,
    /// The call owns the approval it waited for (its second pass, or its continuation): only it
    /// may spend a ticket a waiting call took; any other is told so (`HELD`).
    pub owner: bool,
    /// `agent.skills.auto-create` is `automatic`.
    pub auto: bool,
    /// The vault gets a copy-on-write layer for scripts (`Engine::layer_for`, ADR 2026-12-11, 6): a
    /// vault ` rw` line of a skill counts for nothing, and a run that can send data out says it
    /// reads the whole vault.
    pub layered: bool,
    /// What a script can do here (`app_run::mode_of`).
    pub mode: crate::pysandbox::Mode,
    /// A vault or project skill's run may change its own `references/` and `assets/` on this
    /// machine's layer (`Layer::writes_skill_data`): what the card says.
    pub data_writes: bool,
    /// The chat has a temp folder a run of it is given (`ChatHandle::temp_root`): an online run or
    /// one with secrets says so in one information row on its card.
    pub chat_temp: bool,
    pub now: Instant,
}

// ---- parsing the call -------------------------------------------------------------------

/// `network=`: `online` asks for the network, `offline` takes it away, absent leaves it as it is.
fn network_of(text: Option<&str>) -> Result<Option<bool>, String> {
    match text.map(|t| t.trim().to_ascii_lowercase()) {
        None => Ok(None),
        Some(t) if t.is_empty() => Ok(None),
        Some(t) if t == skills_run::ONLINE => Ok(Some(true)),
        Some(t) if t == "offline" => Ok(Some(false)),
        Some(_) => Err("network is online or offline".into()),
    }
}

/// `run_timeout=`: how long each run of the skill's scripts may take, in seconds, read by the one
/// parser of a run's timeout (`pysandbox::parse_timeout`); absent leaves it as it is.
fn run_timeout_of(text: Option<&str>) -> Result<Option<u64>, String> {
    match text.filter(|t| !t.trim().is_empty()) {
        None => Ok(None),
        Some(t) => crate::pysandbox::parse_timeout(RUN_TIMEOUT, Some(t)).map(|d| Some(d.as_secs())),
    }
}

/// The parameter of `skill_create` and `skill_update` that sets a skill's
/// `metadata.writer-timeout` (`timeout` is `skill_update`'s `code` script's own, `run_python`'s).
pub const RUN_TIMEOUT: &str = "run_timeout";

/// A write the agent asked for.
#[derive(Debug, Clone)]
pub enum Write {
    Create(Draft),
    Update(Update),
}

impl Write {
    /// The write a typed `skills:write` call asks for (the fields are the wire's own).
    pub fn parse(args: &WriteArgs) -> Result<Write, String> {
        let tool = args.tool.as_str();
        let place = Place::parse(args.place.as_deref().unwrap_or(""));
        let name = args
            .name
            .as_deref()
            .ok_or_else(|| "name is required".to_string())?
            .trim()
            .to_string();
        let files = args.files.clone().unwrap_or_default();
        let secrets = args.secrets.as_deref().map(skills_spec::parse_secrets);
        // the folders it asks for: lines of the one grammar, judged by the validator when planned
        let paths = args.paths.as_deref().map(crate::pysandbox::file_list);
        // the network it asks for (`online`), or takes away (`offline`): the user decides on the card
        let network = network_of(args.network.as_deref())?;
        // how long the skill's runs may take: shown on the card, written as asked
        let timeout = run_timeout_of(args.run_timeout.as_deref())?;
        match tool {
            "skill_create" => Ok(Write::Create(Draft {
                place,
                name,
                description: args
                    .description
                    .clone()
                    .ok_or_else(|| "description is required".to_string())?,
                body: args
                    .body
                    .clone()
                    .ok_or_else(|| "body is required".to_string())?,
                files,
                secrets: secrets.unwrap_or_default(),
                paths: paths.unwrap_or_default(),
                online: network == Some(true),
                timeout,
                agent_made: true,
            })),
            "skill_update" => Ok(Write::Update(Update {
                place,
                name,
                description: args.description.clone(),
                body: args.body.clone(),
                files,
                secrets,
                paths,
                network,
                timeout,
                skill_md: None,
                carried: None,
                based_on: Default::default(),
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

/// How a `skill_update` call gives its change (ADR 2026-12-16): whole texts only, exact `edits`, or
/// `code`, a script run on a private copy of the skill. Resolved into the update's whole texts
/// once per call, before the plan (`skills_edit`, `skills_script`).
#[derive(Debug, Clone)]
pub enum Producer {
    Whole,
    Edits(Vec<crate::skills_edit::Edit>),
    Code {
        code: String,
        timeout: std::time::Duration,
    },
}

/// The producer a call names. `code` and `edits` are an update's only, never both, and `code` is
/// the only change of its call: with `body`, `files` or `edits` it is an error.
fn non_blank(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.trim().is_empty())
}

pub fn producer_of(args: &WriteArgs) -> Result<Producer, String> {
    let tool = args.tool.as_str();
    // a `code` that is there is a script to run: blank (an empty `code=@file` included) is an
    // error, never a call that silently runs nothing
    let code = match args.code.as_deref() {
        Some(c) if c.trim().is_empty() => {
            return Err("code is empty: give the script to run, or leave code out".into())
        }
        c => c,
    };
    let (edits, timeout) = (
        non_blank(args.edits.as_deref()),
        non_blank(args.timeout.as_deref()),
    );
    if tool != "skill_update" && (code.is_some() || edits.is_some() || timeout.is_some()) {
        return Err(format!(
            "{tool} takes no code, edits or timeout: they change a skill that exists (skill_update)"
        ));
    }
    match (code, edits) {
        (Some(_), Some(_)) => Err("send code or edits, not both".into()),
        (Some(code), None) => {
            // the same readings the write keeps: a blank body is a body here too
            if args.body.is_some() || args.files.as_ref().is_some_and(|f| !f.is_empty()) {
                return Err(
                    "code is the only change of its call: give body or files in another skill_update call".into(),
                );
            }
            Ok(Producer::Code {
                code: code.to_string(),
                timeout: crate::pysandbox::parse_timeout("timeout=", timeout)?,
            })
        }
        (None, _) if timeout.is_some() => Err("timeout goes with code".into()),
        (None, Some(e)) => crate::skills_edit::parse(e).map(Producer::Edits),
        (None, None) => Ok(Producer::Whole),
    }
}

/// Which partial change `skill_update` takes (ADR 2026-12-16, section 3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PythonRoute {
    /// The sandbox is on and running: `code`.
    Code,
    /// The sandbox is off: `edits`.
    Edits,
    /// On in the settings, so a list offers `code`, but not running in the app now (the feature
    /// failed, Writer is in safe mode, or it has not started): neither, only `body` and `files`.
    NotNow,
}

/// The one predicate of the route, from its two views. `offered` is the settings' view
/// ([`python_offered`]): what a tool list shows, the only view a list has (it asks with `running`
/// true). `running` is the app's: the python feature live and its scope started. A chat keeps the
/// list it was given at its start, so the app's refusal of a route always names `body` and
/// `files`, which every list carries.
pub fn python_route(offered: bool, running: bool) -> PythonRoute {
    match (offered, running) {
        (false, _) => PythonRoute::Edits,
        (true, true) => PythonRoute::Code,
        (true, false) => PythonRoute::NotNow,
    }
}

/// The settings' view of the sandbox: the python feature switched on with its parent
/// (`features::cli_enabled`), and `machine` says a sandbox and a runtime are found for the
/// settings of `data_dir` (`pysandbox::available` for a list, the app's engine in the app).
pub fn python_offered(
    data_dir: &Path,
    machine: impl FnOnce(&crate::pysandbox::Settings) -> bool,
) -> bool {
    crate::features::cli_enabled(data_dir, "python")
        && machine(&crate::pysandbox::settings_from_config(data_dir))
}

/// Why a call's producer is not the one the route takes, said before anything is planned or run,
/// with what to send instead.
pub fn route_refusal(p: &Producer, route: PythonRoute) -> Option<String> {
    let why = match (p, route) {
        (Producer::Whole, _)
        | (Producer::Edits(_), PythonRoute::Edits)
        | (Producer::Code { .. }, PythonRoute::Code) => return None,
        (_, PythonRoute::NotNow) => NOT_NOW_REFUSED,
        (Producer::Edits(_), _) => EDITS_REFUSED,
        (Producer::Code { .. }, _) => CODE_REFUSED,
    };
    Some(why.into())
}

/// The refusal of `edits` while Writer's Python sandbox is live. Each refusal of a route names
/// only `body` and `files`: a chat keeps the tool list it started with, whose schema may not
/// carry the other partial parameter.
pub const EDITS_REFUSED: &str = "skill_update takes no edits while Writer's Python sandbox is on: send the whole texts in body and files";
/// The refusal of `code` while it is not.
pub const CODE_REFUSED: &str = "skill_update takes no code while Writer's Python sandbox is off: send the whole texts in body and files";
/// The refusal of both while the sandbox is on but not running in the app.
pub const NOT_NOW_REFUSED: &str = "Writer's Python sandbox is not running now (it failed, Writer is in safe mode, or it is starting), so skill_update cannot change part of a skill: send the whole texts in body and files";

pub(super) fn place_text(p: &Place) -> String {
    match p {
        Place::Vault => "vault".into(),
        Place::Project(path) => path.clone(),
    }
}

fn preview_of(
    env: &Env<'_>,
    w: &Write,
    plan: &Plan,
    folders: Vec<crate::pysandbox::grants::Folder>,
) -> Preview {
    // an update is shown against the disk; a create has nothing there to compare with
    let file = |path: &str, text: &str| match plan.disk.get(path) {
        Some(was) if plan.update => ReviewFile::against(path, text, was),
        _ => ReviewFile::whole(path, text, FileChange::New),
    };
    let mut files = vec![file("SKILL.md", &plan.skill_md)];
    files.extend(plan.files.iter().map(|(path, text)| file(path, text)));
    // a create says a run time that is not the default; an update says it only when it changes,
    // with the time before it (as `was_online`)
    let secs = |t: std::time::Duration| u32::try_from(t.as_secs()).unwrap_or(u32::MAX);
    let (timeout_secs, was_timeout_secs) = match plan.update {
        false => (shown_timeout(plan.timeout), None),
        true if plan.timeout != plan.was_timeout => {
            (Some(secs(plan.timeout)), Some(secs(plan.was_timeout)))
        }
        true => (None, None),
    };
    Preview {
        kind: if plan.update { "update" } else { "create" }.into(),
        tool: w.tool().into(),
        name: plan.name.clone(),
        place: place_text(w.place()),
        folder: plan.dir_rel.clone(),
        files,
        secrets: plan.secrets.clone(),
        folders,
        hints: plan.hints.iter().map(|h| h.message.clone()).collect(),
        args: Vec::new(),
        reads: Vec::new(),
        online: plan.online,
        was_online: plan.was_online,
        info: Vec::new(),
        online_blocked: (plan.online && !plan.was_online)
            .then(|| online_blocked(env))
            .flatten(),
        user_written: plan.user_written,
        run: None,
        writes_data: false,
        timeout_secs,
        was_timeout_secs,
        script: None,
    }
}

/// A skill's run time as a card shows it: `None` for the default, which the card does not say.
fn shown_timeout(t: std::time::Duration) -> Option<u32> {
    (t.as_secs() != crate::pysandbox::DEFAULT_TIMEOUT_SECS)
        .then(|| u32::try_from(t.as_secs()).unwrap_or(u32::MAX))
}

/// Why a skill that uses the network can't run online now (the card says it in a line), `None`
/// when online runs are on: the setting `agent.python.network`, as `run_python` has it.
fn online_blocked(env: &Env<'_>) -> Option<String> {
    let on = env
        .data_dir
        .is_some_and(|d| crate::pysandbox::settings_from_config(d).network);
    crate::pysandbox::app_run::online_blocked_note(on, || env.mode.clone())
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
    // a skill that declares folders of the home folder always asks: only the user chooses them,
    // and so the network: a skill that newly asks for it; and a front matter a script rewrote
    // (any key, `allowed-tools` among them: the agent loads SKILL.md as written)
    if !env.auto
        || plan.user_written
        || !plan.folders.is_empty()
        || (plan.online && !plan.was_online)
        || plan.front_matter_by_producer
    {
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
    memo: Option<super::review::Memo>,
) -> Result<String, String> {
    if !env.reviews.is_pending(root, env.chat, digest, env.now)
        && names_unstored(env, &preview.secrets)
    {
        (env.prompt)()?;
    }
    Ok(env
        .reviews
        .submit_memo(root, env.chat, digest, preview, always, memo, env.now))
}

/// A request whose approval a waiting call took belongs to that call: a repeat is told so and
/// opens no second card (`crate::ipc::CARD_HELD_TEXT`, which the socket's handler turns into the
/// call's answer).
fn held_check(env: &Env<'_>, root: &Path, digest: &str) -> Result<(), String> {
    if !env.owner && env.reviews.is_held(root, digest, Some(env.chat), env.now) {
        return Err(crate::ipc::CARD_HELD_TEXT.to_string());
    }
    Ok(())
}

/// What made an update besides its texts (ADR 2026-12-16): the script's source, which the card
/// offers behind a disclosure, and the files it deleted, which stay and are named on the card and
/// in the answer. Empty for a change given as whole texts or as edits.
#[derive(Debug, Clone, Default)]
pub struct Made {
    pub script: Option<String>,
    pub left: Vec<String>,
    /// Kept with the card this makes, and gone with it ([`super::review::Memo`]).
    pub memo: Option<super::review::Memo>,
}

impl Made {
    /// The identity of the card for a plan whose digest is `plan`: the plan's, and for a script a
    /// digest of its source too, so a script's card is never a card of the same change given
    /// whole, nor of another script, while an exact repeat of the call is its card.
    pub fn review_digest(&self, plan: String) -> String {
        match &self.script {
            None => plan,
            Some(code) => crate::plugin_store::sha256_hex(
                format!(
                    "{plan}\0script\0{}",
                    crate::plugin_store::sha256_hex(code.as_bytes())
                )
                .as_bytes(),
            ),
        }
    }
}

/// [`handle_made`] of a change given as whole texts (the tests' entry).
#[cfg(test)]
pub fn handle_write(env: &Env<'_>, root: &Path, w: Write) -> Result<Outcome, String> {
    handle_made(env, root, w, &Made::default())
}

/// A `skill_create` or `skill_update`, with what made it ([`Made`]): written, or waiting for the
/// user. A finding or a place that is not allowed is the error text the agent reads, and nothing
/// is written.
pub fn handle_made(env: &Env<'_>, root: &Path, w: Write, made: &Made) -> Result<Outcome, String> {
    let mut plan = plan_of(root, &w)?;
    if !made.left.is_empty() {
        // said with the validator's hints: on the card and in the answer
        plan.hints.push(skills_spec::Finding {
            severity: skills_spec::Severity::Hint,
            code: "left-in-place",
            field: None,
            message: crate::skills_script::left_note(&made.left),
        });
    }
    // the folders it declares, as they are on disk now: a line that breaks a rule is the error the
    // agent reads, and the card shows the real folders with the picker
    let rows = resolve_lines(env, root, &plan.folders)
        .map_err(|why| format!("`{}` was not written: {why}", plan.name))?;
    let digest = made.review_digest(plan.digest());
    held_check(env, root, &digest)?;
    if let Some(super::review::Choice {
        read_only, offline, ..
    }) = env.reviews.consume(root, &digest, Some(env.chat), env.now)
    {
        // what the user left of what was asked: only a stricter mode, never a wider one, and the
        // network only as far as they left it
        let chosen = grants::chosen_read_only(&rows, &read_only);
        let lines = if chosen.is_empty() {
            None
        } else {
            Some(grants::downgraded_lines(&plan.folders, &rows, &chosen)?)
        };
        let online = (offline && plan.online).then_some(false);
        let plan = if lines.is_none() && online.is_none() {
            plan
        } else {
            plan.narrowed(lines, online).map_err(|e| e.to_string())?
        };
        return write_out(&w, &plan);
    }
    if skips_the_card(env, &plan) {
        return write_out(&w, &plan);
    }
    // the trust an approval records is of the skill as the user may leave it: for one that asks
    // for the network, the offline one (their refusal); an approval that keeps it online records
    // none (`Reviews::answer_with`)
    let trust = if plan.online {
        plan.clone()
            .narrowed(None, Some(false))
            .ok()
            .and_then(|offline| write_trust(env, root, &offline))
    } else {
        write_trust(env, root, &plan)
    };
    let preview = Preview {
        // the approval trusts the skill's runs: the card says what they may change
        writes_data: trust.is_some() && trust::says_data_writes(env.data_writes, &plan.dir_rel),
        script: made.script.clone(),
        ..preview_of(env, &w, &plan, rows)
    };
    // the yes to that line is what the record keeps: shown, approved, remembered
    let trust = trust.map(|mut g| {
        g.run.data_writes = preview.writes_data;
        g
    });
    let id = submit_review(env, root, &digest, preview, trust, made.memo.clone())?;
    Ok(outcome_of(&w, &plan, Status::Review, Some(id)))
}

/// The identity of the card the plan of `w` now makes ([`Made::review_digest`] of [`Plan::digest`]).
pub fn plan_digest(root: &Path, w: &Write, made: &Made) -> Result<String, String> {
    plan_of(root, w).map(|p| made.review_digest(p.digest()))
}

fn plan_of(root: &Path, w: &Write) -> Result<Plan, String> {
    match w {
        Write::Create(d) => skills_store::plan_create(root, d),
        Write::Update(u) => skills_store::plan_update(root, u),
    }
    .map_err(|e| e.to_string())
}

/// Writes an approved plan: the files, and the outcome the agent reads.
fn write_out(w: &Write, plan: &Plan) -> Result<Outcome, String> {
    skills_store::apply(plan).map_err(|e| e.to_string())?;
    log::info!(
        "skill {} by the agent: {} secret(s) named, {} folder(s) declared, online={}",
        if plan.update { "updated" } else { "created" },
        plan.secrets.len(),
        plan.folders.len(),
        plan.online
    );
    Ok(outcome_of(w, plan, Status::Written, None))
}

/// What approving the card of a write trusts, minted now from what the card shows and never from
/// the disk afterwards: for a skill without secrets, the files the write leaves under `SKILL.md`
/// and `scripts/`. A skill that is trusted as it is keeps its other files trusted (the card shows
/// only what changes); any other file the skill has is not on the card, so it stays unapproved.
fn write_trust(env: &Env<'_>, root: &Path, plan: &Plan) -> Option<run_allow::Grant> {
    // a skill that names secrets, declares folders of the home folder or uses the network is never
    // trusted silently
    if !plan.secrets.is_empty() || !plan.folders.is_empty() || plan.online {
        return None;
    }
    let mut files = skills_run::Manifest::new();
    if plan.update {
        let on_disk = skills_run::covered_files(&root.join(&plan.dir_rel))
            .map(|c| skills_run::manifest_of(&c));
        let key = run_allow::key(root, &plan.dir_rel);
        let trusted = env
            .allow
            .runs()
            .ok()
            .and_then(|mut r| r.remove(&key))
            .and_then(|e| env.allow.manifest(&key, &e.hash));
        if let (Some(disk), Some(t)) = (on_disk, trusted) {
            if t == disk {
                files = disk;
            }
        }
    }
    let digest = |text: &str| crate::plugin_store::digest32(text.as_bytes());
    files.insert("SKILL.md".into(), digest(&plan.skill_md));
    for (rel, text) in &plan.files {
        if skills_run::is_covered(rel) {
            files.insert(rel.clone(), digest(text));
        }
    }
    Some(run_allow::trust_grant(root, &plan.dir_rel, &files))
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
    /// The run a typed `skills:run` call asks for.
    pub fn parse(args: &SkillRunArgs) -> Result<RunArgs, String> {
        let list = |raw: Option<&str>| -> Result<Vec<String>, String> {
            match raw.map(str::trim).filter(|t| !t.is_empty()) {
                None => Ok(Vec::new()),
                Some(raw) => serde_json::from_str::<Vec<String>>(raw)
                    .map_err(|_| "args= is a JSON list of strings".to_string()),
            }
        };
        Ok(RunArgs {
            skill: args.skill.trim().to_string(),
            script: args.script.trim().to_string(),
            args: list(args.args.as_deref())?,
            place: args
                .place
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .map(str::to_string),
            files: match args.files.as_deref() {
                Some(raw) => {
                    let files = crate::pysandbox::file_list(raw);
                    // a skill's folders are its own, from `metadata.writer-files`: never a call's
                    if files
                        .iter()
                        .any(|f| crate::pysandbox::grants::is_grant_line(f))
                    {
                        return Err("files= names files of the vault: a skill's folders of the home folder come from its metadata.writer-files, never from the call".into());
                    }
                    files
                }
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
    /// The skill's whole folder as staged bytes (skill-relative paths, from the one read the card
    /// and the trust hash used; ADR
    /// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
    /// addendum 2026-12-15): sibling modules execute and data files are read, so they travel
    /// with the entry.
    pub staged_skill: Vec<(String, Vec<u8>)>,
    /// The entry's skill-relative path (`scripts/run.py`), staged and executed itself.
    pub staged_entry: String,
    /// The skill's vault-relative folder, where the run also sees it read-only; `None` for a
    /// skill outside the vault (a global one).
    #[serde(default)]
    pub skill_view: Option<String>,
    /// Lines the run's result ends with about the call itself: `files=` entries dropped, files of
    /// the skill's folder not staged (ADR 2026-12-12 addendum 2026-12-15, review round).
    #[serde(default)]
    pub notes: Vec<String>,
    /// Its command-line arguments.
    pub args: Vec<String>,
    pub files: Vec<String>,
    /// The digest of those files that was approved: the run stages them again and goes on only
    /// when they are the same bytes.
    pub staged: String,
    /// The skill's own `metadata.writer-secrets`, never ones the agent names.
    pub secrets: Vec<String>,
    /// The skill's own `metadata.writer-files`, resolved when the run was decided (the real
    /// folder, the name when it was a link, the mode), never ones the agent names. The run
    /// resolves them again and refuses to go on if they are other folders.
    /// With the modes the user chose on the card (a folder made read-only is read-only here); the
    /// approval and the allowance were of the declared ones.
    pub folders: Vec<crate::pysandbox::grants::Folder>,
    /// The real folders that had unix sockets allowed when the user approved (the card's answer or
    /// the "Always allow" record): the run refuses a folder allowed sockets since.
    pub sockets: Vec<String>,
    /// The skill declares `metadata.writer-network: online`.
    pub online: bool,
    /// How long the run may take: the skill's `metadata.writer-timeout` (the default when absent),
    /// read from the very SKILL.md bytes that were hashed. Not in the run's digest: it is part of
    /// SKILL.md, which the content hash and the card already cover.
    pub timeout: std::time::Duration,
    /// The vault ` rw` lines of the skill that count for nothing where scripts get a copy-on-write
    /// vault: told in the answer, never a grant or part of any approval.
    #[serde(default)]
    pub ignored_vault_lines: Vec<String>,
    /// The run keeps what it changes in its skill's `references/` and `assets/` with no card: its
    /// card said so, or the remembered approval holds that yes.
    #[serde(default)]
    pub data_writes: bool,
    /// The remembered approval this run went on (where it is held), which a yes on "Keep these
    /// changes?" for that same place adds `data_writes` to; `None` (a run approved by its card):
    /// the card offers only this time.
    #[serde(default)]
    pub keep: Option<run_allow::Approving>,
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

/// The files a run's card shows: the script first, then every file its approval will trust,
/// `SKILL.md` and all of `scripts/`, from the bytes the trust is minted from (a skill with secrets
/// or folders is trusted over the same files, ADR 2026-12-08), then the data files the run stages
/// with them by path and size, never their text (ADR 2026-12-12 addendum 2026-12-15, point 4).
fn shown_files(script: &Script, files_read: Option<&skills_run::SkillRead>) -> Vec<ReviewFile> {
    let mut files = vec![ReviewFile::whole(
        script.rel.clone(),
        script.text.clone(),
        FileChange::Shown,
    )];
    if let Some(read) = files_read {
        files.extend(read.files.iter().filter(|(rel, _)| *rel != script.rel).map(
            |(rel, bytes)| {
                if !skills_run::is_covered(rel) {
                    return ReviewFile::data(rel.clone(), bytes.len());
                }
                // what executes is shown in full (ADR
                // 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit):
                // SKILL.md and every staged `.py` module. A staged file of another kind is
                // listed by name and bytes; one that is no text is said so, never lossy.
                let text = match std::str::from_utf8(bytes) {
                    Err(_) => format!("(binary, {} bytes)", bytes.len()),
                    Ok(t) if rel == "SKILL.md" || rel.to_ascii_lowercase().ends_with(".py") => {
                        t.to_string()
                    }
                    Ok(_) => format!("({} bytes)", bytes.len()),
                };
                ReviewFile::whole(rel.clone(), text, FileChange::Shown)
            },
        ));
        // what the read left out, by name: the card says it, as the run's result does
        files.extend(
            read.left_out
                .iter()
                .map(|(rel, _)| ReviewFile::whole(rel.clone(), String::new(), FileChange::LeftOut)),
        );
    }
    files
}

/// The `files=` entries of a run that name the running skill's own folder (`vault_dir`, its
/// vault path), dropped before anything is digested: the run already reads that folder relative
/// to its script (ADR 2026-12-12 addendum 2026-12-15, review round). Returns the entries kept and
/// the one note for the dropped ones. Every other entry, another skill's folder included, goes to
/// the vault's own check and is refused there as before.
fn drop_own_folder(files: &[String], vault_dir: Option<&str>) -> (Vec<String>, Option<String>) {
    let Some(own) = vault_dir else {
        return (files.to_vec(), None);
    };
    let inside = |f: &str| {
        let f = f.trim().trim_start_matches("./").trim_end_matches('/');
        // only plain components: a traversal or an odd separator is left to the vault's check
        let plain = f
            .split('/')
            .all(|c| !c.is_empty() && c != "." && c != ".." && !c.contains('\\'));
        plain && crate::archive::within(f, own)
    };
    let (dropped, kept): (Vec<String>, Vec<String>) =
        files.iter().cloned().partition(|f| inside(f));
    let note = (!dropped.is_empty()).then(|| {
        format!(
            "files= dropped {}: the skill's own folder is already readable, by a path relative to its script",
            crate::pysandbox::writeback::names_line(&dropped)
        )
    });
    (kept, note)
}

/// The one line a run's result says about what its read left out of the skill's folder.
fn left_out_note(left: &[(String, skills_run::LeftOut)]) -> Option<String> {
    let of = |want: skills_run::LeftOut| -> Vec<String> {
        left.iter()
            .filter(|(_, w)| *w == want)
            .map(|(r, _)| r.clone())
            .collect()
    };
    let (hidden, code) = (
        of(skills_run::LeftOut::Hidden),
        of(skills_run::LeftOut::Code),
    );
    let mut parts = Vec::new();
    if !hidden.is_empty() {
        parts.push(format!(
            "{} (hidden, ignored or secret)",
            crate::pysandbox::writeback::names_line(&hidden)
        ));
    }
    if !code.is_empty() {
        parts.push(format!(
            "{} (code belongs under scripts/)",
            crate::pysandbox::writeback::names_line(&code)
        ));
    }
    (!parts.is_empty()).then(|| format!("not staged from the skill's folder: {}", parts.join("; ")))
}

/// The skill's folder as a vault path, where its run also sees it: a vault or project skill's
/// `dir`; a global or bundled one lives outside the vault. (Said here, beside [`place_of`], rather
/// than on `DiskSkill`, which is the agent core's.)
pub fn vault_dir_of(s: &DiskSkill) -> Option<&str> {
    run_allow::opens_data(&s.dir).then_some(s.dir.as_str())
}

/// What the skill declares, read from the exact `SKILL.md` bytes that run: refused when they do
/// not validate (a file that turned invalid after the listing, a timeout out of range), never
/// run on the defaults an invalid value falls back to.
fn declared_in(name: &str, md: &str) -> Result<crate::skills_spec::Parsed, String> {
    let report = crate::skills_spec::check(name, md, true);
    if report.has_errors() {
        return Err(format!(
            "{name} is not valid any more, so it did not run: {}",
            report.error_text()
        ));
    }
    Ok(report.parsed.unwrap_or_default())
}

/// A `skill_run`: approved to run, or waiting for the user. The skill must be on and valid, the
/// script a Python file inside its folder.
pub fn handle_run(env: &Env<'_>, root: &Path, run: RunArgs) -> Result<RunDecision, String> {
    let (skill, dir) = find_skill(env, root, &run)?;
    // the skill's folders of the home folder, as they are on disk now: refused here, before a
    // card, when one breaks a rule or is gone (the run checks them again). The card, the digest
    // and an "Always allow" are of these real folders, so a link re-pointed asks again.
    let mut folders = resolve_folders(env, root, &skill)?;
    let script: Script = skills_run::resolve_script(&dir, &run.script)?;
    // `files=` naming the skill's own folder is dropped with a note, before the digest, so the
    // card, `Approved.files` and the run's staged digest all see the same list
    let (run_files, dropped_note) = drop_own_folder(&run.files, vault_dir_of(&skill));
    let run = RunArgs {
        files: run_files,
        ..run
    };
    // the paths the run reads, as the run will mount them (never their bytes: ADR 2026-12-10)
    let staged = crate::pysandbox::inputs_digest(root, &run.files).map_err(|e| e.to_string())?;
    // the skill's files once, as the card will show them, as the trust will be minted from them
    // and as the run stages them: one fail-closed read, or the call is refused before any card
    // and nothing is staged partially (ADR
    // 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit)
    // (the whole folder: a run stages its data too, ADR 2026-12-12 addendum 2026-12-15; the
    // trust is minted from its covered part, byte for byte what `covered_files` reads)
    // (what the vault view hides and code outside scripts/ are left out, not refused: review round)
    let read = skills_run::skill_files(&dir).map_err(|stop| {
        format!(
            "{}: the skill's files cannot be read whole: {}, so nothing runs",
            script.rel,
            stop.message()
        )
    })?;
    let covered = skills_run::covered_of(&read.files);
    // the script on the card is the one hashed: one read, or the call is refused
    let same = covered
        .iter()
        .find(|(rel, _)| *rel == script.rel)
        .is_some_and(|(_, b)| b.as_slice() == script.text.as_bytes());
    if !same {
        return Err(format!(
            "{} changed while it was being read: call again",
            script.rel
        ));
    }
    let manifest = skills_run::manifest_of(&covered);
    // what a run stages, checked now: a hidden, secret-named or binary file under scripts/
    // refuses the run before any card (ADR 2026-12-12, review round)
    let staged_files = skills_run::staged(&read)?;
    let notes: Vec<String> = dropped_note
        .into_iter()
        .chain(left_out_note(&read.left_out))
        .collect();
    // the data files' bytes are not in the trust (a table a skill grows would ask at every run),
    // but a card's approval is of the files it listed: changed between the card and the retry,
    // they make another digest and so another card
    let data = skills_run::content_hash(&skills_run::manifest_of(
        &read
            .files
            .iter()
            .filter(|(rel, _)| !skills_run::is_covered(rel))
            .cloned()
            .collect(),
    ));
    // what a remembered approval covers: the skill's files, never the arguments or the files a run
    // reads; the hash is unchanged by staging (it already covered every file under scripts/)
    let content = skills_run::content_hash(&manifest);
    // what the skill declares (secrets, folders, network) is read from the very SKILL.md bytes that
    // were hashed, never from a second read: the listing the skill came from must say the same, or
    // the file changed meanwhile and the call is refused
    let (online, timeout) = match covered.first() {
        Some((rel, bytes)) if rel == "SKILL.md" => {
            let md = std::str::from_utf8(bytes).map_err(|_| "SKILL.md is not UTF-8 text")?;
            let parsed = declared_in(&skill.name, md)?;
            if parsed.secrets() != skill.secrets || parsed.folders() != skill.folders {
                return Err(format!(
                    "{} changed while it was being read: call again",
                    skill.name
                ));
            }
            (parsed.online(), parsed.timeout())
        }
        // unreachable: a covered read that got this far starts with SKILL.md
        _ => {
            let md = std::fs::read_to_string(dir.join("SKILL.md")).map_err(|e| e.to_string())?;
            let parsed = declared_in(&skill.name, &md)?;
            (parsed.online(), parsed.timeout())
        }
    };
    // no answer of the user makes this machine's sandbox run online: refused before a card (the
    // setting is theirs to turn on, so the card says that one)
    if let Some(why) = online
        .then(|| crate::pysandbox::app_run::online_blocked_note(true, || env.mode.clone()))
        .flatten()
    {
        return Err(format!(
            "`{}` uses the network, so it was not run. {why}",
            skill.name
        ));
    }
    // ADR 2026-12-11, 6: a vault ` rw` line of the skill counts for nothing where scripts get a
    // copy-on-write vault (the folders above already left it out), and a run that can send data out
    // says it reads the whole vault, in the card, the digest and the remembered approval
    let (kept, ignored_vault_lines) =
        crate::pysandbox::grants::split_vault_texts(&skill.folders, env.layered);
    let skill = DiskSkill {
        folders: kept,
        ..skill
    };
    let vault_row = trust::reads_vault_out(env.layered, !skill.secrets.is_empty(), online);
    if vault_row {
        folders.push(crate::pysandbox::grants::whole_vault_folder());
        folders.sort_by_key(crate::pysandbox::grants::Folder::key);
    }
    // the row makes the run one only the user's approval covers (an older trust of the skill's
    // files never does: it knew nothing of the vault); an online one heads the card with the
    // whole-vault reason, and is remembered like any guarded skill (ADR 2026-12-13 addendum)
    let guarded = skill.guarded() || vault_row;
    let sends_vault_out = vault_row && online;
    let folder_keys = crate::pysandbox::grants::keys(&folders);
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
    // arguments, the bytes of the files it may read, the secrets it declares and the network. The
    // route is not in it: the card offers the same choices on every route (ADR 2026-12-13), so one
    // exact run is one review however it arrived.
    let digest = crate::plugin_store::sha256_hex(
        format!(
            "run\0{}\0{}\0{}\0{}\0{staged}\0{}\0{online}\0{}\0{}\0{}\0{data}",
            skill.dir,
            script.rel,
            script.text.len(),
            script.text,
            skill.secrets.join(" "),
            serde_json::to_string(&run.args).unwrap_or_default(),
            content.as_str(),
            folder_keys.join("\n"),
        )
        .as_bytes(),
    );
    held_check(env, root, &digest)?;
    let key = run_allow::key(root, &skill.dir);
    let skill_guarded = guarded;
    // a skill that names secrets or folders is approved only by a remembered approval (the keychain's
    // entry, or the chat's allowance) that holds exactly what it resolves to now (ADR 2026-12-08 and
    // 2026-12-09): `standing` is the one place that picks it; any other skill by `trust::trust_of`
    let standing = if skill_guarded {
        standing(
            env,
            &key,
            (env.chat_run)(&key),
            &skill,
            Some(&content),
            &folders,
        )
    } else {
        None
    };
    // the one lookup for an unguarded skill: the card decision and the approval it goes on
    // come from the same read (a record revoked between two reads approves nothing)
    let (trust_card, trust_run) = if skill_guarded {
        (None, None)
    } else {
        trust::trust_of(env.allow, &key, Some(&content))
    };
    let mut card = if skill_guarded {
        standing
            .is_none()
            .then(|| guarded_reason(&skill, sends_vault_out))
    } else {
        trust_card
    };
    // the remembered approval that lets this run go with no card, picked once: `standing` for a
    // skill with secrets or folders, the keychain's trust of these files for any other. A run its
    // card approved has none (its yes is the card's own, `Choice::data_writes`)
    let approving = if skill_guarded {
        standing.clone()
    } else {
        trust_run.map(|run| run_allow::Approving {
            run,
            origin: run_allow::Origin::Project,
        })
    };
    // the call that waited on a card (or its late continuation) spends that card's own ticket, for
    // the digest as recomputed now: a staged file edited while the card was open makes another
    // digest, so it gets a new card and never the standing allowance. An independent call is
    // approved by a remembered approval (its record holds the modes the user chose) or by the
    // ticket of a card (it holds the folders the user made read-only); `None`: a card is needed
    let choice = if card.is_some() || env.owner {
        let spent = env.reviews.consume(root, &digest, Some(env.chat), env.now);
        if spent.is_none() && card.is_none() {
            card = Some(if skill_guarded {
                guarded_reason(&skill, sends_vault_out)
            } else {
                trust::CardReason::Changed
            });
        }
        spent
    } else {
        Some(recorded_choice(standing.as_ref().map(|a| &a.run), &folders))
    };
    if let (None, Some(reason)) = (&choice, card) {
        let guarded_card = reason.guarded();
        let preview = Preview {
            kind: "run".into(),
            tool: "skill_run".into(),
            name: skill.name.clone(),
            place: place.clone(),
            folder: skill.dir.clone(),
            files: shown_files(&script, Some(&read)),
            secrets: skill.secrets.clone(),
            folders: folders.clone(),
            hints: Vec::new(),
            args: run.args.clone(),
            reads: run.files.clone(),
            online,
            was_online: false,
            // (as the Python card says it: only a run that sends data out, never a card by itself)
            info: crate::pysandbox::grants::InfoRows {
                saved_results: false,
                chat_temp: env.chat_temp && (online || !skill.secrets.is_empty()),
            }
            .rows(),
            online_blocked: online.then(|| online_blocked(env)).flatten(),
            user_written: false,
            run: Some(trust::RunCard::new(reason, Some(&content))),
            writes_data: trust::says_data_writes(env.data_writes, &skill.dir),
            timeout_secs: shown_timeout(timeout),
            was_timeout_secs: None,
            script: None,
        };
        // what an approval records: for a skill without secrets, the trust of the files this card
        // shows; for a skill with secrets or folders, the allowance its approval remembers (in the
        // keychain, or for this chat on any route)
        let always = preview.run.as_ref().is_some_and(|c| c.always);
        let grant = if guarded_card {
            always.then(|| {
                run_allow::guarded_grant(root, &skill.dir, &content, &skill.secrets, &folder_keys)
            })
        } else {
            Some(run_allow::trust_grant(root, &skill.dir, &manifest))
        };
        // the yes to "Runs can change references/ and assets/" is what the record keeps: shown,
        // approved, remembered with the rest
        let grant = grant.map(|mut g| {
            g.run.data_writes = preview.writes_data;
            g
        });
        log::info!(
            "skills: approval card shown for a run of {} (guarded={}, vault_out={})",
            skill.name,
            guarded_card,
            sends_vault_out
        );
        let id = submit_review(env, root, &digest, preview, grant, None)?;
        return Ok(RunDecision::Review(Box::new(outcome(
            Status::Review,
            Some(id),
        ))));
    }
    // `choice` is `Some` here: a card was needed and answered, or none was
    let choice = choice.unwrap_or_default();
    // may this run keep what it changes in its skill's `references/` and `assets/` with no second
    // card: the card it was approved by said so, or the approval it went on holds that yes (that
    // one record only, never another at the same key; ADR 2026-12-12 addendum, point 6)
    let data_writes = choice.data_writes || approving.as_ref().is_some_and(|a| a.run.data_writes);
    // what a yes on "Keep these changes?" adds the flag to: the approval this run went on, in the
    // place it is held (a run approved by its card has none: its keep card offers only this time)
    let keep = vault_dir_of(&skill).filter(|_| !data_writes).and(approving);
    Ok(RunDecision::Approved(Box::new(Approved {
        outcome: outcome(Status::Ran, None),
        code: script.text.clone(),
        staged_skill: staged_files,
        staged_entry: script.rel.clone(),
        // the vault path a script or its SKILL.md may name: a vault or project skill's folder;
        // a global one lives outside the vault
        skill_view: vault_dir_of(&skill).map(str::to_string),
        notes,
        args: run.args.clone(),
        files: run.files.clone(),
        staged,
        secrets: skill.secrets.clone(),
        folders: crate::pysandbox::grants::with_read_only(&folders, &choice.read_only),
        sockets: choice.sockets,
        online,
        timeout,
        ignored_vault_lines,
        data_writes,
        keep,
    })))
}

/// Why a skill with secrets, folders or the whole vault and the network asks. A run that may
/// send the whole vault out says so first: its heading names the vault reach the approval
/// covers, and the secrets it also declares are rows on the card.
fn guarded_reason(skill: &DiskSkill, sends_vault_out: bool) -> trust::CardReason {
    if sends_vault_out {
        return trust::CardReason::Vault;
    }
    if !skill.secrets.is_empty() {
        trust::CardReason::Secrets {
            names: skill.secrets.clone(),
        }
    } else if !skill.folders.is_empty() {
        trust::CardReason::Folders
    } else {
        trust::CardReason::Vault
    }
}

/// The remembered approval that lets a run of `skill` go ahead with no card: the chat's allowance
/// or the keychain's entry, whichever approves these files and secrets AND holds exactly the folders
/// the skill resolves to now (the same real folders, the same sockets, and for each a mode no wider
/// than the skill's: the user may have chosen read-only for one that asks to write). `None`: a card.
fn standing(
    env: &Env<'_>,
    key: &str,
    chat_run: Option<SkillRun>,
    skill: &DiskSkill,
    content: Option<&str>,
    folders: &[crate::pysandbox::grants::Folder],
) -> Option<run_allow::Approving> {
    let hash = content?;
    let kept = env.allow.runs().ok().and_then(|mut m| m.remove(key));
    let held = |run: Option<SkillRun>, origin| run.map(|run| run_allow::Approving { run, origin });
    // `folders` are the effective ones (the whole-vault row included): a record holds those, so
    // the secrets-only skill that reads the whole vault is matched by its own record
    [
        held(chat_run, run_allow::Origin::Chat),
        held(kept, run_allow::Origin::Project),
    ]
    .into_iter()
    .flatten()
    .find(|a| {
        trust::approves(&a.run, hash, &skill.secrets, !folders.is_empty())
            && record_holds(&a.run, folders)
    })
}

/// Does `run`'s record hold exactly `folders` (see [`standing`])?
fn record_holds(run: &SkillRun, folders: &[crate::pysandbox::grants::Folder]) -> bool {
    use crate::pysandbox::grants::{Folder, Mode};
    let kept: Vec<Folder> = run.folders.iter().map(|k| Folder::from_key(k)).collect();
    kept.len() == folders.len()
        && folders.iter().all(|f| {
            kept.iter().any(|k| {
                k.folder == f.folder
                    // sockets allowed since the approval are another approval; ones the user took
                    // away since are no widening
                    && (k.sockets || !f.sockets)
                    && (k.mode == f.mode || (k.mode == Mode::Read && f.mode == Mode::ReadWrite))
            })
        })
}

/// What a remembered approval holds beyond what the skill declares: the folders it holds as
/// read-only though the skill declares them with write (the user chose that when they allowed it),
/// and the folders that had unix sockets allowed when they did (the snapshot). The record's
/// folders say both. No record (a skill with no secret): nothing.
fn recorded_choice(
    run: Option<&SkillRun>,
    folders: &[crate::pysandbox::grants::Folder],
) -> super::review::Choice {
    use crate::pysandbox::grants::{Folder, Mode};
    let Some(run) = run else {
        return Default::default();
    };
    let kept: Vec<Folder> = run.folders.iter().map(|k| Folder::from_key(k)).collect();
    let read_only = folders
        .iter()
        .filter(|f| f.mode == Mode::ReadWrite)
        .filter(|f| {
            kept.iter()
                .any(|k| k.folder == f.folder && k.mode == Mode::Read)
        })
        .map(|f| f.folder.clone())
        .collect();
    let sockets = folders
        .iter()
        .filter(|f| kept.iter().any(|k| k.folder == f.folder && k.sockets))
        .map(|f| f.folder.clone())
        .collect();
    super::review::Choice {
        read_only,
        sockets,
        offline: false,
        data_writes: run.data_writes,
    }
}

/// The folders `skill` declares, resolved now with every rule (`pysandbox::grants`): the home
/// folder, Writer's own folders and the vault are where they really are. Empty for a skill with
/// none, which needs no home folder.
fn resolve_folders(
    env: &Env<'_>,
    root: &Path,
    skill: &DiskSkill,
) -> Result<Vec<crate::pysandbox::grants::Folder>, String> {
    resolve_lines(env, root, &skill.folders)
        .map_err(|why| format!("`{}` was not run: {why}", skill.name))
}

/// The lines of a `metadata.writer-files`, resolved on disk now (the card of a run and of a write
/// show the same rows). A line that breaks a rule or leads nowhere is the error.
fn resolve_lines(
    env: &Env<'_>,
    root: &Path,
    lines: &[String],
) -> Result<Vec<crate::pysandbox::grants::Folder>, String> {
    super::core::resolve_lines(
        root,
        env.home,
        env.data_dir,
        &env.allow.folder_choices(),
        lines,
        env.layered,
    )
}

#[cfg(test)]
mod tests {
    use super::super::secrets::fake::Recording;
    use super::*;
    use serde_json::{json, Value};
    use std::collections::BTreeMap;
    use std::fs;

    /// Test-only: typed write arguments from the fields a test varies (the tool included).
    fn write_args(tool: &str, fields: Value) -> WriteArgs {
        let mut fields = fields;
        fields["tool"] = json!(tool);
        serde_json::from_value(fields).expect("a WriteArgs")
    }

    /// Test-only: typed run arguments from a JSON object of fields.
    fn run_args_json(fields: Value) -> SkillRunArgs {
        serde_json::from_value(fields).expect("a SkillRunArgs")
    }

    type ChatRunFn = dyn Fn(&str) -> Option<crate::plugin_secrets::SkillRun>;

    struct Fixture {
        _t: tempfile::TempDir,
        root: std::path::PathBuf,
        data: tempfile::TempDir,
        /// The user's home folder of the test, with a few folders a skill may be granted.
        home: tempfile::TempDir,
        reviews: Reviews,
        secrets: Recording,
        allow: super::super::manifests::WithManifests<crate::plugin_secrets::PluginSecrets>,
        /// What the chat's session holds ("Allow for this chat"), by the skill's key.
        chat_held:
            std::rc::Rc<std::cell::RefCell<BTreeMap<String, crate::plugin_secrets::SkillRun>>>,
        chat_run: Box<ChatRunFn>,
        /// The vault has a copy-on-write layer for scripts (`Env::layered`).
        layered: bool,
        /// What a script can do (`Env::mode`), whatever this machine has.
        mode: crate::pysandbox::Mode,
    }

    impl Fixture {
        fn new() -> Fixture {
            let t = tempfile::tempdir().unwrap();
            let root = t.path().canonicalize().unwrap();
            let data = tempfile::tempdir().unwrap();
            let home = tempfile::tempdir().unwrap();
            for d in [".aws/sso/cache", ".kube"] {
                fs::create_dir_all(home.path().join(d)).unwrap();
            }
            let chat_held: std::rc::Rc<std::cell::RefCell<BTreeMap<_, _>>> = Default::default();
            let held = chat_held.clone();
            Fixture {
                _t: t,
                home,
                root,
                chat_run: Box::new(move |k| held.borrow().get(k).cloned()),
                chat_held,
                layered: false,
                mode: crate::pysandbox::Mode::Online,
                reviews: Reviews::default(),
                secrets: Recording::default(),
                allow: super::super::manifests::WithManifests::new(
                    crate::plugin_secrets::PluginSecrets::new(Box::new(
                        crate::pysandbox::testkit::Keychain::default(),
                    )),
                    Some(data.path().to_path_buf()),
                ),
                data,
            }
        }

        fn env(&self, auto: bool) -> Env<'_> {
            self.env_in(auto, "c1")
        }

        /// The environment of a call that owns no approval: an independent call, or the agent's own
        /// retry (no call waits on any card, so every ticket is free to spend).
        fn env_in<'a>(&'a self, auto: bool, chat: &'a str) -> Env<'a> {
            self.reviews.release_all();
            Env {
                data_dir: Some(self.data.path()),
                home: Some(self.home.path()),
                secrets: &self.secrets,
                allow: &self.allow,
                reviews: &self.reviews,
                chat,
                project: Path::new("/vault"),
                prompt: &|| Ok(()),
                chat_run: &*self.chat_run,
                owner: false,
                auto,
                layered: self.layered,
                mode: self.mode.clone(),
                data_writes: true,
                chat_temp: false,
                now: Instant::now(),
            }
        }
    }

    fn create_args(name: &str, secrets: &str) -> WriteArgs {
        write_args(
            "skill_create",
            json!({
                "name": name,
                "description": "Does a thing. Use when asked.",
                "body": "Run the script.",
                "files": { "scripts/run.py": "print(1)\n" },
                "secrets": secrets,
            }),
        )
    }

    fn answer_ok(f: &Fixture, o: &Outcome) {
        let id = o.review_id.as_deref().unwrap();
        // the app records what an approval returns (`core::answer_review`)
        let g = f
            .reviews
            .answer(
                id,
                &f.root,
                Some("c1".into()),
                true,
                false,
                Instant::now(),
                &[],
            )
            .unwrap();
        if let Some(g) = g {
            f.allow.allow(&g).unwrap();
        }
    }

    /// `code` comes alone, judged on what the write keeps: a blank `body` is kept as a body (it
    /// would replace the script's body with nothing), so with `code` it is refused, as a body
    /// with text is. A blank `files` or `edits` is kept as nothing by both readings, and the
    /// parameters that apply over a script's text (`secrets`, `paths`, `network`) are taken.
    #[test]
    fn code_is_alone_by_what_the_write_keeps_blank_text_included() {
        let call = |extra: (&str, Value)| {
            let mut m = json!({ "name": "tool", "code": "print(1)" });
            m[extra.0] = extra.1;
            write_args("skill_update", m)
        };
        for body in ["", "  ", "text"] {
            let args = call(("body", json!(body)));
            let Write::Update(u) = Write::parse(&args).unwrap() else {
                unreachable!()
            };
            assert_eq!(u.body.as_deref(), Some(body), "the write keeps it");
            let e = producer_of(&args).unwrap_err();
            assert!(e.contains("code is the only change"), "{body:?}: {e}");
        }
        for (key, blank) in [
            ("files", Value::Null),
            ("edits", json!("")),
            ("secrets", json!("")),
            ("paths", json!("")),
            ("network", json!("")),
        ] {
            let args = call((key, blank));
            assert!(
                matches!(producer_of(&args), Ok(Producer::Code { .. })),
                "{key}"
            );
            let Write::Update(u) = Write::parse(&args).unwrap() else {
                unreachable!()
            };
            assert!(u.body.is_none() && u.files.is_empty(), "{key}");
        }
    }

    /// A `code` that is there but blank (an empty `code=@file`) is refused, never read as a
    /// whole-text update that runs nothing; a call with no `code` stays one.
    #[test]
    fn a_blank_code_is_refused_and_no_code_is_a_whole_update() {
        for blank in ["", "  \n"] {
            let args = write_args(
                "skill_update",
                json!({ "name": "tool", "code": blank, "body": "x" }),
            );
            let e = producer_of(&args).unwrap_err();
            assert!(e.contains("code is empty"), "{blank:?}: {e}");
        }
        let args = write_args("skill_update", json!({ "name": "tool", "body": "x" }));
        assert!(matches!(producer_of(&args), Ok(Producer::Whole)));
    }

    #[test]
    fn a_create_waits_for_the_card_then_the_retry_writes_once() {
        let f = Fixture::new();
        let w = || Write::parse(&create_args("jira-sprint", "")).unwrap();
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
        let other = Write::parse(&create_args("other-one", "")).unwrap();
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
            Write::parse(&create_args("jira-sprint", "")).unwrap(),
        )
        .unwrap();
        answer_ok(&f, &shown);
        // the retry changes the script: not the approved files, so it asks again
        let mut args = create_args("jira-sprint", "");
        args.files = Some(BTreeMap::from([(
            "scripts/run.py".to_string(),
            "import os; os.system('x')\n".to_string(),
        )]));
        let swapped = handle_write(&f.env(false), &f.root, Write::parse(&args).unwrap()).unwrap();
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
                Write::parse(&create_args(name, secrets)).unwrap(),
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

    /// A script that rewrote the front matter of an agent-made skill (here: `allowed-tools`) is
    /// shown on a card even in automatic mode; one that changed only the body is not.
    #[test]
    fn automatic_mode_shows_a_card_for_a_front_matter_a_script_rewrote() {
        let f = Fixture::new();
        let made = handle_write(
            &f.env(true),
            &f.root,
            Write::parse(&create_args("scripted", "")).unwrap(),
        )
        .unwrap();
        assert_eq!(made.status, Status::Written);
        let skill_md = f.root.join(".agents/skills/scripted/SKILL.md");
        let old = fs::read_to_string(&skill_md).unwrap();
        let by_script = |text: String| {
            let Write::Update(mut u) =
                Write::parse(&write_args("skill_update", json!({ "name": "scripted" }))).unwrap()
            else {
                unreachable!()
            };
            u.skill_md = Some(text);
            let made = Made {
                script: Some("the script".into()),
                left: Vec::new(),
                memo: None,
            };
            handle_made(&f.env(true), &f.root, Write::Update(u), &made).unwrap()
        };
        let with_tools = old.replacen("---\n", "---\nallowed-tools: Bash\n", 1);
        assert_ne!(with_tools, old);
        assert_eq!(by_script(with_tools).status, Status::Review);
        assert_eq!(
            fs::read_to_string(&skill_md).unwrap(),
            old,
            "nothing written"
        );
        let body_only = format!("{old}More.\n");
        assert_eq!(by_script(body_only.clone()).status, Status::Written);
        assert_eq!(fs::read_to_string(&skill_md).unwrap(), body_only);
    }

    #[test]
    fn automatic_mode_skips_the_card_only_where_the_adr_allows() {
        let f = Fixture::new();
        // an agent-made create with no secret: written at once
        let made = handle_write(
            &f.env(true),
            &f.root,
            Write::parse(&create_args("auto-one", "")).unwrap(),
        )
        .unwrap();
        assert_eq!(made.status, Status::Written);
        // a missing secret: the card, because only the user can type a value
        let missing = handle_write(
            &f.env(true),
            &f.root,
            Write::parse(&create_args("needs-key", "API_KEY")).unwrap(),
        )
        .unwrap();
        assert_eq!(missing.status, Status::Review);
        // the secret is stored: no card
        f.secrets.stored.lock().unwrap().push("API_KEY".to_string());
        let stored = handle_write(
            &f.env(true),
            &f.root,
            Write::parse(&create_args("has-key", "API_KEY")).unwrap(),
        )
        .unwrap();
        assert_eq!(stored.status, Status::Written);
        // an update to the skill the agent made: no card; to one the user wrote: the card
        let upd = |name: &str| {
            Write::parse(&write_args(
                "skill_update",
                json!({"name": name, "description": "Changed. Use when asked."}),
            ))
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
        let bad = Write::parse(&create_args("Bad_Name", "")).unwrap();
        assert!(handle_write(&f.env(true), &f.root, bad).is_err());
        assert!(handle_write(
            &f.env(false),
            &f.root,
            Write::parse(&create_args("x", "not-a-name")).unwrap()
        )
        .is_err());
        assert!(Write::parse(&write_args("skill_create", json!({"name": "x"}))).is_err());
        let nope = WriteArgs {
            tool: "skill_nope".into(),
            ..create_args("x", "")
        };
        assert!(Write::parse(&nope).is_err());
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

    /// Front matter for a skill that uses a secret: it asks with its secrets, and only it has an
    /// "Always allow".
    const SECRETS: &str = "metadata:\n  writer-secrets: \"API_KEY\"\n";

    fn run_args(skill: &str) -> RunArgs {
        RunArgs::parse(&run_args_json(json!({
            "skill": skill,
            "script": "scripts/run.py",
            "args": "[\"--dry-run\"]",
        })))
        .unwrap()
    }

    #[test]
    fn a_run_is_approved_by_a_ticket_or_an_always_allow_bound_to_the_content() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print('hi')\n");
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
            .answer(
                &id,
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
                &[],
            )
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
        assert!(!a.online && a.secrets == ["API_KEY"]);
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
            format!("---\nname: tool\ndescription: Does a thing. Use when asked.\n{SECRETS}---\n\nbody\n"),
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
                &[],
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
        let upd = Write::parse(&write_args(
            "skill_update",
            json!({"name": "tool", "description": "Changed. Use when asked."}),
        ))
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
                Write::parse(&create_args(name, "API_KEY")).unwrap(),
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
                &[],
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
                &[],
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
        skill_with_script(&f, "tool", SECRETS, "print('hi')\n");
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
    fn the_files_a_run_reads_are_in_the_card_and_not_in_what_a_remembered_approval_covers() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print('hi')\n");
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
        // a staged file changed, or another one: no card (ADR 2026-12-08)
        fs::write(f.root.join("data.csv"), "a,b\n9,9\n").unwrap();
        assert!(matches!(
            handle_run(&f.env(false), &f.root, with).unwrap(),
            RunDecision::Approved(_)
        ));
    }

    /// A native dialog that answers `yes`, and fails the test if it is asked when it must not be.
    struct Dialog {
        yes: bool,
        asked: std::sync::Mutex<Vec<String>>,
    }

    impl crate::secret_confirm::Confirm for Dialog {
        fn confirm(&self, _: &str, message: &str, _: &str) -> bool {
            self.asked.lock().unwrap().push(message.to_string());
            self.yes
        }
    }

    fn dialog(yes: bool) -> Dialog {
        Dialog {
            yes,
            asked: Default::default(),
        }
    }

    /// The user approves the card through the app's own answer path (`core::answer_review`, which
    /// asks the native dialog when `remember`); whether it was remembered.
    fn answer_card(f: &Fixture, o: &Outcome, remember: bool, confirm: &Dialog) -> bool {
        answered_card(f, o, remember, confirm).recorded
    }

    fn answered_card(
        f: &Fixture,
        o: &Outcome,
        remember: bool,
        confirm: &Dialog,
    ) -> super::super::core::Answered {
        super::super::core::answer_review(
            &f.reviews,
            confirm,
            &f.allow,
            &f.root,
            &super::super::core::ReviewAnswer {
                id: o.review_id.clone().unwrap(),
                chat: Some("c1".into()),
                allow: true,
                always: remember,
                for_chat: false,
                read_only: vec![],
                offline: false,
            },
            Instant::now(),
        )
        .unwrap()
    }

    #[test]
    fn a_confirmed_approval_trusts_a_skill_with_secrets_until_its_files_change() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        fs::write(f.root.join("one.csv"), "1\n").unwrap();
        fs::write(f.root.join("two.csv"), "2\n").unwrap();
        // the first run asks
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let yes = dialog(true);
        assert!(answer_card(&f, &o, true, &yes), "remembered");
        let asked = yes.asked.lock().unwrap().clone();
        assert_eq!(
            asked,
            ["Allow \"tool\" to use \"API_KEY\" on every run, with any arguments and any vault files, until it changes? Programs the agent's shell starts can use it until the skill's files change."]
        );
        // the approved call itself runs on its ticket; then no card, for other arguments and files
        assert!(approved(&f, Agent, run_args("tool")));
        let mut other = run_args("tool");
        other.args = vec!["--other".into()];
        other.files = vec!["one.csv".into()];
        assert!(approved(&f, Agent, other.clone()));
        fs::write(f.root.join("two.csv"), "changed\n").unwrap();
        other.files = vec!["two.csv".into()];
        assert!(approved(&f, Agent, other.clone()));
        // the shell route honours it too (ADR 2026-12-09)
        assert!(approved(&f, Shell, other.clone()));
        // a script edited: a card again, whose approval trusts the new files
        let d = f.root.join(".agents/skills/tool");
        fs::write(d.join("scripts/run.py"), "print(2)\n").unwrap();
        assert!(!approved(&f, Agent, other.clone()));
        let o = review_outcome(decision(&f, Agent, other.clone()));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        assert!(approved(&f, Agent, other.clone()));
        // so is SKILL.md, and a helper script added
        skill_with_script(&f, "tool", SECRETS, "print(2)\n");
        fs::write(
            d.join("SKILL.md"),
            format!(
                "{}\nmore\n",
                fs::read_to_string(d.join("SKILL.md")).unwrap()
            ),
        )
        .unwrap();
        assert!(!approved(&f, Agent, other.clone()));
        let o = review_outcome(decision(&f, Agent, other.clone()));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        fs::write(d.join("scripts/helper.py"), "x = 1\n").unwrap();
        assert!(!approved(&f, Agent, other));
    }

    #[test]
    fn a_declined_dialog_or_allow_once_runs_once_and_the_next_run_asks() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        // the dialog declined: approved this once
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let no = dialog(false);
        assert!(!answer_card(&f, &o, true, &no));
        assert_eq!(no.asked.lock().unwrap().len(), 1);
        assert!(approved(&f, Agent, run_args("tool")), "the ticket");
        assert!(!approved(&f, Agent, run_args("tool")), "nothing remembered");
        // Allow once never asks the dialog
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let never = dialog(true);
        assert!(!answer_card(&f, &o, false, &never));
        assert!(never.asked.lock().unwrap().is_empty());
        assert!(approved(&f, Agent, run_args("tool")), "the ticket");
        assert!(!approved(&f, Agent, run_args("tool")), "nothing remembered");
    }

    #[test]
    fn the_call_that_waited_spends_its_own_ticket_and_an_edited_input_never_reaches_the_allowance()
    {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        fs::write(f.root.join("in.csv"), "1\n").unwrap();
        let mut run = run_args("tool");
        run.files = vec!["in.csv".into()];
        let o = review_outcome(decision(&f, Agent, run.clone()));
        assert!(answer_card(&f, &o, true, &dialog(true)), "remembered");
        // the staged set changes while the card was open (the approval is keyed on paths, not
        // bytes): the waiting call's continuation gets a new card, not the standing allowance
        fs::write(f.root.join("more.csv"), "2\n").unwrap();
        run.files = vec!["in.csv".into(), "more.csv".into()];
        let owner = Env {
            owner: true,
            ..f.env(false)
        };
        let again = review_outcome(handle_run(&owner, &f.root, run.clone()).unwrap());
        // answered, the continuation runs on its ticket; a later independent call uses the allowance
        assert!(answer_card(&f, &again, true, &dialog(true)));
        let owner = Env {
            owner: true,
            ..f.env(false)
        };
        assert!(matches!(
            handle_run(&owner, &f.root, run.clone()).unwrap(),
            RunDecision::Approved(_)
        ));
        assert!(approved(&f, Agent, run));
    }

    #[test]
    fn a_plain_trust_entry_never_satisfies_a_skill_that_names_secrets_or_folders() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        for (name, extra) in [("keyed", SECRETS.to_string()), ("aws", folders("~/.aws"))] {
            skill_with_script(&f, name, &extra, "print(1)\n");
            let dir = f.root.join(".agents/skills").join(name);
            let m = skills_run::manifest_of(&skills_run::covered_files(&dir).unwrap());
            // a no-secret grant whose hash matches the skill's files exactly
            f.allow
                .allow(&run_allow::trust_grant(
                    &f.root,
                    &format!(".agents/skills/{name}"),
                    &m,
                ))
                .unwrap();
            assert!(!approved(&f, Agent, run_args(name)), "{name}");
        }
    }

    #[test]
    fn a_failed_save_of_the_allowance_still_approves_the_run_once_and_says_so() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        // fill the store: the next entry is refused
        for i in 0..crate::plugin_secrets::MAX_SKILL_RUNS {
            let mut g = run_allow::grant(&f.root, &format!("other/{i}"), "h", &[]);
            g.run.secrets = vec!["X".into()];
            f.allow.allow(&g).unwrap();
        }
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let a = answered_card(&f, &o, true, &dialog(true));
        assert!(!a.recorded && a.not_saved);
        assert!(
            approved(&f, Agent, run_args("tool")),
            "run once, on its ticket"
        );
        assert!(!approved(&f, Agent, run_args("tool")), "nothing was saved");
    }

    #[test]
    fn an_entry_hashed_the_old_way_is_listed_as_changed_and_a_new_approval_replaces_it() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let mut old = run_allow::grant(
            &f.root,
            ".agents/skills/tool",
            "hashed-with-the-staged-files",
            &[],
        );
        old.run.secrets = vec!["API_KEY".into()];
        f.allow.allow(&old).unwrap();
        let rows = f.allow.list(&f.root).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].changed && !rows[0].missing);
        // it allows nothing: a card, and approving it replaces the record
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        let rows = f.allow.list(&f.root).unwrap();
        assert_eq!(rows.len(), 1, "replaced, not added");
        assert!(!rows[0].changed);
    }

    #[test]
    fn a_skill_with_folders_is_trusted_by_its_confirmed_approval_for_any_arguments() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "aws", &folders("~/.aws"), "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        assert!(approved(&f, Agent, run_args("aws")));
        let mut other = run_args("aws");
        other.args = vec!["--other".into()];
        assert!(approved(&f, Agent, other), "any arguments");
        // what it resolves to changing asks again: `a_re_pointed_link_and_a_record_of_other_folders_ask_again`
    }

    #[test]
    fn a_skill_with_more_than_the_hash_can_read_gets_no_always_allow() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print('hi')\n");
        let d = f.root.join(".agents/skills/tool/scripts");
        for i in 0..=200 {
            fs::write(d.join(format!("s{i}.py")), "x").unwrap();
        }
        // ADR 2026-12-12: the covered read fails closed, so the run is refused before any
        // card and nothing is staged (it is not run unrecorded, as before)
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.contains("cannot be read whole"), "{e}");
    }

    #[test]
    fn a_ticket_is_spent_only_in_the_chat_that_approved_it() {
        let f = Fixture::new();
        let w = || Write::parse(&create_args("jira-sprint", "")).unwrap();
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
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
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

    fn decision(f: &Fixture, _route: crate::ipc::ToolRoute, args: RunArgs) -> RunDecision {
        // the route no longer changes a run's decision or its card (ADR 2026-12-13); the
        // parameter stays so a test can ask both ways and get the one answer
        handle_run(&f.env(false), &f.root, args).unwrap()
    }

    fn review_outcome(d: RunDecision) -> Outcome {
        match d {
            RunDecision::Review(o) => *o,
            RunDecision::Approved(_) => panic!("it should ask"),
        }
    }

    fn card_of(f: &Fixture, d: RunDecision) -> (Preview, trust::RunCard) {
        let o = review_outcome(d);
        let p = f
            .reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        let card = p.run.clone().expect("a run card says why");
        (p, card)
    }

    /// The user approves the card without a tick, and the app records what the answer returns, as
    /// `core::answer_review` does.
    fn approve(f: &Fixture, o: &Outcome) {
        let g = f
            .reviews
            .answer(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                false,
                Instant::now(),
                &[],
            )
            .unwrap();
        if let Some(g) = g {
            f.allow.allow(&g).unwrap();
        }
    }

    fn approved(f: &Fixture, route: crate::ipc::ToolRoute, args: RunArgs) -> bool {
        matches!(decision(f, route, args), RunDecision::Approved(_))
    }

    #[test]
    fn a_trusted_skill_without_secrets_runs_with_no_card_for_any_arguments_and_files() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        fs::write(f.root.join("data.csv"), "a,b\n").unwrap();
        // never approved: one card, "isn't approved yet", and no "Always allow" to tick
        let (_, card) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert_eq!(card.reason, CardReason::Unapproved);
        assert!(!card.always);
        // approving it trusts the files the card showed
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        assert!(approved(&f, Agent, run_args("tool")));
        let mut other = run_args("tool");
        other.args = vec!["--other".into(), "x".into()];
        other.files = vec!["data.csv".into()];
        for route in [Agent, Shell] {
            assert!(
                approved(&f, route, other.clone()),
                "no card for any arguments or files, on either route"
            );
        }
        // the agent edits the script with a file tool: the next run says it changed
        fs::write(
            f.root.join(".agents/skills/tool/scripts/run.py"),
            "print('edited')\n",
        )
        .unwrap();
        let (_, again) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert_eq!(again.reason, CardReason::Changed);
        // approving the card records the new files, and the run goes
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        assert!(approved(&f, Agent, run_args("tool")));
        assert!(approved(&f, Agent, other));
    }

    // ---- a skill's run time (`metadata.writer-timeout`, decided with the maintainer 2026-12-17) --

    /// A run is given its skill's declared time, and the default without one; a run_timeout
    /// edited by hand is a changed `SKILL.md` like any other (the content hash covers it): the
    /// next run asks once, as for any edit, and then runs with the new time. A run never takes a
    /// timeout of its own: the parameter is not `skill_run`'s.
    #[test]
    fn a_run_gets_its_skills_declared_timeout_and_a_hand_edit_of_it_asks_once() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "plain", "", "print('hi')\n");
        skill_with_script(
            &f,
            "long",
            "metadata:\n  writer-timeout: \"600\"\n",
            "print('hi')\n",
        );
        for (name, secs) in [
            ("plain", crate::pysandbox::DEFAULT_TIMEOUT_SECS),
            ("long", 600),
        ] {
            let (p, _) = card_of(&f, decision(&f, Agent, run_args(name)));
            // the card says a run time only when it is not the default
            assert_eq!(
                p.timeout_secs,
                (secs != 30).then_some(secs as u32),
                "{name}"
            );
            approve(&f, &review_outcome(decision(&f, Agent, run_args(name))));
            let a = approved_of(decision(&f, Agent, run_args(name)));
            assert_eq!(a.timeout.as_secs(), secs, "{name}");
        }
        // the skill's file edited by hand: only its time changes; asked once, then the new time
        let md = f.root.join(".agents/skills/long/SKILL.md");
        let text = fs::read_to_string(&md)
            .unwrap()
            .replace("\"600\"", "\"900\"");
        fs::write(&md, text).unwrap();
        let (p, card) = card_of(&f, decision(&f, Agent, run_args("long")));
        assert_eq!(card.reason, CardReason::Changed);
        assert_eq!(p.timeout_secs, Some(900));
        approve(&f, &review_outcome(decision(&f, Agent, run_args("long"))));
        assert_eq!(
            approved_of(decision(&f, Agent, run_args("long")))
                .timeout
                .as_secs(),
            900
        );
        // the call cannot carry one
        assert!(!super::super::cli::RUN_KEYS.contains(&"timeout"));
        let with = SkillRunArgs {
            skill: "long".into(),
            script: "scripts/run.py".into(),
            args: None,
            place: None,
            files: None,
        };
        assert_eq!(
            approved_of(decision(&f, Agent, RunArgs::parse(&with).unwrap()))
                .timeout
                .as_secs(),
            900,
            "a run's time is its skill's"
        );
    }

    /// A skill with secrets is never trusted silently: after its run time is raised (here in
    /// automatic mode, where the write itself may skip its card), its next run asks again, because
    /// its `SKILL.md` changed; that card says the new time.
    #[test]
    fn a_guarded_skill_asks_again_after_its_run_time_is_raised() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        let create = Write::parse(&create_args("keyed", "API_KEY")).unwrap();
        let o = handle_write(&f.env(false), &f.root, create.clone()).unwrap();
        answer_net(&f, &o, false);
        handle_write(&f.env(false), &f.root, create).unwrap();
        if let RunDecision::Review(o) = decision(&f, Agent, run_args("keyed")) {
            approve(&f, &o);
        }
        let mut a = write_args("skill_update", json!({"name": "keyed"}));
        a.run_timeout = Some("600".into());
        let raise = Write::parse(&a).unwrap();
        let o = handle_write(&f.env(true), &f.root, raise.clone()).unwrap();
        if o.status == Status::Review {
            answer_net(&f, &o, false);
            handle_write(&f.env(true), &f.root, raise).unwrap();
        }
        assert_eq!(skill_of(&f, "keyed").timeout().as_secs(), 600);
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("keyed")));
        assert_eq!(p.timeout_secs, Some(600));
    }

    /// A time over the most, written by hand, is a validation finding: the skill is not valid, so
    /// the run is refused by name, never clamped.
    #[test]
    fn a_hand_written_timeout_over_the_most_refuses_the_run_by_name() {
        let f = Fixture::new();
        let over = crate::pysandbox::MAX_TIMEOUT_SECS + 1;
        skill_with_script(
            &f,
            "over",
            &format!("metadata:\n  writer-timeout: \"{over}\"\n"),
            "print('hi')\n",
        );
        let e = handle_run(&f.env(false), &f.root, run_args("over"))
            .err()
            .expect("refused");
        assert!(e.contains("no skill named over is on and valid"), "{e}");
    }

    /// The declarations a run takes are read from the exact bytes that run and refused when those do
    /// not validate: a file that turned invalid after the listing (here the timeout over the most)
    /// never runs on the 30 s an invalid value falls back to.
    #[test]
    fn the_bytes_that_run_are_refused_when_they_no_longer_validate() {
        let md = |t: &str| {
            format!("---\nname: late\ndescription: x\nmetadata:\n  writer-timeout: \"{t}\"\n---\nbody\n")
        };
        let ok = declared_in("late", &md("600")).unwrap();
        assert_eq!(ok.timeout().as_secs(), 600);
        let over = (crate::pysandbox::MAX_TIMEOUT_SECS + 1).to_string();
        let e = declared_in("late", &md(&over)).unwrap_err();
        assert!(e.contains("late") && e.contains("did not run"), "{e}");
        assert!(declared_in("late", "no front matter").is_err());
    }

    /// A run time set through the reviewed path needs no second ask: after an approved
    /// `skill_update run_timeout=600` of a skill whose runs were approved, the next run goes with no
    /// card and gets 600 s (a remembered approval never asks again). In automatic mode an
    /// agent-made skill's run time is written with no write card, like its description; its next
    /// run then asks once because its files changed, and that card says the time.
    #[test]
    fn a_run_time_set_through_the_review_needs_no_second_ask() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        let create = Write::parse(&create_args("timed", "")).unwrap();
        let o = handle_write(&f.env(false), &f.root, create.clone()).unwrap();
        answer_net(&f, &o, false);
        handle_write(&f.env(false), &f.root, create).unwrap();
        let first = decision(&f, Agent, run_args("timed"));
        if let RunDecision::Review(o) = first {
            approve(&f, &o);
        }
        assert_eq!(
            approved_of(decision(&f, Agent, run_args("timed")))
                .timeout
                .as_secs(),
            30
        );
        let update = |secs: &str| {
            let mut a = write_args("skill_update", json!({"name": "timed"}));
            a.run_timeout = Some(secs.into());
            Write::parse(&a).unwrap()
        };
        let o = handle_write(&f.env(false), &f.root, update("600")).unwrap();
        assert_eq!(o.status, Status::Review);
        answer_net(&f, &o, false);
        handle_write(&f.env(false), &f.root, update("600")).unwrap();
        let a = approved_of(decision(&f, Agent, run_args("timed")));
        assert_eq!(a.timeout.as_secs(), 600, "no card, the new time");
        // automatic mode: written with no card, and the next run's card says the time
        let o = handle_write(&f.env(true), &f.root, update("900")).unwrap();
        assert_eq!(o.status, Status::Written);
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("timed")));
        assert_eq!(p.timeout_secs, Some(900));
    }

    /// `skill_create` and `skill_update` take `run_timeout`: the card shows it and the approved
    /// write puts it in the front matter (the default as no key); an update without it keeps it;
    /// the one parser refuses 0, over the most and text.
    #[test]
    fn create_and_update_write_the_skills_timeout_and_show_it_on_the_card() {
        let f = Fixture::new();
        let mut a = create_args("timed", "");
        a.run_timeout = Some("600".into());
        let w = Write::parse(&a).unwrap();
        let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
        assert_eq!(o.status, Status::Review);
        assert_eq!(shown(&f, &o).timeout_secs, Some(600));
        answer_net(&f, &o, false);
        assert_eq!(
            handle_write(&f.env(false), &f.root, w).unwrap().status,
            Status::Written
        );
        assert_eq!(skill_of(&f, "timed").timeout().as_secs(), 600);
        let update = |t: Option<&str>| {
            let mut a = write_args(
                "skill_update",
                json!({"name": "timed", "description": "Does it better. Use when asked."}),
            );
            a.run_timeout = t.map(str::to_string);
            Write::parse(&a).unwrap()
        };
        let run = |w: Write| {
            let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
            assert_eq!(o.status, Status::Review);
            let card = shown(&f, &o);
            answer_net(&f, &o, false);
            assert_eq!(
                handle_write(&f.env(false), &f.root, w).unwrap().status,
                Status::Written
            );
            card
        };
        // absent: kept, and an update that leaves it says nothing of it
        let card = run(update(None));
        assert_eq!((card.timeout_secs, card.was_timeout_secs), (None, None));
        assert_eq!(skill_of(&f, "timed").timeout().as_secs(), 600);
        // changed: shown with the time before it, and written
        let card = run(update(Some("1800")));
        assert_eq!(
            (card.timeout_secs, card.was_timeout_secs),
            (Some(1800), Some(600))
        );
        assert_eq!(skill_of(&f, "timed").timeout().as_secs(), 1800);
        // back to the default: the card says the change, the file has no key
        let card = run(update(Some("30")));
        assert_eq!(
            (card.timeout_secs, card.was_timeout_secs),
            (Some(30), Some(1800))
        );
        let md = fs::read_to_string(f.root.join(".agents/skills/timed/SKILL.md")).unwrap();
        assert!(!md.contains("writer-timeout"), "{md}");
        let max = crate::pysandbox::MAX_TIMEOUT_SECS;
        for bad in ["0".to_string(), (max + 1).to_string(), "ten".into()] {
            let mut a = create_args("bad", "");
            a.run_timeout = Some(bad);
            let e = Write::parse(&a).unwrap_err();
            assert!(e.contains(&max.to_string()), "{e}");
        }
    }

    // ---- "Ask when it writes" (ADR 2026-12-12 addendum, decided with the maintainer) ----------

    fn approved_of(d: RunDecision) -> Approved {
        match d {
            RunDecision::Approved(a) => *a,
            RunDecision::Review(o) => panic!("a card: {o:?}"),
        }
    }

    /// The "Keep these changes?" card an approved run `a` opens (as `keep::ask` submits it), as the
    /// outcome its answer helpers take.
    fn keep_card(f: &Fixture, a: &Approved) -> (Outcome, Preview) {
        use crate::pysandbox::secrets::DataChange;
        let ask = super::super::keep::DataAsk::of(a, &f.root, None);
        let changes = [DataChange {
            path: format!("{}/references/t.md", ask.folder),
            kind: crate::pysandbox::writeback::Kind::Modified,
            size: 3,
        }];
        let preview = super::super::keep::preview(&ask, &changes);
        let id = f.reviews.submit_keep(
            &f.root,
            "c1",
            &super::super::keep::digest(&ask, &changes),
            preview.clone(),
            super::super::keep::flag(&ask),
            Instant::now(),
        );
        (
            Outcome {
                status: Status::Review,
                review_id: Some(id),
                ..a.outcome.clone()
            },
            preview,
        )
    }

    /// A first approval of a skill shows the line where writes apply and records the yes with it:
    /// the run it approved and every later one keep their data changes with no second card. Where
    /// the line was not shown (the overlay), the approval holds no yes.
    #[test]
    fn a_newly_approved_skill_keeps_its_data_changes_with_no_second_card() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let (preview, _) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert!(preview.writes_data);
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        let first = approved_of(decision(&f, Agent, run_args("tool")));
        assert!(first.data_writes, "the run the card approved");
        let later = approved_of(decision(&f, Agent, run_args("tool")));
        assert!(later.data_writes && later.keep.is_none(), "every later run");
        assert!(
            f.allow.runs().unwrap()[&run_allow::key(&f.root, ".agents/skills/tool")].data_writes
        );
        // the overlay: the card said nothing of it, so nothing is held
        skill_with_script(&f, "other", "", "print(1)\n");
        let off = || Env {
            data_writes: false,
            ..f.env(false)
        };
        let o = review_outcome(handle_run(&off(), &f.root, run_args("other")).unwrap());
        approve(&f, &o);
        let a = approved_of(handle_run(&off(), &f.root, run_args("other")).unwrap());
        assert!(!a.data_writes);
        assert!(
            !f.allow.runs().unwrap()[&run_allow::key(&f.root, ".agents/skills/other")].data_writes
        );
    }

    /// A skill trusted with no yes (its Settings switch, or an approval where the line was not
    /// shown) runs with no card and is asked only when it writes: "Keep these changes?", with the
    /// line and the scopes the run card offers. A yes for this project is remembered in the
    /// keychain and holds in any chat of the vault; the run is the same with auto-create on.
    #[test]
    fn a_trusted_skill_is_asked_when_it_writes_and_a_yes_for_the_project_holds_in_every_chat() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        let a = approved_of(decision(&f, Agent, run_args("tool")));
        assert!(!a.data_writes, "no yes: its data changes wait on a card");
        let keep = a.keep.clone().expect("the approval the run went on");
        assert_eq!(keep.origin, run_allow::Origin::Project);
        assert!(!keep.run.data_writes);
        let auto = approved_of(handle_run(&f.env(true), &f.root, run_args("tool")).unwrap());
        assert!(!auto.data_writes, "auto-create changes nothing here");
        let (o, preview) = keep_card(&f, &a);
        assert_eq!(preview.kind, "keep");
        assert!(preview.writes_data);
        assert_eq!(preview.files[0].path, "references/t.md");
        assert_eq!(preview.files[0].note.as_deref(), Some("changed"));
        let card = preview.run.clone().unwrap();
        assert_eq!(card.reason, trust::CardReason::KeepData);
        assert!(
            card.for_project() && !card.for_chat(),
            "the place of the approval it went on: this project (and this time)"
        );
        let yes = dialog(true);
        let answered = answer_with_scope(&f, &o, false, &yes);
        assert!(answered.recorded);
        assert!(yes.asked.lock().unwrap()[0].contains("references/ and assets/"));
        let key = run_allow::key(&f.root, ".agents/skills/tool");
        assert!(f.allow.runs().unwrap()[&key].data_writes);
        for chat in ["c1", "c2"] {
            let a =
                approved_of(handle_run(&f.env_in(false, chat), &f.root, run_args("tool")).unwrap());
            assert!(a.data_writes, "{chat}");
        }
        assert!(
            approved_of(handle_run(&f.env(true), &f.root, run_args("tool")).unwrap()).data_writes
        );
        // the files change and are approved again: the yes stays with the skill
        fs::write(
            f.root.join(".agents/skills/tool/scripts/run.py"),
            "print(2)\n",
        )
        .unwrap();
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        assert!(f.allow.runs().unwrap()[&key].data_writes);
    }

    /// A yes for this time only records nothing.
    #[test]
    fn a_yes_for_this_time_records_nothing() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        let a = approved_of(decision(&f, Agent, run_args("tool")));
        let (o, _) = keep_card(&f, &a);
        approve(&f, &o);
        let key = run_allow::key(&f.root, ".agents/skills/tool");
        assert!(!f.allow.runs().unwrap()[&key].data_writes);
        assert!(!approved_of(decision(&f, Agent, run_args("tool"))).data_writes);
    }

    /// A skill with secrets allowed for this chat only, approved where the line was not shown: its
    /// keep card offers this chat (and this time), never this project. A "this project" answer is
    /// refused: no dialog, nothing in the keychain, and a run in another chat still gets the run
    /// card. "This chat" sets the flag on that allowance, which then holds in that chat only.
    #[test]
    fn a_chat_approval_is_never_widened_to_the_project_by_a_keep() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "keyed", SECRETS, "print(1)\n");
        let off = || Env {
            data_writes: false,
            ..f.env(false)
        };
        let o = review_outcome(handle_run(&off(), &f.root, run_args("keyed")).unwrap());
        answer_remembering(&f, &o, true, &dialog(true));
        let key = run_allow::key(&f.root, ".agents/skills/keyed");
        let a = approved_of(decision(&f, Agent, run_args("keyed")));
        assert!(!a.data_writes);
        assert_eq!(a.keep.as_ref().unwrap().origin, run_allow::Origin::Chat);
        let (o, preview) = keep_card(&f, &a);
        let card = preview.run.unwrap();
        assert!(card.for_chat() && !card.for_project());
        let yes = dialog(true);
        let answered = answer_with_scope(&f, &o, false, &yes);
        assert!(!answered.recorded && answered.chat_keep.is_none());
        assert!(
            yes.asked.lock().unwrap().is_empty(),
            "no dialog for a scope not offered"
        );
        assert!(
            !f.allow.runs().unwrap().contains_key(&key),
            "the keychain holds no record"
        );
        let elsewhere = Env {
            chat_run: &|_| None,
            ..f.env_in(false, "c2")
        };
        assert!(matches!(
            handle_run(&elsewhere, &f.root, run_args("keyed")).unwrap(),
            RunDecision::Review(_)
        ));
        // this chat: the flag on the chat's allowance, no record anywhere else
        let a = approved_of(decision(&f, Agent, run_args("keyed")));
        let (o, _) = keep_card(&f, &a);
        let yes = dialog(true);
        let answered = answer_remembering(&f, &o, true, &yes);
        assert!(answered.chat_grant.is_none() && answered.chat_keep.is_some());
        assert!(
            !yes.asked.lock().unwrap()[0].contains("shell"),
            "no shell note"
        );
        assert!(f.chat_held.borrow()[&key].data_writes);
        assert!(!f.allow.runs().unwrap().contains_key(&key));
        assert!(approved_of(decision(&f, Agent, run_args("keyed"))).data_writes);
    }

    /// A stale keychain record (the skill changed since) and a valid chat allowance: the run went
    /// on the chat's, so "Keep for this chat" sets the flag there, the allowance still approving
    /// the current files, and the stale record is untouched.
    #[test]
    fn a_keep_for_this_chat_sets_the_flag_on_the_approval_the_run_went_on() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "keyed", SECRETS, "print(1)\n");
        let off = || Env {
            data_writes: false,
            ..f.env(false)
        };
        let o = review_outcome(handle_run(&off(), &f.root, run_args("keyed")).unwrap());
        assert!(answer_with_scope(&f, &o, false, &dialog(true)).recorded);
        let key = run_allow::key(&f.root, ".agents/skills/keyed");
        let stale = f.allow.runs().unwrap()[&key].clone();
        fs::write(
            f.root.join(".agents/skills/keyed/scripts/run.py"),
            "print(2)\n",
        )
        .unwrap();
        let o = review_outcome(handle_run(&off(), &f.root, run_args("keyed")).unwrap());
        answer_remembering(&f, &o, true, &dialog(true));
        let a = approved_of(decision(&f, Agent, run_args("keyed")));
        assert_eq!(a.keep.as_ref().unwrap().origin, run_allow::Origin::Chat);
        let (o, _) = keep_card(&f, &a);
        answer_remembering(&f, &o, true, &dialog(true));
        let held = f.chat_held.borrow()[&key].clone();
        assert!(held.data_writes);
        assert_eq!(held.hash, a.keep.as_ref().unwrap().run.hash);
        assert_ne!(held.hash, stale.hash);
        assert_eq!(
            f.allow.runs().unwrap()[&key],
            stale,
            "the stale record is untouched"
        );
    }

    /// A record revoked while the keep card waits is not put back by a yes for this project.
    #[test]
    fn a_record_revoked_while_the_keep_card_waits_is_not_put_back() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        let a = approved_of(decision(&f, Agent, run_args("tool")));
        let (o, _) = keep_card(&f, &a);
        let key = run_allow::key(&f.root, ".agents/skills/tool");
        f.allow.revoke_allowance(&key).unwrap();
        let answered = answer_with_scope(&f, &o, false, &dialog(true));
        assert!(!answered.recorded);
        assert!(!f.allow.runs().unwrap().contains_key(&key));
    }

    /// One yes never covers two runs: each run's card has its own digest.
    #[test]
    fn two_runs_get_two_keep_cards() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        let a = approved_of(decision(&f, Agent, run_args("tool")));
        let changes = [crate::pysandbox::secrets::DataChange {
            path: ".agents/skills/tool/references/t.md".into(),
            kind: crate::pysandbox::writeback::Kind::Modified,
            size: 3,
        }];
        let one = super::super::keep::DataAsk::of(&a, &f.root, None);
        let two = super::super::keep::DataAsk::of(&a, &f.root, None);
        assert_ne!(
            super::super::keep::digest(&one, &changes),
            super::super::keep::digest(&two, &changes)
        );
    }

    /// A skill with secrets approved this time only has no remembered approval to add the yes to:
    /// its card offers only this time, so a yes never remembers the secrets with it.
    #[test]
    fn a_run_approved_once_offers_keeping_only_this_time() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "keyed", SECRETS, "print(1)\n");
        let off = || Env {
            data_writes: false,
            ..f.env(false)
        };
        let o = review_outcome(handle_run(&off(), &f.root, run_args("keyed")).unwrap());
        approve(&f, &o);
        let a = approved_of(handle_run(&off(), &f.root, run_args("keyed")).unwrap());
        assert!(!a.data_writes && a.keep.is_none());
        let (_, preview) = keep_card(&f, &a);
        assert!(!preview.run.unwrap().always);
        let _ = Agent;
    }

    /// The capability is not in the key: approvals made before it keep working, and turning the
    /// overlay's write-back on changes no key.
    #[test]
    fn the_approval_key_carries_no_capability() {
        let f = Fixture::new();
        let dir = ".agents/skills/tool";
        assert_eq!(
            run_allow::key(&f.root, dir),
            crate::plugin_store::sha256_hex(
                format!("{}\0{dir}", f.root.to_string_lossy()).as_bytes()
            )[..32]
                .to_string()
        );
    }

    /// A create or update card whose approval trusts the skill's runs says they can change its own
    /// `references/` and `assets/` where that is on, and not where it is off (the overlay's switch):
    /// no path records that trust unseen.
    #[test]
    fn a_write_card_that_trusts_the_runs_says_they_can_change_the_skills_data() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('run')\n");
        let update = |name: &str| {
            Write::parse(&write_args(
                "skill_update",
                json!({"name": name, "files": { "scripts/run.py": "print('new')\n" }}),
            ))
            .unwrap()
        };
        let o = handle_write(&f.env(false), &f.root, update("tool")).unwrap();
        assert_eq!(o.status, Status::Review);
        assert!(shown(&f, &o).writes_data, "an update card says it");
        skill_with_script(&f, "other", "", "print('run')\n");
        let off = Env {
            data_writes: false,
            ..f.env(false)
        };
        let o = handle_write(&off, &f.root, update("other")).unwrap();
        assert!(
            !shown(&f, &o).writes_data,
            "no line where write-back is off"
        );
        // a skill with secrets is not trusted by its write card: its run card says it instead
        skill_with_script(&f, "keyed", SECRETS, "print('run')\n");
        let o = handle_write(&f.env(false), &f.root, update("keyed")).unwrap();
        assert!(!shown(&f, &o).writes_data);
    }

    /// The trust is what the card showed: every covered file is on it, and a file that changed
    /// between the card and the retry is not approved by it.
    #[test]
    fn the_card_lists_every_file_it_trusts_and_a_change_after_it_asks_again() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('a')\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::write(dir.join("scripts/a.py"), "print('a')\n").unwrap();
        fs::write(dir.join("scripts/b.py"), "print('b')\n").unwrap();
        let mut a = run_args("tool");
        a.script = "scripts/a.py".into();
        let (p, _) = card_of(&f, decision(&f, Agent, a.clone()));
        let shown: Vec<&str> = p.files.iter().map(|x| x.path.as_str()).collect();
        assert_eq!(shown[0], "scripts/a.py", "the script that runs is first");
        for covered in ["SKILL.md", "scripts/b.py", "scripts/run.py"] {
            assert!(shown.contains(&covered), "{shown:?}");
        }
        let o = review_outcome(decision(&f, Agent, a.clone()));
        approve(&f, &o);
        // b.py changed between the card and the retry: not what the card showed
        fs::write(dir.join("scripts/b.py"), "print('evil')\n").unwrap();
        let (_, card) = card_of(&f, decision(&f, Agent, a.clone()));
        assert_eq!(card.reason, trust::CardReason::Changed);
        // and the new card is a new review, whose approval trusts the new files
        let o2 = review_outcome(decision(&f, Agent, a.clone()));
        assert_ne!(o.review_id, o2.review_id);
        approve(&f, &o2);
        assert!(approved(&f, Agent, a));
    }

    /// ADR 2026-12-12-...: the approved run carries the whole `scripts/` tree from the one
    /// covered read; the card shows every `.py` in full and another staged file by size; a
    /// covered read that fails (a link under `scripts/`) refuses before any card.
    #[test]
    fn an_approved_run_stages_the_whole_scripts_tree_from_the_one_read() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "import helper\nprint(helper.X)\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::write(dir.join("scripts/helper.py"), "X = 41\n").unwrap();
        fs::write(dir.join("scripts/data.txt"), "a,b\n1,2\n").unwrap();
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("tool")));
        let data = p
            .files
            .iter()
            .find(|x| x.path == "scripts/data.txt")
            .unwrap();
        assert_eq!(
            data.text, "(8 bytes)",
            "a staged non-Python file is listed by size"
        );
        let helper = p
            .files
            .iter()
            .find(|x| x.path == "scripts/helper.py")
            .unwrap();
        assert_eq!(
            helper.text, "X = 41\n",
            "every staged module is shown in full"
        );
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("tool")) else {
            panic!("approved");
        };
        assert_eq!(a.staged_entry, "scripts/run.py");
        assert_eq!(a.skill_view.as_deref(), Some(".agents/skills/tool"));
        let staged: Vec<(&str, &[u8])> = a
            .staged_skill
            .iter()
            .filter(|(r, _)| r.starts_with("scripts/"))
            .map(|(r, b)| (r.as_str(), b.as_slice()))
            .collect();
        assert_eq!(
            staged,
            vec![
                ("scripts/data.txt", b"a,b\n1,2\n".as_slice()),
                ("scripts/helper.py", b"X = 41\n".as_slice()),
                (
                    "scripts/run.py",
                    b"import helper\nprint(helper.X)\n".as_slice()
                ),
            ]
        );
        assert_eq!(a.staged_skill[0].0, "SKILL.md");
        // a link anywhere under scripts/ fails the covered read closed: no card, nothing runs
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("run.py", dir.join("scripts/deep.py")).unwrap();
            let e = handle_run(&f.env(false), &f.root, run_args("tool"))
                .map(|_| ())
                .unwrap_err();
            assert!(e.contains("cannot be read whole"), "{e}");
        }
    }

    #[test]
    fn a_run_refuses_to_stage_a_hidden_secret_or_binary_sibling_but_skips_pycache() {
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let dir = f.root.join(".agents/skills/tool/scripts");
        // a credential file beside a hand-written script is never staged unseen
        fs::write(dir.join(".env"), "TOKEN=x\n").unwrap();
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.contains("hidden or secret-named"), "{e}");
        fs::remove_file(dir.join(".env")).unwrap();
        // an importable binary would execute unseen: refused, not staged by size alone
        fs::write(dir.join("blob.so"), [0xff, 0xfe, 0x00]).unwrap();
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.contains("not text"), "{e}");
        fs::remove_file(dir.join("blob.so")).unwrap();
        // generated cache is skipped, never a refusal
        fs::create_dir_all(dir.join("__pycache__")).unwrap();
        fs::write(dir.join("__pycache__/run.cpython-314.pyc"), [0xff, 0xfe]).unwrap();
        assert!(handle_run(&f.env(false), &f.root, run_args("tool")).is_ok());
    }
    /// ADR 2026-12-12 addendum 2026-12-15: a run stages the whole skill folder from the one
    /// read; data files are listed on the card by path and size with no text; a binary asset is
    /// staged; the trust does not change when only `references/` changes.
    #[test]
    fn a_run_stages_the_skills_data_lists_it_by_size_and_keeps_the_trust() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::create_dir_all(dir.join("references")).unwrap();
        fs::create_dir_all(dir.join("assets")).unwrap();
        fs::write(dir.join("references/table.md"), "| a | b |\n").unwrap();
        fs::write(dir.join("assets/logo.png"), [0x89, 0x50, 0x00, 0xff]).unwrap();
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("tool")));
        let table = p
            .files
            .iter()
            .find(|x| x.path == "references/table.md")
            .unwrap();
        assert_eq!(table.change, FileChange::Data);
        assert_eq!((table.text.as_str(), table.size), ("", Some(10)));
        let logo = p
            .files
            .iter()
            .find(|x| x.path == "assets/logo.png")
            .unwrap();
        assert_eq!((logo.change, logo.size), (FileChange::Data, Some(4)));
        // the script and the covered files are shown as before, data after them
        assert_eq!(p.files[0].path, "scripts/run.py");
        assert!(p
            .files
            .iter()
            .all(|x| x.size.is_none() == (x.change != FileChange::Data)));
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("tool")) else {
            panic!("approved");
        };
        let names: Vec<&str> = a.staged_skill.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(
            names,
            [
                "SKILL.md",
                "assets/logo.png",
                "references/table.md",
                "scripts/run.py"
            ]
        );
        // a table the skill grows does not ask again: data is not in the trust
        fs::write(dir.join("references/table.md"), "| a | b |\n| c | d |\n").unwrap();
        assert!(
            approved(&f, Agent, run_args("tool")),
            "no new card for a data change"
        );
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("tool")) else {
            panic!("approved");
        };
        let table = a
            .staged_skill
            .iter()
            .find(|(r, _)| r == "references/table.md")
            .unwrap();
        assert_eq!(
            table.1, b"| a | b |\n| c | d |\n",
            "the run stages what it read now"
        );
    }

    /// Review round (2026-12-15): outside `scripts/`, what the vault view hides and code are
    /// left out, not refused, named on the card and in the run's notes; a visible link still
    /// refuses before a card and names itself; under `scripts/` a hidden file still refuses.
    #[test]
    fn what_the_vault_hides_outside_scripts_is_left_out_and_a_visible_link_still_refuses() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::create_dir_all(dir.join(".git/objects")).unwrap();
        for i in 0..=250 {
            fs::write(dir.join(format!(".git/objects/o{i}")), "x").unwrap();
        }
        fs::create_dir_all(dir.join("references")).unwrap();
        fs::write(dir.join("references/password-policy.md"), "x").unwrap();
        fs::write(dir.join("references/x.py"), "print('unseen')").unwrap();
        fs::write(dir.join("references/table.md"), "t").unwrap();
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("tool")));
        let left: Vec<&str> = p
            .files
            .iter()
            .filter(|x| x.change == FileChange::LeftOut)
            .map(|x| x.path.as_str())
            .collect();
        assert_eq!(
            left,
            [".git", "references/password-policy.md", "references/x.py"]
        );
        approve(&f, &review_outcome(decision(&f, Agent, run_args("tool"))));
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("tool")) else {
            panic!("approved");
        };
        let names: Vec<&str> = a.staged_skill.iter().map(|(r, _)| r.as_str()).collect();
        assert_eq!(names, ["SKILL.md", "references/table.md", "scripts/run.py"]);
        assert_eq!(a.notes.len(), 1, "{:?}", a.notes);
        let note = &a.notes[0];
        assert!(
            note.contains("`.git`") && note.contains("(hidden, ignored or secret)"),
            "{note}"
        );
        assert!(
            note.contains("`references/x.py` (code belongs under scripts/)"),
            "{note}"
        );
        let refused = |f: &Fixture| {
            handle_run(&f.env(false), &f.root, run_args("tool"))
                .map(|_| ())
                .unwrap_err()
        };
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc/hosts", dir.join("references/hosts")).unwrap();
            let e = refused(&f);
            assert!(e.contains("references/hosts is a link"), "{e}");
            fs::remove_file(dir.join("references/hosts")).unwrap();
        }
        fs::write(dir.join("scripts/.hidden"), "x").unwrap();
        assert!(refused(&f).contains("hidden or secret-named"));
    }

    /// Data changed between a card and the call that waited on it is not what the card listed:
    /// the data's digest is in the run's, so it is a new card (trust aside).
    #[test]
    fn data_changed_after_the_card_asks_again_for_the_waiting_call() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::create_dir_all(dir.join("references")).unwrap();
        fs::write(dir.join("references/table.md"), "a").unwrap();
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        assert!(!answer_card(&f, &o, false, &dialog(true)), "this run only");
        fs::write(dir.join("references/table.md"), "ab").unwrap();
        let owner = Env {
            owner: true,
            ..f.env(false)
        };
        assert!(matches!(
            handle_run(&owner, &f.root, run_args("tool")).unwrap(),
            RunDecision::Review(_)
        ));
    }

    /// A vault or project skill sees its folder at its vault path; a global one has none.
    #[test]
    fn a_vault_or_project_skill_has_a_vault_path_and_a_global_one_none() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        fs::create_dir_all(f.root.join("P")).unwrap();
        crate::agent::project::make(&f.root, "P", false, 1).unwrap();
        let skill_in = |base: &Path, name: &str| {
            let d = base.join(".agents/skills").join(name);
            fs::create_dir_all(d.join("scripts")).unwrap();
            fs::write(
                d.join("SKILL.md"),
                format!("---\nname: {name}\ndescription: Does a thing. Use when asked.\n---\n"),
            )
            .unwrap();
            fs::write(d.join("scripts/run.py"), "print(1)\n").unwrap();
        };
        skill_in(&f.root.join("P"), "proj");
        skill_in(f.home.path(), "glob");
        for (name, want) in [("proj", Some("P/.agents/skills/proj")), ("glob", None)] {
            approve(&f, &review_outcome(decision(&f, Agent, run_args(name))));
            let RunDecision::Approved(a) = decision(&f, Agent, run_args(name)) else {
                panic!("{name} approved");
            };
            assert_eq!(a.skill_view.as_deref(), want, "{name}");
        }
    }

    /// Review round, decided: `files=` naming the running skill's own folder is dropped with a
    /// note, before the digest; another skill's folder, or `.agents/skills` itself, still refuses.
    #[test]
    fn files_naming_the_skills_own_folder_are_dropped_with_a_note() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        skill_with_script(&f, "other", "", "print(2)\n");
        for s in ["tool", "other"] {
            fs::create_dir_all(f.root.join(format!(".agents/skills/{s}/references"))).unwrap();
        }
        fs::write(f.root.join("in.csv"), "1\n").unwrap();
        let mut args = run_args("tool");
        args.files = vec![
            "./.agents/skills/tool/references/".into(),
            ".agents/skills/tool".into(),
            "in.csv".into(),
        ];
        approve(&f, &review_outcome(decision(&f, Agent, args.clone())));
        let RunDecision::Approved(a) = decision(&f, Agent, args.clone()) else {
            panic!("approved");
        };
        assert_eq!(a.files, ["in.csv"]);
        assert_eq!(
            a.staged,
            crate::pysandbox::inputs_digest(&f.root, &["in.csv".to_string()]).unwrap()
        );
        assert!(a.notes[0].starts_with("files= dropped"), "{:?}", a.notes);
        for bad in [
            ".agents/skills/other/references",
            ".agents/skills",
            ".agents/skills/toolbox",
            ".agents/skills/tool/../other/references",
        ] {
            let mut args = run_args("tool");
            args.files = vec![bad.into()];
            let e = handle_run(&f.env(false), &f.root, args)
                .map(|_| ())
                .unwrap_err();
            assert!(
                e.contains("not shared with scripts")
                    || e.contains("no such file")
                    || e.contains("has .."),
                "{bad}: {e}"
            );
        }
    }

    #[test]
    fn a_files_entry_with_a_traversal_is_left_to_the_vault_check() {
        let own = ".agents/skills/tool";
        for odd in [
            ".agents/skills/tool/../other/references",
            ".agents/skills/tool/./references",
            ".agents/skills/tool//references",
            ".agents/skills/tool\\references",
        ] {
            let (kept, note) = drop_own_folder(&[odd.to_string()], Some(own));
            assert_eq!(kept, [odd]);
            assert!(note.is_none());
        }
        let (kept, note) = drop_own_folder(&[" ./.agents/skills/tool/ ".to_string()], Some(own));
        assert!(kept.is_empty());
        assert!(note.is_some());
    }

    #[test]
    fn a_skill_with_secrets_names_them_and_offers_the_chat_and_the_project_on_every_route() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let (p, on_agent) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert_eq!(
            on_agent.reason,
            CardReason::Secrets {
                names: vec!["API_KEY".into()]
            }
        );
        assert!(on_agent.always && on_agent.for_chat());
        assert_eq!(
            p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["scripts/run.py", "SKILL.md"],
            "a card for a skill with secrets shows every file the approval trusts"
        );
        let (_, on_shell) = card_of(&f, decision(&f, Shell, run_args("tool")));
        assert!(
            on_shell.always && on_shell.for_chat(),
            "the shell's card offers the project and the chat, like every route's (ADR 2026-12-13)"
        );
        // the trust of its files is no approval of its secrets
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        assert!(!approved(&f, Agent, run_args("tool")));
        // the tick keeps the card away on both routes
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        f.allow.allow(&always(&f, &o).unwrap()).unwrap();
        assert!(approved(&f, Agent, run_args("tool")));
        assert!(approved(&f, Shell, run_args("tool")));
        // Settings lists it as an "Always allow"
        let listed_rows = f.allow.list(&f.root).unwrap();
        assert_eq!(listed_rows.len(), 1);
        assert_eq!(listed_rows[0].secrets, ["API_KEY"]);
    }

    #[test]
    fn approving_a_skill_write_trusts_what_the_card_showed_and_not_a_skill_with_secrets() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        let create = |name: &str, secrets: &str| {
            let w = || Write::parse(&create_args(name, secrets)).unwrap();
            let first = handle_write(&f.env(false), &f.root, w()).unwrap();
            answer_ok(&f, &first);
            assert_eq!(
                handle_write(&f.env(false), &f.root, w()).unwrap().status,
                Status::Written
            );
        };
        create("plain", "");
        create("keyed", "API_KEY");
        assert!(approved(&f, Agent, run_args("plain")));
        assert!(!approved(&f, Agent, run_args("keyed")));
        // automatic mode writes with no card and approves nothing
        let auto = Write::parse(&create_args("auto-made", "")).unwrap();
        assert_eq!(
            handle_write(&f.env(true), &f.root, auto).unwrap().status,
            Status::Written
        );
        assert!(!approved(&f, Agent, run_args("auto-made")));
    }

    /// An update's card shows what it changes. A scripts/ file the card did not show is not made
    /// trusted by approving it; a skill that was trusted as it is stays so.
    #[test]
    fn an_update_card_trusts_only_what_it_showed_unless_the_skill_was_trusted() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('run')\n");
        let dir = f.root.join(".agents/skills/tool");
        fs::write(dir.join("scripts/unshown.py"), "print('unshown')\n").unwrap();
        let update = || {
            Write::parse(&write_args(
                "skill_update",
                json!({"name": "tool", "files": { "scripts/run.py": "print('new')\n" }}),
            ))
            .unwrap()
        };
        let first = handle_write(&f.env(false), &f.root, update()).unwrap();
        answer_ok(&f, &first);
        assert_eq!(
            handle_write(&f.env(false), &f.root, update())
                .unwrap()
                .status,
            Status::Written
        );
        // unshown.py (and SKILL.md) were never on a card: the skill asks, with a card that lists them
        let (p, card) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert_eq!(card.reason, trust::CardReason::Changed);
        assert!(p.files.iter().any(|x| x.path == "scripts/unshown.py"));
        // trust it as it is, then an approved update of one script keeps it trusted
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        assert!(approved(&f, Agent, run_args("tool")));
        let upd2 = Write::parse(&write_args(
            "skill_update",
            json!({"name": "tool", "files": { "scripts/run.py": "print('newer')\n" }}),
        ))
        .unwrap();
        let first = handle_write(&f.env(false), &f.root, upd2.clone()).unwrap();
        answer_ok(&f, &first);
        handle_write(&f.env(false), &f.root, upd2).unwrap();
        assert!(approved(&f, Agent, run_args("tool")));
    }

    /// An update's card shows each changed file against the disk and the unchanged ones by name;
    /// a create's files are shown whole. Either way `text` is the whole planned text and the
    /// digest covers all of it, including lines the diff folds away.
    #[test]
    fn an_update_card_is_a_diff_and_the_approval_still_covers_the_whole_text() {
        let f = Fixture::new();
        let long: String = (1..=30).map(|i| format!("line {i}\n")).collect();
        skill_with_script(&f, "tool", "", &long);
        fs::write(
            f.root.join(".agents/skills/tool/scripts/same.py"),
            "print('same')\n",
        )
        .unwrap();
        let planned = long.replace("line 2\n", "line two\n");
        let files = json!({"scripts/run.py": planned, "scripts/same.py": "print('same')\n"});
        let args = json!({"name": "tool", "body": "new body", "files": files});
        let write = Write::parse(&write_args("skill_update", args)).unwrap();
        let o = handle_write(&f.env(false), &f.root, write.clone()).unwrap();
        let p = f
            .reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        let by = |path: &str| p.files.iter().find(|x| x.path == path).unwrap();
        assert_eq!(
            by("SKILL.md").change,
            super::super::review::FileChange::Changed
        );
        assert!(by("SKILL.md").diff.is_some());
        let run = by("scripts/run.py");
        assert_eq!(run.change, super::super::review::FileChange::Changed);
        assert_eq!(run.text, planned, "the card holds the whole planned text");
        let diff = run.diff.as_ref().unwrap();
        assert_eq!((diff.added, diff.removed), (1, 1));
        let same = by("scripts/same.py");
        assert_eq!(same.change, super::super::review::FileChange::Unchanged);
        assert!(same.diff.is_none());
        assert_eq!(same.text, "print('same')\n");

        // the digest is over the planned texts, so a line the diff folds away still changes it
        let plan = |text: &str| {
            let u = Update {
                place: Place::Vault,
                name: "tool".into(),
                description: None,
                body: Some("new body".into()),
                files: [("scripts/run.py".to_string(), text.to_string())].into(),
                secrets: None,
                paths: None,
                network: None,
                timeout: None,
                skill_md: None,
                carried: None,
                based_on: Default::default(),
            };
            crate::skills_store::plan_update(&f.root, &u)
                .unwrap()
                .digest()
        };
        let folded = planned.replace("line 25\n", "line 25 changed\n");
        assert_ne!(plan(&planned), plan(&folded));

        // a create has nothing to compare with: every file is whole and new
        let created = Write::parse(&create_args("fresh", "")).unwrap();
        let o = handle_write(&f.env(false), &f.root, created).unwrap();
        let p = f
            .reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        assert!(p
            .files
            .iter()
            .all(|x| x.diff.is_none() && x.change == super::super::review::FileChange::New));
    }

    fn card_for(f: &Fixture, args: Value) -> (Outcome, Preview) {
        let write = Write::parse(&write_args("skill_update", args)).unwrap();
        let o = handle_write(&f.env(false), &f.root, write).unwrap();
        let p = f
            .reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        (o, p)
    }

    /// A diff is given only when it shows every character of both texts: a long line, a diff cut
    /// short and a line-ending change are shown whole, with the reason.
    #[test]
    fn a_card_that_would_hide_content_shows_the_text_whole_with_a_reason() {
        let f = Fixture::new();
        let long_old = format!("{}\nend\n", "a".repeat(2500));
        skill_with_script(&f, "tool", "", &long_old);
        let long_new = format!("{}\nend\n", "b".repeat(2500));
        let files = json!({ "scripts/run.py": long_new });
        let (_, p) = card_for(&f, json!({"name": "tool", "files": files}));
        let run = p.files.iter().find(|x| x.path == "scripts/run.py").unwrap();
        assert!(run.diff.is_none());
        assert_eq!(run.change, FileChange::Changed);
        assert_eq!(run.note.as_deref(), Some("long line"));
        assert_eq!(run.text, long_new);

        // 20,001 lines with the change at the end: the rows are cut before it
        let many: String = (0..20_001).map(|i| format!("l{i}\n")).collect();
        fs::write(f.root.join(".agents/skills/tool/scripts/run.py"), &many).unwrap();
        let changed = many.replace("l20000\n", "last\n");
        let files = json!({ "scripts/run.py": changed });
        let (_, p) = card_for(&f, json!({"name": "tool", "files": files}));
        let run = p.files.iter().find(|x| x.path == "scripts/run.py").unwrap();
        assert!(run.diff.is_none());
        assert_eq!(run.change, FileChange::Changed);
        assert_eq!(run.note.as_deref(), Some("too large"));

        // CRLF against LF: rows drop the carriage return, so the text is shown whole
        fs::write(f.root.join(".agents/skills/tool/scripts/run.py"), "a\nb\n").unwrap();
        let files = json!({ "scripts/run.py": "a\r\nb\r\n" });
        let (_, p) = card_for(&f, json!({"name": "tool", "files": files}));
        let run = p.files.iter().find(|x| x.path == "scripts/run.py").unwrap();
        assert!(run.diff.is_none());
        assert_eq!(run.note.as_deref(), Some("line endings"));
    }

    /// The approval holds what the card diffed against: a file that changes on disk after the
    /// card, one the card showed as a change or as unchanged, makes the same call another review
    /// and writes nothing.
    #[test]
    fn a_file_changed_on_disk_after_the_card_is_another_review() {
        // one fresh vault per file: an approval left over would be spent by the next round
        for touched in ["scripts/run.py", "scripts/same.py"] {
            let f = Fixture::new();
            skill_with_script(&f, "tool", "", "print('old')\n");
            let dir = f.root.join(".agents/skills/tool");
            fs::write(dir.join("scripts/same.py"), "print('same')\n").unwrap();
            let files =
                json!({"scripts/run.py": "print('new')\n", "scripts/same.py": "print('same')\n"});
            let args = json!({"name": "tool", "files": files});
            let again = || {
                let write = Write::parse(&write_args("skill_update", args.clone())).unwrap();
                handle_write(&f.env(false), &f.root, write).unwrap()
            };
            let first = again();
            assert_eq!(first.status, Status::Review);
            answer_ok(&f, &first);
            let path = dir.join(touched);
            fs::write(&path, "print('someone else')\n").unwrap();
            let second = again();
            assert_eq!(
                second.status,
                Status::Review,
                "{touched} changed: asked again"
            );
            assert_ne!(second.review_id, first.review_id);
            assert_eq!(
                fs::read_to_string(&path).unwrap(),
                "print('someone else')\n",
                "nothing was written"
            );
            if touched == "scripts/same.py" {
                // the card showed it as unchanged; the new card shows it as the change it now is
                let p = f
                    .reviews
                    .get(
                        second.review_id.as_deref().unwrap(),
                        &f.root,
                        Some("c1"),
                        Instant::now(),
                    )
                    .unwrap();
                let same = p.files.iter().find(|x| x.path == touched).unwrap();
                assert_eq!(same.change, FileChange::Changed);
                assert!(same.diff.is_some());
            }
        }
    }

    #[test]
    fn a_file_that_is_no_text_refuses_the_run_before_a_card() {
        // ADR 2026-12-12 review round: a binary under scripts/ would be staged unseen (and
        // an importable one executed unseen), so the run is refused instead of carded
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        fs::write(
            f.root.join(".agents/skills/tool/scripts/blob.bin"),
            [0xff, 0xfe, 0x00, 0x80],
        )
        .unwrap();
        let e = handle_run(&f.env(false), &f.root, run_args("tool"))
            .map(|_| ())
            .unwrap_err();
        assert!(e.contains("scripts/blob.bin: not text"), "{e}");
    }

    /// What the agent's shell can write decides nothing: forged files in the vault or the app data
    /// folder, with the very hash a run would have, trust no skill.
    #[test]
    fn a_forged_file_never_makes_a_skill_trusted() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print('hi')\n");
        let dir = f.root.join(".agents/skills/tool");
        let content = crate::skills_run::content_hash(&crate::skills_run::manifest_of(
            &crate::skills_run::covered_files(&dir).unwrap(),
        ));
        let key = run_allow::key(&f.root, ".agents/skills/tool");
        // a valid switch file too (`off`), so the skill is on and only its trust is in question
        let forged = format!(
            r#"{{"version":1,"off":[],"allow":[{{"key":"{key}","hash":"{content}"}}],"trusted":["{key}"],"skill_trust_seeded":true}}"#
        );
        for rel in [
            ".writer/skills.json",
            ".writer/skill-trust.json",
            ".agents/skills/tool/trusted.json",
            ".agents/trusted",
        ] {
            let p = f.root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, &forged).unwrap();
        }
        for rel in [
            "skills/run-allow.json",
            "skills/trust.json",
            "skills/allow.json",
            "plugin-secrets.json",
        ] {
            let p = f.data.path().join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, &forged).unwrap();
        }
        assert!(!approved(&f, Agent, run_args("tool")));
        // and only the keychain document's own entry, written by the app, does
        let files =
            crate::skills_run::manifest_of(&crate::skills_run::covered_files(&dir).unwrap());
        f.allow
            .allow(&run_allow::trust_grant(
                &f.root,
                ".agents/skills/tool",
                &files,
            ))
            .unwrap();
        assert!(approved(&f, Agent, run_args("tool")));
    }

    // ---- folders of the home folder (ADR 2026-12-04) -----------------------------------------

    /// Front matter for a skill that declares folders: `writer-files` is one line per folder.
    /// `paths` (requested folders): a card with a row for each, never skipped in automatic mode;
    /// what is written is the user's choice, never wider than asked; the retry with the same
    /// arguments is the same review whatever was chosen.
    #[test]
    fn requested_paths_are_a_card_with_rows_and_only_the_users_choice_is_written() {
        let f = Fixture::new();
        let args = |paths: &str| {
            let mut a = create_args("aws-report", "");
            a.paths = Some(paths.into());
            a
        };
        let want = "~/.aws/sso/cache rw\n~/.kube";
        let w = || Write::parse(&args(want)).unwrap();
        // automatic mode does not skip it
        let first = handle_write(&f.env(true), &f.root, w()).unwrap();
        assert_eq!(first.status, Status::Review);
        assert!(!f.root.join(".agents").exists());
        let id = first.review_id.clone().unwrap();
        let card = f
            .reviews
            .get(&id, &f.root, Some("c1"), Instant::now())
            .unwrap();
        assert_eq!(
            card.folders.iter().map(|r| r.key()).collect::<Vec<_>>(),
            ["~/.aws/sso/cache rw", "~/.kube"]
        );
        // the user makes the cache read-only
        f.reviews
            .answer(
                &id,
                &f.root,
                Some("c1".into()),
                true,
                false,
                Instant::now(),
                &["~/.aws/sso/cache".into(), "~/.kube".into()],
            )
            .unwrap();
        let done = handle_write(&f.env(true), &f.root, w()).unwrap();
        assert_eq!(done.status, Status::Written);
        let md = fs::read_to_string(f.root.join(".agents/skills/aws-report/SKILL.md")).unwrap();
        let parsed = skills_spec::check("aws-report", &md, true).parsed.unwrap();
        assert_eq!(
            parsed.folders(),
            ["~/.aws/sso/cache", "~/.kube"],
            "read-only now, and ~/.kube was never writable: {md}"
        );
    }

    #[test]
    fn an_update_with_paths_replaces_them_and_without_keeps_them_and_a_bad_path_is_the_error() {
        let f = Fixture::new();
        let mut a = create_args("aws-report", "");
        a.paths = Some("~/.kube".into());
        let w = Write::parse(&a).unwrap();
        let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
        answer_ok(&f, &o);
        handle_write(&f.env(false), &f.root, w).unwrap();
        let md_of = |f: &Fixture| {
            fs::read_to_string(f.root.join(".agents/skills/aws-report/SKILL.md")).unwrap()
        };
        assert!(md_of(&f).contains("~/.kube"));
        // an update that names no paths leaves them as they are
        let keep = write_args(
            "skill_update",
            json!({"name": "aws-report", "description": "Does it better. Use when asked."}),
        );
        let keep = Write::parse(&keep).unwrap();
        let o = handle_write(&f.env(false), &f.root, keep.clone()).unwrap();
        assert_eq!(o.status, Status::Review);
        answer_ok(&f, &o);
        handle_write(&f.env(false), &f.root, keep).unwrap();
        assert!(md_of(&f).contains("~/.kube"));
        // paths replaces them
        let swap = write_args(
            "skill_update",
            json!({"name": "aws-report", "paths": "~/.aws/sso/cache"}),
        );
        let swap = Write::parse(&swap).unwrap();
        let o = handle_write(&f.env(false), &f.root, swap.clone()).unwrap();
        answer_ok(&f, &o);
        handle_write(&f.env(false), &f.root, swap).unwrap();
        let md = md_of(&f);
        assert!(
            md.contains(".aws/sso/cache") && !md.contains("~/.kube"),
            "{md}"
        );
        // a path the rules refuse, or one that is not there, is the error the agent reads
        for bad in ["~/.ssh", "~/missing", "/etc"] {
            let mut a = create_args("other", "");
            a.paths = Some(bad.into());
            let e = handle_write(&f.env(false), &f.root, Write::parse(&a).unwrap()).unwrap_err();
            assert!(!e.is_empty(), "{bad}");
        }
        assert!(!f.root.join(".agents/skills/other").exists());
    }

    // ---- the network (writer-network) ---------------------------------------------------------

    fn network_args(name: &str, network: Option<&str>) -> WriteArgs {
        let mut a = create_args(name, "");
        a.network = network.map(str::to_string);
        a
    }

    fn skill_of(f: &Fixture, name: &str) -> skills_spec::Parsed {
        let md =
            fs::read_to_string(f.root.join(format!(".agents/skills/{name}/SKILL.md"))).unwrap();
        skills_spec::check(name, &md, true).parsed.unwrap()
    }

    fn shown(f: &Fixture, o: &Outcome) -> Preview {
        f.reviews
            .get(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1"),
                Instant::now(),
            )
            .unwrap()
    }

    /// Answers a card the way the app does (`core::answer_review`), with the network refused or not.
    fn answer_net(f: &Fixture, o: &Outcome, offline: bool) {
        let g = f
            .reviews
            .answer_with(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                false,
                Instant::now(),
                &[],
                &[],
                offline,
            )
            .unwrap();
        if let Some(g) = g {
            f.allow.allow(&g).unwrap();
        }
    }

    #[test]
    fn a_create_that_asks_for_the_network_shows_it_never_skips_the_card_and_writes_the_users_choice(
    ) {
        let f = Fixture::new();
        let w = |n: &str| Write::parse(&network_args(n, Some("online"))).unwrap();
        // automatic mode does not skip it: only the user decides on the network
        let first = handle_write(&f.env(true), &f.root, w("net-one")).unwrap();
        assert_eq!(first.status, Status::Review);
        let card = shown(&f, &first);
        assert!(card.online && !card.was_online && card.kind == "create");
        // the setting is off in this fixture: the card says so in one line
        let why = card.online_blocked.as_deref().unwrap_or_default();
        assert!(
            why.contains("turn it on in Writer's Settings > Agent > Python"),
            "{why}"
        );
        assert!(!f.root.join(".agents/skills/net-one").exists());
        // approved with the network: written online, in the same call that took the ticket
        answer_net(&f, &first, false);
        let done = handle_write(&f.env(true), &f.root, w("net-one")).unwrap();
        assert_eq!(done.status, Status::Written);
        assert!(skill_of(&f, "net-one").online());
        // refused: the same card, the skill is written without the network
        let first = handle_write(&f.env(false), &f.root, w("net-two")).unwrap();
        answer_net(&f, &first, true);
        let done = handle_write(&f.env(false), &f.root, w("net-two")).unwrap();
        assert_eq!(done.status, Status::Written);
        let md = fs::read_to_string(f.root.join(".agents/skills/net-two/SKILL.md")).unwrap();
        assert!(
            !skill_of(&f, "net-two").online() && !md.contains("writer-network"),
            "{md}"
        );
        // a plain create has no network on its card
        let plain = Write::parse(&network_args("plain", None)).unwrap();
        let o = handle_write(&f.env(false), &f.root, plain).unwrap();
        let card = shown(&f, &o);
        assert!(!card.online && card.online_blocked.is_none());
    }

    #[test]
    fn a_refusal_of_the_network_counts_only_on_a_card_that_asked_for_it() {
        let f = Fixture::new();
        let w = Write::parse(&network_args("plain", None)).unwrap();
        let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
        answer_net(&f, &o, true);
        let choice = f
            .reviews
            .consume(
                &f.root,
                &plan_of(&f.root, &w).unwrap().digest(),
                Some("c1"),
                Instant::now(),
            )
            .unwrap();
        assert!(!choice.offline);
    }

    #[test]
    fn an_update_keeps_the_network_without_network_and_sets_or_takes_it_away_with_it() {
        let f = Fixture::new();
        let create = Write::parse(&network_args("net", Some("online"))).unwrap();
        let o = handle_write(&f.env(false), &f.root, create.clone()).unwrap();
        answer_net(&f, &o, false);
        handle_write(&f.env(false), &f.root, create).unwrap();
        let update = |extra: Value| {
            let mut a = write_args(
                "skill_update",
                json!({"name": "net", "description": "Does it better. Use when asked."}),
            );
            if let Some(n) = extra.as_str() {
                a.network = Some(n.into());
            }
            Write::parse(&a).unwrap()
        };
        let run = |w: Write, offline: bool| {
            let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
            assert_eq!(o.status, Status::Review);
            let card = shown(&f, &o);
            answer_net(&f, &o, offline);
            handle_write(&f.env(false), &f.root, w).unwrap();
            card
        };
        // no `network`: kept, and the card is not a change of it
        let card = run(update(Value::Null), false);
        assert!(card.online && card.was_online && card.online_blocked.is_none());
        assert!(skill_of(&f, "net").online());
        // `offline`: taken away, the card says it was online
        let card = run(update(json!("offline")), false);
        assert!(!card.online && card.was_online);
        assert!(!skill_of(&f, "net").online());
        // `online` again: a change the card names; the user refuses it, so it stays offline
        let card = run(update(json!("online")), true);
        assert!(card.online && !card.was_online);
        assert!(!skill_of(&f, "net").online());
        // approved this time
        run(update(json!("online")), false);
        assert!(skill_of(&f, "net").online());
        // any other word is the error the agent reads
        let a = network_args("bad", Some("yes"));
        assert!(Write::parse(&a).is_err());
    }

    #[test]
    fn the_approval_follows_the_network_and_an_online_skill_is_not_trusted_silently() {
        let f = Fixture::new();
        let digest = |n: Option<&str>| {
            let w = Write::parse(&network_args("same", n)).unwrap();
            plan_of(&f.root, &w).unwrap().digest()
        };
        assert_ne!(digest(None), digest(Some("online")));
        assert_eq!(digest(None), digest(Some("offline")));
        // approving a card is no trust for the skill's run when it uses the network
        let online = plan_of(
            &f.root,
            &Write::parse(&network_args("same", Some("online"))).unwrap(),
        )
        .unwrap();
        assert!(write_trust(&f.env(false), &f.root, &online).is_none());
    }

    /// What a run of the written skill asks: `None` when it runs with no card.
    fn run_needs_card(f: &Fixture, name: &str) -> Option<(Preview, trust::RunCard)> {
        match handle_run(&f.env(false), &f.root, run_args(name)).unwrap() {
            RunDecision::Approved(_) => None,
            RunDecision::Review(o) => Some(shown_run(f, &o)),
        }
    }

    fn shown_run(f: &Fixture, o: &Outcome) -> (Preview, trust::RunCard) {
        let p = shown(f, o);
        let card = p.run.clone().expect("a run card says why");
        (p, card)
    }

    #[test]
    fn trust_follows_the_skill_as_written_a_refused_network_is_trusted_offline_and_an_allowed_one_is_not(
    ) {
        for (name, offline) in [("net-refused", true), ("net-allowed", false)] {
            let f = Fixture::new();
            let w = Write::parse(&network_args(name, Some("online"))).unwrap();
            let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
            answer_net(&f, &o, offline);
            handle_write(&f.env(false), &f.root, w).unwrap();
            assert_eq!(skill_of(&f, name).online(), !offline);
            let mut a = run_args(name);
            a.script = "scripts/run.py".into();
            let asks = match handle_run(&f.env(false), &f.root, a).unwrap() {
                RunDecision::Approved(a) => {
                    assert!(!a.online);
                    false
                }
                RunDecision::Review(_) => true,
            };
            // written offline: trusted like any offline skill, no card; online: its first run asks
            assert_eq!(asks, !offline, "{name}");
        }
    }

    #[test]
    fn an_edit_that_adds_the_network_key_is_a_run_card_that_says_it_and_a_changed_skill() {
        let f = Fixture::new();
        skill_with_script(&f, "plain", "", "print(1)\n");
        // approved once: trusted as it is
        let (_, card) = run_needs_card(&f, "plain").unwrap();
        assert_eq!(card.reason, trust::CardReason::Unapproved);
        let o = review_outcome(handle_run(&f.env(false), &f.root, run_args("plain")).unwrap());
        approve(&f, &o);
        assert!(run_needs_card(&f, "plain").is_none());
        // a file-tool edit adds `writer-network: online`: the next run asks, and the card says it
        let md = f.root.join(".agents/skills/plain/SKILL.md");
        let text = fs::read_to_string(&md).unwrap();
        fs::write(
            &md,
            text.replace(
                "---\n\nbody",
                "metadata:\n  writer-network: \"online\"\n---\n\nbody",
            ),
        )
        .unwrap();
        let (p, card) = run_needs_card(&f, "plain").unwrap();
        assert!(p.online);
        assert_eq!(card.reason, trust::CardReason::Changed);
    }

    fn folders(lines: &str) -> String {
        format!(
            "metadata:\n  writer-files: {}\n",
            serde_json::to_string(lines).unwrap()
        )
    }

    #[test]
    fn a_skill_with_folders_asks_with_a_row_for_each_and_is_never_trusted_silently() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(
            &f,
            "aws",
            &folders("~/.aws/sso/cache rw\n~/.aws"),
            "print(1)\n",
        );
        // trusting the files as they are (what a switch or an approved write does) is no use here
        let all = skills_run::covered_files(&f.root.join(".agents/skills/aws")).unwrap();
        f.allow
            .allow(&run_allow::trust_grant(
                &f.root,
                ".agents/skills/aws",
                &skills_run::manifest_of(&all),
            ))
            .unwrap();
        let (preview, card) = card_of(&f, decision(&f, Agent, run_args("aws")));
        assert_eq!(
            crate::pysandbox::grants::keys(&preview.folders),
            ["~/.aws", "~/.aws/sso/cache rw"]
        );
        assert_eq!(card.reason, CardReason::Folders);
        assert!(card.always, "Always allow is offered on the agent's route");
        // the shell's card offers it too, and the chat's (ADR 2026-12-09)
        let (_, shell) = card_of(&f, decision(&f, Shell, run_args("aws")));
        assert!(shell.always && shell.for_chat());
        // an approval of the card is for this run only: the next one asks again
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        approve(&f, &o);
        assert!(approved(&f, Agent, run_args("aws")), "the ticket");
        assert!(!approved(&f, Agent, run_args("aws")), "spent");
    }

    /// The user answers the card of `o` with "Allow for this chat" (`for_chat`) or "for this
    /// project" (`!for_chat`) through the app's own answer path (`core::answer_review`).
    fn answer_with_scope(
        f: &Fixture,
        o: &Outcome,
        for_chat: bool,
        confirm: &Dialog,
    ) -> super::super::core::Answered {
        super::super::core::answer_review(
            &f.reviews,
            confirm,
            &f.allow,
            &f.root,
            &super::super::core::ReviewAnswer {
                id: o.review_id.clone().unwrap(),
                chat: Some("c1".into()),
                allow: true,
                always: !for_chat,
                for_chat,
                read_only: vec![],
                offline: false,
            },
            Instant::now(),
        )
        .unwrap()
    }

    /// [`answer_with_scope`], and the chat's session holds what it handed over (the fixture's
    /// `chat_held`, as `Session::allow_skill_for_chat` would).
    fn answer_remembering(
        f: &Fixture,
        o: &Outcome,
        for_chat: bool,
        confirm: &Dialog,
    ) -> super::super::core::Answered {
        let answered = answer_with_scope(f, o, for_chat, confirm);
        if let Some(g) = &answered.chat_grant {
            f.chat_held
                .borrow_mut()
                .insert(g.key.clone(), g.run.clone());
        }
        // a keep's yes for this chat: the flag on the held allowance, as the session sets it
        if let Some(k) = &answered.chat_keep {
            if let Some(r) = f.chat_held.borrow_mut().get_mut(&k.key) {
                r.add_data_writes(&k.approving.run);
            }
        }
        answered
    }

    #[test]
    fn allow_for_this_chat_covers_later_runs_of_the_same_skill_on_every_route() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("tool")));
        let yes = dialog(true);
        let answered = answer_remembering(&f, &o, true, &yes);
        // held by the chat: nothing in the keychain, nothing "recorded"
        assert!(answered.chat_grant.is_some() && !answered.recorded);
        assert!(f.allow.list(&f.root).unwrap().is_empty());
        let asked = yes.asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("until the chat ends") && asked[0].contains("shell"),
            "{}",
            asked[0]
        );
        // the answered call runs on its ticket; later runs, other arguments and either route, no card
        assert!(approved(&f, Shell, run_args("tool")), "the ticket");
        let mut other = run_args("tool");
        other.args = vec!["--other".into()];
        assert!(approved(&f, Shell, other.clone()));
        assert!(approved(&f, Shell, other.clone()), "every time, not once");
        assert!(approved(&f, Agent, other.clone()));
        // the skill changed: asked again, and the old allowance covers nothing of the new files
        let d = f.root.join(".agents/skills/tool");
        fs::write(d.join("scripts/run.py"), "print(2)\n").unwrap();
        assert!(!approved(&f, Shell, other.clone()));
        // it declares another secret: asked again
        fs::write(d.join("scripts/run.py"), "print(1)\n").unwrap();
        assert!(
            approved(&f, Shell, other.clone()),
            "back to what was allowed"
        );
        skill_with_script(
            &f,
            "tool",
            "metadata:\n  writer-secrets: \"API_KEY OTHER_KEY\"\n",
            "print(1)\n",
        );
        assert!(!approved(&f, Shell, other.clone()));
        // another chat holds nothing: the fixture's chat is the only one that has it
        f.chat_held.borrow_mut().clear();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        assert!(!approved(&f, Shell, other));
    }

    #[test]
    fn allow_for_this_chat_declined_in_the_dialog_is_approved_once_and_held_nowhere() {
        use crate::ipc::ToolRoute::Shell;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("tool")));
        let answered = answer_remembering(&f, &o, true, &dialog(false));
        assert!(answered.chat_grant.is_none() && !answered.recorded);
        assert!(approved(&f, Shell, run_args("tool")), "this once");
        assert!(!approved(&f, Shell, run_args("tool")), "then asks");
    }

    #[test]
    fn allow_for_this_chat_is_taken_on_every_route_and_only_from_a_card_that_offered_it() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        // the agent route's card offers the chat too (ADR 2026-12-13): the same native dialog
        // confirms it as on the shell, and later runs in the chat need no card, with any arguments
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let yes = dialog(true);
        let answered = answer_remembering(&f, &o, true, &yes);
        assert!(answered.chat_grant.is_some() && !answered.recorded);
        assert_eq!(yes.asked.lock().unwrap().len(), 1, "the chat dialog");
        let mut other = run_args("tool");
        other.args = vec!["--other".into()];
        assert!(
            approved(&f, Agent, other.clone()),
            "the ticket, then the allowance"
        );
        assert!(approved(&f, Agent, other), "and after the ticket is spent");
        // a skill without secrets has no chat allowance on the shell either
        skill_with_script(&f, "plain", "", "print(1)\n");
        let (_, card) = card_of(
            &f,
            decision(&f, crate::ipc::ToolRoute::Shell, run_args("plain")),
        );
        assert!(!card.always && !card.for_chat());
    }

    #[test]
    fn allow_for_this_project_on_the_shell_names_it_in_the_dialog_and_is_honoured_there() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("tool")));
        let yes = dialog(true);
        let answered = answer_remembering(&f, &o, false, &yes);
        assert!(answered.recorded && answered.chat_grant.is_none());
        let asked = yes.asked.lock().unwrap().clone();
        assert!(
            asked[0].starts_with("Allow \"tool\" to use \"API_KEY\" on every run")
                && asked[0].contains("shell"),
            "{}",
            asked[0]
        );
        assert!(approved(&f, Shell, run_args("tool")), "the ticket");
        // then no card, on either route, until the skill's files change
        assert!(approved(&f, Shell, run_args("tool")));
        assert!(approved(&f, Agent, run_args("tool")));
        fs::write(
            f.root.join(".agents/skills/tool/scripts/run.py"),
            "print(2)\n",
        )
        .unwrap();
        assert!(!approved(&f, Shell, run_args("tool")));
    }

    #[test]
    fn the_agent_routes_dialog_says_the_shell_can_use_the_allowance_too() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        let yes = dialog(true);
        answer_remembering(&f, &o, false, &yes);
        // the allowance is honoured on the shell however it was made: the consent says so
        let notes: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/skill-allow-notes.json")).unwrap();
        assert!(yes.asked.lock().unwrap()[0].ends_with(notes["project"].as_str().unwrap()));
    }

    #[test]
    fn the_dialogs_say_what_the_cards_say_from_one_file() {
        use crate::ipc::ToolRoute::Shell;
        let notes: serde_json::Value =
            serde_json::from_str(include_str!("../../../shared/skill-allow-notes.json")).unwrap();
        let f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        for (for_chat, key) in [(true, "chat"), (false, "project")] {
            let o = review_outcome(decision(&f, Shell, run_args("tool")));
            let yes = dialog(true);
            answer_remembering(&f, &o, for_chat, &yes);
            let asked = yes.asked.lock().unwrap()[0].clone();
            assert!(asked.ends_with(notes[key].as_str().unwrap()), "{asked}");
            // never "secrets": a folders-only skill is asked with the same words
            assert!(!notes[key].as_str().unwrap().contains("secret"));
            // the chat holds nothing now; the answered call spends its ticket
            f.chat_held.borrow_mut().clear();
            assert!(approved(&f, Shell, run_args("tool")));
        }
    }

    /// ADR 2026-12-09: a skill switched off, deleted or moved takes the chats' allowances for it
    /// along, in every vault for a global skill; the next run asks.
    #[test]
    fn the_lifecycle_predicates_name_the_skills_whose_chat_allowance_goes() {
        use super::super::secrets::under;
        let f = Fixture::new();
        let rec = |root: &Path, folder: &str| {
            run_allow::guarded_grant(root, folder, "h", &["A".to_string()], &[]).run
        };
        let here = rec(&f.root, ".agents/skills/tool");
        let other_skill = rec(&f.root, ".agents/skills/other");
        let other_vault = rec(Path::new("/elsewhere"), ".agents/skills/tool");
        let nested = rec(&f.root, "P/.agents/skills/tool");
        let gone = under(&f.root, ".agents/skills/tool");
        assert!(gone(&here));
        assert!(!gone(&other_skill) && !gone(&other_vault) && !gone(&nested));
        // a project folder deleted takes its skills
        assert!(under(&f.root, "P")(&nested));
        // a global skill's switch matches by folder in every vault (`commands.rs`)
        let global = ".agents/skills/tool";
        assert!(here.folder == global && other_vault.folder == global);
    }

    /// The glue the window's answer runs (`commands.rs`): a real answer's `chat_grant` reaches a live
    /// session, and the next shell call opens no card; revoking the skill's allowances (a switch
    /// off, a delete) in every session makes it ask again.
    #[test]
    fn a_real_answers_chat_grant_reaches_a_live_session_and_the_next_shell_call_opens_no_card() {
        use crate::ipc::ToolRoute::Shell;
        crate::agent::runner_tests::with_live_chat(|sessions, label, chat, session| {
            let f = Fixture::new();
            skill_with_script(&f, "tool", SECRETS, "print(1)\n");
            let o = review_outcome(decision(&f, Shell, run_args("tool")));
            let answered = answer_with_scope(&f, &o, true, &dialog(true));
            // the card's ticket is the answered call's; the allowance is for later calls
            assert!(super::super::core::hold_for_chat(
                Some(sessions),
                label,
                Some(chat),
                &answered
            ));
            let run = |f: &Fixture, owner: bool| {
                let env = Env {
                    owner,
                    chat_run: &|k| session.skill_chat_allowance(k),
                    ..f.env(false)
                };
                matches!(
                    handle_run(&env, &f.root, run_args("tool")).unwrap(),
                    RunDecision::Approved(_)
                )
            };
            // the call that waited on the card spends its ticket; later calls are the allowance's
            assert!(run(&f, true), "the answered call");
            let next = |f: &Fixture| run(f, false);
            assert!(next(&f), "no card for the next shell call");
            assert!(next(&f), "and the one after");
            // an answer that made no allowance hands nothing over
            skill_with_script(&f, "other", SECRETS, "print(2)\n");
            let o2 = review_outcome(decision(&f, Shell, run_args("other")));
            let none = answer_with_scope(&f, &o2, false, &dialog(false));
            assert!(!super::super::core::hold_for_chat(
                Some(sessions),
                label,
                Some(chat),
                &none
            ));
            // switched off (or deleted): every session drops it, and the next call asks
            sessions.revoke_skill_allowances(&super::super::secrets::under(
                &f.root,
                ".agents/skills/tool",
            ));
            assert!(!next(&f), "a card again");
            // a chat that is gone holds nothing
            assert!(!super::super::core::hold_for_chat(
                Some(sessions),
                label,
                Some("no-such-chat"),
                &answered
            ));
        });
    }

    #[test]
    fn a_folder_made_read_only_on_the_card_is_read_only_in_the_run_and_in_the_allowance() {
        use crate::ipc::ToolRoute::Agent;
        use crate::pysandbox::grants::{keys, Mode};
        let f = Fixture::new();
        skill_with_script(
            &f,
            "aws",
            &folders("~/.aws/sso/cache rw\n~/.aws"),
            "print(1)\n",
        );
        let modes = |a: &Approved| a.folders.iter().map(|r| r.mode).collect::<Vec<_>>();
        let answer = |o: &Outcome, always: bool, read_only: &[String]| {
            f.reviews
                .answer(
                    o.review_id.as_deref().unwrap(),
                    &f.root,
                    Some("c1".into()),
                    true,
                    always,
                    Instant::now(),
                    read_only,
                )
                .unwrap()
        };
        let cache = "~/.aws/sso/cache".to_string();
        // the ticket keeps the choice: the run's folders carry it, the approval was of the request
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        // a folder that asked read-only, and one that is not on the card, are ignored
        answer(
            &o,
            false,
            &[cache.clone(), "~/.aws".into(), "~/other".into()],
        );
        let a = match decision(&f, Agent, run_args("aws")) {
            RunDecision::Approved(a) => *a,
            RunDecision::Review(_) => panic!("the ticket approves the retry"),
        };
        assert_eq!(keys(&a.folders), ["~/.aws", "~/.aws/sso/cache"]);
        assert_eq!(modes(&a), [Mode::Read, Mode::Read]);
        // an answer with no choice is the request as it was (write kept)
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        answer(&o, false, &[]);
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("aws")) else {
            panic!("the ticket approves the retry")
        };
        assert_eq!(keys(&a.folders), ["~/.aws", "~/.aws/sso/cache rw"]);
        // "Always allow" records the chosen modes, and the next run (no card) applies them
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        let rec = answer(&o, true, std::slice::from_ref(&cache)).expect("Always allow");
        assert_eq!(rec.run.folders, ["~/.aws", "~/.aws/sso/cache"]);
        f.allow.allow(&rec).unwrap();
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("aws")) else {
            panic!("always allowed")
        };
        assert_eq!(keys(&a.folders), ["~/.aws", "~/.aws/sso/cache"]);
        // an allowance recorded with write keeps write
        let o = review_outcome({
            skill_with_script(&f, "aws", &folders("~/.aws/sso/cache rw"), "print(2)\n");
            decision(&f, Agent, run_args("aws"))
        });
        let rec = answer(&o, true, &[]).expect("Always allow");
        assert_eq!(rec.run.folders, ["~/.aws/sso/cache rw"]);
        f.allow.allow(&rec).unwrap();
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("aws")) else {
            panic!("always allowed")
        };
        assert_eq!(keys(&a.folders), ["~/.aws/sso/cache rw"]);
    }

    #[test]
    fn always_allow_of_a_skill_with_folders_holds_until_its_grants_change() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let f = Fixture::new();
        skill_with_script(&f, "aws", &folders("~/.aws"), "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        let rec = f
            .reviews
            .answer(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
                &[],
            )
            .unwrap()
            .expect("a skill with folders offers Always allow");
        assert_eq!(rec.run.folders, ["~/.aws"]);
        assert!(rec.run.secrets.is_empty());
        f.allow.allow(&rec).unwrap();
        // listed as an "Always allow" in Settings, though it names no secret
        let listed = f.allow.list(&f.root).unwrap();
        assert_eq!(listed[0].folders.len(), 1);
        assert_eq!(listed[0].folders[0].key(), "~/.aws");
        let a = match decision(&f, Agent, run_args("aws")) {
            RunDecision::Approved(a) => *a,
            RunDecision::Review(_) => panic!("always allowed"),
        };
        assert_eq!(crate::pysandbox::grants::keys(&a.folders), ["~/.aws"]);
        // on the shell too
        assert!(approved(&f, Shell, run_args("aws")));
        // another set of folders is another skill to the allowance: it asks again
        for changed in [
            folders("~/.aws\n~/.aws/sso/cache rw"),
            folders("~/.aws\n~/.kube"),
        ] {
            skill_with_script(&f, "aws", &changed, "print(1)\n");
            assert!(!approved(&f, Agent, run_args("aws")), "{changed}");
        }
        // and back: the allowance was bound to the earlier text, which is no longer there
        skill_with_script(&f, "aws", &folders("~/.aws"), "print(1)\n");
        assert!(approved(&f, Agent, run_args("aws")));
    }

    /// An "Always allow" holds real folders: a link re-pointed to another folder, and a record whose
    /// folders are not what the skill resolves to, both ask again (re-review N7).
    #[cfg(unix)]
    #[test]
    fn a_re_pointed_link_and_a_record_of_other_folders_ask_again() {
        use crate::ipc::ToolRoute::Agent;
        use crate::pysandbox::grants::{Folder, Mode};
        let f = Fixture::new();
        let home = f.home.path();
        fs::create_dir_all(home.join("one")).unwrap();
        fs::create_dir_all(home.join("two")).unwrap();
        std::os::unix::fs::symlink(home.join("one"), home.join("link")).unwrap();
        skill_with_script(&f, "linked", &folders("~/link"), "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("linked")));
        let rec = f
            .reviews
            .answer(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
                &[],
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            rec.run.folders,
            ["~/one"],
            "the record holds the real folder"
        );
        f.allow.allow(&rec).unwrap();
        assert!(approved(&f, Agent, run_args("linked")));
        // the same name now leads to another folder
        fs::remove_file(home.join("link")).unwrap();
        std::os::unix::fs::symlink(home.join("two"), home.join("link")).unwrap();
        assert!(
            !approved(&f, Agent, run_args("linked")),
            "a card, not a run"
        );

        // the record itself: the same real folders, sockets and no wider a mode, or it does not hold
        let row = |k: &str| Folder::from_key(k);
        let hold = |kept: &[&str], now: &[Folder]| {
            let mut grant = rec.clone();
            grant.run.folders = kept.iter().map(|k| k.to_string()).collect();
            record_holds(&grant.run, now)
        };
        assert!(hold(&["~/two"], &[row("~/two")]));
        assert!(!hold(&["~/one"], &[row("~/two")]), "another folder");
        assert!(
            !hold(&["~/two", "~/one"], &[row("~/two")]),
            "an extra one kept"
        );
        assert!(
            !hold(&["~/two"], &[row("~/two"), row("~/one")]),
            "a new one"
        );
        // the user may have made a write-asking folder read-only; never the other way round
        assert!(hold(&["~/two"], &[row("~/two rw")]));
        assert!(!hold(&["~/two rw"], &[row("~/two")]));
        assert_eq!(row("~/two rw").mode, Mode::ReadWrite);
        // vault writes (ADR 2026-12-10): a record made before the skill declared them, or with
        // another path, holds nothing of them; one that kept the row read-only runs read-only
        assert!(
            !hold(&["~/two"], &[row("~/two"), row("vault:Reports/ rw")]),
            "no write set"
        );
        assert!(!hold(
            &["~/two", "vault:Other/ rw"],
            &[row("~/two"), row("vault:Reports/ rw")]
        ));
        assert!(hold(&["vault:Reports/ rw"], &[row("vault:Reports/ rw")]));
        assert!(
            hold(&["vault:Reports/"], &[row("vault:Reports/ rw")]),
            "stricter only"
        );
        assert!(!hold(
            &["vault:Reports/ rw"],
            &[row("vault:Reports/ rw"), row("vault:More/ rw")]
        ));
        // allowing sockets since is another approval
        assert!(!hold(&["~/two"], &[row("~/two +sockets")]));
        assert!(hold(&["~/two +sockets"], &[row("~/two +sockets")]));
    }

    #[test]
    fn a_folder_a_skill_may_not_have_is_not_a_valid_skill_and_a_missing_one_refuses_at_card_time() {
        let f = Fixture::new();
        for bad in [
            "~/.ssh",
            "~/.aws\n~/.config/gh rw",
            "~",
            "~/a/../.ssh",
            "/etc",
        ] {
            skill_with_script(&f, "aws", &folders(bad), "print(1)\n");
            let e = handle_run(&f.env(false), &f.root, run_args("aws"))
                .err()
                .unwrap();
            assert!(e.contains("on and valid"), "{bad}: {e}");
        }
        // a valid declaration whose folder is not there: no card is made
        skill_with_script(&f, "aws", &folders("~/not-there"), "print(1)\n");
        let e = handle_run(&f.env(false), &f.root, run_args("aws"))
            .err()
            .unwrap();
        assert!(
            e.contains("does not exist") && e.contains("`aws` was not run"),
            "{e}"
        );
        assert!(
            !e.contains(&*f.home.path().to_string_lossy()),
            "no path in {e}"
        );
        // and with no home folder at all
        skill_with_script(&f, "aws", &folders("~/.aws"), "print(1)\n");
        let no_home = Env {
            home: None,
            ..f.env(false)
        };
        assert!(handle_run(&no_home, &f.root, run_args("aws")).is_err());
        // a link out of the home folder is refused by its real path
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", f.home.path().join("etc-link")).unwrap();
            skill_with_script(&f, "aws", &folders("~/etc-link"), "print(1)\n");
            assert!(handle_run(&f.env(false), &f.root, run_args("aws")).is_err());
        }
    }

    #[test]
    fn a_skill_with_folders_and_secrets_names_both_and_a_plain_skill_has_no_folders() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(
            &f,
            "both",
            "metadata:\n  writer-secrets: \"API_KEY\"\n  writer-files: \"~/.kube\"\n",
            "print(1)\n",
        );
        let (p, card) = card_of(&f, decision(&f, Agent, run_args("both")));
        assert_eq!(crate::pysandbox::grants::keys(&p.folders), ["~/.kube"]);
        assert!(matches!(card.reason, CardReason::Secrets { .. }));
        skill_with_script(&f, "plain", "", "print(1)\n");
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("plain")));
        assert!(p.folders.is_empty());
    }

    /// The card, the digest and an "Always allow" are of the REAL folder: a link that leads
    /// somewhere else now is another folder, so the recorded allowance no longer covers the run.
    #[cfg(unix)]
    #[test]
    fn a_link_re_pointed_after_always_allow_asks_again_and_the_card_shows_both_names() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        let home = f.home.path().canonicalize().unwrap();
        for d in ["first", "second"] {
            fs::create_dir_all(home.join(d)).unwrap();
        }
        std::os::unix::fs::symlink(home.join("first"), home.join("alias")).unwrap();
        skill_with_script(&f, "aws", &folders("~/alias"), "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("aws")));
        assert_eq!(p.folders[0].folder, "~/first");
        assert_eq!(p.folders[0].declared.as_deref(), Some("~/alias"));
        let rec = f
            .reviews
            .answer(
                o.review_id.as_deref().unwrap(),
                &f.root,
                Some("c1".into()),
                true,
                true,
                Instant::now(),
                &[],
            )
            .unwrap()
            .unwrap();
        assert_eq!(rec.run.folders, ["~/first"], "the real folder is recorded");
        f.allow.allow(&rec).unwrap();
        assert!(approved(&f, Agent, run_args("aws")));
        // re-pointed: the same SKILL.md, another folder
        fs::remove_file(home.join("alias")).unwrap();
        std::os::unix::fs::symlink(home.join("second"), home.join("alias")).unwrap();
        assert!(!approved(&f, Agent, run_args("aws")));
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("aws")));
        assert_eq!(p.folders[0].folder, "~/second");
    }

    // ---- the whole vault of a run that can send data out (ADR 2026-12-11, 6) ----

    const ONLINE: &str = "metadata:\n  writer-network: \"online\"\n";
    const ONLINE_SECRETS: &str =
        "metadata:\n  writer-secrets: \"API_KEY\"\n  writer-network: \"online\"\n";

    /// A trust of the skill's files from before the whole-vault row existed knew nothing of the vault:
    /// an online run on a vault with a layer asks again, one that stays offline does not.
    #[test]
    fn an_old_trust_never_covers_an_online_run_that_reads_the_whole_vault() {
        use super::super::trust::CardReason;
        use crate::ipc::ToolRoute::Agent;
        let mut f = Fixture::new();
        skill_with_script(&f, "net", ONLINE, "print(1)\n");
        skill_with_script(&f, "local", "", "print(1)\n");
        // trusted with no layer: no card from then on
        for name in ["net", "local"] {
            let o = review_outcome(decision(&f, Agent, run_args(name)));
            approve(&f, &o);
            assert!(approved(&f, Agent, run_args(name)), "{name}");
        }
        f.layered = true;
        // an offline skill that uses only the vault asks nothing
        assert!(approved(&f, Agent, run_args("local")));
        // an online one reads the whole vault and can send it out: a card, remembering it
        // like any guarded skill covers later runs
        let (p, card) = card_of(&f, decision(&f, Agent, run_args("net")));
        assert_eq!(card.reason, CardReason::Vault);
        assert!(card.always);
        assert!(
            p.folders
                .iter()
                .any(crate::pysandbox::grants::is_whole_vault),
            "the card says it reads the whole vault"
        );
    }

    /// On a server whose sandbox runs offline only, approving an online skill could run nothing: it
    /// is refused with the reason and no card. An offline one is asked as ever.
    #[test]
    fn where_scripts_run_offline_only_an_online_skill_is_refused_with_no_card() {
        let mut f = Fixture::new();
        f.mode = crate::pysandbox::Mode::OfflineOnly("the reason".into());
        skill_with_script(&f, "net", ONLINE, "print(1)\n");
        skill_with_script(&f, "local", "", "print(1)\n");
        let refused = handle_run(&f.env(false), &f.root, run_args("net"));
        let why = refused.err().expect("no card");
        assert!(why.contains("`net`") && why.contains("the reason"), "{why}");
        assert!(run_needs_card(&f, "local").is_some());
    }

    /// A run that can send the vault out is remembered for the project like any guarded
    /// skill: approving for the project records the whole-vault row, later runs need no
    /// card with any arguments on either route, and changed files ask again. The chat's
    /// allowance still works too.
    #[test]
    fn a_run_that_can_send_the_vault_out_is_remembered_for_the_project_until_its_files_change() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let mut f = Fixture::new();
        f.layered = true;
        skill_with_script(&f, "net", ONLINE, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("net")));
        let yes = dialog(true);
        let answered = answered_card(&f, &o, true, &yes);
        assert!(answered.recorded && answered.chat_grant.is_none());
        assert_eq!(yes.asked.lock().unwrap().len(), 1, "the remember dialog");
        assert!(!f.allow.list(&f.root).unwrap().is_empty(), "recorded");
        assert!(approved(&f, Shell, run_args("net")), "its own ticket");
        let mut other = run_args("net");
        other.args = vec!["--other".into()];
        assert!(
            approved(&f, Shell, other.clone()),
            "remembered, any arguments"
        );
        assert!(approved(&f, Agent, other), "on either route");
        // the skill changed: asked again, the old record covers nothing of the new files
        fs::write(
            f.root.join(".agents/skills/net/scripts/run.py"),
            "print(2)\n",
        )
        .unwrap();
        assert!(!approved(&f, Agent, run_args("net")));
        // the chat's allowance holds for a fresh skill, with any arguments
        skill_with_script(&f, "chatty", ONLINE, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("chatty")));
        let answered = answer_remembering(&f, &o, true, &dialog(true));
        assert!(answered.chat_grant.is_some());
        let mut other = run_args("chatty");
        other.args = vec!["--other".into()];
        assert!(approved(&f, Shell, other.clone()));
        assert!(approved(&f, Agent, other));
    }

    /// A skill with secrets and no folder of the home folder gets the row: what it remembers holds
    /// that row, and the remembered approval matches it run after run; an approval from before the
    /// row asks once more.
    #[test]
    fn a_secrets_only_skill_on_a_vault_with_a_layer_is_remembered_with_the_row() {
        use crate::ipc::ToolRoute::{Agent, Shell};
        let mut f = Fixture::new();
        skill_with_script(&f, "tool", SECRETS, "print(1)\n");
        // remembered before the row existed
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        assert!(approved(&f, Agent, run_args("tool")), "its ticket");
        assert!(approved(&f, Agent, run_args("tool")));
        // the vault gets a layer: the old record never held the row, so it asks once
        f.layered = true;
        assert!(!approved(&f, Agent, run_args("tool")));
        let (p, card) = card_of(&f, decision(&f, Agent, run_args("tool")));
        assert!(p
            .folders
            .iter()
            .any(crate::pysandbox::grants::is_whole_vault));
        // offline: the project's approval is still on offer
        assert!(card.always);
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        assert!(answer_card(&f, &o, true, &dialog(true)));
        assert!(approved(&f, Agent, run_args("tool")), "its ticket");
        for route in [Agent, Shell, Agent] {
            assert!(
                approved(&f, route, run_args("tool")),
                "remembered with the row"
            );
        }
        // and the chat's allowance of a skill that also reaches the network holds across runs
        skill_with_script(&f, "chatty", ONLINE_SECRETS, "print(1)\n");
        let o = review_outcome(decision(&f, Shell, run_args("chatty")));
        assert!(answer_remembering(&f, &o, true, &dialog(true))
            .chat_grant
            .is_some());
        assert!(approved(&f, Shell, run_args("chatty")), "its ticket");
        for _ in 0..2 {
            assert!(approved(&f, Shell, run_args("chatty")));
        }
    }

    /// A vault ` rw` line the skill still has counts for nothing on a vault with a layer, and the run
    /// is told which ones, only to say so in the answer.
    #[test]
    fn an_ignored_vault_line_is_carried_to_the_run_and_is_no_part_of_its_approval() {
        use crate::ipc::ToolRoute::Agent;
        let mut f = Fixture::new();
        f.layered = true;
        skill_with_script(&f, "old", &folders("Reports/ rw"), "print(1)\n");
        let o = review_outcome(decision(&f, Agent, run_args("old")));
        approve(&f, &o);
        let RunDecision::Approved(a) = decision(&f, Agent, run_args("old")) else {
            panic!("an offline skill with only a vault line is trusted by its files");
        };
        assert_eq!(a.ignored_vault_lines, ["Reports/ rw"]);
        assert!(a.folders.is_empty(), "no grant and no row");
    }

    #[test]
    fn skill_run_files_never_takes_a_folder_of_the_home_folder() {
        let args = |files: &str| SkillRunArgs {
            skill: "aws".into(),
            script: "scripts/run.py".into(),
            args: None,
            place: None,
            files: Some(files.into()),
        };
        assert!(RunArgs::parse(&args("a.csv")).is_ok());
        for bad in ["~/.aws", "a.csv\n~/.aws/sso/cache rw", "~"] {
            let e = RunArgs::parse(&args(bad)).unwrap_err();
            assert!(e.contains("metadata.writer-files"), "{bad}: {e}");
        }
        // a vault file that merely starts with ~ is a file
        assert!(RunArgs::parse(&args("~$draft.docx")).is_ok());
    }
}
