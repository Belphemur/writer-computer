//! Writing a skill (ADR 2026-12-02, spec `SPECs/agent-skills-spec.md` "Storage"): the one write
//! path of the New skill form and of the agent's `skill_create` / `skill_update`. Tauri-free.
//!
//! A skill is a folder `<root>/.agents/skills/<name>/` of the vault or of a project, holding
//! `SKILL.md` and the spec's optional `scripts/`, `references/` and `assets/`. Every write first
//! builds a [`Plan`] and runs the one validator (`skills_spec::check`) over the `SKILL.md` it would
//! write: an error writes nothing. The plan holds names of secrets, never a value; storing a value
//! is not this module's business (`features/skills/rust/secrets.rs`).
//!
//! Confinement: a project folder goes through `vault_ops::confine`, `.agents` and `.agents/skills`
//! must be plain folders (a link is refused, never followed), file paths of a skill are plain
//! relative paths under the three folders, and nothing is written outside the skill's own folder.
//! Nothing is ever written under `.claude/` or `.obsidian/`, and no link is created.

use crate::agent::skills::TwinRelation;
use crate::fs_entry;
use crate::open_folder::{self, Folder};
use crate::skills_spec::{self, Finding};
use crate::vault_ops;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const AGENTS_DIR: &str = crate::agent::skills::AGENTS_DIR;
const CLAUDE_DIR: &str = crate::agent::skills::CLAUDE_DIR;
const FILE_FOLDERS: [&str; 3] = ["scripts/", "references/", "assets/"];
pub const MAX_FILES: usize = 40;
pub const MAX_FILE_BYTES: usize = 256 * 1024;
/// How much of the current `SKILL.md` an update reads to plan itself: more than a `SKILL.md` may
/// be, so a skill that grew past its limit can still be shortened by the update.
const PLAN_READ_BYTES: u64 = 1024 * 1024;
pub const MAX_TOTAL_BYTES: usize = 1024 * 1024;
/// The most file text one `skill_create` / `skill_update` call may carry (ADR
/// 2026-12-12-stage-a-skills-scripts-folder-in-the-sandbox-and-align-the-skill-write-limit,
/// review round): every file's text, not the body or description, which the 64 KiB
/// SKILL.md cap already bounds. One maximum-size file fits in any call, create included;
/// a larger skill grows over several calls (files a call leaves out stay).
pub const MAX_WRITE_CALL_BYTES: usize = 256 * 1024;

/// Where a skill lives: the vault root or a project folder (vault-relative).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Vault,
    Project(String),
}

impl Place {
    /// `""` and `vault` are the vault; anything else is a project folder.
    pub fn parse(text: &str) -> Place {
        let t = text.trim().trim_matches('/');
        if t.is_empty() || t.eq_ignore_ascii_case("vault") {
            Place::Vault
        } else {
            Place::Project(t.to_string())
        }
    }

    pub fn label(&self) -> String {
        match self {
            Place::Vault => "vault".into(),
            Place::Project(p) => format!("project {p}"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// The validator found errors: nothing was written.
    #[error("{}", .0.iter().filter(|f| f.is_error()).map(|f| f.message.as_str()).collect::<Vec<_>>().join("; "))]
    Findings(Vec<Finding>),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Io(String),
}

impl From<vault_ops::VaultOpError> for StoreError {
    fn from(e: vault_ops::VaultOpError) -> Self {
        StoreError::Invalid(e.to_string())
    }
}

/// What a new skill is made of.
#[derive(Debug, Clone)]
pub struct Draft {
    pub place: Place,
    pub name: String,
    pub description: String,
    pub body: String,
    /// `scripts/…`, `references/…`, `assets/…` and their text.
    pub files: BTreeMap<String, String>,
    pub secrets: Vec<String>,
    /// The folders of the home folder it asks for, as lines of `metadata.writer-files` (`~/.aws`,
    /// `~/.aws/sso/cache rw`): the user's choice on the card is what is written.
    pub paths: Vec<String>,
    /// It asks to use the network (`metadata.writer-network: online`): the user's choice on the
    /// card is what is written.
    pub online: bool,
    /// How long each run of its scripts may take, in seconds (`metadata.writer-timeout`), as the
    /// call asked: `None` (or the default) writes no key. Shown on the card.
    pub timeout: Option<u64>,
    /// The agent wrote it: the file says so (`metadata.writer-created-by`).
    pub agent_made: bool,
}

/// A change to an existing skill: what is `None` stays as it is.
#[derive(Debug, Clone)]
pub struct Update {
    pub place: Place,
    pub name: String,
    pub description: Option<String>,
    pub body: Option<String>,
    pub files: BTreeMap<String, String>,
    pub secrets: Option<Vec<String>>,
    /// The new lines of `metadata.writer-files`, replacing the old; left as they are when `None`.
    pub paths: Option<Vec<String>>,
    /// `Some(true)` asks for the network, `Some(false)` takes it away; left as it is when `None`.
    pub network: Option<bool>,
    /// The new `metadata.writer-timeout` in seconds (the default takes the key away); left as it
    /// is when `None`.
    pub timeout: Option<u64>,
    /// A producer's whole new `SKILL.md` (a script's result, or exact edits of its body: ADR
    /// 2026-12-16), the text the fields above then patch. The keys the tool's own parameters own
    /// ([`guarded_change`]) must be as on disk, or the plan is refused. `None`: the file
    /// on disk is the base.
    pub skill_md: Option<String>,
    /// What the call itself carried, when a producer resolved it into the whole texts above (the
    /// edits' texts, a script): the one-call limit counts this. `None`: the files' texts.
    pub carried: Option<usize>,
    /// What a producer read each file it changed from, as [`Current::fold`] has it (`SKILL.md`
    /// always, for a script): the plan is refused when the disk no longer holds that, so a change
    /// made while a script ran is never overwritten by a result made from the older text.
    pub based_on: BTreeMap<String, String>,
}

/// What a write would do, checked and ready.
#[derive(Debug, Clone)]
pub struct Plan {
    pub name: String,
    pub update: bool,
    /// The skill's folder, vault-relative.
    pub dir_rel: String,
    /// The text of `SKILL.md` to write.
    pub skill_md: String,
    /// The other files to write, relative to the skill's folder.
    pub files: BTreeMap<String, String>,
    /// The hints: the skill loads, and could be better.
    pub hints: Vec<Finding>,
    pub secrets: Vec<String>,
    /// The folders of the home folder the written `SKILL.md` declares (`metadata.writer-files`),
    /// as lines: read once with the validation, so a card's trust never parses the text again.
    pub folders: Vec<String>,
    /// The written `SKILL.md` declares the network (`metadata.writer-network: online`).
    pub online: bool,
    /// An update: the skill declared the network before it. `false` for a create.
    pub was_online: bool,
    /// How long each run of the written skill's scripts may take (`metadata.writer-timeout`, the
    /// default when absent), read once with the validation.
    pub timeout: std::time::Duration,
    /// An update: the skill's run time before it (the default for a create), for the card.
    pub was_timeout: std::time::Duration,
    /// The existing skill was written by the user (an update to it always asks).
    pub user_written: bool,
    /// An update whose producer (a script) changed `SKILL.md`'s front matter itself: whatever key
    /// it touched (`allowed-tools` among them), the user sees it on a card, never automatic mode.
    pub front_matter_by_producer: bool,
    /// What the result was derived from ([`Update::based_on`]): part of the card's identity when
    /// there is any, so a result made from other inputs is another card. Empty for whole texts.
    pub based_on: BTreeMap<String, String>,
    /// An update: each file it writes (`SKILL.md` and `files`) as it was on disk when planned;
    /// empty for a create. Part of the digest, and what the review card diffs against.
    pub disk: BTreeMap<String, Current>,
    root: PathBuf,
    base: PathBuf,
}

impl Plan {
    /// What the user approves, as the app computes it: the folder, whether it is an update, the
    /// text of every file the write would leave and the secret names. A card is bound to this
    /// digest, never to arguments a client sent, so an approval covers exactly these files.
    pub fn digest(&self) -> String {
        let mut buf = format!("{}\0{}\0{}\0", self.dir_rel, self.update, self.skill_md);
        for (rel, text) in &self.files {
            buf.push_str(&format!("{rel}\0{}\0{text}\0", text.len()));
        }
        buf.push_str(&self.secrets.join(" "));
        // what the write replaces: the card's diff is of this, so approving it is approving this
        for (rel, now) in &self.disk {
            buf.push_str(&format!("\0disk\0{rel}\0{}", now.fold()));
        }
        // what a producer's result was made from beyond the files it writes (those are in `disk`,
        // which the plan checked equals `based_on`): empty for whole texts and edits, so their
        // digest is what it always was and edits plan as the same change given whole
        for (rel, read) in self
            .based_on
            .iter()
            .filter(|(rel, _)| !self.disk.contains_key(*rel))
        {
            buf.push_str(&format!("\0based\0{rel}\0{read}"));
        }
        crate::plugin_store::sha256_hex(buf.as_bytes())
    }

    /// The same plan with what the user's choices on the card leave of what was asked: `lines` as
    /// `metadata.writer-files` (`None`: as planned) and `online` as `metadata.writer-network`
    /// (`None`: as planned). Only those values of the planned text are rewritten (nothing is read
    /// from the disk again) and the result is judged by the validator like any text.
    pub fn narrowed(
        mut self,
        lines: Option<Vec<String>>,
        online: Option<bool>,
    ) -> Result<Plan, StoreError> {
        self.skill_md = skills_spec::patch_text(
            &self.skill_md,
            None,
            None,
            None,
            lines.as_deref(),
            online,
            None,
        )
        .map_err(StoreError::Invalid)?;
        let report = skills_spec::check(&self.name, &self.skill_md, true);
        if report.has_errors() {
            return Err(StoreError::Findings(report.findings));
        }
        let parsed = report.parsed.as_ref();
        self.folders = parsed.map(|p| p.folders()).unwrap_or_default();
        self.online = parsed.is_some_and(|p| p.online());
        Ok(self)
    }

    pub fn skill_md_rel(&self) -> String {
        format!("{}/SKILL.md", self.dir_rel)
    }

    fn dir_abs(&self) -> PathBuf {
        self.base.join(AGENTS_DIR).join(&self.name)
    }
}

/// Why a file on disk is not shown as text on a review card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// It, or a folder above it, is a link: Writer reads and writes through none.
    Link,
    /// Over the read cap.
    TooLarge,
    /// Not UTF-8.
    NotText,
    /// Not a regular file.
    NotFile,
}

impl Why {
    /// The terse reason on the card.
    pub fn label(self) -> &'static str {
        match self {
            Why::Link => "link",
            Why::TooLarge => "too large",
            Why::NotText => "not text",
            Why::NotFile => "not a file",
        }
    }
}

/// A file of a skill as it was on disk when the update was planned. Read once, held on the
/// [`Plan`] and folded into its digest: the card's diff and the approval are of this state, so a
/// file that changes after the card makes the next call another review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Current {
    Absent,
    Text(String),
    /// There, but not shown as text; `hash` is of the bytes read (empty for a link).
    Opaque {
        why: Why,
        hash: String,
    },
}

impl Current {
    /// The file whose bytes are `buf`, as a plan reads it.
    pub fn of_bytes(buf: &[u8]) -> Current {
        let opaque = |why| Current::Opaque {
            why,
            hash: crate::plugin_store::sha256_hex(buf),
        };
        if buf.len() as u64 > PLAN_READ_BYTES {
            return opaque(Why::TooLarge);
        }
        match std::str::from_utf8(buf) {
            Ok(t) => Current::Text(t.to_string()),
            Err(_) => opaque(Why::NotText),
        }
    }

    /// The file whose whole bytes are `buf`, as a plan would read it from disk: within the plan's
    /// read cap, so its [`Current::fold`] is the one a plan compares (a large file's included).
    pub fn as_planned(buf: &[u8]) -> Current {
        Current::of_bytes(&buf[..buf.len().min(PLAN_READ_BYTES as usize + 1)])
    }

    /// What the digest holds of this file, and what a producer's [`Update::based_on`] names.
    pub fn fold(&self) -> String {
        match self {
            Current::Absent => "absent".into(),
            Current::Text(t) => format!("text:{}", crate::plugin_store::sha256_hex(t.as_bytes())),
            Current::Opaque { why, hash } => format!("opaque:{}:{hash}", why.label()),
        }
    }
}

/// The file `rel` of the skill folder `dir` as it is now: read through no link (none in the path,
/// none at the file) and within `PLAN_READ_BYTES`.
fn read_current(dir: &Path, rel: &str) -> Current {
    let link = || Current::Opaque {
        why: Why::Link,
        hash: String::new(),
    };
    if fs_entry::symlink_in_path(dir, Path::new(rel)).is_some() {
        return link();
    }
    let path = dir.join(rel);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Current::Absent,
        Ok(m) if m.is_file() => {}
        _ => {
            return Current::Opaque {
                why: Why::NotFile,
                hash: String::new(),
            }
        }
    }
    match open_folder::read_capped(&path, PLAN_READ_BYTES) {
        Ok(buf) => Current::of_bytes(&buf),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Current::Absent,
        Err(_) => Current::Opaque {
            why: Why::NotFile,
            hash: String::new(),
        },
    }
}

/// What a write did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub dir_rel: String,
    pub skill_md_rel: String,
    pub files: Vec<String>,
}

/// The folder a place names, and its vault-relative prefix. A project is a folder with a valid
/// `project.md` (`agent::project::read`, the one rule that says what a project is): any other
/// folder, `.claude`, `.writer` or a plain notes folder, is refused.
/// The first link in the path of a skill folder (`<place>/.agents/skills/<name>`, the place as the
/// project is registered), as a vault-relative path.
pub fn link_in_dir(root: &Path, dir_rel: &str) -> Option<PathBuf> {
    fs_entry::symlink_in_path(root, Path::new(dir_rel))
}

/// The real folder, vault-relative, of a folder `dir_rel` that a link is on the way to
/// ([`link_in_dir`]): `Store/skills/x` for `.agents/skills/x` when `.agents/skills` links to
/// `Store/skills`. `None` with no link on the way, or a target outside the vault or gone. The one
/// rule of a skill's real folder: the scan's `real_dir` (Settings, the run's write-back) and what
/// the sandbox hides of the skills a link reaches (`pysandbox::skill::LinkedSkills`).
pub fn real_dir_in(root: &Path, dir_rel: &str) -> Option<String> {
    link_in_dir(root, dir_rel)?;
    let real = root.join(dir_rel).canonicalize().ok()?;
    let rel = real.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/")).filter(|r| !r.is_empty())
}

/// Whether Writer may write the skill folder `dir_rel`: no link anywhere in its path. The one rule
/// of `skill_update` (`plan_update`, `apply`) and of the Settings row's `writable`.
pub fn writable_dir(root: &Path, dir_rel: &str) -> bool {
    link_in_dir(root, dir_rel).is_none()
}

fn base_of(root: &Path, place: &Place) -> Result<(PathBuf, String), StoreError> {
    match place {
        // with its links resolved, as `confine` answers a project's
        Place::Vault => Ok((vault_ops::settle(root, root)?, String::new())),
        Place::Project(p) => {
            let c = vault_ops::confine(root, p)?;
            let project = crate::agent::project::read(root, &c.rel)
                .map_err(|_| StoreError::Invalid(format!("{p} is not a project of the vault")))?;
            Ok((c.abs, format!("{}/", project.info.path.trim_matches('/'))))
        }
    }
}

/// The longest path of a skill's file, in bytes.
const MAX_PATH_BYTES: usize = 200;

fn check_file_path(rel: &str) -> Result<(), StoreError> {
    let ok = FILE_FOLDERS.iter().any(|f| rel.starts_with(f))
        && !rel.contains('\\')
        && !rel.contains('\0')
        && rel.len() <= MAX_PATH_BYTES
        && rel.split('/').all(|c| !c.is_empty() && !c.starts_with('.'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::Invalid(format!(
            "{rel}: a file of a skill is a plain path under scripts/, references/ or assets/"
        )))
    }
}

/// What a script may leave in its copy of a skill to be read back (ADR 2026-12-16): a skill's own
/// limits, `SKILL.md` counted with its files, so nothing past what a plan could take is read.
pub const SCRIPT_READ_BACK: crate::pysandbox::writeback::Caps = crate::pysandbox::writeback::Caps {
    files: MAX_FILES + 1,
    file_bytes: MAX_FILE_BYTES as u64,
    total: (MAX_TOTAL_BYTES + skills_spec::MAX_SKILL_FILE_BYTES) as u64,
    // the deepest path `check_file_path` takes: one-byte names, each with its `/`
    path_entries: MAX_PATH_BYTES.div_ceil(2),
    place: "its copy of the skill",
};

/// The one per-call limit (ADR 2026-12-12-...-write-limit): the UTF-8 lengths of `body` and
/// `description` when present, plus every file's text. Enforced here, in the one plan path, so
/// every route refuses identically before any card.
fn check_write_call(total: usize) -> Result<(), StoreError> {
    if total > MAX_WRITE_CALL_BYTES {
        return Err(StoreError::Invalid(format!(
            "this call is {} bytes over the {} KiB one-call limit ({} bytes of text in one call): split into several files or several skill_update calls (files a call leaves out stay)",
            total - MAX_WRITE_CALL_BYTES,
            MAX_WRITE_CALL_BYTES / 1024,
            total
        )));
    }
    Ok(())
}

fn check_files(files: &BTreeMap<String, String>) -> Result<(), StoreError> {
    if files.len() > MAX_FILES {
        return Err(StoreError::Invalid(format!(
            "a skill has at most {MAX_FILES} files besides SKILL.md"
        )));
    }
    let mut total = 0;
    for (rel, text) in files {
        check_file_path(rel)?;
        if text.len() > MAX_FILE_BYTES {
            return Err(StoreError::Invalid(format!(
                "{rel} is over {} KB",
                MAX_FILE_BYTES / 1024
            )));
        }
        total += text.len();
    }
    if total > MAX_TOTAL_BYTES {
        return Err(StoreError::Invalid(format!(
            "the files of a skill are at most {} KB together",
            MAX_TOTAL_BYTES / 1024
        )));
    }
    Ok(())
}

/// What [`finish`] turns into a [`Plan`].
struct Built<'a> {
    root: &'a Path,
    base: PathBuf,
    prefix: &'a str,
    name: &'a str,
    update: bool,
    text: String,
    files: BTreeMap<String, String>,
    has_scripts: bool,
    was_online: bool,
    was_timeout: std::time::Duration,
    user_written: bool,
    front_matter_by_producer: bool,
    based_on: BTreeMap<String, String>,
    disk: BTreeMap<String, Current>,
}

/// The finished plan, or the findings that stop it.
fn finish(b: Built<'_>) -> Result<Plan, StoreError> {
    let report = skills_spec::check(b.name, &b.text, b.has_scripts);
    if report.has_errors() {
        return Err(StoreError::Findings(report.findings));
    }
    let folders = report
        .parsed
        .as_ref()
        .map(|p| p.folders())
        .unwrap_or_default();
    let online = report.parsed.as_ref().is_some_and(|p| p.online());
    let timeout = report.parsed.as_ref().map_or(
        std::time::Duration::from_secs(crate::pysandbox::DEFAULT_TIMEOUT_SECS),
        skills_spec::Parsed::timeout,
    );
    // the card's secrets are the written text's, read once with its validation: never a list the
    // call gave on its own, which the text may say otherwise
    let secrets = report
        .parsed
        .as_ref()
        .map(|p| p.secrets())
        .unwrap_or_default();
    Ok(Plan {
        name: b.name.to_string(),
        update: b.update,
        dir_rel: format!("{}{AGENTS_DIR}/{}", b.prefix, b.name),
        skill_md: b.text,
        files: b.files,
        hints: report.findings,
        secrets,
        folders,
        online,
        was_online: b.was_online,
        timeout,
        was_timeout: b.was_timeout,
        user_written: b.user_written,
        front_matter_by_producer: b.front_matter_by_producer,
        based_on: b.based_on,
        disk: b.disk,
        root: b.root.to_path_buf(),
        base: b.base,
    })
}

/// What a call's files carry, for [`check_write_call`].
fn files_bytes(files: &BTreeMap<String, String>) -> usize {
    files.values().map(|t| t.len()).sum()
}

/// Plans a new skill. Errors: a finding of the validator, a place or path that is not allowed, a
/// skill of that name that exists already.
pub fn plan_create(root: &Path, d: &Draft) -> Result<Plan, StoreError> {
    check_write_call(files_bytes(&d.files))?;
    check_files(&d.files)?;
    let (base, prefix) = base_of(root, &d.place)?;
    let meta = skills_spec::metadata_with(
        &BTreeMap::new(),
        &d.secrets,
        &d.paths,
        d.online,
        d.timeout,
        d.agent_made,
    );
    let text = skills_spec::render(&d.name, &d.description, &meta, &d.body);
    // the name is judged before it touches a path
    let has_scripts = d.files.keys().any(|k| k.starts_with("scripts/"));
    let plan = finish(Built {
        root,
        base,
        prefix: &prefix,
        name: &d.name,
        update: false,
        text,
        files: d.files.clone(),
        has_scripts,
        was_online: false,
        was_timeout: std::time::Duration::from_secs(crate::pysandbox::DEFAULT_TIMEOUT_SECS),
        user_written: false,
        front_matter_by_producer: false,
        based_on: BTreeMap::new(),
        disk: BTreeMap::new(),
    })?;
    if fs::symlink_metadata(plan.dir_abs()).is_ok() {
        return Err(StoreError::Invalid(format!(
            "{} exists in {}: use skill_update to change it",
            d.name,
            d.place.label()
        )));
    }
    Ok(plan)
}

/// The folder of an existing skill an update may write: the place, the name's rules, no link on
/// the way, a plain `SKILL.md`. The one check of [`plan_update`], and what a producer of an update
/// reads the skill from before it resolves (`skills_edit`, `skills_script`): `(base, prefix, folder)`.
fn existing_skill(
    root: &Path,
    place: &Place,
    name: &str,
) -> Result<(PathBuf, String, PathBuf), StoreError> {
    let (base, prefix) = base_of(root, place)?;
    if let Some(e) = skills_spec::name_problem(name) {
        return Err(StoreError::Findings(vec![e]));
    }
    let dir = base.join(AGENTS_DIR).join(name);
    // the skill's folder is a plain folder and so is every folder above it: an update never
    // writes through a link, whatever it points to
    let dir_rel = format!("{prefix}{AGENTS_DIR}/{name}");
    if !writable_dir(root, &dir_rel) {
        return Err(StoreError::Invalid(format!(
            "{name} is reached through a link: Writer does not write through one"
        )));
    }
    fs::symlink_metadata(dir.join("SKILL.md"))
        .ok()
        .filter(|m| m.is_file() && !m.file_type().is_symlink())
        .ok_or_else(|| {
            StoreError::Invalid(format!(
                "{name} does not exist in {}: use skill_create",
                place.label()
            ))
        })?;
    Ok((base, prefix, dir))
}

/// The folder of the existing skill `name` in `place` that an update may write ([`existing_skill`]).
pub fn update_dir(root: &Path, place: &Place, name: &str) -> Result<PathBuf, StoreError> {
    existing_skill(root, place, name).map(|(_, _, dir)| dir)
}

/// The file `rel` of a skill folder as an update would read it ([`read_current`]): the one read a
/// producer resolves an edit against. `rel` is `SKILL.md` or a path an update may write
/// ([`check_file_path`]), checked before anything is read.
pub fn current_file(dir: &Path, rel: &str) -> Result<Current, StoreError> {
    if rel != "SKILL.md" {
        check_file_path(rel)?;
    }
    Ok(read_current(dir, rel))
}

/// Plans a change to an existing skill of Writer's storage.
pub fn plan_update(root: &Path, u: &Update) -> Result<Plan, StoreError> {
    check_write_call(u.carried.unwrap_or_else(|| files_bytes(&u.files)))?;
    check_files(&u.files)?;
    let (base, prefix, dir) = existing_skill(root, &u.place, &u.name)?;
    let file = dir.join("SKILL.md");
    // An update is judged on its result, not on the file it starts from: the current SKILL.md is
    // read up to PLAN_READ_BYTES so that one over the limit can be shortened by this call. A
    // file over even that cannot be patched (its edits would act on a cut text): the call must
    // carry the new body.
    let buf = open_folder::read_capped(&file, PLAN_READ_BYTES)
        .map_err(|e| StoreError::Io(e.to_string()))?;
    let cut = buf.len() as u64 > PLAN_READ_BYTES;
    // the one read of what the write replaces: SKILL.md from these bytes, the other files now
    let mut disk = BTreeMap::from([("SKILL.md".to_string(), Current::of_bytes(&buf))]);
    for rel in u.files.keys() {
        disk.insert(rel.clone(), read_current(&dir, rel));
    }
    // a producer's result is of the text it read: a file changed since (by the user while the
    // script ran) is not overwritten with it
    for (rel, read) in &u.based_on {
        let now = disk
            .get(rel)
            .map_or_else(|| read_current(&dir, rel).fold(), Current::fold);
        if now != *read {
            return Err(StoreError::Invalid(format!(
                "{rel} changed while this update was being made: the result is of the older text, so nothing was written; send the call again"
            )));
        }
    }
    if cut && u.body.is_none() {
        return Err(StoreError::Invalid(too_large_update(false)));
    }
    let old = decode_current(buf, cut)?;
    let report = skills_spec::check(&u.name, &old, true);
    let Some(parsed) = report.parsed else {
        return Err(StoreError::Invalid(
            "its SKILL.md does not parse: fix it by hand first".into(),
        ));
    };
    let agent_made = parsed.created_by_agent();
    // a producer's whole text: what the parameters own stays as it is on disk, read as the
    // validator reads it for every consumer
    if let Some(new) = &u.skill_md {
        if let Some(refusal) = guarded_change(&u.name, &parsed, new) {
            return Err(StoreError::Invalid(refusal));
        }
    }
    let front_matter_by_producer = u
        .skill_md
        .as_deref()
        .is_some_and(|new| front_matter_of(new) != front_matter_of(&old));
    // only what changed is rewritten: `allowed-tools`, `license`, comments and every other key
    // stay byte for byte
    let text = skills_spec::patch_text(
        u.skill_md.as_deref().unwrap_or(&old),
        u.description.as_deref(),
        u.body.as_deref(),
        u.secrets.as_deref(),
        u.paths.as_deref(),
        u.network,
        u.timeout,
    )
    .map_err(StoreError::Invalid)?;
    let has_scripts =
        dir.join("scripts").is_dir() || u.files.keys().any(|k| k.starts_with("scripts/"));
    // the front matter alone over the limit is not something a new body can fix
    let front_matter_over =
        skills_spec::fences(&text).is_some_and(|f| f.close > skills_spec::MAX_SKILL_FILE_BYTES);
    finish(Built {
        root,
        base,
        prefix: &prefix,
        name: &u.name,
        update: true,
        text,
        files: u.files.clone(),
        has_scripts,
        was_online: parsed.online(),
        was_timeout: parsed.timeout(),
        user_written: !agent_made,
        front_matter_by_producer,
        based_on: u.based_on.clone(),
        disk,
    })
    .map_err(|e| match e {
        // the same finding with the update's wording; the other findings come back as they are
        StoreError::Findings(mut f) => {
            for x in f.iter_mut().filter(|x| x.code == "too-large") {
                x.message = too_large_update(front_matter_over);
            }
            StoreError::Findings(f)
        }
        other => other,
    })
}

/// The front-matter facts a call changes only through their own parameter, each the `metadata.`
/// key and the parameter that sets it: the one table behind [`guarded_change`]'s hint and the
/// edit's error naming where to go (`skills_edit`). The description is a parameter too, and the
/// only one no key guards.
pub const FRONT_MATTER_PARAMS: &[(&str, &str)] = &[
    (skills_spec::SECRETS_KEY, "secrets"),
    (skills_spec::FILES_KEY, "paths"),
    (crate::skills_run::NETWORK_KEY, "network"),
    (skills_spec::TIMEOUT_KEY, "run_timeout"),
];

/// The parameters that change the front matter, as a sentence part: `description, secrets, paths,
/// network or run_timeout`.
pub fn front_matter_params_text() -> String {
    let names: Vec<&str> = std::iter::once("description")
        .chain(FRONT_MATTER_PARAMS.iter().map(|(_, param)| *param))
        .collect();
    let (last, rest) = names.split_last().expect("at least one");
    format!("{} or {last}", rest.join(", "))
}

/// "use the X parameter" for a guarded `metadata.` key.
fn use_param(key: &str) -> String {
    let param = FRONT_MATTER_PARAMS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or("matching", |(_, p)| p);
    format!("use the {param} parameter")
}

/// Why a producer's whole text `new` cannot replace the skill parsed as `old` (ADR 2026-12-16,
/// 2.5): the name is the folder's, the secrets, folders, network and run time are set through
/// their own parameters, the first three the user's choices on a
/// card, and the agent mark is Writer's (it decides whether automatic mode may skip the card), so
/// no text of a script changes any of them. Both sides are the validator's own parse
/// ([`skills_spec::check`]), the one reading every consumer has, so a key spelled another way (a
/// top-level `metadata.writer-secrets`) is no decoy. `None` when it may.
fn guarded_change(folder: &str, old: &skills_spec::Parsed, new: &str) -> Option<String> {
    use crate::skills_run::NETWORK_KEY;
    use skills_spec::{CREATED_BY_KEY, FILES_KEY, SECRETS_KEY, TIMEOUT_KEY};
    let Some(new) = skills_spec::check(folder, new, true).parsed else {
        return Some("SKILL.md's front matter no longer parses: keep it valid YAML".into());
    };
    let meta = |p: &skills_spec::Parsed, key: &str| p.metadata.get(key).cloned();
    let guarded = [
        (
            old.name == new.name,
            "name",
            "the skill's name cannot change".to_string(),
        ),
        (
            old.secrets() == new.secrets(),
            SECRETS_KEY,
            use_param(SECRETS_KEY),
        ),
        (
            meta(old, FILES_KEY) == meta(&new, FILES_KEY),
            FILES_KEY,
            use_param(FILES_KEY),
        ),
        (
            meta(old, NETWORK_KEY) == meta(&new, NETWORK_KEY),
            NETWORK_KEY,
            use_param(NETWORK_KEY),
        ),
        (
            meta(old, TIMEOUT_KEY) == meta(&new, TIMEOUT_KEY),
            TIMEOUT_KEY,
            use_param(TIMEOUT_KEY),
        ),
        (
            old.created_by_agent() == new.created_by_agent(),
            CREATED_BY_KEY,
            "Writer sets it".to_string(),
        ),
    ];
    guarded
        .into_iter()
        .find(|(same, ..)| !same)
        .map(|(_, key, what)| {
            let key = if key == "name" {
                key.to_string()
            } else {
                format!("metadata.{key}")
            };
            format!("`{key}` in SKILL.md cannot be changed this way: {what}")
        })
}

/// The front matter of `text`, as the one split has it ([`skills_spec::body_start`]).
fn front_matter_of(text: &str) -> Option<&str> {
    skills_spec::body_start(text).map(|at| &text[..at])
}

fn too_large_update(front_matter: bool) -> String {
    let kb = skills_spec::MAX_SKILL_FILE_BYTES / 1024;
    if front_matter {
        format!("SKILL.md's front matter is over {kb} KB: shorten the description or metadata in this update")
    } else {
        format!(
            "SKILL.md is over {kb} KB: shorten it in this update (move detail into references/)"
        )
    }
}

/// The current `SKILL.md` as text, strictly: an update rewrites the file, so a byte that is not
/// UTF-8 must never be turned into U+FFFD and written back. When the read was cut (only a call
/// with a new body gets here) a character cut in two at the end is dropped; any other invalid
/// byte refuses.
fn decode_current(buf: Vec<u8>, cut: bool) -> Result<String, StoreError> {
    let not_utf8 = || StoreError::Invalid("its SKILL.md is not UTF-8: fix it by hand first".into());
    match String::from_utf8(buf) {
        Ok(s) => Ok(s),
        Err(e) if cut && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            String::from_utf8(bytes).map_err(|_| not_utf8())
        }
        Err(_) => Err(not_utf8()),
    }
}

/// The `.agents/skills` folder of the place `base` of the vault `root`, made when missing. Its links
/// are resolved up to the place and none is on the way below it, so what is written there goes
/// through none (`open_folder`), also when one is put there meanwhile.
fn skills_dir(root: &Path, base: &Path) -> Result<PathBuf, StoreError> {
    let dir = vault_ops::settle(root, base)?.join(AGENTS_DIR);
    Folder::make(&dir).map_err(|_| {
        StoreError::Invalid(format!(
            "{AGENTS_DIR} is not a plain folder: Writer does not write through a link"
        ))
    })?;
    Ok(dir)
}

/// Writes a plan: the files first, `SKILL.md` last (a folder without it is not a skill). A write
/// that fails halfway puts everything back: a new skill is removed again, an update restores each
/// file it touched.
pub fn apply(plan: &Plan) -> Result<Applied, StoreError> {
    if !writable_dir(&plan.root, &plan.dir_rel) {
        return Err(StoreError::Invalid(format!(
            "{} is reached through a link: Writer does not write through one",
            plan.name
        )));
    }
    let dir = skills_dir(&plan.root, &plan.base)?.join(&plan.name);
    if plan.update {
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() && !m.file_type().is_symlink() => {}
            _ => {
                return Err(StoreError::Invalid(format!(
                    "{} no longer exists as a folder",
                    plan.name
                )))
            }
        }
        // what each file is now against what the plan read: a save made since the plan (or the
        // card) is not replaced. This narrows the window to the writes below; it does not close it
        // and each file the result was made from but does not write (a script's input it left)
        let changed = plan
            .disk
            .iter()
            .find_map(|(rel, was)| (read_current(&dir, rel) != *was).then_some(rel));
        let read_changed = || {
            plan.based_on
                .iter()
                .filter(|(rel, _)| !plan.disk.contains_key(*rel))
                .find_map(|(rel, read)| (read_current(&dir, rel).fold() != *read).then_some(rel))
        };
        if let Some(rel) = changed.or_else(read_changed) {
            return Err(StoreError::Invalid(format!(
                "{rel} changed since this update was planned: nothing was written; send the call again"
            )));
        }
    } else {
        open_folder::create_dir(&dir).map_err(|e| StoreError::Io(format!("{}: {e}", plan.name)))?;
    }
    // what each file held before, so a failure puts it back (`None`: it did not exist)
    let mut before: Vec<(PathBuf, Option<Vec<u8>>)> = Vec::new();
    let mut write = |rel: &str, text: &str| -> Result<(), StoreError> {
        let path = dir.join(rel);
        if plan.update {
            let old = match open_folder::read(&path) {
                Ok(bytes) => Some(bytes),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                // what cannot be put back is not replaced
                Err(e) => return Err(StoreError::Io(format!("{rel}: {e}"))),
            };
            before.push((path.clone(), old));
        }
        vault_ops::write_bytes_creating(&path, text.as_bytes())
            .map_err(|e| StoreError::Io(format!("{rel}: {e}")))
    };
    let result = (|| {
        for (rel, text) in &plan.files {
            write(rel, text)?;
        }
        write("SKILL.md", &plan.skill_md)
    })();
    if let Err(e) = result {
        if plan.update {
            for (path, old) in before.into_iter().rev() {
                let _ = match old {
                    Some(bytes) => vault_ops::write_bytes(&path, &bytes),
                    None => vault_ops::remove_file(&path),
                };
            }
        } else {
            let _ = open_folder::remove_tree(&dir);
        }
        return Err(e);
    }
    Ok(Applied {
        dir_rel: plan.dir_rel.clone(),
        skill_md_rel: plan.skill_md_rel(),
        files: plan.files.keys().cloned().collect(),
    })
}

/// The starter script of a new skill (the form's "scripts" folder): run through `run_python`
/// (`online=true` for the network), a dry run first where it changes things.
pub fn starter_script(name: &str) -> String {
    format!(
        "\"\"\"{name}: the work of this skill. SKILL.md says when and how to run it.\n\n\
Run with --dry-run first: it prints what would happen and changes nothing.\n\"\"\"\n\
import argparse\n\n\n\
def main() -> None:\n    \
parser = argparse.ArgumentParser()\n    \
parser.add_argument(\"--dry-run\", action=\"store_true\")\n    \
args = parser.parse_args()\n    \
print(\"dry run\" if args.dry_run else \"run\")\n\n\n\
if __name__ == \"__main__\":\n    main()\n"
    )
}

/// The folders above a skill's own entry must be real: when `.agents/skills` or `.claude/skills`
/// (or a folder above them) is a link, a rename or a trash there would land on what the link points
/// to, a folder Writer did not list. The entry itself may be a link (it is handled as one).
fn refuse_linked_parent(root: &Path, parent_rel: &str) -> Result<(), StoreError> {
    match crate::fs_entry::symlink_in_path(root, Path::new(parent_rel)) {
        Some(link) => Err(StoreError::Invalid(format!(
            "{} is a link: change the skill in the folder it points to",
            link.display()
        ))),
        None => Ok(()),
    }
}

/// Moves a skill of `.claude/skills` to `.agents/skills` of the same place (the row's "Move to
/// .agents"): a rename of the folder inside the vault, refused when the target exists or the
/// folder is a link. `dir_rel` is the skill's folder as the listing gave it.
pub fn move_to_agents(root: &Path, dir_rel: &str) -> Result<String, StoreError> {
    let claude = crate::agent::skills::CLAUDE_DIR;
    let (prefix, name) = dir_rel
        .rsplit_once(&format!("{claude}/"))
        .filter(|(_, n)| !n.is_empty() && !n.contains('/'))
        .ok_or_else(|| StoreError::Invalid("only a skill of .claude/skills moves".into()))?;
    refuse_linked_parent(root, dir_rel.rsplit_once('/').map_or("", |(p, _)| p))?;
    let from = vault_ops::confine(root, dir_rel)?;
    let meta = fs::symlink_metadata(&from.abs).map_err(|e| StoreError::Io(e.to_string()))?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(StoreError::Invalid(
            "this skill is a link: move the folder it points to by hand".into(),
        ));
    }
    let base = if prefix.is_empty() {
        root.to_path_buf()
    } else {
        vault_ops::confine(root, prefix.trim_end_matches('/'))?.abs
    };
    let to = skills_dir(root, &base)?.join(name);
    if fs::symlink_metadata(&to).is_ok() {
        return Err(StoreError::Invalid(format!(
            "{name} already exists in .agents/skills"
        )));
    }
    open_folder::rename(&from.abs, &to).map_err(|e| StoreError::Io(e.to_string()))?;
    // a rename Writer does itself is not seen as a move: its switch follows the folder here
    let moved_to = format!("{prefix}{AGENTS_DIR}/{name}");
    crate::skills_state::on_move(root, dir_rel, &moved_to).map_err(StoreError::Io)?;
    Ok(moved_to)
}

/// What a delete moved to the trash, and the dangling `.claude` link it cleaned up.
#[derive(Debug, PartialEq, Eq)]
pub struct Deleted {
    pub trashed: PathBuf,
    pub claude_link_removed: bool,
}

/// Deletes a skill's folder as the listing gave it (the user's Delete, in Settings and in the
/// card). `trash` is what moves a path to the trash (the app passes `open_folder::trash`, a host `open_folder::trash_in(&root, ...)`).
///
/// - A plain folder, or a skill that is itself a link: the folder's own entry is trashed, so a
///   link costs the link only and what it points to stays.
/// - A folder above the skill is a link (`.agents/skills` links to another folder): the skill's
///   canonical folder is trashed, and only when it is a skill folder inside the vault, outside
///   `.obsidian` and `.git` (`vault_ops::confine` on the resolved path). The page asks first and
///   names both paths.
///
/// Afterwards the `.claude/skills` entry of the same name is removed when it is a link that now
/// dangles on exactly the folder just trashed, and its own folder is plain.
pub fn delete(
    root: &Path,
    dir_rel: &str,
    trash: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<Deleted, StoreError> {
    let (parent_rel, name) = dir_rel
        .rsplit_once('/')
        .filter(|(_, n)| !n.is_empty() && *n != "." && *n != "..")
        .ok_or_else(|| StoreError::Invalid("not a skill folder".into()))?;
    let parent = vault_ops::confine(root, parent_rel)?;
    let entry = parent.abs.join(name);
    fs::symlink_metadata(&entry)
        .map_err(|_| StoreError::Invalid(format!("{name} no longer exists")))?;
    // `parent.abs` is the canonical folder: when the listed parent is a link this is the real one
    let linked_parent = fs_entry::symlink_in_path(root, Path::new(parent_rel)).is_some();
    if linked_parent {
        let real = vault_ops::confine(root, dir_rel)?;
        let meta = fs::symlink_metadata(&real.abs).map_err(|e| StoreError::Io(e.to_string()))?;
        // the canonical folder is a skill folder of one of the two places, not any folder a link
        // happens to lead to (`.writer/`, a notes folder)
        let in_skills_folder = [AGENTS_DIR, CLAUDE_DIR].iter().any(|f| {
            real.rel
                .rsplit_once(&format!("{f}/"))
                .is_some_and(|(pre, n)| {
                    (pre.is_empty() || pre.ends_with('/')) && !n.is_empty() && !n.contains('/')
                })
        });
        if !in_skills_folder
            || !meta.is_dir()
            || meta.file_type().is_symlink()
            || !real.abs.join("SKILL.md").is_file()
        {
            return Err(StoreError::Invalid(format!(
                "{name} is not a skill folder inside the vault"
            )));
        }
    }
    trash(&entry).map_err(StoreError::Io)?;
    let claude_link_removed = remove_dangling_claude_link(root, dir_rel, &entry);
    Ok(Deleted {
        trashed: entry,
        claude_link_removed,
    })
}

/// `a/b/../c` as `a/c`, no disk access (the target of a link that dangles cannot be resolved).
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Removes `.claude/skills/<name>` beside the deleted `.agents/skills/<name>` when it is a link, it
/// now dangles, its target is the path just trashed, and nothing above it is a link.
fn remove_dangling_claude_link(root: &Path, deleted_rel: &str, trashed: &Path) -> bool {
    let Some(claude_rel) = crate::agent::skills::claude_twin_dir(deleted_rel) else {
        return false;
    };
    let Some((parent_rel, name)) = claude_rel.rsplit_once('/') else {
        return false;
    };
    if refuse_linked_parent(root, parent_rel).is_err() {
        return false;
    }
    let Ok(parent) = vault_ops::confine(root, parent_rel) else {
        return false;
    };
    let link = parent.abs.join(name);
    let Ok(meta) = fs::symlink_metadata(&link) else {
        return false;
    };
    if !meta.file_type().is_symlink() || fs::metadata(&link).is_ok() {
        return false;
    }
    let Ok(target) = fs::read_link(&link) else {
        return false;
    };
    let resolved = normalize(&parent.abs.join(target));
    resolved == trashed && open_folder::remove(&link).is_ok()
}

/// The row's "Remove the .claude copy": trashes the `.claude/skills` entry of the skill whose
/// `.agents/skills` folder is `agents_dir`, only while the two are separate folders. When they
/// are one folder (a link either way, the whole `skills` folder included) it is refused, so the
/// pair's target is never trashed. The relation is judged again here, on disk, never taken from the
/// page. Answers whether the copies differed (what the confirmation said).
pub fn remove_claude_copy(
    root: &Path,
    agents_dir: &str,
    trash: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<TwinRelation, StoreError> {
    let claude_dir = crate::agent::skills::claude_twin_dir(agents_dir)
        .ok_or_else(|| StoreError::Invalid("only a skill of .agents/skills has a copy".into()))?;
    let name = agents_dir.rsplit('/').next().unwrap_or(agents_dir);
    let a = vault_ops::confine(root, agents_dir)?;
    let c = vault_ops::confine(root, &claude_dir)?;
    if fs::symlink_metadata(&c.abs).is_err() {
        return Err(StoreError::Invalid(format!(
            "{name} has no copy in .claude"
        )));
    }
    let (Ok(a_real), Ok(c_real)) = (a.abs.canonicalize(), c.abs.canonicalize()) else {
        return Err(StoreError::Invalid("a skill folder cannot be read".into()));
    };
    let mut budget = crate::agent::skills::TWIN_BUDGET;
    let relation = crate::agent::skills::relation(&a_real, &c_real, &mut budget);
    if relation == TwinRelation::Linked {
        return Err(StoreError::Invalid(format!(
            "{name} is one folder linked in .claude: nothing to remove"
        )));
    }
    delete(root, &claude_dir, trash)?;
    Ok(relation)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills_spec::check;

    fn vault() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        (t, root)
    }

    fn draft(name: &str) -> Draft {
        Draft {
            place: Place::Vault,
            name: name.into(),
            description: "Does a thing. Use when asked.".into(),
            body: "## Steps\n1. Run it.".into(),
            files: BTreeMap::from([("scripts/run.py".to_string(), "print(1)\n".to_string())]),
            secrets: vec!["JIRA_TOKEN".into()],
            paths: vec![],
            online: false,
            timeout: None,
            agent_made: true,
        }
    }

    /// What an update replaces is read once, through no link, and is part of the digest.
    #[cfg(unix)]
    /// What a script's copy was given, as `Current::as_planned` folds it, is what a plan reads of
    /// the same file on disk, past the plan's read cap included: the `based_on` check compares
    /// like with like, so a large file left as it was never refuses the result.
    #[test]
    fn a_staged_file_is_folded_as_the_plan_reads_it() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().canonicalize().unwrap();
        let sizes = [
            0,
            10,
            PLAN_READ_BYTES as usize,
            PLAN_READ_BYTES as usize + 1,
            2 * PLAN_READ_BYTES as usize + 7,
        ];
        for (i, n) in sizes.into_iter().enumerate() {
            let rel = format!("assets/f{i}");
            fs::create_dir_all(dir.join("assets")).unwrap();
            let bytes: Vec<u8> = (0..n).map(|b| b"ab\n"[b % 3]).collect();
            fs::write(dir.join(&rel), &bytes).unwrap();
            assert_eq!(
                Current::as_planned(&bytes).fold(),
                read_current(&dir, &rel).fold(),
                "{n} bytes"
            );
        }
        let binary = vec![0xffu8; PLAN_READ_BYTES as usize + 3];
        fs::write(dir.join("assets/bin"), &binary).unwrap();
        assert_eq!(
            Current::as_planned(&binary).fold(),
            read_current(&dir, "assets/bin").fold()
        );
    }

    #[test]
    fn an_update_reads_what_it_replaces_through_no_link_and_the_digest_holds_it() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        apply(&plan_create(&root, &draft("tool")).unwrap()).unwrap();
        let dir = root.join(".agents/skills/tool");
        let outside = root.join("outside");
        fs::create_dir_all(outside.join("inner")).unwrap();
        fs::write(outside.join("inner/x.py"), "secret\n").unwrap();
        fs::write(outside.join("real.py"), "real\n").unwrap();
        // a link in a middle folder, a link at the file, over the cap, not UTF-8
        symlink(&outside, dir.join("references")).unwrap();
        symlink(outside.join("real.py"), dir.join("scripts/linked.py")).unwrap();
        fs::write(
            dir.join("scripts/big.py"),
            vec![b'a'; PLAN_READ_BYTES as usize + 1],
        )
        .unwrap();
        fs::write(dir.join("scripts/blob.py"), [0xff, 0xfe, 0x80]).unwrap();
        let update = |files: &[&str]| Update {
            place: Place::Vault,
            name: "tool".into(),
            description: None,
            body: Some("new".into()),
            files: files
                .iter()
                .map(|f| (f.to_string(), "x\n".to_string()))
                .collect(),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        let names = [
            "references/inner/x.py",
            "scripts/linked.py",
            "scripts/big.py",
            "scripts/blob.py",
            "scripts/run.py",
            "scripts/new.py",
        ];
        let plan = plan_update(&root, &update(&names)).unwrap();
        let why = |rel: &str| match &plan.disk[rel] {
            Current::Opaque { why, .. } => Some(*why),
            _ => None,
        };
        assert_eq!(why("references/inner/x.py"), Some(Why::Link));
        assert_eq!(why("scripts/linked.py"), Some(Why::Link));
        assert_eq!(why("scripts/big.py"), Some(Why::TooLarge));
        assert_eq!(why("scripts/blob.py"), Some(Why::NotText));
        assert_eq!(
            plan.disk["scripts/run.py"],
            Current::Text("print(1)\n".into())
        );
        assert_eq!(plan.disk["scripts/new.py"], Current::Absent);
        assert!(matches!(plan.disk["SKILL.md"], Current::Text(_)));
        // nothing behind a link is in the plan, and a change on disk is another digest
        let digest = plan.digest();
        assert_eq!(
            plan_update(&root, &update(&names)).unwrap().digest(),
            digest
        );
        fs::write(dir.join("scripts/blob.py"), [0xff, 0xfe, 0x81]).unwrap();
        assert_ne!(
            plan_update(&root, &update(&names)).unwrap().digest(),
            digest
        );
        fs::write(dir.join("scripts/new.py"), "appeared\n").unwrap();
        assert_ne!(
            plan_update(&root, &update(&names)).unwrap().digest(),
            digest
        );
    }

    #[test]
    fn create_writes_the_folder_and_the_validator_reads_it_back() {
        let (_t, root) = vault();
        let plan = plan_create(&root, &draft("jira-sprint")).unwrap();
        assert!(plan.hints.is_empty());
        let done = apply(&plan).unwrap();
        assert_eq!(done.skill_md_rel, ".agents/skills/jira-sprint/SKILL.md");
        let text = fs::read_to_string(root.join(&done.skill_md_rel)).unwrap();
        let r = check("jira-sprint", &text, true);
        assert!(r.findings.is_empty(), "{:?}", r.findings);
        let p = r.parsed.unwrap();
        assert_eq!(p.secrets(), ["JIRA_TOKEN"]);
        assert!(p.created_by_agent());
        assert_eq!(
            fs::read_to_string(root.join(".agents/skills/jira-sprint/scripts/run.py")).unwrap(),
            "print(1)\n"
        );
        // nothing outside .agents was written, and no link
        let top: Vec<_> = fs::read_dir(&root)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(top, [".agents"]);
        // creating it again is refused, and says to update
        let again = plan_create(&root, &draft("jira-sprint")).unwrap_err();
        assert!(again.to_string().contains("skill_update"));
    }

    #[test]
    fn a_finding_writes_nothing() {
        let (_t, root) = vault();
        for bad in ["Jira_Sprint", "-x", "a--b", ""] {
            let e = plan_create(&root, &draft(bad)).unwrap_err();
            assert!(matches!(e, StoreError::Findings(_)), "{bad}: {e}");
        }
        let mut d = draft("ok");
        d.description = String::new();
        assert!(matches!(
            plan_create(&root, &d),
            Err(StoreError::Findings(_))
        ));
        let mut d = draft("ok");
        d.secrets = vec!["not-a-name".into()];
        assert!(matches!(
            plan_create(&root, &d),
            Err(StoreError::Findings(_))
        ));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    #[test]
    fn files_stay_under_the_three_folders() {
        let (_t, root) = vault();
        for bad in [
            "SKILL.md",
            "../x",
            "scripts/../../x",
            "/etc/x",
            "scripts//x",
            "scripts/.hidden",
            "other/x.py",
            "scripts\\x",
        ] {
            let mut d = draft("ok");
            d.files = BTreeMap::from([(bad.to_string(), "x".to_string())]);
            assert!(
                matches!(plan_create(&root, &d), Err(StoreError::Invalid(_))),
                "{bad}"
            );
        }
        let mut d = draft("ok");
        d.files = BTreeMap::from([("scripts/big.py".to_string(), "x".repeat(MAX_FILE_BYTES + 1))]);
        assert!(plan_create(&root, &d).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }

    /// ADR 2026-12-12-...-write-limit: one call carries at most MAX_WRITE_CALL_BYTES of text
    /// (body + description + files), on create and update alike, refused before any write.
    #[test]
    fn one_call_carries_at_most_the_write_limit() {
        let (_t, root) = vault();
        // exactly one maximum-size file fits any call (create included): the body and
        // description are not counted, the 64 KiB SKILL.md cap bounds them separately
        let mut d = draft("ok");
        let room = MAX_WRITE_CALL_BYTES;
        d.files = BTreeMap::from([("scripts/big.py".to_string(), "x".repeat(room + 1))]);
        let e = plan_create(&root, &d).unwrap_err();
        let text = e.to_string();
        assert!(text.contains("one-call limit"), "{text}");
        assert!(
            text.contains(&format!("{} KiB", MAX_WRITE_CALL_BYTES / 1024)),
            "{text}"
        );
        assert!(text.contains("split into several files"), "{text}");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
        // at the limit it plans; and an update without body/description counts files only
        d.files = BTreeMap::from([("scripts/big.py".to_string(), "x".repeat(room))]);
        apply(&plan_create(&root, &d).unwrap()).unwrap();
        let mut u = update_of(None, &[]);
        u.name = "ok".into();
        u.files = BTreeMap::from([(
            "scripts/big.py".to_string(),
            "y".repeat(MAX_WRITE_CALL_BYTES + 1),
        )]);
        assert!(plan_update(&root, &u)
            .unwrap_err()
            .to_string()
            .contains("one-call limit"));
    }

    #[test]
    fn a_project_skill_lives_in_the_projects_folder() {
        let (_t, root) = vault();
        fs::create_dir_all(root.join("Projects/Sprints")).unwrap();
        crate::agent::project::make(&root, "Projects/Sprints", false, 1).unwrap();
        let mut d = draft("sprint-notes");
        d.place = Place::Project("Projects/Sprints".into());
        let done = apply(&plan_create(&root, &d).unwrap()).unwrap();
        assert_eq!(
            done.skill_md_rel,
            "Projects/Sprints/.agents/skills/sprint-notes/SKILL.md"
        );
        assert!(root.join(&done.skill_md_rel).is_file());
        d.place = Place::Project("Nope".into());
        assert!(plan_create(&root, &d).is_err());
        d.place = Place::Project("../out".into());
        assert!(plan_create(&root, &d).is_err());
        d.place = Place::Project(".obsidian".into());
        assert!(plan_create(&root, &d).is_err());
    }

    #[test]
    fn a_place_must_be_a_project_not_any_folder() {
        let (_t, root) = vault();
        for folder in [".claude", ".writer", "Notes"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        fs::create_dir_all(root.join("Real")).unwrap();
        crate::agent::project::make(&root, "Real", false, 1).unwrap();
        let mut d = draft("x");
        for bad in [".claude", ".writer", "Notes", "Real/nope"] {
            d.place = Place::Project(bad.into());
            let e = plan_create(&root, &d).unwrap_err();
            assert!(e.to_string().contains("not a project"), "{bad}: {e}");
        }
        d.place = Place::Project("Real".into());
        assert!(plan_create(&root, &d).is_ok());
        assert!(!root.join(".claude/.agents").exists() && !root.join("Notes/.agents").exists());
    }

    #[cfg(unix)]
    #[test]
    fn an_update_never_writes_through_a_linked_skill_folder() {
        let (_t, root) = vault();
        let out = tempfile::tempdir().unwrap();
        fs::write(
            out.path().join("SKILL.md"),
            "---\nname: linked\ndescription: outside\n---\n\nkeep\n",
        )
        .unwrap();
        fs::create_dir_all(root.join(".agents/skills")).unwrap();
        std::os::unix::fs::symlink(out.path(), root.join(".agents/skills/linked")).unwrap();
        let u = Update {
            place: Place::Vault,
            name: "linked".into(),
            description: Some("changed".into()),
            body: None,
            files: BTreeMap::from([("scripts/x.py".to_string(), "x".to_string())]),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        assert!(plan_update(&root, &u)
            .unwrap_err()
            .to_string()
            .contains("link"));
        // a plan made before the folder was swapped for a link is refused when applied
        apply(&plan_create(&root, &draft("later")).unwrap()).unwrap();
        let mut ok = u.clone();
        ok.name = "later".into();
        let plan = plan_update(&root, &ok).unwrap();
        fs::remove_dir_all(root.join(".agents/skills/later")).unwrap();
        std::os::unix::fs::symlink(out.path(), root.join(".agents/skills/later")).unwrap();
        assert!(apply(&plan).is_err());
        let mut left: Vec<_> = fs::read_dir(out.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["SKILL.md"]);
        assert!(fs::read_to_string(out.path().join("SKILL.md"))
            .unwrap()
            .contains("outside"));
    }

    /// The plan reads the skill's folders once, with the validation (the card's trust never parses
    /// the text a second time), and an update keeps the declaration as it was.
    #[test]
    fn a_plan_carries_the_folders_its_skill_md_declares() {
        let (_t, root) = vault();
        assert!(plan_create(&root, &draft("none"))
            .unwrap()
            .folders
            .is_empty());
        let dir = root.join(".agents/skills/aws");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: aws\ndescription: Lists buckets. Use when asked.\nmetadata:\n  writer-files: \"~/.aws\\n~/.aws/sso/cache rw\"\n---\n\nold\n",
        )
        .unwrap();
        let plan = plan_update(
            &root,
            &Update {
                place: Place::Vault,
                name: "aws".into(),
                description: Some("Lists buckets and objects. Use when asked.".into()),
                body: None,
                files: BTreeMap::new(),
                secrets: None,
                paths: None,
                network: None,
                timeout: None,
                skill_md: None,
                carried: None,
                based_on: Default::default(),
            },
        )
        .unwrap();
        assert_eq!(plan.folders, ["~/.aws", "~/.aws/sso/cache rw"]);
        assert!(plan.skill_md.contains("writer-files"));
    }

    #[test]
    fn an_update_keeps_every_other_front_matter_byte() {
        let (_t, root) = vault();
        let dir = root.join(".agents/skills/rich");
        fs::create_dir_all(&dir).unwrap();
        let head = "---\nname: rich\n# a comment\ndescription: old\nlicense: MIT\nallowed-tools: Bash(git status:*) Read\ndisable-model-invocation: true\nmetadata:\n  author: me\n---\n";
        fs::write(dir.join("SKILL.md"), format!("{head}\nold body\n")).unwrap();
        let u = Update {
            place: Place::Vault,
            name: "rich".into(),
            description: Some("new words".into()),
            body: Some("new body".into()),
            files: BTreeMap::new(),
            secrets: Some(vec!["API_KEY".into()]),
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        let plan = plan_update(&root, &u).unwrap();
        // the card shows this text: it is what will be on disk
        assert!(plan.skill_md.contains("license: MIT\nallowed-tools: Bash(git status:*) Read\ndisable-model-invocation: true\n"));
        assert!(plan.skill_md.contains("# a comment\n"));
        apply(&plan).unwrap();
        let text = fs::read_to_string(dir.join("SKILL.md")).unwrap();
        assert_eq!(text, plan.skill_md);
        assert!(text.contains("description: new words\n"));
        assert!(text.contains("  author: me\n"));
        assert!(text.ends_with("---\n\nnew body\n"));
        let p = check("rich", &text, false).parsed.unwrap();
        assert_eq!(p.secrets(), ["API_KEY"]);
        // an update that changes nothing but a file leaves SKILL.md byte for byte
        let before = fs::read_to_string(dir.join("SKILL.md")).unwrap();
        let only_file = Update {
            place: Place::Vault,
            name: "rich".into(),
            description: None,
            body: None,
            files: BTreeMap::from([("references/n.md".to_string(), "n".to_string())]),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        apply(&plan_update(&root, &only_file).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), before);
        // removing every secret removes only that key
        let none = Update {
            secrets: Some(vec![]),
            paths: None,
            network: None,
            timeout: None,
            files: BTreeMap::new(),
            ..only_file
        };
        let plan = plan_update(&root, &none).unwrap();
        assert!(!plan.skill_md.contains("writer-secrets") && plan.skill_md.contains("author: me"));
    }

    #[test]
    fn a_failed_update_puts_the_files_back() {
        let (_t, root) = vault();
        apply(&plan_create(&root, &draft("a-skill")).unwrap()).unwrap();
        let dir = root.join(".agents/skills/a-skill");
        let skill = fs::read_to_string(dir.join("SKILL.md")).unwrap();
        let u = Update {
            place: Place::Vault,
            name: "a-skill".into(),
            description: Some("changed".into()),
            body: None,
            files: BTreeMap::from([
                ("scripts/run.py".to_string(), "print(2)\n".to_string()),
                // a file where a folder must go: the second write fails
                ("scripts/run.py/inner.py".to_string(), "x".to_string()),
            ]),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        let plan = plan_update(&root, &u).unwrap();
        assert!(apply(&plan).is_err());
        assert_eq!(fs::read_to_string(dir.join("SKILL.md")).unwrap(), skill);
        assert_eq!(
            fs::read_to_string(dir.join("scripts/run.py")).unwrap(),
            "print(1)\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn deleting_a_linked_skill_trashes_the_link_and_not_its_target() {
        let (_t, root) = vault();
        let out = tempfile::tempdir().unwrap();
        fs::write(out.path().join("SKILL.md"), "x").unwrap();
        fs::create_dir_all(root.join(".agents/skills")).unwrap();
        let link = root.join(".agents/skills/linked");
        std::os::unix::fs::symlink(out.path(), &link).unwrap();
        let mut got = None;
        delete(&root, ".agents/skills/linked", |p| {
            got = Some(p.to_path_buf());
            Ok(())
        })
        .unwrap();
        // the path trashed is the link itself, never the folder it resolves to
        assert_eq!(got.unwrap(), link);
        assert!(out.path().join("SKILL.md").is_file());
        // a folder that is gone, and a path that is not a skill folder, are refused
        assert!(delete(&root, ".agents/skills/none", |_| Ok(())).is_err());
        assert!(delete(&root, "linked", |_| Ok(())).is_err());
        assert!(delete(&root, "../x/.agents/skills/a", |_| Ok(())).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_move_refuses_to_go_through_a_linked_skills_folder() {
        let (_t, root) = vault();
        let d = root.join(".agents/skills/mine");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), "---\nname: mine\ndescription: x\n---\n").unwrap();
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
        let err = move_to_agents(&root, ".claude/skills/mine").unwrap_err();
        assert!(err.to_string().contains("link"), "{err}");
        assert!(d.join("SKILL.md").is_file());
        // a link above the folder, in the middle of a path
        fs::create_dir_all(root.join("P")).unwrap();
        std::os::unix::fs::symlink("../.agents", root.join("P/.claude")).unwrap();
        assert!(move_to_agents(&root, "P/.claude/skills/mine").is_err());
        assert!(d.join("SKILL.md").is_file());
    }

    /// Security review R9: the skill's folder became a link while its files were written: no file is
    /// made or changed behind it, and undoing the write removes nothing there.
    #[cfg(unix)]
    #[test]
    fn a_skill_folder_swapped_for_a_link_costs_nothing_behind_it() {
        let (_t, root) = vault();
        let out = tempfile::tempdir().unwrap();
        let theirs = out.path().canonicalize().unwrap();
        fs::write(theirs.join("SKILL.md"), "theirs").unwrap();
        let swap = |name: &str| {
            let (at, to) = (root.join(".agents/skills").join(name), theirs.clone());
            crate::commands::fs::before_rename_hook(Some(Box::new(move |_| {
                if !at.is_symlink() {
                    fs::rename(&at, at.with_extension("moved")).unwrap();
                    std::os::unix::fs::symlink(&to, &at).unwrap();
                }
            })));
        };
        let created = plan_create(&root, &draft("made")).unwrap();
        apply(&plan_create(&root, &draft("changed")).unwrap()).unwrap();
        let updated = plan_update(
            &root,
            &Update {
                place: Place::Vault,
                name: "changed".into(),
                description: None,
                body: Some("New steps.".into()),
                files: BTreeMap::from([("scripts/run.py".to_string(), "print(2)\n".to_string())]),
                secrets: None,
                paths: None,
                network: None,
                timeout: None,
                skill_md: None,
                carried: None,
                based_on: Default::default(),
            },
        )
        .unwrap();
        for (name, plan) in [("made", created), ("changed", updated)] {
            swap(name);
            let done = apply(&plan);
            crate::commands::fs::before_rename_hook(None);
            assert!(done.is_err(), "{name}");
            assert_eq!(fs::read_dir(&theirs).unwrap().count(), 1, "{name}");
            let kept = fs::read_to_string(theirs.join("SKILL.md")).unwrap();
            assert_eq!(kept, "theirs", "{name}");
        }
    }

    #[test]
    fn a_moved_skill_stays_as_switched() {
        let (_t, root) = vault();
        let d = root.join(".claude/skills/mine");
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), "---\nname: mine\ndescription: x\n---\n").unwrap();
        crate::skills_state::set_vault(&root, ".claude/skills/mine", false).unwrap();
        let to = move_to_agents(&root, ".claude/skills/mine").unwrap();
        assert_eq!(to, ".agents/skills/mine");
        let off = crate::skills_state::read_vault(&root);
        assert!(off.contains(".agents/skills/mine") && !off.contains(".claude/skills/mine"));
    }

    #[test]
    fn the_digest_follows_the_files_and_nothing_else() {
        let (_t, root) = vault();
        let a = plan_create(&root, &draft("one")).unwrap().digest();
        assert_eq!(a, plan_create(&root, &draft("one")).unwrap().digest());
        let mut d = draft("one");
        d.files.insert("scripts/run.py".into(), "print(2)\n".into());
        assert_ne!(a, plan_create(&root, &d).unwrap().digest());
        let mut d = draft("one");
        d.secrets.push("OTHER_KEY".into());
        assert_ne!(a, plan_create(&root, &d).unwrap().digest());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_agents_folder_is_not_written_through() {
        let (_t, root) = vault();
        let out = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(out.path(), root.join(".agents")).unwrap();
        let plan = plan_create(&root, &draft("x")).unwrap();
        assert!(matches!(apply(&plan), Err(StoreError::Invalid(_))));
        assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
    }

    #[test]
    fn update_changes_what_is_given_and_keeps_the_rest_and_the_agent_mark() {
        let (_t, root) = vault();
        apply(&plan_create(&root, &draft("a-skill")).unwrap()).unwrap();
        let u = Update {
            place: Place::Vault,
            name: "a-skill".into(),
            description: None,
            body: Some("New steps.".into()),
            files: BTreeMap::from([("references/notes.md".to_string(), "n\n".to_string())]),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        let plan = plan_update(&root, &u).unwrap();
        assert!(!plan.user_written);
        apply(&plan).unwrap();
        let text = fs::read_to_string(root.join(".agents/skills/a-skill/SKILL.md")).unwrap();
        let p = check("a-skill", &text, true).parsed.unwrap();
        assert_eq!(p.body.trim(), "New steps.");
        assert_eq!(
            p.description.as_deref(),
            Some("Does a thing. Use when asked.")
        );
        assert_eq!(p.secrets(), ["JIRA_TOKEN"]);
        assert!(p.created_by_agent());
        assert!(root.join(".agents/skills/a-skill/scripts/run.py").is_file());
        assert!(root
            .join(".agents/skills/a-skill/references/notes.md")
            .is_file());
        // a skill that does not exist is not created by an update
        let mut missing = u.clone();
        missing.name = "nope".into();
        assert!(plan_update(&root, &missing)
            .unwrap_err()
            .to_string()
            .contains("skill_create"));
    }

    /// A skill whose SKILL.md is `len` bytes, written by hand into a vault.
    fn skill_of_size(root: &Path, len: usize) {
        let dir = root.join(".agents/skills/fat");
        fs::create_dir_all(&dir).unwrap();
        let head = "---\nname: fat\ndescription: Does a thing. Use when asked.\n---\n";
        fs::write(
            dir.join("SKILL.md"),
            format!("{head}{}", "x".repeat(len - head.len())),
        )
        .unwrap();
    }

    fn update_of(body: Option<String>, files: &[(&str, String)]) -> Update {
        Update {
            place: Place::Vault,
            name: "fat".into(),
            description: None,
            body,
            files: files
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        }
    }

    fn message_of(e: StoreError) -> String {
        assert!(matches!(e, StoreError::Findings(_)), "{e:?}");
        e.to_string()
    }

    #[test]
    fn an_update_is_judged_on_its_result_not_on_the_size_it_starts_from() {
        let (_t, root) = vault();
        skill_of_size(&root, 66 * 1024);
        // replacing the oversized SKILL.md with a short body: accepted
        let plan = plan_update(&root, &update_of(Some("Short.".into()), &[])).unwrap();
        assert!(plan.skill_md.len() < 1000);
        // adding a reference, changing the description or the secrets leaves it oversized: refused
        let fix = "shorten it in this update";
        let add = update_of(None, &[("references/a.md", "y".repeat(10 * 1024))]);
        assert!(message_of(plan_update(&root, &add).unwrap_err()).contains(fix));
        let mut desc = update_of(None, &[]);
        desc.description = Some("Changed. Use when asked.".into());
        assert!(message_of(plan_update(&root, &desc).unwrap_err()).contains(fix));
        let mut sec = update_of(None, &[]);
        sec.secrets = Some(vec!["JIRA_TOKEN".into()]);
        assert!(message_of(plan_update(&root, &sec).unwrap_err()).contains(fix));
        // a result over the limit is refused, with the same wording
        let huge = update_of(Some("z".repeat(skills_spec::MAX_SKILL_FILE_BYTES)), &[]);
        assert!(message_of(plan_update(&root, &huge).unwrap_err()).contains(fix));
        // a small skill pushed over 64 KiB gets it too
        let (_t2, root2) = vault();
        skill_of_size(&root2, 1000);
        let push = update_of(Some("z".repeat(70 * 1024)), &[]);
        assert!(message_of(plan_update(&root2, &push).unwrap_err()).contains(fix));
        // and a small skill still takes a plain update
        assert!(plan_update(&root2, &add).is_ok());
    }

    #[test]
    fn the_other_findings_still_come_back_with_the_reworded_one() {
        let (_t, root) = vault();
        skill_of_size(&root, 1000);
        let mut u = update_of(Some("z".repeat(70 * 1024)), &[]);
        u.secrets = Some(vec!["not a secret".into()]);
        let Err(StoreError::Findings(f)) = plan_update(&root, &u) else {
            panic!("findings expected")
        };
        assert!(f
            .iter()
            .any(|x| x.code == "too-large" && x.message.contains("shorten it in this update")));
        assert!(f.iter().any(|x| x.code == "secret-name"));
    }

    #[test]
    fn a_front_matter_over_the_limit_says_so() {
        let (_t, root) = vault();
        skill_of_size(&root, 1000);
        let mut u = update_of(Some("Short.".into()), &[]);
        u.description = Some("d".repeat(70 * 1024));
        let e = plan_update(&root, &u).unwrap_err().to_string();
        assert!(e.contains("front matter is over"), "{e}");
    }

    #[test]
    fn an_update_never_rewrites_a_skill_md_that_is_not_utf8() {
        let (_t, root) = vault();
        let dir = root.join(".agents/skills/fat");
        fs::create_dir_all(&dir).unwrap();
        let mut bytes =
            b"---\nname: fat\ndescription: Does a thing. Use when asked.\n---\n\ncaf".to_vec();
        bytes.push(0xE9);
        bytes.extend_from_slice(b"\n");
        fs::write(dir.join("SKILL.md"), &bytes).unwrap();
        let mut u = update_of(None, &[]);
        u.description = Some("New. Use when asked.".into());
        let e = plan_update(&root, &u).unwrap_err().to_string();
        assert!(e.contains("not UTF-8"), "{e}");
        assert_eq!(fs::read(dir.join("SKILL.md")).unwrap(), bytes);
    }

    #[test]
    fn a_current_skill_md_over_the_read_cap_can_only_be_replaced() {
        let (_t, root) = vault();
        skill_of_size(&root, PLAN_READ_BYTES as usize + 5000);
        let patch = update_of(None, &[("references/a.md", "y".into())]);
        assert!(plan_update(&root, &patch)
            .unwrap_err()
            .to_string()
            .contains("shorten it in this update"));
        let replace = update_of(Some("Short.".into()), &[]);
        let plan = plan_update(&root, &replace).unwrap();
        assert!(plan.skill_md.len() < 1000);
        // a multi-byte character cut in two by the read cap is dropped, not refused
        let (_t2, root2) = vault();
        let dir = root2.join(".agents/skills/fat");
        fs::create_dir_all(&dir).unwrap();
        let head = "---\nname: fat\ndescription: Does a thing. Use when asked.\n---\n";
        let pad = PLAN_READ_BYTES as usize - head.len() - 1;
        fs::write(
            dir.join("SKILL.md"),
            format!("{head}{}\u{e9}{}", "x".repeat(pad), "x".repeat(100)),
        )
        .unwrap();
        assert!(plan_update(&root2, &replace).is_ok());
    }

    #[test]
    fn an_update_to_a_skill_the_user_wrote_is_marked_so() {
        let (_t, root) = vault();
        let dir = root.join(".agents/skills/mine");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("SKILL.md"),
            "---\nname: mine\ndescription: by hand\nmetadata:\n  author: me\n---\n\nbody\n",
        )
        .unwrap();
        let u = Update {
            place: Place::Vault,
            name: "mine".into(),
            description: Some("changed".into()),
            body: None,
            files: BTreeMap::new(),
            secrets: Some(vec!["X_KEY".into()]),
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        let plan = plan_update(&root, &u).unwrap();
        assert!(plan.user_written);
        apply(&plan).unwrap();
        let p = check(
            "mine",
            &fs::read_to_string(dir.join("SKILL.md")).unwrap(),
            true,
        )
        .parsed
        .unwrap();
        assert_eq!(p.description.as_deref(), Some("changed"));
        assert_eq!(p.metadata.get("author").map(String::as_str), Some("me"));
        assert!(!p.created_by_agent());
        assert_eq!(p.secrets(), ["X_KEY"]);
    }

    #[test]
    fn the_starter_script_is_valid_python_shaped_and_named() {
        let s = starter_script("x");
        assert!(s.contains("--dry-run") && s.contains("def main"));
    }

    #[test]
    fn a_claude_skill_moves_to_agents_of_the_same_place() {
        let (_t, root) = vault();
        let d = root.join("P/.claude/skills/book-notes");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            "---\nname: book-notes\ndescription: x\n---\n",
        )
        .unwrap();
        assert!(move_to_agents(&root, "P/.agents/skills/book-notes").is_err());
        let to = move_to_agents(&root, "P/.claude/skills/book-notes").unwrap();
        assert_eq!(to, "P/.agents/skills/book-notes");
        assert!(root.join("P/.agents/skills/book-notes/SKILL.md").is_file());
        assert!(!d.exists());
        // an existing target is not overwritten
        fs::create_dir_all(root.join(".claude/skills/a")).unwrap();
        fs::create_dir_all(root.join(".agents/skills/a")).unwrap();
        assert!(move_to_agents(&root, ".claude/skills/a").is_err());
        assert!(root.join(".claude/skills/a").is_dir());
    }

    fn skill_at(root: &Path, base: &str, name: &str, body: &str) {
        let d = root.join(base).join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: {name}\ndescription: x\n---\n{body}"),
        )
        .unwrap();
    }

    fn trashed(root: &Path, dir: &str) -> Result<(TwinRelation, Option<PathBuf>), StoreError> {
        let mut got = None;
        let r = remove_claude_copy(root, dir, |p| {
            got = Some(p.to_path_buf());
            Ok(())
        })?;
        Ok((r, got))
    }

    #[test]
    fn removing_the_claude_copy_trashes_that_entry_and_says_whether_they_differed() {
        let (_t, root) = vault();
        skill_at(&root, ".agents/skills", "a", "same");
        skill_at(&root, ".claude/skills", "a", "same");
        skill_at(&root, ".agents/skills", "b", "one");
        skill_at(&root, ".claude/skills", "b", "two");
        let (r, got) = trashed(&root, ".agents/skills/a").unwrap();
        assert_eq!(
            (r, got),
            (TwinRelation::Same, Some(root.join(".claude/skills/a")))
        );
        let (r, got) = trashed(&root, ".agents/skills/b").unwrap();
        assert_eq!(
            (r, got),
            (TwinRelation::Differs, Some(root.join(".claude/skills/b")))
        );
        // a project's copy is its own
        skill_at(&root, "P/.agents/skills", "c", "x");
        skill_at(&root, "P/.claude/skills", "c", "y");
        assert_eq!(
            trashed(&root, "P/.agents/skills/c").unwrap().1,
            Some(root.join("P/.claude/skills/c"))
        );
        // no copy, a `.claude` folder, a path that is not a skill: refused
        skill_at(&root, ".agents/skills", "solo", "x");
        assert!(trashed(&root, ".agents/skills/solo").is_err());
        assert!(trashed(&root, ".claude/skills/a").is_err());
        assert!(trashed(&root, "x").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_pair_never_has_its_target_trashed_in_any_layout() {
        use std::os::unix::fs::symlink;
        // per-skill links, either way
        for claude_links in [true, false] {
            let (_t, root) = vault();
            let (real, link) = if claude_links {
                (".agents/skills", ".claude/skills")
            } else {
                (".claude/skills", ".agents/skills")
            };
            skill_at(&root, real, "x", "body");
            fs::create_dir_all(root.join(link)).unwrap();
            symlink(root.join(real).join("x"), root.join(link).join("x")).unwrap();
            assert!(trashed(&root, ".agents/skills/x").is_err());
            assert!(root.join(real).join("x/SKILL.md").is_file());
            // Delete on the `.agents` row trashes the link when `.agents` holds the link, and
            // never anything else
            if !claude_links {
                let mut got = None;
                delete(&root, ".agents/skills/x", |p| {
                    got = Some(p.to_path_buf());
                    Ok(())
                })
                .unwrap();
                assert_eq!(got.unwrap(), root.join(".agents/skills/x"));
                assert!(root.join(".claude/skills/x/SKILL.md").is_file());
            }
        }
        // the whole skills folder is a link, either way: nothing is removed or moved; Delete
        // trashes the canonical skill folder, which is inside the vault
        for claude_links in [true, false] {
            let (_t, root) = vault();
            let (real, link) = if claude_links {
                (".agents/skills", ".claude/skills")
            } else {
                (".claude/skills", ".agents/skills")
            };
            skill_at(&root, real, "x", "body");
            fs::create_dir_all(root.join(link).parent().unwrap()).unwrap();
            symlink(root.join(real), root.join(link)).unwrap();
            assert!(trashed(&root, ".agents/skills/x").is_err());
            assert!(move_to_agents(&root, ".claude/skills/x").is_err());
            let want = root.join(real).join("x");
            for via in [".agents/skills/x", ".claude/skills/x"] {
                let mut got = None;
                let done = delete(&root, via, |p| {
                    got = Some(p.to_path_buf());
                    Ok(())
                })
                .unwrap();
                assert_eq!(got.unwrap(), want, "{via}");
                assert_eq!(done.trashed, want);
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_folder_is_trashed_only_inside_the_vault_and_never_in_dot_git_or_obsidian() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        let out = tempfile::tempdir().unwrap();
        skill_at(out.path(), "", "x", "body");
        fs::create_dir_all(root.join(".agents")).unwrap();
        symlink(out.path(), root.join(".agents/skills")).unwrap();
        let called = std::cell::Cell::new(false);
        let try_delete = |root: &Path| {
            delete(root, ".agents/skills/x", |_| {
                called.set(true);
                Ok(())
            })
        };
        assert!(try_delete(&root).is_err());
        for hidden in [".obsidian/skills", ".git/skills"] {
            let (_t2, r2) = vault();
            skill_at(&r2, hidden, "x", "body");
            fs::create_dir_all(r2.join(".agents")).unwrap();
            symlink(r2.join(hidden), r2.join(".agents/skills")).unwrap();
            assert!(try_delete(&r2).is_err(), "{hidden}");
        }
        assert!(!called.get());
        assert!(out.path().join("x/SKILL.md").is_file());
        // `.writer/x/SKILL.md` behind a link: a skill file in a folder that is no skills folder
        let (_t4, r4) = vault();
        skill_at(&r4, ".writer", "x", "body");
        fs::create_dir_all(r4.join(".agents")).unwrap();
        symlink(r4.join(".writer"), r4.join(".agents/skills")).unwrap();
        assert!(try_delete(&r4).is_err());
        assert!(r4.join(".writer/x/SKILL.md").is_file());
        assert!(!called.get());
        // a link to a folder that is no skill (here the vault's own notes) is refused too
        let (_t3, r3) = vault();
        fs::create_dir_all(r3.join("Notes/x")).unwrap();
        fs::create_dir_all(r3.join(".agents")).unwrap();
        symlink(r3.join("Notes"), r3.join(".agents/skills")).unwrap();
        assert!(try_delete(&r3).is_err());
        assert!(!called.get());
    }

    #[cfg(unix)]
    #[test]
    fn after_a_delete_only_a_claude_link_that_dangles_on_that_folder_is_removed() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        let gone = |p: &Path| fs::remove_dir_all(p).map_err(|e| e.to_string());
        // relative and absolute links to the deleted folder go; one to another place stays
        for (name, absolute) in [("rel", false), ("abs", true)] {
            skill_at(&root, ".agents/skills", name, "x");
            fs::create_dir_all(root.join(".claude/skills")).unwrap();
            let target = if absolute {
                root.join(".agents/skills").join(name)
            } else {
                PathBuf::from(format!("../../.agents/skills/{name}"))
            };
            symlink(target, root.join(".claude/skills").join(name)).unwrap();
            let done = delete(&root, &format!(".agents/skills/{name}"), gone).unwrap();
            assert!(done.claude_link_removed, "{name}");
            assert!(fs::symlink_metadata(root.join(".claude/skills").join(name)).is_err());
        }
        // pointing elsewhere (it exists): stays
        skill_at(&root, ".agents/skills", "other", "x");
        skill_at(&root, "Elsewhere", "other", "x");
        symlink(
            root.join("Elsewhere/other"),
            root.join(".claude/skills/other"),
        )
        .unwrap();
        assert!(
            !delete(&root, ".agents/skills/other", gone)
                .unwrap()
                .claude_link_removed
        );
        assert!(root.join(".claude/skills/other/SKILL.md").is_file());
        // already dangling on something else: stays
        skill_at(&root, ".agents/skills", "lost", "x");
        symlink("../../nowhere/lost", root.join(".claude/skills/lost")).unwrap();
        assert!(
            !delete(&root, ".agents/skills/lost", gone)
                .unwrap()
                .claude_link_removed
        );
        assert!(fs::symlink_metadata(root.join(".claude/skills/lost")).is_ok());
        // a `.claude/skills` that is itself a link is never touched
        let (_t2, r2) = vault();
        skill_at(&r2, ".agents/skills", "x", "x");
        fs::create_dir_all(r2.join(".claude")).unwrap();
        symlink(r2.join(".agents/skills"), r2.join(".claude/skills")).unwrap();
        assert!(
            !delete(&r2, ".agents/skills/x", gone)
                .unwrap()
                .claude_link_removed
        );
    }
}
