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
use super::review::{FileChange, Preview, ReviewFile, Reviews};
use super::run_allow::{self, Allowances};
use super::secrets::AgentSecrets;
use super::trust;
use crate::agent::skills::{self, DiskSkill};
use crate::pysandbox::grants;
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
    /// How the call reached the socket: the shell route never honours a skill's "Always allow".
    pub route: crate::ipc::ToolRoute,
    /// The chat's project: a secret granted only to other projects is not stored for this run.
    pub project: &'a Path,
    /// Counts one prompt for a secret's value against the chat (`ChatHandle::count_secret_prompt`):
    /// asked once when a review card that names secrets not stored yet is created, so a skill tool
    /// cannot open cards past the limits of a request card or into a muted chat.
    pub prompt: &'a dyn Fn() -> Result<(), String>,
    /// The call owns the approval it waited for (its second pass, or its continuation): only it
    /// may spend a ticket a waiting call took; any other is told so (`HELD`).
    pub owner: bool,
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

/// `network=`: `online` asks for the network, `offline` takes it away, absent leaves it as it is.
fn network_of(args: &Map<String, Value>) -> Result<Option<bool>, String> {
    match text(args, "network")?.map(|t| t.trim().to_ascii_lowercase()) {
        None => Ok(None),
        Some(t) if t.is_empty() => Ok(None),
        Some(t) if t == skills_run::ONLINE => Ok(Some(true)),
        Some(t) if t == "offline" => Ok(Some(false)),
        Some(_) => Err("network is online or offline".into()),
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
        // the folders it asks for: lines of the one grammar, judged by the validator when planned
        let paths = text(args, "paths")?.map(crate::pysandbox::file_list);
        // the network it asks for (`online`), or takes away (`offline`): the user decides on the card
        let network = network_of(args)?;
        match tool {
            "skill_create" => Ok(Write::Create(Draft {
                place,
                name,
                description: required(args, "description")?.to_string(),
                body: required(args, "body")?.to_string(),
                files,
                secrets: secrets.unwrap_or_default(),
                paths: paths.unwrap_or_default(),
                online: network == Some(true),
                agent_made: true,
            })),
            "skill_update" => Ok(Write::Update(Update {
                place,
                name,
                description: text(args, "description")?.map(str::to_string),
                body: text(args, "body")?.map(str::to_string),
                files,
                secrets,
                paths,
                network,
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
        online_blocked: (plan.online && !plan.was_online)
            .then(|| online_blocked(env))
            .flatten(),
        user_written: plan.user_written,
        run: None,
    }
}

/// Why a skill that uses the network can't run online now (the card says it in a line), `None`
/// when online runs are on: the setting `agent.python.network` and the OS, as `run_python` has them.
fn online_blocked(env: &Env<'_>) -> Option<String> {
    let on = env
        .data_dir
        .is_some_and(|d| crate::pysandbox::settings_from_config(d).network);
    crate::pysandbox::app_run::online_blocked_note(crate::platform::Os::current(), on)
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
    // and so the network: a skill that newly asks for it
    if !env.auto
        || plan.user_written
        || !plan.folders.is_empty()
        || (plan.online && !plan.was_online)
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

/// A request whose approval a waiting call took belongs to that call: a repeat is told so and
/// opens no second card (`crate::ipc::CARD_HELD_TEXT`, which the socket's handler turns into the
/// call's answer).
fn held_check(env: &Env<'_>, root: &Path, digest: &str) -> Result<(), String> {
    if !env.owner && env.reviews.is_held(root, digest, Some(env.chat), env.now) {
        return Err(crate::ipc::CARD_HELD_TEXT.to_string());
    }
    Ok(())
}

/// A `skill_create` or `skill_update`: written, or waiting for the user. A finding or a place that
/// is not allowed is the error text the agent reads, and nothing is written.
pub fn handle_write(env: &Env<'_>, root: &Path, w: Write) -> Result<Outcome, String> {
    let plan = plan_of(root, &w)?;
    // the folders it declares, as they are on disk now: a line that breaks a rule is the error the
    // agent reads, and the card shows the real folders with the picker
    let rows = resolve_lines(env, root, &plan.folders)
        .map_err(|why| format!("`{}` was not written: {why}", plan.name))?;
    let digest = plan.digest();
    held_check(env, root, &digest)?;
    if let Some(super::review::Choice {
        read_only, offline, ..
    }) = env.reviews.consume(root, &digest, Some(env.chat), env.now)
    {
        // what the user left of what was asked: only a stricter mode, never a wider one, and the
        // network only as far as they left it
        let chosen = grants::chosen_read_only(&rows, &read_only);
        let lines =
            (!chosen.is_empty()).then(|| grants::downgraded_lines(&plan.folders, &rows, &chosen));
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
    let id = submit_review(env, root, &digest, preview_of(env, &w, &plan, rows), trust)?;
    Ok(outcome_of(&w, &plan, Status::Review, Some(id)))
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
/// or folders is trusted over the same files, ADR 2026-12-08).
fn shown_files(script: &Script, covered: Option<&skills_run::Covered>) -> Vec<ReviewFile> {
    let mut files = vec![ReviewFile::whole(
        script.rel.clone(),
        script.text.clone(),
        FileChange::Shown,
    )];
    if let Some(covered) = covered {
        files.extend(
            covered
                .iter()
                .filter(|(rel, _)| *rel != script.rel)
                .map(|(rel, bytes)| {
                    // a file that is no text is said so, never shown as a lossy copy of itself
                    ReviewFile::whole(
                        rel.clone(),
                        std::str::from_utf8(bytes)
                            .map(str::to_string)
                            .unwrap_or_else(|_| format!("(binary, {} bytes)", bytes.len())),
                        FileChange::Shown,
                    )
                }),
        );
    }
    files
}

/// A `skill_run`: approved to run, or waiting for the user. The skill must be on and valid, the
/// script a Python file inside its folder.
pub fn handle_run(env: &Env<'_>, root: &Path, run: RunArgs) -> Result<RunDecision, String> {
    let (skill, dir) = find_skill(env, root, &run)?;
    // the skill's folders of the home folder, as they are on disk now: refused here, before a
    // card, when one breaks a rule or is gone (the run checks them again). The card, the digest
    // and an "Always allow" are of these real folders, so a link re-pointed asks again.
    let folders = resolve_folders(env, root, &skill)?;
    let folder_keys = crate::pysandbox::grants::keys(&folders);
    let script: Script = skills_run::resolve_script(&dir, &run.script)?;
    // the bytes of every file the run reads, as the run will stage them
    let staged = crate::pysandbox::inputs_digest(
        env.data_dir.ok_or("Writer has no data folder here")?,
        root,
        &run.files,
        &crate::pysandbox::Limits::default(),
    )
    .map_err(|e| e.to_string())?;
    // the skill's files once, as the card will show them and as the trust will be minted from them
    let covered = skills_run::covered_files(&dir);
    // the script on the card is the one hashed: one read, or the call is refused
    if let Some(c) = &covered {
        let same = c
            .iter()
            .find(|(rel, _)| *rel == script.rel)
            .is_some_and(|(_, b)| b.as_slice() == script.text.as_bytes());
        if !same {
            return Err(format!(
                "{} changed while it was being read: call again",
                script.rel
            ));
        }
    }
    let manifest = covered.as_ref().map(skills_run::manifest_of);
    // what a remembered approval covers: the skill's files, never the arguments or the files a run
    // reads (`None`: the skill cannot be read whole, so it asks every time)
    let content = manifest.as_ref().map(skills_run::content_hash);
    // what the skill declares (secrets, folders, network) is read from the very SKILL.md bytes that
    // were hashed, never from a second read: the listing the skill came from must say the same, or
    // the file changed meanwhile and the call is refused
    let online = match covered.as_ref().and_then(|c| c.first()) {
        Some((rel, bytes)) if rel == "SKILL.md" => {
            let md = std::str::from_utf8(bytes).map_err(|_| "SKILL.md is not UTF-8 text")?;
            let parsed = crate::skills_spec::check(&skill.name, md, true)
                .parsed
                .unwrap_or_default();
            if parsed.secrets() != skill.secrets || parsed.folders() != skill.folders {
                return Err(format!(
                    "{} changed while it was being read: call again",
                    skill.name
                ));
            }
            parsed.online()
        }
        // not readable whole: no hash, so every run asks, and the declaration is the listing's
        _ => {
            let md = std::fs::read_to_string(dir.join("SKILL.md")).map_err(|e| e.to_string())?;
            skills_run::skill_declares_online(&skill.name, &md)
        }
    };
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
    // arguments, the bytes of the files it may read, the secrets it declares and the network, and
    // whether it came by the shell (its card offers no remember, so it is another review)
    let shell = env.route == crate::ipc::ToolRoute::Shell;
    let digest = crate::plugin_store::sha256_hex(
        format!(
            "run\0{}\0{}\0{}\0{}\0{staged}\0{}\0{online}\0{}\0{shell}\0{}\0{}",
            skill.dir,
            script.rel,
            script.text.len(),
            script.text,
            skill.secrets.join(" "),
            serde_json::to_string(&run.args).unwrap_or_default(),
            content.as_deref().unwrap_or("-"),
            folder_keys.join("\n"),
        )
        .as_bytes(),
    );
    held_check(env, root, &digest)?;
    let key = run_allow::key(root, &skill.dir);
    let skill_guarded = skill.guarded();
    let mut card = trust::needs_card(
        env.allow,
        &key,
        &skill.secrets,
        &skill.folders,
        content.as_deref(),
        env.route,
    );
    // a remembered approval holds the real folders and modes the user approved: what the skill
    // resolves to now must be those (a link re-pointed, a folder allowed sockets since), else a card
    if card.is_none() && skill_guarded && !record_holds(env, &key, &folders) {
        card = Some(guarded_reason(&skill));
    }
    // the call that waited on a card (or its late continuation) spends that card's own ticket, for
    // the digest as recomputed now: a staged file edited while the card was open makes another
    // digest, so it gets a new card and never the standing allowance. An independent call is
    // approved by a remembered approval (its record holds the modes the user chose) or by the
    // ticket of a card (it holds the folders the user made read-only); `None`: a card is needed
    let choice = if card.is_some() || env.owner {
        let spent = env.reviews.consume(root, &digest, Some(env.chat), env.now);
        if spent.is_none() && card.is_none() {
            card = Some(if skill_guarded {
                guarded_reason(&skill)
            } else {
                trust::CardReason::Changed
            });
        }
        spent
    } else {
        Some(recorded_choice(env, &key, &folders))
    };
    if let (None, Some(reason)) = (&choice, card) {
        let guarded_card = reason.guarded();
        let preview = Preview {
            kind: "run".into(),
            tool: "skill_run".into(),
            name: skill.name.clone(),
            place: place.clone(),
            folder: skill.dir.clone(),
            files: shown_files(&script, covered.as_ref()),
            secrets: skill.secrets.clone(),
            folders: folders.clone(),
            hints: Vec::new(),
            args: run.args.clone(),
            reads: run.files.clone(),
            online,
            was_online: false,
            online_blocked: online.then(|| online_blocked(env)).flatten(),
            user_written: false,
            run: Some(trust::RunCard::new(reason, env.route, content.as_deref())),
        };
        // what an approval records: for a skill without secrets, the trust of the files this card
        // shows; for a skill with secrets or folders, the allowance its approval remembers (never on the shell)
        let always = preview.run.as_ref().is_some_and(|c| c.always);
        let grant = if guarded_card {
            content.filter(|_| always).map(|h| {
                run_allow::guarded_grant(root, &skill.dir, &h, &skill.secrets, &folder_keys)
            })
        } else {
            manifest.map(|m| run_allow::trust_grant(root, &skill.dir, &m))
        };
        let id = submit_review(env, root, &digest, preview, grant)?;
        return Ok(RunDecision::Review(Box::new(outcome(
            Status::Review,
            Some(id),
        ))));
    }
    // `choice` is `Some` here: a card was needed and answered, or none was
    let choice = choice.unwrap_or_default();
    Ok(RunDecision::Approved(Box::new(Approved {
        outcome: outcome(Status::Ran, None),
        code: script.text.clone(),
        args: run.args.clone(),
        files: run.files.clone(),
        staged,
        secrets: skill.secrets.clone(),
        folders: crate::pysandbox::grants::with_read_only(&folders, &choice.read_only),
        sockets: choice.sockets,
        online,
    })))
}

/// Why a skill with secrets or folders asks.
fn guarded_reason(skill: &DiskSkill) -> trust::CardReason {
    if skill.secrets.is_empty() {
        trust::CardReason::Folders
    } else {
        trust::CardReason::Secrets {
            names: skill.secrets.clone(),
        }
    }
}

/// Does the remembered approval of the skill at `key` hold exactly the folders it resolves to now: the
/// same real folders, the same sockets, and for each a mode no wider than the skill's (the user
/// may have chosen read-only for one that asks to write)?
fn record_holds(env: &Env<'_>, key: &str, folders: &[crate::pysandbox::grants::Folder]) -> bool {
    use crate::pysandbox::grants::{Folder, Mode};
    let Some(run) = env.allow.runs().ok().and_then(|mut m| m.remove(key)) else {
        return false;
    };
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

/// What an "Always allow" of the skill at `key` holds beyond what the skill declares: the folders
/// it holds as read-only though the skill declares them with write (the user chose that when they
/// allowed it), and the folders that had unix sockets allowed when they did (the snapshot). The
/// record's folders say both.
fn recorded_choice(
    env: &Env<'_>,
    key: &str,
    folders: &[crate::pysandbox::grants::Folder],
) -> super::review::Choice {
    use crate::pysandbox::grants::{Folder, Mode};
    let Some(run) = env.allow.runs().ok().and_then(|mut m| m.remove(key)) else {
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
    )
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
        /// The user's home folder of the test, with a few folders a skill may be granted.
        home: tempfile::TempDir,
        reviews: Reviews,
        secrets: Recording,
        allow: super::super::manifests::WithManifests<crate::plugin_secrets::PluginSecrets>,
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
            Fixture {
                _t: t,
                home,
                root,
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
                route: crate::ipc::ToolRoute::Agent,
                project: Path::new("/vault"),
                prompt: &|| Ok(()),
                owner: false,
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

    /// Front matter for a skill that uses a secret: it asks with its secrets, and only it has an
    /// "Always allow".
    const SECRETS: &str = "metadata:\n  writer-secrets: \"API_KEY\"\n";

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
        fn confirm(&self, _: &str, message: &str) -> bool {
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
            ["Allow \"tool\" to use \"API_KEY\" on every run, with any arguments and any vault files, until it changes?"]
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
        // never on the shell route
        assert!(!approved(&f, Shell, other.clone()));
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
        // a staged file is edited while the card was open: the waiting call's continuation gets a
        // new card, not the standing allowance
        fs::write(f.root.join("in.csv"), "edited\n").unwrap();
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

    fn decision(f: &Fixture, route: crate::ipc::ToolRoute, args: RunArgs) -> RunDecision {
        handle_run(
            &Env {
                route,
                ..f.env(false)
            },
            &f.root,
            args,
        )
        .unwrap()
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

    #[test]
    fn a_skill_with_secrets_names_them_and_never_offers_to_remember_on_the_shell() {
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
        assert!(on_agent.always);
        assert_eq!(
            p.files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["scripts/run.py", "SKILL.md"],
            "a card for a skill with secrets shows every file the approval trusts"
        );
        let (_, on_shell) = card_of(&f, decision(&f, Shell, run_args("tool")));
        assert!(!on_shell.always, "never offered on the shell route");
        // the trust of its files is no approval of its secrets
        let all = listed(&f.root, Some(f.data.path()), None).unwrap();
        trust::record_folders(&f.allow, &f.root, &all, None);
        assert!(!approved(&f, Agent, run_args("tool")));
        // the tick on the agent's route keeps the card away there and not on the shell
        let o = review_outcome(decision(&f, Agent, run_args("tool")));
        f.allow.allow(&always(&f, &o).unwrap()).unwrap();
        assert!(approved(&f, Agent, run_args("tool")));
        assert!(!approved(&f, Shell, run_args("tool")));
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
            let w = || Write::parse("skill_create", &create_args(name, secrets)).unwrap();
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
        let auto = Write::parse("skill_create", &create_args("auto-made", "")).unwrap();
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
            Write::parse(
                "skill_update",
                json!({"name": "tool", "files": "{\"scripts/run.py\": \"print('new')\\n\"}"})
                    .as_object()
                    .unwrap(),
            )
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
        let upd2 = Write::parse(
            "skill_update",
            json!({"name": "tool", "files": "{\"scripts/run.py\": \"print('newer')\\n\"}"})
                .as_object()
                .unwrap(),
        )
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
        let files =
            json!({"scripts/run.py": planned, "scripts/same.py": "print('same')\n"}).to_string();
        let args = json!({"name": "tool", "body": "new body", "files": files});
        let write = Write::parse("skill_update", args.as_object().unwrap()).unwrap();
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
            };
            crate::skills_store::plan_update(&f.root, &u)
                .unwrap()
                .digest()
        };
        let folded = planned.replace("line 25\n", "line 25 changed\n");
        assert_ne!(plan(&planned), plan(&folded));

        // a create has nothing to compare with: every file is whole and new
        let created = Write::parse("skill_create", &create_args("fresh", "")).unwrap();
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
        let write = Write::parse("skill_update", args.as_object().unwrap()).unwrap();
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
        let files = json!({ "scripts/run.py": long_new }).to_string();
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
        let files = json!({ "scripts/run.py": changed }).to_string();
        let (_, p) = card_for(&f, json!({"name": "tool", "files": files}));
        let run = p.files.iter().find(|x| x.path == "scripts/run.py").unwrap();
        assert!(run.diff.is_none());
        assert_eq!(run.change, FileChange::Changed);
        assert_eq!(run.note.as_deref(), Some("too large"));

        // CRLF against LF: rows drop the carriage return, so the text is shown whole
        fs::write(f.root.join(".agents/skills/tool/scripts/run.py"), "a\nb\n").unwrap();
        let files = json!({ "scripts/run.py": "a\r\nb\r\n" }).to_string();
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
                json!({"scripts/run.py": "print('new')\n", "scripts/same.py": "print('same')\n"})
                    .to_string();
            let args = json!({"name": "tool", "files": files});
            let again = || {
                let write = Write::parse("skill_update", args.as_object().unwrap()).unwrap();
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
    fn a_file_that_is_no_text_is_said_to_be_binary_on_the_card() {
        use crate::ipc::ToolRoute::Agent;
        let f = Fixture::new();
        skill_with_script(&f, "tool", "", "print(1)\n");
        fs::write(
            f.root.join(".agents/skills/tool/scripts/blob.bin"),
            [0xff, 0xfe, 0x00, 0x80],
        )
        .unwrap();
        let (p, _) = card_of(&f, decision(&f, Agent, run_args("tool")));
        let blob = p
            .files
            .iter()
            .find(|x| x.path == "scripts/blob.bin")
            .unwrap();
        assert_eq!(blob.text, "(binary, 4 bytes)");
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
        let forged = format!(
            r#"{{"version":1,"allow":[{{"key":"{key}","hash":"{content}"}}],"trusted":["{key}"],"skill_trust_seeded":true}}"#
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
            a.insert("paths".into(), json!(paths));
            a
        };
        let want = "~/.aws/sso/cache rw\n~/.kube";
        let w = || Write::parse("skill_create", &args(want)).unwrap();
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
        a.insert("paths".into(), json!("~/.kube"));
        let w = Write::parse("skill_create", &a).unwrap();
        let o = handle_write(&f.env(false), &f.root, w.clone()).unwrap();
        answer_ok(&f, &o);
        handle_write(&f.env(false), &f.root, w).unwrap();
        let md_of = |f: &Fixture| {
            fs::read_to_string(f.root.join(".agents/skills/aws-report/SKILL.md")).unwrap()
        };
        assert!(md_of(&f).contains("~/.kube"));
        // an update that names no paths leaves them as they are
        let keep = json!({"name": "aws-report", "description": "Does it better. Use when asked."});
        let keep = Write::parse("skill_update", keep.as_object().unwrap()).unwrap();
        let o = handle_write(&f.env(false), &f.root, keep.clone()).unwrap();
        assert_eq!(o.status, Status::Review);
        answer_ok(&f, &o);
        handle_write(&f.env(false), &f.root, keep).unwrap();
        assert!(md_of(&f).contains("~/.kube"));
        // paths replaces them
        let swap = json!({"name": "aws-report", "paths": "~/.aws/sso/cache"});
        let swap = Write::parse("skill_update", swap.as_object().unwrap()).unwrap();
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
            a.insert("paths".into(), json!(bad));
            let e = handle_write(
                &f.env(false),
                &f.root,
                Write::parse("skill_create", &a).unwrap(),
            )
            .unwrap_err();
            assert!(!e.is_empty(), "{bad}");
        }
        assert!(!f.root.join(".agents/skills/other").exists());
    }

    // ---- the network (writer-network) ---------------------------------------------------------

    fn network_args(name: &str, network: Option<&str>) -> Map<String, Value> {
        let mut a = create_args(name, "");
        if let Some(n) = network {
            a.insert("network".into(), json!(n));
        }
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
        let w = |n: &str| Write::parse("skill_create", &network_args(n, Some("online"))).unwrap();
        // automatic mode does not skip it: only the user decides on the network
        let first = handle_write(&f.env(true), &f.root, w("net-one")).unwrap();
        assert_eq!(first.status, Status::Review);
        let card = shown(&f, &first);
        assert!(card.online && !card.was_online && card.kind == "create");
        // the setting is off in this fixture: the card says so in one line
        assert!(card.online_blocked.is_some());
        if !cfg!(target_os = "linux") {
            assert_eq!(
                card.online_blocked.as_deref(),
                Some("Online runs are off in Settings > Agent")
            );
        }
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
        let plain = Write::parse("skill_create", &network_args("plain", None)).unwrap();
        let o = handle_write(&f.env(false), &f.root, plain).unwrap();
        let card = shown(&f, &o);
        assert!(!card.online && card.online_blocked.is_none());
    }

    #[test]
    fn a_refusal_of_the_network_counts_only_on_a_card_that_asked_for_it() {
        let f = Fixture::new();
        let w = Write::parse("skill_create", &network_args("plain", None)).unwrap();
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
        let create = Write::parse("skill_create", &network_args("net", Some("online"))).unwrap();
        let o = handle_write(&f.env(false), &f.root, create.clone()).unwrap();
        answer_net(&f, &o, false);
        handle_write(&f.env(false), &f.root, create).unwrap();
        let update = |extra: Value| {
            let mut a = json!({"name": "net", "description": "Does it better. Use when asked."});
            if let Some(n) = extra.as_str() {
                a["network"] = json!(n);
            }
            Write::parse("skill_update", a.as_object().unwrap()).unwrap()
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
        let mut a = network_args("bad", Some("yes"));
        a.insert("name".into(), json!("bad"));
        assert!(Write::parse("skill_create", &a).is_err());
    }

    #[test]
    fn the_approval_follows_the_network_and_an_online_skill_is_not_trusted_silently() {
        let f = Fixture::new();
        let digest = |n: Option<&str>| {
            let w = Write::parse("skill_create", &network_args("same", n)).unwrap();
            plan_of(&f.root, &w).unwrap().digest()
        };
        assert_ne!(digest(None), digest(Some("online")));
        assert_eq!(digest(None), digest(Some("offline")));
        // approving a card is no trust for the skill's run when it uses the network
        let online = plan_of(
            &f.root,
            &Write::parse("skill_create", &network_args("same", Some("online"))).unwrap(),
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
            let w = Write::parse("skill_create", &network_args(name, Some("online"))).unwrap();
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
        // the shell's card has none, like a skill with secrets
        let (_, shell) = card_of(&f, decision(&f, Shell, run_args("aws")));
        assert!(!shell.always);
        // an approval of the card is for this run only: the next one asks again
        let o = review_outcome(decision(&f, Agent, run_args("aws")));
        approve(&f, &o);
        assert!(approved(&f, Agent, run_args("aws")), "the ticket");
        assert!(!approved(&f, Agent, run_args("aws")), "spent");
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
        // never on the shell
        assert!(!approved(&f, Shell, run_args("aws")));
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
        let key = run_allow::key(&f.root, ".agents/skills/linked");
        let row = |k: &str| Folder::from_key(k);
        let env = f.env(false);
        let hold = |kept: &[&str], now: &[Folder]| {
            let mut grant = rec.clone();
            grant.run.folders = kept.iter().map(|k| k.to_string()).collect();
            f.allow.allow(&grant).unwrap();
            record_holds(&env, &key, now)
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

    #[test]
    fn skill_run_files_never_takes_a_folder_of_the_home_folder() {
        let args = |files: &str| -> Map<String, Value> {
            json!({"skill": "aws", "script": "scripts/run.py", "files": files})
                .as_object()
                .unwrap()
                .clone()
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
