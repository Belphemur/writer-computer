//! Writer-managed agent skills. Every workspace gets `writer-cli`,
//! `writer-search` and `writer-bases` in both `<vault>/.agents/skills/` and
//! `<vault>/.claude/skills/`, so Claude Code and other agents opened in the vault
//! know how to use the `writer` CLI. Spec: `SPECs/managed-vault-skills-spec.md`.
//!
//! Tauri-free (the app glue is `commands/skills.rs`, the CLI front end is
//! `cli/cmd_skills.rs`), so the same code runs in both.
//!
//! Update policy per `<root>/<name>` directory, decided by the markers in its
//! `SKILL.md` frontmatter (`writer-managed: true`, `writer-skills-version`,
//! `writer-content-hash`, `writer-files`):
//!
//! | installed                                   | action                             |
//! | ------------------------------------------- | ---------------------------------- |
//! | missing                                     | install                            |
//! | marked, older version                       | update                             |
//! | marked, same version, a file differs/missing| restore (the files are Writer's)   |
//! | marked, same version, identical             | nothing                            |
//! | marked, newer version                       | leave, report                      |
//! | no marker (the user's own skill)            | never touch, report                |
//! | marked, name no longer bundled              | remove what Writer wrote           |
//!
//! A skills folder (or a folder above it) that is a symlink to a target inside the vault is
//! followed: skills are installed and updated through it, but nothing is removed through it. A
//! dangling link or a cycle is skipped and reported (`skipped-symlink`); one leaving the vault is
//! an error.
//!
//! Nothing is written outside the vault (every path goes through
//! `vault_ops::confine`, which resolves symlinks), nothing into `.obsidian` or
//! `.git`, and only files Writer wrote are ever deleted.

mod bundle;
mod bundle_dir;
pub mod claude_folder;
mod migrate;
#[cfg(test)]
mod tests;
mod user_dir;

pub use bundle::{all as all_skills, BundledFile, BundledSkill, BUNDLE_VERSION, SKILLS};
pub use bundle_dir::{
    ensure as ensure_bundle, read_stamp as read_bundle_stamp, Bundle, Stamp as BundleStamp, Sweep,
    Written as BundleWritten, PLUGIN_NAME,
};
pub use migrate::{
    recorded as migration_recorded, remove_vault_copies, run_job, run_job_with, system_trash,
    Cleanup, Entry as MigrationEntry, Job, Migration, Outcome,
};
pub use user_dir::{
    ensure as ensure_user_skills, sweep as sweep_user_skills, UserSkillLink, UserSkills,
    USER_PLUGIN_NAME,
};

use crate::vault_ops::{self, VaultOpError};
use serde::Serialize;
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

/// The skills that teach the vault queries (`BundledSkill::query`, declared by their owners), among
/// the ones `present` names (a bundle's skills; `None`: every bundled one, for a backend with no
/// bundle). The project block of a chat's instructions names these.
pub fn query_skills(present: Option<&[String]>) -> Vec<&'static str> {
    all_skills()
        .filter(|s| s.query && present.is_none_or(|p| p.iter().any(|n| n == s.name)))
        .map(|s| s.name)
        .collect()
}

/// A bundle-shaped view for a backend whose own MCP server is wired: the bundle's skills as links
/// in one folder under the app data, without the skills whose owners declare them the shell route
/// of Writer's tools (`cli_route`, ADR 2026-12-01 addendum 2026-12-08). Written with the same
/// immutable link-folder writer as a chat's user skills, so a running session keeps its folder.
pub fn mcp_skills_view(bundle: &Bundle) -> Result<Option<Bundle>, String> {
    let Some(data_dir) = bundle.app_data_dir() else {
        return Err("the skill bundle is not under the app data folder".into());
    };
    let links: Vec<UserSkillLink> = all_skills()
        .filter(|s| !s.cli_route && bundle.skills().iter().any(|n| n == s.name))
        .map(|s| UserSkillLink {
            name: s.name.to_string(),
            dir: bundle.skills_dir().join(s.name),
        })
        .collect();
    if links.is_empty() {
        // every skill-contributing feature can be off: an empty selection is a successful
        // answer, not a failed view. Give OpenCode a real empty skills folder, never the full
        // bundle with the CLI skills it was meant to leave out.
        let root = bundle.path().parent().unwrap_or(data_dir).join("mcp-empty");
        std::fs::create_dir_all(root.join("skills"))
            .map_err(|e| format!("create the empty skill view: {e}"))?;
        return Ok(Some(Bundle::view(root, Vec::new())));
    }
    Ok(ensure_user_skills(data_dir, &links)?
        .map(|view| Bundle::view(view.path(), view.skills().to_vec())))
}

/// Where each agent family looks for skills, relative to the vault root.
pub const SKILL_ROOTS: [&str; 2] = [".agents/skills", CLAUDE_SKILL_ROOT];

/// The skills folder the spawned `claude` loads (project setting source).
pub const CLAUDE_SKILL_ROOT: &str = ".claude/skills";

/// The app-wide setting (global scope, default true) that turns the sync off.
pub const SETTING_KEY: &str = "workspace.managed-agent-skills";

/// Is the vault install on, as the global config file says right now (`workspace.managed-agent-skills`;
/// the schema's default when the user never set it, off). The one reader, for the app glue and the
/// CLI: a job reads it inside `SYNC_LOCK` right before it acts, so the last setting wins and a
/// window holding an older `Settings` never acts on a stale value.
pub fn install_on(data_dir: &Path) -> bool {
    crate::config::read_global_bool(data_dir, SETTING_KEY).unwrap_or_else(|| {
        crate::config::default_settings()
            .get(SETTING_KEY)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    })
}

pub const KEY_MANAGED: &str = "writer-managed";
pub const KEY_VERSION: &str = "writer-skills-version";
pub const KEY_HASH: &str = "writer-content-hash";
pub const KEY_FILES: &str = "writer-files";

const SKILL_FILE: &str = "SKILL.md";

/// Serialises syncs inside one process (several windows can open the same
/// vault at once). Across processes the writes are atomic and deterministic,
/// so concurrent runs converge on the same bytes.
static SYNC_LOCK: Mutex<()> = Mutex::new(());
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Write what is needed.
    Apply,
    /// Report what would change, write nothing.
    Check,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    Installed,
    Updated,
    /// Same version, but a managed file was edited or missing.
    Restored,
    UpToDate,
    /// A managed skill that is no longer bundled was removed.
    Removed,
    /// Installed by a newer Writer; left untouched.
    SkippedNewer,
    /// A skill of the same name the user wrote (no marker); left untouched.
    SkippedUserOwned,
    /// The skill folder, or a folder above it, is a dangling or cyclic symlink; nothing is
    /// installed through it. (A link that stays inside the vault is followed.)
    SkippedSymlink,
    /// The skill belongs to a built-in feature that is switched off: nothing is installed or
    /// updated, and what is already there stays untouched.
    SkippedFeatureOff,
    Error,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Installed => "installed",
            Action::Updated => "updated",
            Action::Restored => "restored",
            Action::UpToDate => "up-to-date",
            Action::Removed => "removed",
            Action::SkippedNewer => "skipped-newer",
            Action::SkippedUserOwned => "skipped-user-owned",
            Action::SkippedSymlink => "skipped-symlink",
            Action::SkippedFeatureOff => "skipped-feature-off",
            Action::Error => "error",
        }
    }

    /// Something the user may want to know about (not a routine outcome).
    pub fn is_problem(self) -> bool {
        matches!(
            self,
            Action::SkippedNewer
                | Action::SkippedUserOwned
                | Action::SkippedSymlink
                | Action::Error
        )
    }

    pub fn is_change(self) -> bool {
        matches!(
            self,
            Action::Installed | Action::Updated | Action::Restored | Action::Removed
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkillOutcome {
    /// Vault-relative skill directory, e.g. `.agents/skills/writer-cli`.
    pub dir: String,
    pub action: Action,
    /// Human-readable reason (versions, the refusal, the error).
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SyncReport {
    pub bundle_version: u32,
    /// `false` for [`Mode::Check`]: the actions are what would happen.
    pub applied: bool,
    pub outcomes: Vec<SkillOutcome>,
}

impl SyncReport {
    pub fn changed(&self) -> bool {
        self.outcomes.iter().any(|o| o.action.is_change())
    }

    pub fn problems(&self) -> impl Iterator<Item = &SkillOutcome> {
        self.outcomes.iter().filter(|o| o.action.is_problem())
    }

    /// Worth telling the UI about.
    pub fn notable(&self) -> bool {
        self.changed() || self.problems().next().is_some()
    }
}

// ---------------------------------------------------------------------------
// Rendering: bundled source -> the bytes installed in a vault
// ---------------------------------------------------------------------------

/// Hash of one skill's source files (path and content, in bundle order).
pub fn skill_hash(skill: &BundledSkill) -> String {
    let mut buf: Vec<u8> = Vec::new();
    for f in skill.files {
        buf.extend_from_slice(f.rel.as_bytes());
        buf.push(0);
        buf.extend_from_slice(&(f.content.len() as u64).to_le_bytes());
        buf.extend_from_slice(f.content.as_bytes());
    }
    crate::plugin_store::sha256_hex(&buf)
}

/// Hash over the whole bundle (every skill name and hash).
pub fn bundle_fingerprint() -> String {
    let mut buf = String::new();
    for s in all_skills() {
        buf.push_str(s.name);
        buf.push('\0');
        buf.push_str(&skill_hash(s));
        buf.push('\n');
    }
    crate::plugin_store::sha256_hex(buf.as_bytes())
}

/// Files of a skill other than `SKILL.md`, as listed in the marker.
fn extra_files(skill: &BundledSkill) -> Vec<&'static str> {
    skill
        .files
        .iter()
        .map(|f| f.rel)
        .filter(|r| *r != SKILL_FILE)
        .collect()
}

fn notice() -> String {
    format!(
        "<!-- Managed by Writer (skills bundle v{BUNDLE_VERSION}). Writer overwrites this file when it updates; \
edits are lost. To customise, copy this skill to a folder with another name and delete the `{KEY_MANAGED}` line. -->"
    )
}

/// The exact text installed for `file` of `skill`.
pub fn render(skill: &BundledSkill, file: &BundledFile) -> String {
    if file.rel != SKILL_FILE {
        return format!("{}\n\n{}", notice(), file.content);
    }
    let src = file.content;
    // Source `SKILL.md` always starts with a frontmatter block (tested).
    let close = src
        .strip_prefix("---\n")
        .and_then(|rest| rest.find("\n---\n").map(|i| i + 4))
        .expect("bundled SKILL.md must start with a frontmatter block");
    let (front, body) = src.split_at(close + 1); // front ends with "\n"
    let mut out = String::with_capacity(src.len() + 400);
    out.push_str(front);
    out.push_str(&format!("{KEY_MANAGED}: true\n"));
    out.push_str(&format!("{KEY_VERSION}: {BUNDLE_VERSION}\n"));
    out.push_str(&format!("{KEY_HASH}: {}\n", skill_hash(skill)));
    let extras = extra_files(skill);
    if !extras.is_empty() {
        out.push_str(&format!("{KEY_FILES}: \"{}\"\n", extras.join(",")));
    }
    // `body` starts with the closing fence "---\n".
    out.push_str("---\n");
    out.push_str(&notice());
    out.push('\n');
    out.push_str(&body[4..]);
    out
}

// ---------------------------------------------------------------------------
// Reading what is installed
// ---------------------------------------------------------------------------

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Marker {
    pub version: Option<u32>,
    pub hash: Option<String>,
    pub files: Vec<String>,
}

/// The managed marker of an installed `SKILL.md`, or `None` when the file has
/// no frontmatter or no `writer-managed: true` line.
pub fn parse_marker(text: &str) -> Option<Marker> {
    let rest = text
        .strip_prefix("---\n")
        .or_else(|| text.strip_prefix("---\r\n"))?;
    let mut marker = Marker::default();
    let mut managed = false;
    for line in rest.lines() {
        if line.trim_end() == "---" {
            return managed.then_some(marker);
        }
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        let v = v.trim().trim_matches('"');
        match k.trim() {
            KEY_MANAGED => managed = v == "true",
            KEY_VERSION => marker.version = v.parse().ok(),
            KEY_HASH => marker.hash = Some(v.to_string()),
            KEY_FILES => {
                marker.files = v
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect()
            }
            _ => {}
        }
    }
    None // no closing fence: not a frontmatter block
}

/// The canonical path of the directory entry `path`, a link followed by `fs_entry::follow_link`
/// (inside the vault only, no visibility rule), or `None` for a file or a link that is not usable.
fn followed_dir(
    path: &Path,
    file_type: std::fs::FileType,
    parent_real: &Path,
    root_real: &Path,
) -> Option<PathBuf> {
    if file_type.is_symlink() {
        match crate::fs_entry::follow_link(path, parent_real, Some(root_real)) {
            Some((real, crate::fs_entry::EntryKind::Dir)) => Some(real),
            _ => None,
        }
    } else {
        path.file_name()
            .filter(|_| file_type.is_dir())
            .map(|n| parent_real.join(n))
    }
}

/// One managed skill folder: where it is listed (`.agents/skills/writer-cli`, possibly through a
/// link) and where it really is (vault-relative, canonical), the same for a plain folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedDir {
    pub listed: String,
    pub real: String,
}

/// The folders under the skills roots whose `SKILL.md` carries the managed marker, each entry
/// classified by `fs_entry::follow_link` (a link to an in-vault folder counts, one that leaves the
/// vault, dangles or loops does not), and only through a skills root that stays inside the vault.
pub fn managed_folders(root: &Path) -> Vec<ManagedDir> {
    let Some(root_real) = crate::fs_entry::canonical_root(Some(root)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for skill_root in SKILL_ROOTS {
        let Ok(parent_real) = root.join(skill_root).canonicalize() else {
            continue;
        };
        if !parent_real.starts_with(&root_real) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&parent_real) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let Some(real) = followed_dir(&entry.path(), file_type, &parent_real, &root_real)
            else {
                continue;
            };
            let Ok(real_rel) = real.strip_prefix(&root_real) else {
                continue;
            };
            // a bounded read: the marker sits in the frontmatter at the top
            let Ok(text) = std::fs::read_to_string(real.join(SKILL_FILE)) else {
                continue;
            };
            if parse_marker(&text).is_some() {
                out.push(ManagedDir {
                    listed: format!("{skill_root}/{}", entry.file_name().to_string_lossy()),
                    real: real_rel.to_string_lossy().replace('\\', "/"),
                });
            }
        }
    }
    out.sort_by(|a, b| a.listed.cmp(&b.listed));
    out
}

/// Vault-relative skill directories (`.agents/skills/writer-cli`) whose `SKILL.md` carries the
/// managed marker, as listed (through a link when there is one).
pub fn managed_dirs(root: &Path) -> Vec<String> {
    managed_folders(root)
        .into_iter()
        .map(|d| d.listed)
        .collect()
}

/// [`managed_dirs`] plus each folder's real path, deduplicated: what the sidebar badge and the
/// "overwritten on update" editor warning match a file against, however the user reached it.
pub fn managed_dirs_with_real(root: &Path) -> Vec<String> {
    let mut all = BTreeSet::new();
    for d in managed_folders(root) {
        all.insert(d.listed);
        all.insert(d.real);
    }
    all.into_iter().collect()
}

/// Are all bundled skills installed under `.claude/skills`, i.e. will the spawned `claude` see
/// the `writer` skills? Built on [`managed_dirs`], so a skills folder or skill folder that is a link into the vault counts, and one Writer skipped
/// as a broken link (`skipped-symlink`), a user-owned skill of the same name, or the setting turned off all count
/// as "not installed".
pub fn claude_skills_installed(root: &Path) -> bool {
    let dirs = managed_dirs(root);
    all_skills().all(|s| dirs.contains(&format!("{CLAUDE_SKILL_ROOT}/{}", s.name)))
}

// ---------------------------------------------------------------------------
// Filesystem access, confined to the vault
// ---------------------------------------------------------------------------

struct Vault {
    root: PathBuf,
    mode: Mode,
}

fn io_err(e: std::io::Error) -> String {
    e.to_string()
}

impl Vault {
    fn confine(&self, rel: &str) -> Result<PathBuf, String> {
        vault_ops::confine(&self.root, rel)
            .map(|c| c.abs)
            .map_err(|e: VaultOpError| e.to_string())
    }

    /// `Ok(None)` when the file does not exist; non-UTF-8 content is `Err`.
    fn read(&self, abs: &Path) -> Result<Option<String>, std::io::Error> {
        match std::fs::read_to_string(abs) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Atomic write: a unique temp file in the same directory, then rename.
    fn write(&self, abs: &Path, text: &str) -> Result<(), String> {
        if self.mode == Mode::Check {
            return Ok(());
        }
        let parent = abs
            .parent()
            .ok_or_else(|| format!("invalid path {}", abs.display()))?;
        std::fs::create_dir_all(parent).map_err(io_err)?;
        let tmp = parent.join(format!(
            ".writer-skill-{}-{}.tmp",
            std::process::id(),
            TMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let result = (|| {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            std::fs::rename(&tmp, abs)
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&tmp);
            return Err(io_err(e));
        }
        Ok(())
    }

    fn remove_file(&self, abs: &Path) -> Result<(), String> {
        if self.mode == Mode::Check {
            return Ok(());
        }
        match std::fs::remove_file(abs) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_err(e)),
        }
    }

    /// Best effort: only removes an empty directory.
    fn remove_empty_dir(&self, abs: &Path) {
        if self.mode == Mode::Apply {
            let _ = std::fs::remove_dir(abs);
        }
    }
}

/// A temp file of an interrupted atomic write.
fn is_temp_name(name: &str) -> bool {
    name.starts_with(".writer-skill-") && name.ends_with(".tmp")
}

/// Names of the entries in `dir`, or `None` when it is not a directory.
fn entry_names(dir: &Path) -> Option<Vec<String>> {
    let rd = std::fs::read_dir(dir).ok()?;
    Some(
        rd.filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Sync
// ---------------------------------------------------------------------------

fn outcome(dir: &str, action: Action, detail: impl Into<String>) -> SkillOutcome {
    SkillOutcome {
        dir: dir.to_string(),
        action,
        detail: detail.into(),
    }
}

/// What the path `rel` (a skills folder or a skill folder) is, link-wise.
enum LinkState {
    /// No component is a link.
    Plain,
    /// Every link on it targets a visible folder inside the vault: install and update through
    /// it, never remove.
    Followed,
    /// A link that cannot be used (dangling, looping, hidden or leaving the vault), with the reason.
    Broken(String),
}

/// Classifies every link component of `rel` with `fs_entry::follow_link`, the one classifier
/// (without the sidebar's visibility rule: installing never depends on what the tree shows). A link
/// leaving the vault never gets here with a good verdict: `Vault::confine` refuses it first.
fn link_state(v: &Vault, rel: &str) -> LinkState {
    use crate::fs_entry::{follow_link, link_target, EntryKind, LinkTarget};
    let mut abs = v.root.clone();
    let mut state = LinkState::Plain;
    for c in Path::new(rel).components() {
        let Some(parent_real) = abs.canonicalize().ok() else {
            return LinkState::Broken(format!("{} cannot be resolved", abs.display()));
        };
        abs.push(c);
        let Ok(meta) = std::fs::symlink_metadata(&abs) else {
            break; // not there yet: an install creates it
        };
        if !meta.file_type().is_symlink() {
            continue;
        }
        let name = abs
            .strip_prefix(&v.root)
            .unwrap_or(&abs)
            .display()
            .to_string();
        match follow_link(&abs, &parent_real, Some(&v.root)) {
            Some((_, EntryKind::Dir)) => state = LinkState::Followed,
            _ => {
                return LinkState::Broken(match link_target(&abs, &parent_real, Some(&v.root)) {
                    LinkTarget::Dangling => format!("{name} is a dangling or looping link"),
                    LinkTarget::Cycle => format!("{name} is a link cycle"),
                    _ => format!("{name} is a link that is not a followable folder"),
                })
            }
        }
    }
    state
}

/// Refuse to write or remove a managed file whose path has a link in it: `below` is where the
/// check starts (the vault root for a removal, the skill folder for a write: a linked skills
/// folder is installed through, a link inside a skill folder is never written through).
fn refuse_link(below: &Path, rel: &str) -> Result<(), String> {
    match crate::fs_entry::symlink_in_path(below, Path::new(rel)) {
        Some(link) => Err(format!(
            "{rel} goes through the link {}; Writer does not write or remove through it",
            link.display()
        )),
        None => Ok(()),
    }
}

/// Install, update or restore one bundled skill under `base` (a `SKILL_ROOTS` entry).
fn sync_skill(v: &Vault, base: &str, skill: &BundledSkill) -> SkillOutcome {
    let dir_rel = format!("{base}/{}", skill.name);
    let fail = |e: String| outcome(&dir_rel, Action::Error, e);
    let dir_abs = match v.confine(&dir_rel) {
        Ok(p) => p,
        Err(e) => return fail(format!("refused: {e}")),
    };
    // `log_report` warns once for a skipped link
    if let LinkState::Broken(detail) = link_state(v, &dir_rel) {
        return outcome(&dir_rel, Action::SkippedSymlink, detail);
    }
    let skill_md = dir_abs.join(SKILL_FILE);
    let installed = match v.read(&skill_md) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
            return outcome(
                &dir_rel,
                Action::SkippedUserOwned,
                "SKILL.md is not valid UTF-8 text",
            )
        }
        Err(e) => return fail(format!("cannot read SKILL.md: {e}")),
    };

    // What Writer would install, as (absolute path, text); SKILL.md last so an
    // interrupted run never leaves a marker over missing references.
    let mut wanted: Vec<(PathBuf, String, &'static str)> = Vec::new();
    let mut order: Vec<&BundledFile> = skill.files.iter().filter(|f| f.rel != SKILL_FILE).collect();
    order.extend(skill.files.iter().filter(|f| f.rel == SKILL_FILE));
    for f in order {
        match v.confine(&format!("{dir_rel}/{}", f.rel)) {
            Ok(abs) => wanted.push((abs, render(skill, f), f.rel)),
            Err(e) => return fail(format!("refused: {e}")),
        }
    }

    let (marker, fresh) =
        match installed.as_deref() {
            None => {
                // No SKILL.md: a fresh install, or a leftover of an interrupted
                // one (only entries Writer would create). Anything else in the
                // directory is the user's.
                let tops: BTreeSet<&str> = skill
                    .files
                    .iter()
                    .filter_map(|f| f.rel.split('/').next())
                    .collect();
                match entry_names(&dir_abs) {
                    Some(names)
                        if names
                            .iter()
                            .any(|n| !tops.contains(n.as_str()) && !is_temp_name(n)) =>
                    {
                        return outcome(
                            &dir_rel,
                            Action::SkippedUserOwned,
                            "the folder exists without a managed SKILL.md",
                        )
                    }
                    _ => (None, true),
                }
            }
            Some(text) => match parse_marker(text) {
                None => return outcome(
                    &dir_rel,
                    Action::SkippedUserOwned,
                    "a skill with this name exists and is not Writer-managed; it was not touched. \
Rename it, or delete it to let Writer install its own",
                ),
                Some(m) => (Some(m), false),
            },
        };

    let installed_version = marker.as_ref().map(|m| m.version.unwrap_or(0));
    if let Some(iv) = installed_version {
        if iv > BUNDLE_VERSION {
            log::info!(
                "managed skills: {dir_rel} was installed by a newer Writer (v{iv} > v{BUNDLE_VERSION}); left untouched"
            );
            return outcome(
                &dir_rel,
                Action::SkippedNewer,
                format!("installed version {iv} is newer than this Writer's {BUNDLE_VERSION}"),
            );
        }
    }

    let mut differing: Vec<&(PathBuf, String, &'static str)> = Vec::new();
    for w in &wanted {
        match v.read(&w.0) {
            Ok(Some(t)) if t == w.1 => {}
            Ok(_) => differing.push(w),
            // Unreadable or not text: it is not what we wrote.
            Err(_) => differing.push(w),
        }
    }
    if differing.is_empty() && !fresh {
        // Files match; still drop files a previous version listed and this one does not.
        if let Some(m) = &marker {
            if let Err(e) = remove_stale(v, &dir_rel, &dir_abs, skill, m) {
                return fail(e);
            }
        }
        return outcome(&dir_rel, Action::UpToDate, "");
    }

    // `abs` is already resolved, so the link check runs on the unresolved skill folder and the
    // bundled path, over every file before the first write: a refusal leaves the skill untouched
    let unresolved = v.root.join(&dir_rel);
    for (_, _, rel) in &differing {
        if let Err(e) = refuse_link(&unresolved, rel) {
            return fail(e);
        }
    }
    for (abs, text, _) in differing {
        if let Err(e) = v.write(abs, text) {
            return fail(format!("cannot write {}: {e}", abs.display()));
        }
    }
    if let Some(m) = &marker {
        if let Err(e) = remove_stale(v, &dir_rel, &dir_abs, skill, m) {
            return fail(e);
        }
    }
    match installed_version {
        None => outcome(
            &dir_rel,
            Action::Installed,
            format!("version {BUNDLE_VERSION}"),
        ),
        Some(iv) if iv < BUNDLE_VERSION => outcome(
            &dir_rel,
            Action::Updated,
            format!("version {iv} -> {BUNDLE_VERSION}"),
        ),
        Some(_) => outcome(
            &dir_rel,
            Action::Restored,
            "a managed file was edited or missing",
        ),
    }
}

/// Delete files the installed marker lists that this bundle no longer ships.
fn remove_stale(
    v: &Vault,
    dir_rel: &str,
    dir_abs: &Path,
    skill: &BundledSkill,
    marker: &Marker,
) -> Result<(), String> {
    let keep: BTreeSet<&str> = skill.files.iter().map(|f| f.rel).collect();
    for rel in &marker.files {
        if rel == SKILL_FILE || keep.contains(rel.as_str()) {
            continue;
        }
        let rel_path = format!("{dir_rel}/{rel}");
        let abs = v.confine(&rel_path)?;
        if let Err(e) = refuse_link(&v.root, &rel_path) {
            // under a linked folder: dropped files stay (logged here, the skill is still current)
            log::info!("managed skills: {e}");
            continue;
        }
        v.remove_file(&abs)?;
        if let Some(parent) = abs.parent() {
            if parent != dir_abs {
                v.remove_empty_dir(parent);
            }
        }
    }
    Ok(())
}

/// Why [`remove_marked_files`] stopped.
#[derive(Debug)]
enum RemoveError {
    /// Left as it is, for good: a listed path goes through a link or leaves the skill folder, or
    /// the Trash would not take an edited file. It never succeeds on a retry, so it is not a failure.
    Kept(String),
    Io(String),
}

impl std::fmt::Display for RemoveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RemoveError::Kept(m) | RemoveError::Io(m) => f.write_str(m),
        }
    }
}

/// How a marked file leaves the vault.
enum Disposal<'a> {
    /// A skill the bundle no longer ships: its files go as they are.
    Delete,
    /// The vault cleanup (data must not be lost): a file that is byte for byte what this version
    /// installs is deleted; any other (edited, from an older version, of a skill this bundle does
    /// not ship) goes to the Trash through the function, and stays when that fails.
    TrashUnlessCurrent(&'a dyn Fn(&Path) -> Result<(), String>),
}

/// A marker entry stays inside its skill folder: plain names only (no `..`, no root, no `.`).
fn inside_skill_folder(rel: &str) -> bool {
    !rel.is_empty()
        && Path::new(rel)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

/// Is `abs` exactly the text this version installs as `rel` of `skill`?
fn is_current(skill: Option<&BundledSkill>, rel: &str, abs: &Path) -> bool {
    let Some(skill) = skill else { return false };
    let Some(file) = skill.files.iter().find(|f| f.rel == rel) else {
        return false;
    };
    std::fs::read_to_string(abs).is_ok_and(|have| have == render(skill, file))
}

/// Remove a managed skill folder: the files its marker lists, `SKILL.md`, the sub-folders that
/// leaves empty and the folder itself when empty (an unlisted file keeps it). The one removal
/// of Writer's own files, for a skill the bundle no longer ships and for the vault cleanup
/// (`migrate.rs`). `dir_rel` must not go through a link (a caller that followed one passes the
/// real path). Every listed path is checked (inside the folder, no link in it, confined) before
/// the first file goes, as `sync_skill` does, so a refusal leaves the folder whole.
fn remove_marked_files(
    v: &Vault,
    dir_rel: &str,
    dir_abs: &Path,
    marker: &Marker,
    disposal: &Disposal<'_>,
) -> Result<(), RemoveError> {
    let mut targets = Vec::new();
    for rel in marker.files.iter().map(String::as_str).chain([SKILL_FILE]) {
        if !inside_skill_folder(rel) {
            return Err(RemoveError::Kept(
                "a marker entry leaves the skill folder".into(),
            ));
        }
        let rel_path = format!("{dir_rel}/{rel}");
        refuse_link(&v.root, &rel_path).map_err(RemoveError::Kept)?;
        let abs = v.confine(&rel_path).map_err(RemoveError::Kept)?;
        targets.push((rel, abs));
    }
    let skill = dir_rel
        .rsplit('/')
        .next()
        .and_then(|name| all_skills().find(|s| s.name == name));
    for (rel, abs) in targets {
        match disposal {
            Disposal::TrashUnlessCurrent(trash) if !is_current(skill, rel, &abs) => {
                if std::fs::symlink_metadata(&abs).is_ok() && v.mode == Mode::Apply {
                    trash(&abs).map_err(RemoveError::Kept)?;
                }
            }
            _ => v.remove_file(&abs).map_err(RemoveError::Io)?,
        }
        if let Some(p) = abs.parent() {
            if p != dir_abs {
                v.remove_empty_dir(p);
            }
        }
    }
    v.remove_empty_dir(dir_abs);
    Ok(())
}

/// Remove managed skills under `base` that this bundle no longer ships.
fn remove_obsolete(v: &Vault, base: &str, out: &mut Vec<SkillOutcome>) {
    let Ok(base_abs) = v.confine(base) else {
        return; // refused paths are reported by `sync_skill`
    };
    let Ok(rd) = std::fs::read_dir(&base_abs) else {
        return;
    };
    let root_real = crate::fs_entry::canonical_root(Some(&v.root));
    let Ok(parent_real) = base_abs.canonicalize() else {
        return;
    };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .filter(|e| {
            let (Ok(ft), Some(root_real)) = (e.file_type(), root_real.as_deref()) else {
                return false;
            };
            followed_dir(&e.path(), ft, &parent_real, root_real).is_some()
        })
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !all_skills().any(|s| s.name == n))
        .collect();
    names.sort();
    for name in names {
        let dir_rel = format!("{base}/{name}");
        let Ok(dir_abs) = v.confine(&dir_rel) else {
            continue;
        };
        if let Err(e) = refuse_link(&v.root, &dir_rel) {
            log::info!("managed skills: obsolete skill kept: {e}");
            continue;
        }
        let Ok(Some(text)) = v.read(&dir_abs.join(SKILL_FILE)) else {
            continue;
        };
        let Some(marker) = parse_marker(&text) else {
            continue; // the user's skill
        };
        if marker.version.unwrap_or(0) > BUNDLE_VERSION {
            continue; // a newer Writer's skill
        }
        let result = remove_marked_files(v, &dir_rel, &dir_abs, &marker, &Disposal::Delete)
            .map_err(|e| e.to_string());
        out.push(match result {
            Ok(()) => outcome(
                &dir_rel,
                Action::Removed,
                "no longer part of Writer's bundle",
            ),
            Err(e) => outcome(&dir_rel, Action::Error, e),
        });
    }
}

/// Bring the managed skills of the vault at `root` up to date.
///
/// Errors are per skill, in the report; the function itself only fails when
/// `root` is not an openable directory.
pub fn sync(root: &Path, mode: Mode) -> Result<SyncReport, String> {
    sync_except(root, mode, &[])
}

/// [`sync`] that leaves the skills named in `held` alone (their feature is off, see
/// `features::held_skills`): reported as [`Action::SkippedFeatureOff`], never installed, updated
/// or removed.
pub fn sync_except(root: &Path, mode: Mode, held: &[&str]) -> Result<SyncReport, String> {
    let root = open_root(root)?;
    let _guard = SYNC_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    Ok(sync_locked(root, mode, held))
}

/// The vault root, canonical, or why it cannot be opened. The reason names no path: it reaches
/// the log (`spawn_skills_job`), which carries error classes only.
fn open_root(root: &Path) -> Result<PathBuf, String> {
    let root = root
        .canonicalize()
        .map_err(|e| format!("cannot open the vault: {}", e.kind()))?;
    if !root.is_dir() {
        return Err("the vault is not a directory".to_string());
    }
    Ok(root)
}

/// [`sync_except`] with `SYNC_LOCK` already held by the caller (a job that read the setting inside it).
fn sync_locked(root: PathBuf, mode: Mode, held: &[&str]) -> SyncReport {
    let v = Vault { root, mode };
    let mut outcomes = Vec::new();
    for base in SKILL_ROOTS {
        for skill in all_skills() {
            outcomes.push(if held.contains(&skill.name) {
                outcome(
                    &format!("{base}/{}", skill.name),
                    Action::SkippedFeatureOff,
                    "its feature is turned off",
                )
            } else {
                sync_skill(&v, base, skill)
            });
        }
        remove_obsolete(&v, base, &mut outcomes);
    }
    SyncReport {
        bundle_version: BUNDLE_VERSION,
        applied: mode == Mode::Apply,
        outcomes,
    }
}
