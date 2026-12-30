//! Skills on disk for the agent pane's `/` menu, the Settings > Skills list and what a chat is
//! handed (spec `SPECs/native-agent-spec.md` section 3.2, `SPECs/agent-skills-spec.md`).
//!
//! Tauri-free. Reads ONLY `<name>/SKILL.md` inside `.claude/skills` and `.agents/skills` of
//! three places: the active project folder, the vault root (dot folders the index, the watcher
//! and the sidebar never show) and, read-only, the user's home (`~/.claude/skills`,
//! `~/.agents/skills`: the user asked to see their global skills). Nothing else under the home is
//! opened (no settings, no credentials, no transcripts), only the front matter is read (and the
//! one validator, `skills_spec`, judges it), and plugin-provided skills are never read (the CLI
//! reports those in `system/init`).
//!
//! Two kinds of skill folder (ADR 2026-12-02): `.agents/skills` is Writer's storage and is handed
//! to a chat through its session plugin, so the switch (`skills_state`) and the validator decide
//! whether it is; `.claude/skills` is read by Claude itself, so it is **native**: it has its
//! switch and its findings too, but Writer cannot stop Claude loading it, so a launch refuses an
//! off or invalid one by name (`native_refusals`) and hands nothing of a name Claude loads itself.
//!
//! Confinement: the project path goes through `vault_ops::confine`; for the vault's folders every
//! skills folder, skill folder and `SKILL.md` is canonicalised and must stay inside the
//! (canonical) vault root, so a symlink out of the vault is skipped. In the home the two skills
//! folders are the allowlist: their entries may be symlinks (people link skills in), but a
//! `SKILL.md` must resolve to a regular file. The scan is bounded (entries per folder, total
//! skills, bytes read per file, description length).

use super::skills_wiring::SkillsAdapter;
use crate::managed_skills::UserSkillLink;
use crate::skills_spec::{self, Finding};
use crate::skills_state::Switches;
use crate::vault_ops::{self, VaultOpError};
use serde::Serialize;
use std::fs;
use std::path::{Path, PathBuf};

/// Where Writer keeps a skill, relative to the vault root, a project folder and the home.
pub const AGENTS_DIR: &str = ".agents/skills";
/// Where Claude looks by itself.
pub const CLAUDE_DIR: &str = ".claude/skills";
/// Folders read, in priority order: when a name exists in several, the first wins (project
/// before vault, `.claude` before `.agents`).
pub const SKILL_DIRS: [&str; 2] = [CLAUDE_DIR, AGENTS_DIR];
/// The folders a backend reads on its own, whatever Writer hands over (OpenCode is given these by
/// its config with the project config off, as Claude finds them itself).
pub const NATIVE_SKILL_DIRS: [&str; 1] = [CLAUDE_DIR];
pub const MAX_ENTRIES_PER_DIR: usize = 200;
pub const MAX_SKILLS: usize = 300;
pub const MAX_SKILL_FILE_BYTES: u64 = skills_spec::MAX_SKILL_FILE_BYTES as u64;
pub const MAX_DESCRIPTION_CHARS: usize = 300;
const MAX_NAME_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct DiskSkill {
    pub name: String,
    /// One line, at most 300 characters; empty when the skill has none.
    pub description: String,
    /// `writer` (Writer's own bundle, loaded in every chat), `project` (a project's folder),
    /// `vault` (the vault root) or `global` (the home).
    pub scope: &'static str,
    /// Vault-relative path of the `SKILL.md`; the absolute path for a `global` or `writer` skill.
    pub path: String,
    /// What the chat's backend takes after the `/` to run it: the skill's name, except for a
    /// bundled one, which the backend names (`SkillsAdapter::skill_name`: Claude `writer:<name>`)
    /// and a user one it is handed (`SkillsAdapter::user_skill_name`). The pane inserts this, and
    /// matches the backend's own row for the skill by it.
    pub invoke: String,
    /// The copies of this skill's name left out of the list because this bundled one stands for
    /// them (`writer` scope only, else empty): same paths as `path` of their scope. Settings says
    /// "shadowed by Writer's skill" for each.
    pub shadows: Vec<String>,
    /// The skill's folder, the key of its switch: vault-relative for `vault` and `project`, the
    /// absolute path otherwise.
    pub dir: String,
    /// The project folder a `project` skill belongs to (vault-relative), else `None`.
    pub project: Option<String>,
    /// Lives in `.claude/skills`: Claude loads it itself, so Writer refuses it by name at launch
    /// when it is off or invalid (`native_refusals`), and does not hand a skill of the same name.
    pub native: bool,
    /// The switch: on unless `.writer/skills.json` (or the device's file for a global skill) says
    /// off. Always true for a bundled skill.
    pub enabled: bool,
    /// What the validator found (errors: not loaded; hints: loaded).
    pub findings: Vec<Finding>,
    /// Why a skill that is on and valid is still not loaded in Writer's chats: the backend's own
    /// copy of its name (a `.claude/skills` one) is off or invalid, and the name is refused
    /// ([`fill_held_back`], from the same [`Refusals`] a launch uses). `None` otherwise.
    pub held_back: Option<String>,
    /// The secrets it needs, by name (`metadata.writer-secrets`).
    pub secrets: Vec<String>,
    /// The folders of the home folder its script is granted (`metadata.writer-files`, ADR
    /// 2026-12-04) as lines (`~/.aws`, `~/.aws/sso/cache rw`), sorted; empty for none.
    pub folders: Vec<String>,
    pub has_scripts: bool,
    /// `metadata.writer-created-by: agent`.
    pub agent_made: bool,
    /// The `.claude/skills` entry of the same name in the same place, when this is a skill of
    /// `.agents/skills` that has one ([`pair_claude`]; Settings shows one row for the two).
    pub also_in_claude: Option<ClaudeTwin>,
    /// Writer can change it with `skill_update`: a skill of `.agents/skills` in the vault or a
    /// project, with no link anywhere in its path. The one rule of `skills_store::plan_update`;
    /// the page only reads it.
    pub writable: bool,
    /// How a link sits in the path of its folder, `None` for a plain folder.
    pub linked: Option<LinkKind>,
    /// The folder once links are followed (vault-relative), set when `linked` is.
    pub real_dir: Option<String>,
    /// The folder as it is on disk once links are followed: what a chat is handed.
    #[serde(skip)]
    #[specta(skip)]
    pub target: Option<PathBuf>,
}

/// How a skill of `.agents/skills` relates to the `.claude/skills` entry of its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum TwinRelation {
    /// Both entries resolve to the same folder (one links to the other, or a whole `skills`
    /// folder is a link): one skill, so nothing to move or remove.
    Linked,
    /// Two folders with the same files.
    Same,
    /// Two folders that differ.
    Differs,
}

/// Where the link in a skill folder's path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub enum LinkKind {
    /// The skill's own folder is a link.
    Entry,
    /// A folder above it (`.agents/skills`) is a link.
    Folder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ClaudeTwin {
    /// The `.claude/skills` entry, as listed (vault-relative, or absolute in the home).
    pub dir: String,
    pub relation: TwinRelation,
    /// How a link sits in the `.claude` entry's path: its own folder, or `.claude/skills`.
    pub linked: Option<LinkKind>,
    /// What the validator found in the copy, filled when it differs (the other relations hold the
    /// same files, so the row's own findings are its findings).
    pub findings: Vec<Finding>,
}

/// The `.claude/skills` entry of the same name beside the `.agents/skills` folder `agents_dir`
/// (as listed: vault-relative or absolute): the one place that spells the pairing.
pub fn claude_twin_dir(agents_dir: &str) -> Option<String> {
    let (prefix, name) = agents_dir
        .rsplit_once(&format!("{AGENTS_DIR}/"))
        .filter(|(_, n)| !n.is_empty() && !n.contains('/'))?;
    Some(format!("{prefix}{CLAUDE_DIR}/{name}"))
}

impl DiskSkill {
    /// On and valid: what a chat may use of it (a native skill is loaded by the backend itself).
    pub fn loaded(&self) -> bool {
        self.enabled && !self.findings.iter().any(Finding::is_error)
    }

    /// Its run is guarded: it names secrets or folders of the home folder, so no silent trust
    /// covers it; the user approves the run, or allows the skill for the chat or the project (ADR 2026-12-09).
    pub fn guarded(&self) -> bool {
        !self.secrets.is_empty() || !self.folders.is_empty()
    }

    /// Writer hands it to a chat: a skill of Writer's storage that is on and valid.
    pub fn handed(&self) -> bool {
        !self.native
            && self.scope != "writer"
            && self.enabled
            && !self.findings.iter().any(Finding::is_error)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SkillsError {
    #[error("{0}")]
    Invalid(String),
}

impl From<VaultOpError> for SkillsError {
    fn from(e: VaultOpError) -> Self {
        SkillsError::Invalid(e.to_string())
    }
}

/// A skill name is a folder name the CLI could use as `/name`: ASCII letters, digits, `.`, `_`,
/// `-`, not starting with `.` or `-`. (What a folder must look like to be read at all; whether
/// the skill is valid is `skills_spec`'s.)
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_NAME_CHARS
        && !name.starts_with(['.', '-'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn one_line(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() > MAX_DESCRIPTION_CHARS {
        let cut: String = flat.chars().take(MAX_DESCRIPTION_CHARS - 1).collect();
        format!("{}…", cut.trim_end())
    } else {
        flat
    }
}

/// `name` and `description` from a `SKILL.md`'s YAML frontmatter, through the one parser
/// (`skills_spec::check`). Missing or broken frontmatter gives `(None, None)`; scalars of any YAML
/// style (plain, quoted, `>`, `|`) are flattened to one line.
pub fn parse_frontmatter(text: &str) -> (Option<String>, Option<String>) {
    match skills_spec::check("", text, true).parsed {
        Some(p) => (p.name, p.description.map(|d| one_line(&d))),
        None => (None, None),
    }
}

/// The text of a `SKILL.md`, up to one byte over the cap (so the validator can say "too large").
/// `path` has its links resolved ([`resolve`], which kept it inside its limit): one that appears
/// since is not followed.
fn read_capped(path: &Path) -> Option<String> {
    let buf = crate::open_folder::read_capped(path, MAX_SKILL_FILE_BYTES).ok()?;
    // A cut can land inside a UTF-8 sequence; the frontmatter is at the top and unaffected.
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// Canonical form of `p`, which must stay inside `limit` when one is given.
fn resolve(limit: Option<&Path>, p: &Path) -> Option<PathBuf> {
    let c = p.canonicalize().ok()?;
    match limit {
        Some(root) => c.starts_with(root).then_some(c),
        None => Some(c),
    }
}

fn rel(root: &Path, abs: &Path) -> Option<String> {
    let r = abs.strip_prefix(root).ok()?;
    let parts: Option<Vec<&str>> = r.components().map(|c| c.as_os_str().to_str()).collect();
    Some(parts?.join("/"))
}

/// What a scan is for: the places it reads and what it knows about switches.
#[derive(Clone, Copy)]
struct Scan<'a> {
    /// The vault root for vault and project folders (everything must stay inside it); `None` for
    /// the home.
    limit: Option<&'a Path>,
    scope: &'static str,
    /// The project folder of a `project` scan.
    project: Option<&'a str>,
    /// The switches, `None` when `.agents/skills` is not read at all (Skills is off).
    user: Option<&'a Switches>,
}

/// Reads the skills of `<base>/.claude/skills` and `<base>/.agents/skills`.
fn scan_dir(scan: Scan<'_>, base: &Path, out: &mut Vec<DiskSkill>) {
    let from = out.len();
    scan_folder(scan, &base.join(CLAUDE_DIR), true, out);
    if scan.user.is_some() {
        scan_folder(scan, &base.join(AGENTS_DIR), false, out);
        inherit_twin_switch(&mut out[from..]);
    }
}

/// One switch per pair: a `.claude/skills` skill whose same-place twin of `.agents/skills` exists
/// takes the twin's switch (the page writes the `.agents` key only, [`claude_twin_dir`] is the one
/// place that spells the pairing), so a pair that is off is refused at launch as one skill.
fn inherit_twin_switch(rows: &mut [DiskSkill]) {
    let twins: std::collections::HashMap<String, bool> = rows
        .iter()
        .filter(|s| !s.native)
        .filter_map(|s| Some((claude_twin_dir(&s.dir)?, s.enabled)))
        .collect();
    for s in rows.iter_mut().filter(|s| s.native) {
        if let Some(&on) = twins.get(&s.dir) {
            s.enabled = on;
        }
    }
}

/// Reads the skills of one folder of skill folders (`<dir>/<name>/SKILL.md`).
fn scan_folder(scan: Scan<'_>, folder: &Path, native: bool, out: &mut Vec<DiskSkill>) {
    let limit = scan.limit;
    let Some(dir) = resolve(limit, folder).filter(|d| d.is_dir()) else {
        return;
    };
    let Ok(entries) = fs::read_dir(&dir) else {
        return;
    };
    let mut names: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    names.sort();
    for dir_name in names.into_iter().take(MAX_ENTRIES_PER_DIR) {
        if out.len() >= MAX_SKILLS {
            return;
        }
        if !valid_name(&dir_name) {
            continue;
        }
        // The skill folder and its SKILL.md may be symlinks (inside the vault, for vault folders).
        let Some(skill_dir) = resolve(limit, &dir.join(&dir_name)).filter(|d| d.is_dir()) else {
            continue;
        };
        // `is_file` on the canonical path: a regular file, not a folder, socket or pipe.
        let Some(file) = resolve(limit, &skill_dir.join("SKILL.md")).filter(|f| f.is_file()) else {
            continue;
        };
        let Some(text) = read_capped(&file) else {
            continue;
        };
        let has_scripts = skill_dir.join("scripts").is_dir();
        let report = skills_spec::check(&dir_name, &text, has_scripts);
        let (name, description) = match &report.parsed {
            Some(p) => (p.name.clone(), p.description.as_deref().map(one_line)),
            None => (None, None),
        };
        // a skill of Writer's storage is its folder's name (the validator wants the two equal);
        // a native one keeps the lenient reading it always had
        let name = if native {
            name.filter(|n| valid_name(n))
                .unwrap_or_else(|| dir_name.clone())
        } else {
            dir_name.clone()
        };
        let (path, key) = match limit {
            Some(root) => {
                let Some(p) = rel(root, &file) else {
                    continue;
                };
                // the key of a switch is the folder where the skill is listed, links not followed:
                // a `.agents/skills` that is itself a link still keys its skills `.agents/skills/x`
                let Some(k) = rel(root, &folder.join(&dir_name)) else {
                    continue;
                };
                (p, k)
            }
            None => (
                file.to_string_lossy().into_owned(),
                folder.join(&dir_name).to_string_lossy().into_owned(),
            ),
        };
        // links in the path of the folder as listed (the rule of `skills_store::plan_update`)
        let linked = limit.and_then(|root| {
            let k = Path::new(&key);
            crate::skills_store::link_in_dir(root, &key).map(|l| {
                if l == k {
                    LinkKind::Entry
                } else {
                    LinkKind::Folder
                }
            })
        });
        let real_dir = limit
            .filter(|_| linked.is_some())
            .and_then(|root| crate::skills_store::real_dir_in(root, &key));
        let writable =
            !native && limit.is_some_and(|root| crate::skills_store::writable_dir(root, &key));
        // a `.claude/skills` skill has its switch too: Writer's Claude launch refuses it by name
        // when it is off (`native_refusals`); the bundle (`user: None`) is always on
        let enabled = scan.user.is_none_or(|sw| {
            !(if scan.scope == "global" {
                sw.global.contains(&name)
            } else {
                sw.vault.contains(&key)
            })
        });
        let parsed = report.parsed.unwrap_or_default();
        out.push(DiskSkill {
            invoke: name.clone(),
            name,
            description: description.unwrap_or_default(),
            scope: scan.scope,
            path,
            shadows: Vec::new(),
            dir: key,
            project: scan.project.map(str::to_string),
            native,
            enabled,
            findings: report.findings,
            held_back: None,
            secrets: parsed.secrets(),
            folders: parsed.folders(),
            has_scripts,
            agent_made: parsed.created_by_agent(),
            also_in_claude: None,
            writable,
            linked,
            real_dir,
            target: Some(skill_dir),
        });
    }
}

/// Writer's own skills, read from the bundle folder (`managed_skills::Bundle`, the same bounds
/// as every other read; the folder must stay inside itself, so a link out of it is skipped). The
/// `path` of an entry is the absolute path of its `SKILL.md`.
fn scan_bundle(bundle: &BundleSource<'_>, out: &mut Vec<DiskSkill>) {
    let Ok(real) = bundle.path.canonicalize() else {
        return;
    };
    let from = out.len();
    let scan = Scan {
        limit: Some(&real),
        scope: "writer",
        project: None,
        user: None,
    };
    scan_folder(scan, &real.join("skills"), true, out);
    for s in &mut out[from..] {
        s.path = real.join(&s.path).to_string_lossy().into_owned();
        s.dir = real.join(&s.dir).to_string_lossy().into_owned();
        if let Some(names) = bundle.names {
            s.invoke = names.skill_name(&s.name);
        }
        s.target = None;
    }
}

/// Writer's skill bundle as a chat's backend sees it: where it is and how the backend names its
/// skills.
pub struct BundleSource<'a> {
    pub path: &'a Path,
    /// How the chat's backend names a bundled skill; `None` for a caller that has no chat (the
    /// Settings list), where a skill is called by its name.
    pub names: Option<&'a dyn SkillsAdapter>,
}

/// Skills visible to a chat whose cwd is `project_path` (vault-relative) or the vault root, plus
/// the user's global ones when `home` is given and Writer's own when `bundle` is, de-duplicated
/// by name (Writer's over project over vault over global, `.claude` over `.agents`), sorted by
/// name. `root` must be canonical. Every user skill is on: [`list_skills_with`] takes the
/// switches.
pub fn list_skills(
    root: &Path,
    project_path: Option<&str>,
    home: Option<&Path>,
    bundle: Option<&BundleSource<'_>>,
) -> Result<Vec<DiskSkill>, SkillsError> {
    list_skills_with(root, project_path, home, bundle, Some(&Switches::default()))
}

/// [`list_skills`] with the switches of Writer's own storage: `Some` reads `.agents/skills` and
/// leaves out a skill that is off or has an error (a `.claude/skills` one is always listed: Claude
/// loads it itself); `None` is the Skills feature off, where only `.claude/skills` is read.
///
/// A skill of any other place with the name of a bundled one is left out (ADR 2026-12-01: the
/// bundle is Writer's, a copy in a vault is ignored in Writer's chats, whether Writer wrote it or
/// not): the bundled entry stands for it and lists its path in `shadows`.
pub fn list_skills_with(
    root: &Path,
    project_path: Option<&str>,
    home: Option<&Path>,
    bundle: Option<&BundleSource<'_>>,
    user: Option<&Switches>,
) -> Result<Vec<DiskSkill>, SkillsError> {
    let mut found = Vec::new();
    if let Some(bundle) = bundle {
        scan_bundle(bundle, &mut found);
    }
    if let Some(p) = project_path.map(str::trim).filter(|p| !p.is_empty()) {
        let confined = vault_ops::confine(root, p)?;
        if confined.abs.is_dir() {
            let scan = Scan {
                limit: Some(root),
                scope: "project",
                project: Some(p),
                user,
            };
            // the project as registered, not its resolved folder: a link in it is a link in the path
            scan_dir(scan, &root.join(p), &mut found);
        }
    }
    let vault = Scan {
        limit: Some(root),
        scope: "vault",
        project: None,
        user,
    };
    scan_dir(vault, root, &mut found);
    if let Some(home) = home {
        let global = Scan {
            limit: None,
            scope: "global",
            project: None,
            user,
        };
        scan_dir(global, home, &mut found);
    }
    // a skill that is off or invalid never takes the place of another of its name; with Skills off
    // (`user: None`) `.claude/skills` is read as it always was
    let switched = user.is_some();
    found.retain(|s| {
        s.scope == "writer"
            || if s.native {
                !switched || s.loaded()
            } else {
                s.handed()
            }
    });
    let mut out: Vec<DiskSkill> = Vec::new();
    let mut at: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for s in found {
        match at.get(&s.name.to_lowercase()) {
            Some(&i) if out[i].scope == "writer" => out[i].shadows.push(s.path),
            Some(_) => {}
            None => {
                at.insert(s.name.to_lowercase(), out.len());
                out.push(s);
            }
        }
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    Ok(out)
}

/// The skills of `list` (from [`list_skills_with`]) a chat is handed: the folders of Writer's
/// storage that are on and valid, and whose name is not a bundled one (`bundled`: the names in
/// Writer's bundle, which stand for any copy).
pub fn user_links(list: &[DiskSkill], bundled: &[String]) -> Vec<UserSkillLink> {
    list.iter()
        .filter(|s| s.handed() && !bundled.contains(&s.name))
        .filter_map(|s| {
            Some(UserSkillLink {
                name: s.name.clone(),
                dir: s.target.clone()?,
            })
        })
        .collect()
}

/// What a chat is handed of Writer's storage: the folder of links, and the global skills a
/// backend that loads `~/.agents/skills` by itself must be told to refuse.
#[derive(Debug, Default)]
pub struct UserSkillSet {
    /// `None` when no skill is on.
    pub folder: Option<crate::managed_skills::UserSkills>,
    /// Names of global skills of Writer's storage that are off or invalid, and that no handed
    /// skill (of another place) or bundled skill carries the name of: refusing the name would
    /// refuse that one too.
    pub denied: Vec<String>,
}

/// The names to refuse: the global skills of `list` that Writer does not hand over, minus the
/// names it does hand over (from any place) or bundles.
pub fn denied_globals(list: &[DiskSkill], bundled: &[String]) -> Vec<String> {
    let mut names: Vec<String> = list
        .iter()
        .filter(|s| s.scope == "global" && !s.native && !s.handed())
        .map(|s| s.name.clone())
        .filter(|n| !bundled.contains(n) && !list.iter().any(|o| o.handed() && o.name == *n))
        .collect();
    names.sort();
    names.dedup();
    names
}

/// What a backend that loads `.claude/skills` itself is told (ADR 2026-12-02 Addendum (3)).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Refusals {
    /// Names Writer does not hand over: the backend already loads a skill of the name (or refuses
    /// it), and a second copy would load twice or undo the refusal.
    pub unhanded: Vec<String>,
    /// Names the backend must refuse, as its launch says.
    pub denied: Vec<String>,
    /// For each refused name a native copy caused, what Settings says of a skill of Writer's
    /// storage with that name ([`fill_held_back`]).
    pub held_back: std::collections::BTreeMap<String, &'static str>,
}

const HELD_OFF: &str = "the .claude copy is off";
const HELD_INVALID: &str = "the .claude copy is invalid";
const HELD_NAME: &str = "its name cannot be refused";

fn sorted(mut v: Vec<String>) -> Vec<String> {
    v.sort();
    v.dedup();
    v
}

/// The native skills (`.claude/skills` of the vault, a project or the home) a launch refuses: off
/// or invalid, not a bundled name (the refusal would stop the bundle's skill too) and a name the
/// refusal can spell ([`valid_name`]: any other gets no refusal, and is not handed either).
fn refused_natives<'a>(
    all: &'a [DiskSkill],
    bundled: &'a [String],
) -> impl Iterator<Item = &'a DiskSkill> {
    all.iter()
        .filter(|s| s.native && s.scope != "writer" && !s.loaded() && !bundled.contains(&s.name))
}

/// For a backend that loads the vault's and the project's `.claude/skills` by itself and whose
/// refusal of a name stops every skill of that name (Claude, probed:
/// `agent/fixtures/claude-skill-deny-probe.json`). A native skill that is off or invalid is
/// refused by name, and no skill of that name is handed; a native one that is on is loaded once, by
/// the backend, so a skill of Writer's storage with its name is not handed. A bundled name is never
/// refused (the refusal would stop the bundle's skill too).
pub fn native_refusals(all: &[DiskSkill], bundled: &[String]) -> Refusals {
    let refused: Vec<&DiskSkill> = refused_natives(all, bundled).collect();
    let denied = sorted(
        refused
            .iter()
            .map(|s| s.name.clone())
            .filter(|n| valid_name(n))
            .collect(),
    );
    let held_back = refused
        .iter()
        .map(|s| {
            let why = if !valid_name(&s.name) {
                HELD_NAME
            } else if !s.enabled {
                HELD_OFF
            } else {
                HELD_INVALID
            };
            (s.name.clone(), why)
        })
        .collect();
    let loaded_here = all
        .iter()
        .filter(|s| s.native && s.scope != "writer" && s.loaded() && s.scope != "global")
        .map(|s| s.name.clone());
    Refusals {
        unhanded: sorted(
            loaded_here
                .chain(refused.iter().map(|s| s.name.clone()))
                .collect(),
        ),
        denied,
        held_back,
    }
}

/// For a backend that identifies skills by bare name (OpenCode): it hands everything and refuses
/// by permission rule, so only the names no handed or bundled skill carries are refused: the
/// global skills of Writer's storage it would load by itself ([`denied_globals`]) and the native
/// skills that are off or invalid.
pub fn name_keyed_refusals(all: &[DiskSkill], bundled: &[String]) -> Refusals {
    let natives = refused_natives(all, bundled)
        .map(|s| s.name.clone())
        .filter(|n| valid_name(n) && !all.iter().any(|o| o.handed() && o.name == *n));
    Refusals {
        unhanded: Vec::new(),
        denied: sorted(
            denied_globals(all, bundled)
                .into_iter()
                .chain(natives)
                .collect(),
        ),
        held_back: Default::default(),
    }
}

/// Marks what Settings says of a row a native copy holds back: a skill of Writer's storage that
/// is on and valid, whose name is refused ([`Refusals::held_back`]); and a native skill whose
/// name cannot be refused.
pub fn fill_held_back(rows: &mut [DiskSkill], refusals: &Refusals) {
    for s in rows.iter_mut().filter(|s| s.scope != "writer") {
        let counts = if s.native { !s.loaded() } else { s.handed() };
        if counts {
            s.held_back = refusals.held_back.get(&s.name).map(|w| (*w).to_string());
        }
    }
}

/// The folder of links a chat starting in `project` of the vault `root` is handed (ADR 2026-12-02):
/// the skills of Writer's storage that are on and valid, in `data_dir`, with a name no bundled
/// skill has, and the global skills to refuse. The one function `agent_start` and the tests share.
pub fn user_skills_folder(
    data_dir: &Path,
    root: &Path,
    project: Option<&str>,
    home: Option<&Path>,
    switches: &Switches,
    backend: &dyn SkillsAdapter,
) -> Result<UserSkillSet, String> {
    let bundled: Vec<String> = crate::managed_skills::Bundle::open(data_dir)
        .map(|b| b.skills().to_vec())
        .unwrap_or_default();
    let listed =
        list_skills_with(root, project, home, None, Some(switches)).map_err(|e| e.to_string())?;
    // every skill with its switch and findings (the listing above leaves the off and invalid ones
    // out), for the names to refuse
    let projects: Vec<String> = project.map(String::from).into_iter().collect();
    let all = inventory(root, &projects, home, None, switches).map_err(|e| e.to_string())?;
    let refusals = backend.refusals(&all, &bundled);
    let links: Vec<UserSkillLink> = user_links(&listed, &bundled)
        .into_iter()
        .filter(|l| !refusals.unhanded.contains(&l.name))
        .collect();
    Ok(UserSkillSet {
        folder: crate::managed_skills::ensure_user_skills(data_dir, &links)?,
        denied: refusals.denied,
    })
}

/// The user skills of a chat about to start (ADR 2026-12-02): what the Skills feature says is on, as
/// the folder of links the backend is handed, and the names it must refuse. Nothing
/// while the feature is off (nothing answers the point), when no skill is on, and when the folder
/// cannot be made (logged: the chat starts without them). `bundle_home` is where the bundle and the
/// folder live (`Host::skills_bundle_home`), `home` the user's home with the global skills, when it
/// can be read. Blocking: file IO.
pub fn chat_user_skills(
    sessions: &super::session::AgentSessions,
    bundle_home: &Path,
    root: &Path,
    project: Option<&str>,
    home: Option<&Path>,
    backend: Option<&str>,
) -> (Option<crate::managed_skills::UserSkills>, Vec<String>) {
    let none = (None, Vec::new());
    let Ok(backend) = sessions.backend_for(backend) else {
        return none;
    };
    let Some(switches) = sessions.points().ask(
        &super::api::USER_SKILLS,
        &super::api::UserSkillsAsk {
            root: root.to_path_buf(),
        },
    ) else {
        return none;
    };
    let Ok(root) = root.canonicalize() else {
        return none;
    };
    match user_skills_folder(
        bundle_home,
        &root,
        project,
        home,
        &switches,
        backend.skills(),
    ) {
        Ok(set) => {
            log::info!(
                "user skills handed to a chat: {}",
                set.folder.as_ref().map_or(0, |f| f.skills().len())
            );
            (set.folder, set.denied)
        }
        Err(_) => {
            // the error may name a path
            log::warn!("user skills: they could not be read, the chat starts without them");
            none
        }
    }
}

/// Gives the user skills of `list` the name their backend takes (`SkillsAdapter::user_skill_name`):
/// what the `/` menu inserts and matches the backend's own row by.
pub fn name_user_skills(list: &mut [DiskSkill], names: &dyn SkillsAdapter) {
    for s in list.iter_mut().filter(|s| s.handed()) {
        s.invoke = names.user_skill_name(&s.name);
    }
}

/// Every skill of the vault, the given projects and the home, with its switch and findings, none
/// left out and none de-duplicated: Settings > Skills (the bundled ones last). `root` must be
/// canonical.
pub fn inventory(
    root: &Path,
    projects: &[String],
    home: Option<&Path>,
    bundle: Option<&BundleSource<'_>>,
    switches: &Switches,
) -> Result<Vec<DiskSkill>, SkillsError> {
    let mut out = Vec::new();
    for p in projects {
        let confined = vault_ops::confine(root, p)?;
        if confined.abs.is_dir() {
            let scan = Scan {
                limit: Some(root),
                scope: "project",
                project: Some(p),
                user: Some(switches),
            };
            scan_dir(scan, &root.join(p), &mut out);
        }
    }
    let vault = Scan {
        limit: Some(root),
        scope: "vault",
        project: None,
        user: Some(switches),
    };
    scan_dir(vault, root, &mut out);
    if let Some(home) = home {
        let global = Scan {
            limit: None,
            scope: "global",
            project: None,
            user: Some(switches),
        };
        scan_dir(global, home, &mut out);
    }
    if let Some(bundle) = bundle {
        scan_bundle(bundle, &mut out);
    }
    Ok(out)
}

/// What the comparison of copies reads at most per tree: a skill is small, and a bigger one is
/// called different. Folders count as entries, so a tree of empty folders stops early.
const TWIN_MAX_ENTRIES: usize = 200;
const TWIN_MAX_BYTES: u64 = 4 * 1024 * 1024;
/// The bytes one inventory reads in all for comparing copies; past it a pair is `Differs`.
pub const TWIN_BUDGET: u64 = 16 * 1024 * 1024;

/// A tree's entries (relative path, is a folder, size), from metadata only. `None` for a link, a
/// special file, a tree over the caps or one that cannot be read.
fn list_tree(
    base: &Path,
    dir: &Path,
    out: &mut std::collections::BTreeMap<String, (bool, u64)>,
) -> Option<()> {
    for entry in fs::read_dir(dir).ok()? {
        let entry = entry.ok()?;
        let meta = fs::symlink_metadata(entry.path()).ok()?;
        let is_dir = meta.is_dir();
        if !is_dir && !meta.is_file() {
            // a link inside a skill is never followed: such a skill is not called the same
            return None;
        }
        if out.len() >= TWIN_MAX_ENTRIES {
            return None;
        }
        let size = if is_dir { 0 } else { meta.len() };
        out.insert(rel(base, &entry.path())?, (is_dir, size));
        if is_dir {
            list_tree(base, &entry.path(), out)?;
        }
    }
    Some(())
}

/// Whether two skill folders hold the same entries with the same bytes. Sizes and names are
/// compared first, from metadata; bytes are read only when those match, out of `budget` (one per
/// inventory). `false` for anything it cannot read in full or afford, so "same" is never a guess.
pub fn same_tree(a: &Path, b: &Path, budget: &mut u64) -> bool {
    let list = |p: &Path| {
        let mut m = std::collections::BTreeMap::new();
        list_tree(p, p, &mut m).map(|()| m)
    };
    let (Some(la), Some(lb)) = (list(a), list(b)) else {
        return false;
    };
    let total: u64 = la.values().map(|(_, n)| n).sum();
    if la != lb || total > TWIN_MAX_BYTES || total * 2 > *budget {
        return false;
    }
    *budget -= total * 2;
    la.iter().filter(|(_, (dir, _))| !dir).all(|(name, _)| {
        let read = |dir: &Path| crate::open_folder::read(&dir.join(name));
        matches!((read(a), read(b)), (Ok(x), Ok(y)) if x == y)
    })
}

/// How the skill folder `agents` relates to the `.claude/skills` entry `claude` (canonical
/// folders, links followed): the one folder, or two copies, the same or not.
pub fn relation(agents: &Path, claude: &Path, budget: &mut u64) -> TwinRelation {
    if agents == claude {
        TwinRelation::Linked
    } else if same_tree(agents, claude, budget) {
        TwinRelation::Same
    } else {
        TwinRelation::Differs
    }
}

/// Settings' one row per skill: a skill of `.agents/skills` that has a `.claude/skills` entry of
/// its name in the same place takes the entry's place, in `also_in_claude`, and the `.claude` row
/// leaves the list. The match is [`claude_twin_dir`] in the same place and project (a `.claude`
/// skill is read by its folder, whatever name its front matter gives). Links are judged on the
/// canonical folders the scan resolved inside the vault (`target`), so a link out of the vault
/// never got this far.
pub fn pair_claude(rows: Vec<DiskSkill>) -> Vec<DiskSkill> {
    let mut hidden = std::collections::HashSet::new();
    let mut paired = rows.clone();
    let mut budget = TWIN_BUDGET;
    for (i, own) in rows.iter().enumerate() {
        if own.native || own.scope == "writer" {
            continue;
        }
        let Some(want) = claude_twin_dir(&own.dir) else {
            continue;
        };
        let twin = rows.iter().enumerate().find(|(_, c)| {
            c.native && c.scope == own.scope && c.project == own.project && c.dir == want
        });
        if let Some((j, c)) = twin {
            if let (Some(a), Some(b)) = (&own.target, &c.target) {
                let relation = relation(a, b, &mut budget);
                paired[i].also_in_claude = Some(ClaudeTwin {
                    dir: c.dir.clone(),
                    linked: c.linked,
                    findings: if relation == TwinRelation::Differs {
                        c.findings.clone()
                    } else {
                        Vec::new()
                    },
                    relation,
                });
                hidden.insert(j);
            }
        }
    }
    paired
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !hidden.contains(i))
        .map(|(_, s)| s)
        .collect()
}

/// A native skill of the vault, on and valid, for the tests of the places that read refusals.
#[cfg(test)]
pub(crate) fn test_native(name: &str) -> DiskSkill {
    DiskSkill {
        name: name.into(),
        description: String::new(),
        scope: "vault",
        path: String::new(),
        invoke: name.into(),
        shadows: Vec::new(),
        dir: String::new(),
        project: None,
        native: true,
        enabled: true,
        findings: Vec::new(),
        held_back: None,
        secrets: Vec::new(),
        folders: Vec::new(),
        has_scripts: false,
        agent_made: false,
        also_in_claude: None,
        writable: false,
        linked: None,
        real_dir: None,
        target: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::claude_adapter::ClaudeAdapter;

    fn vault() -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().canonicalize().unwrap();
        (t, root)
    }

    fn skill(root: &Path, base: &str, name: &str, fm: &str) {
        let d = root.join(base).join(name);
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join("SKILL.md"), format!("---\n{fm}\n---\n\nbody\n")).unwrap();
    }

    #[test]
    fn frontmatter_name_and_description_in_every_yaml_style() {
        assert_eq!(
            parse_frontmatter("---\nname: a-b\ndescription: Does a thing.\n---\nx"),
            (Some("a-b".into()), Some("Does a thing.".into()))
        );
        assert_eq!(
            parse_frontmatter(
                "---\nname: \"q\"\ndescription: >\n  first line\n  second line\n---\n"
            ),
            (Some("q".into()), Some("first line second line".into()))
        );
        assert_eq!(
            parse_frontmatter("---\r\nname: crlf\r\ndescription: 'It''s fine'\r\n---\r\nbody"),
            (Some("crlf".into()), Some("It's fine".into()))
        );
        assert_eq!(parse_frontmatter("no frontmatter"), (None, None));
        assert_eq!(
            parse_frontmatter("---\nname: [unclosed\n---\n"),
            (None, None)
        );
        assert_eq!(parse_frontmatter("---\nname: x\n"), (None, None));
        let long = format!("---\ndescription: {}\n---\n", "w ".repeat(400));
        let d = parse_frontmatter(&long).1.unwrap();
        assert!(d.chars().count() <= MAX_DESCRIPTION_CHARS && d.ends_with('…'));
    }

    #[test]
    fn names_are_cli_safe() {
        for ok in ["writer-cli", "a", "v1.2", "snake_case"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", ".hidden", "-x", "a b", "a/b", "é", &"x".repeat(65)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn lists_both_dot_folders_of_the_vault_and_the_project() {
        let (_t, root) = vault();
        skill(
            &root,
            ".claude/skills",
            "writer-cli",
            "name: writer-cli\ndescription: CLI help",
        );
        skill(
            &root,
            ".agents/skills",
            "writer-search",
            "name: writer-search\ndescription: Search",
        );
        skill(
            &root,
            "Projects/Demo/.claude/skills",
            "local",
            "name: local\ndescription: Project only",
        );
        skill(
            &root,
            "Other/.claude/skills",
            "elsewhere",
            "name: elsewhere",
        );
        let got = list_skills(&root, Some("Projects/Demo"), None, None).unwrap();
        let names: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(
            names,
            vec![
                ("local", "project"),
                ("writer-cli", "vault"),
                ("writer-search", "vault")
            ]
        );
        assert_eq!(got[0].path, "Projects/Demo/.claude/skills/local/SKILL.md");
        assert_eq!(got[1].description, "CLI help");
        // Without a project only the vault's skills show.
        let vault_only = list_skills(&root, None, None, None).unwrap();
        assert_eq!(vault_only.len(), 2);
    }

    #[test]
    fn project_beats_vault_and_claude_beats_agents_for_the_same_name() {
        let (_t, root) = vault();
        skill(
            &root,
            ".claude/skills",
            "dup",
            "name: dup\ndescription: vault claude",
        );
        skill(
            &root,
            ".agents/skills",
            "dup",
            "name: dup\ndescription: vault agents",
        );
        skill(
            &root,
            "P/.agents/skills",
            "dup",
            "name: dup\ndescription: project agents",
        );
        let got = list_skills(&root, Some("P"), None, None).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].description, "project agents");
        let v = list_skills(&root, None, None, None).unwrap();
        assert_eq!(v[0].description, "vault claude");
    }

    #[test]
    fn folder_name_is_used_when_frontmatter_has_no_valid_name() {
        let (_t, root) = vault();
        skill(
            &root,
            ".claude/skills",
            "from-dir",
            "description: no name key",
        );
        skill(
            &root,
            ".claude/skills",
            "also-dir",
            "name: not valid!\ndescription: bad name",
        );
        // with Skills off `.claude/skills` is read leniently, as it always was
        let got = list_skills_with(&root, None, None, None, None).unwrap();
        assert_eq!(
            got.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["also-dir", "from-dir"]
        );
    }

    #[test]
    fn skips_folders_without_skill_md_and_invalid_folder_names() {
        let (_t, root) = vault();
        fs::create_dir_all(root.join(".claude/skills/empty")).unwrap();
        fs::create_dir_all(root.join(".claude/skills/.hidden")).unwrap();
        fs::write(root.join(".claude/skills/loose.md"), "x").unwrap();
        skill(&root, ".claude/skills", ".dot", "name: dot");
        assert!(list_skills(&root, None, None, None).unwrap().is_empty());
    }

    #[test]
    fn rejects_project_paths_that_leave_the_vault() {
        let (_t, root) = vault();
        assert!(list_skills(&root, Some("../outside"), None, None).is_err());
        assert!(list_skills(&root, Some("/etc"), None, None).is_err());
        assert!(list_skills(&root, Some(".git"), None, None).is_err());
        // A missing project folder is not an error: it just has no skills.
        assert!(list_skills(&root, Some("Nope"), None, None)
            .unwrap()
            .is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_out_of_the_vault_are_not_followed() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        let outside = tempfile::tempdir().unwrap();
        let out = outside.path().canonicalize().unwrap();
        // a whole skills folder, a skill folder and a SKILL.md pointing outside
        skill(&out, "skills", "evil", "name: evil\ndescription: outside");
        fs::create_dir_all(root.join("A/.claude")).unwrap();
        symlink(out.join("skills"), root.join("A/.claude/skills")).unwrap();
        fs::create_dir_all(root.join(".claude/skills")).unwrap();
        symlink(
            out.join("skills/evil"),
            root.join(".claude/skills/linked-dir"),
        )
        .unwrap();
        let d = root.join(".claude/skills/file-link");
        fs::create_dir_all(&d).unwrap();
        symlink(out.join("skills/evil/SKILL.md"), d.join("SKILL.md")).unwrap();
        assert!(list_skills(&root, Some("A"), None, None)
            .unwrap()
            .is_empty());
        // a project folder that is itself a symlink out is refused by confinement
        symlink(&out, root.join("Linked")).unwrap();
        assert!(list_skills(&root, Some("Linked"), None, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_inside_the_vault_work() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        skill(
            &root,
            "LLM-Agents/skills",
            "shared",
            "name: shared\ndescription: Linked in",
        );
        fs::create_dir_all(root.join(".claude/skills")).unwrap();
        symlink(
            root.join("LLM-Agents/skills/shared"),
            root.join(".claude/skills/shared"),
        )
        .unwrap();
        let got = list_skills(&root, None, None, None).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, "LLM-Agents/skills/shared/SKILL.md");
    }

    fn home_with(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
        let t = tempfile::tempdir().unwrap();
        let home = t.path().canonicalize().unwrap();
        for (rel, text) in files {
            let p = home.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
        (t, home)
    }

    #[test]
    fn global_skills_come_from_exactly_the_two_home_folders_and_rank_last() {
        let (_t, root) = vault();
        let (_h, home) = home_with(&[
            (
                ".claude/skills/g-claude/SKILL.md",
                "---\nname: g-claude\ndescription: Global one\n---\n",
            ),
            (
                ".agents/skills/g-agents/SKILL.md",
                "---\nname: g-agents\ndescription: In .agents\n---\n",
            ),
            (
                ".claude/skills/clash/SKILL.md",
                "---\nname: clash\ndescription: global clash\n---\n",
            ),
            // never opened or listed: settings, credentials, transcripts, other folders
            (".claude/settings.json", "{\"secret\":1}"),
            (".claude/.credentials.json", "{\"token\":\"x\"}"),
            (".claude/projects/p/SKILL.md", "---\nname: nope\n---\n"),
            (
                ".claude/plugins/x/skills/y/SKILL.md",
                "---\nname: plugin-skill\n---\n",
            ),
            (".other/skills/z/SKILL.md", "---\nname: other\n---\n"),
            (".claude/skills/not-a-skill.txt", "x"),
        ]);
        skill(
            &root,
            ".claude/skills",
            "clash",
            "name: clash\ndescription: vault clash",
        );
        let got = list_skills(&root, None, Some(&home), None).unwrap();
        let names: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(
            names,
            vec![
                ("clash", "vault"),
                ("g-agents", "global"),
                ("g-claude", "global")
            ]
        );
        let g = got.iter().find(|s| s.name == "g-claude").unwrap();
        assert_eq!(g.description, "Global one");
        assert!(
            g.path.starts_with(home.to_str().unwrap()) && g.path.ends_with("g-claude/SKILL.md")
        );
        // no home, no global skills
        assert_eq!(list_skills(&root, None, None, None).unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn global_symlinked_skills_resolve_but_skill_md_must_be_a_regular_file() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        let (_h, home) = home_with(&[]);
        let store = tempfile::tempdir().unwrap();
        let store = store.path().canonicalize().unwrap();
        skill(
            &store,
            "shared",
            "linked",
            "name: linked\ndescription: Elsewhere on disk",
        );
        fs::create_dir_all(home.join(".claude/skills")).unwrap();
        symlink(
            store.join("shared/linked"),
            home.join(".claude/skills/linked"),
        )
        .unwrap();
        // SKILL.md that is a directory, and one that is a symlink to a directory
        fs::create_dir_all(home.join(".claude/skills/dirmd/SKILL.md")).unwrap();
        fs::create_dir_all(home.join(".claude/skills/linkdir")).unwrap();
        symlink(&store, home.join(".claude/skills/linkdir/SKILL.md")).unwrap();
        // a dangling link is skipped, not an error
        symlink(store.join("missing"), home.join(".claude/skills/dangling")).unwrap();
        let got = list_skills(&root, None, Some(&home), None).unwrap();
        assert_eq!(
            got.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            vec!["linked"]
        );
    }

    #[test]
    fn bounds_the_scan() {
        let (_t, root) = vault();
        for i in 0..(MAX_SKILLS + 20) {
            skill(
                &root,
                ".claude/skills",
                &format!("s{i:04}"),
                "description: x",
            );
        }
        assert!(list_skills(&root, None, None, None).unwrap().len() <= MAX_SKILLS);
        // a huge SKILL.md is read only up to the cap and still parses its frontmatter
        let d = root.join(".agents/skills/big");
        fs::create_dir_all(&d).unwrap();
        let body = "y".repeat(2_000_000);
        fs::write(
            d.join("SKILL.md"),
            format!("---\nname: big\ndescription: ok\n---\n{body}"),
        )
        .unwrap();
        let text = read_capped(&d.join("SKILL.md")).unwrap();
        // one byte over the cap is read, so the validator can say "too large"
        assert!(text.len() as u64 <= MAX_SKILL_FILE_BYTES + 1);
        assert_eq!(parse_frontmatter(&text).0.as_deref(), Some("big"));
        // a 66 KB SKILL.md is still reported as too large by the inventory
        let d = root.join(".agents/skills/mid");
        fs::create_dir_all(&d).unwrap();
        fs::write(
            d.join("SKILL.md"),
            format!(
                "---\nname: mid\ndescription: ok\n---\n{}",
                "y".repeat(66 * 1024)
            ),
        )
        .unwrap();
        let text = read_capped(&d.join("SKILL.md")).unwrap();
        assert!(skills_spec::check("mid", &text, true)
            .findings
            .iter()
            .any(|f| f.code == "too-large"));
    }
    /// A backend that names a skill by its name (OpenCode's way).
    #[derive(Debug)]
    struct PlainNames;
    impl SkillsAdapter for PlainNames {
        fn launch_bundle(
            &self,
            _: &crate::managed_skills::Bundle,
        ) -> super::super::skills_wiring::SkillsLaunch {
            unreachable!("the list never launches")
        }
        fn skill_name(&self, name: &str) -> String {
            name.to_string()
        }
        fn launch_user_skills(
            &self,
            _: &crate::managed_skills::UserSkills,
        ) -> super::super::skills_wiring::SkillsLaunch {
            unreachable!("the list never launches")
        }
        fn user_skill_name(&self, name: &str) -> String {
            name.to_string()
        }
        fn refusals(&self, all: &[DiskSkill], bundled: &[String]) -> Refusals {
            name_keyed_refusals(all, bundled)
        }
    }

    fn src<'a>(path: &'a Path, names: &'a dyn SkillsAdapter) -> BundleSource<'a> {
        BundleSource {
            path,
            names: Some(names),
        }
    }

    /// A bundle folder as `managed_skills::ensure_bundle` writes it, with synthetic skills.
    fn bundle(dir: &Path, names: &[&str]) -> PathBuf {
        let root = dir.join("agent-skills/writer");
        for n in names {
            skill(
                &root,
                "skills",
                n,
                &format!("name: {n}\ndescription: Writer's {n}"),
            );
        }
        root
    }

    /// ADR 2026-12-01: a vault or project skill with a bundled skill's name (marked or not) is
    /// left out of the list; the bundled entry stands for it and says which copies it hides.
    #[test]
    fn a_bundled_skill_stands_for_the_vault_and_project_copies_of_its_name() {
        let (t, root) = vault();
        let data = t.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let bundle = bundle(&data, &["writer-cli", "writer-python"]);
        // an unmarked copy and a marked one, a project copy, and the user's own skill
        skill(
            &root,
            ".claude/skills",
            "writer-cli",
            "name: writer-cli\ndescription: mine",
        );
        skill(
            &root,
            ".agents/skills",
            "writer-cli",
            "name: writer-cli\ndescription: managed copy\nwriter-managed: true",
        );
        skill(
            &root,
            "P/.claude/skills",
            "writer-python",
            "name: writer-python\ndescription: project copy",
        );
        skill(
            &root,
            ".claude/skills",
            "mine",
            "name: mine\ndescription: mine",
        );
        let got = list_skills(&root, Some("P"), None, Some(&src(&bundle, &ClaudeAdapter))).unwrap();
        let rows: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(
            rows,
            [
                ("mine", "vault"),
                ("writer-cli", "writer"),
                ("writer-python", "writer")
            ]
        );
        let cli = &got[1];
        assert_eq!(cli.description, "Writer's writer-cli");
        assert!(
            Path::new(&cli.path).is_absolute() && cli.path.ends_with("skills/writer-cli/SKILL.md")
        );
        assert_eq!(
            cli.shadows,
            [
                ".claude/skills/writer-cli/SKILL.md",
                ".agents/skills/writer-cli/SKILL.md"
            ]
        );
        assert_eq!(got[2].shadows, ["P/.claude/skills/writer-python/SKILL.md"]);
        // the backend names the bundled ones; the rest is invoked by name
        assert_eq!(got[1].invoke, "writer:writer-cli");
        assert_eq!(got[0].invoke, "mine");
        let oc = list_skills(&root, Some("P"), None, Some(&src(&bundle, &PlainNames))).unwrap();
        assert_eq!(oc[1].invoke, "writer-cli");
        assert!(got[0].shadows.is_empty());
        // no bundle: nothing is shadowed, the vault copies are listed as before
        let plain = list_skills(&root, Some("P"), None, None).unwrap();
        assert!(plain
            .iter()
            .all(|s| s.scope != "writer" && s.shadows.is_empty()));
        assert_eq!(plain.len(), 3);
    }

    #[test]
    fn the_bundle_is_read_with_the_same_bounds_and_never_through_a_link_out_of_it() {
        let (t, root) = vault();
        let data = t.path().join("data");
        fs::create_dir_all(&data).unwrap();
        let bundle = bundle(&data, &["writer-cli"]);
        let outside = t.path().join("outside");
        skill(&outside, "x", "leak", "name: leak");
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.join("x/leak"), bundle.join("skills/leak")).unwrap();
        // a missing bundle is no skill and no error
        assert!(list_skills(
            &root,
            None,
            None,
            Some(&src(&data.join("nope"), &ClaudeAdapter))
        )
        .unwrap()
        .is_empty());
        let got = list_skills(&root, None, None, Some(&src(&bundle, &ClaudeAdapter))).unwrap();
        assert_eq!(
            got.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["writer-cli"]
        );
    }

    // ---- Writer's storage (ADR 2026-12-02): `.agents/skills`, the switches and the validator -------

    fn good(root: &Path, base: &str, name: &str) {
        skill(
            root,
            base,
            name,
            &format!("name: {name}\ndescription: Does a thing. Use when asked."),
        );
        fs::create_dir_all(root.join(base).join(name).join("scripts")).unwrap();
    }

    #[test]
    fn writer_storage_is_listed_only_while_the_feature_answers_and_native_skills_always() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "mine");
        good(&root, ".claude/skills", "native");
        // Skills off (no switches): `.agents/skills` is not read at all, `.claude/skills` is as it was
        let off = list_skills_with(&root, None, None, None, None).unwrap();
        assert_eq!(
            off.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
            ["native"]
        );
        assert!(off[0].native && off[0].enabled);
        let on = list_skills_with(&root, None, None, None, Some(&Switches::default())).unwrap();
        assert_eq!(
            on.iter()
                .map(|s| (s.name.as_str(), s.native))
                .collect::<Vec<_>>(),
            [("mine", false), ("native", true)]
        );
    }

    #[test]
    fn a_skill_that_is_off_or_invalid_is_not_listed_or_handed_and_never_shadows_another() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "on");
        good(&root, ".agents/skills", "off");
        skill(&root, ".agents/skills", "bad", "name: Bad\ndescription: x");
        skill(&root, ".agents/skills", "nodesc", "name: nodesc");
        // an invalid project skill does not hide the vault skill of its name
        good(&root, ".agents/skills", "dup");
        fs::create_dir_all(root.join("P")).unwrap();
        skill(&root, "P/.agents/skills", "dup", "name: dup");
        let mut sw = Switches::default();
        crate::skills_state::set_vault(&root, ".agents/skills/off", false).unwrap();
        sw.vault = crate::skills_state::read_vault(&root);
        let got = list_skills_with(&root, Some("P"), None, None, Some(&sw)).unwrap();
        let names: Vec<_> = got.iter().map(|s| (s.name.as_str(), s.scope)).collect();
        assert_eq!(names, [("dup", "vault"), ("on", "vault")]);
        let links = user_links(&got, &["on".to_string()]);
        assert_eq!(
            links.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
            ["dup"]
        );
        // the inventory keeps every one, with its switch and what the validator found
        let all = inventory(&root, &["P".to_string()], None, None, &sw).unwrap();
        let by = |n: &str, scope: &str| {
            all.iter()
                .find(|s| s.name == n && s.scope == scope)
                .unwrap()
        };
        assert!(!by("off", "vault").enabled && by("off", "vault").findings.is_empty());
        assert!(by("bad", "vault")
            .findings
            .iter()
            .any(|f| f.code == "name-chars"));
        assert!(by("nodesc", "vault")
            .findings
            .iter()
            .any(|f| f.code == "description-missing"));
        assert!(by("dup", "project").findings.iter().any(|f| f.is_error()));
        assert_eq!(by("dup", "project").project.as_deref(), Some("P"));
        assert!(!by("off", "vault").handed() && by("on", "vault").handed());
        assert_eq!(by("on", "vault").dir, ".agents/skills/on");
        assert!(by("on", "vault").has_scripts);
    }

    #[test]
    fn a_global_skill_is_switched_by_its_name_and_so_is_a_claude_one() {
        let (_t, root) = vault();
        let (_h, home) = home_with(&[
            (
                ".agents/skills/g/SKILL.md",
                "---\nname: g\ndescription: global one\n---\n",
            ),
            (
                ".claude/skills/n/SKILL.md",
                "---\nname: n\ndescription: native one\n---\n",
            ),
        ]);
        let mut sw = Switches::default();
        let all = |sw: &Switches| inventory(&root, &[], Some(&home), None, sw).unwrap();
        assert!(all(&sw).iter().all(|s| s.enabled));
        let data = tempfile::tempdir().unwrap();
        crate::skills_state::set_global(data.path(), "g", false).unwrap();
        crate::skills_state::set_global(data.path(), "n", false).unwrap();
        sw.global = crate::skills_state::read_global(data.path());
        let rows = all(&sw);
        let g = rows.iter().find(|s| s.name == "g").unwrap();
        let n = rows.iter().find(|s| s.name == "n").unwrap();
        assert!(!g.enabled && !n.enabled && n.native);
        assert!(g.dir.starts_with(home.to_str().unwrap()));
    }

    #[test]
    fn user_skills_take_the_backends_name_for_them() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "mine");
        good(&root, ".claude/skills", "native");
        let mut got = list_skills(&root, None, None, None).unwrap();
        name_user_skills(&mut got, &ClaudeAdapter);
        let invoke =
            |got: &[DiskSkill], n: &str| got.iter().find(|s| s.name == n).unwrap().invoke.clone();
        // Claude reaches Writer's storage through a plugin named `skills`; its own folder by name
        assert_eq!(invoke(&got, "mine"), "skills:mine");
        assert_eq!(invoke(&got, "native"), "native");
        name_user_skills(&mut got, &PlainNames);
        assert_eq!(invoke(&got, "mine"), "mine");
    }

    #[test]
    fn global_skills_that_are_off_or_invalid_are_denied_unless_a_handed_skill_has_the_name() {
        let (_t, root) = vault();
        let home = tempfile::tempdir().unwrap();
        let data = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let ok = "name: n\ndescription: fine";
        for n in ["off", "fine", "shared"] {
            skill(
                &home,
                ".agents/skills",
                n,
                &ok.replace("n\n", &format!("{n}\n")),
            );
        }
        skill(
            &home,
            ".agents/skills",
            "broken",
            "name: Broken\ndescription: x",
        );
        skill(
            &home,
            ".claude/skills",
            "native",
            "name: native\ndescription: x",
        );
        // a handed vault skill carries the name `shared`: refusing the name would refuse it too
        skill(
            &root,
            ".agents/skills",
            "shared",
            "name: shared\ndescription: x",
        );
        let mut sw = Switches::default();
        crate::skills_state::set_global(data.path(), "off", false).unwrap();
        crate::skills_state::set_global(data.path(), "shared", false).unwrap();
        sw.global = crate::skills_state::read_global(data.path());
        let set =
            user_skills_folder(data.path(), &root, None, Some(&home), &sw, &PlainNames).unwrap();
        // off and invalid are refused by name; a native skill cannot be switched, so it is not
        assert_eq!(set.denied, ["broken", "off"]);
        // what is handed: the vault's `shared`, and the global `fine`
        let handed = set.folder.unwrap();
        assert_eq!(handed.skills(), ["fine", "shared"]);
    }

    // ---- one row per skill: `.agents` over its `.claude` twin (ADR 2026-12-02, addendum 2) ----

    fn paired(root: &Path) -> Vec<DiskSkill> {
        pair_claude(inventory(root, &[], None, None, &Switches::default()).unwrap())
    }

    fn row<'a>(rows: &'a [DiskSkill], name: &str) -> &'a DiskSkill {
        rows.iter().find(|s| s.name == name).unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_skills_folder_linked_to_the_other_is_one_row_keyed_where_it_is_listed() {
        use std::os::unix::fs::symlink;
        for claude_is_link in [false, true] {
            let (_t, root) = vault();
            let (real, link) = if claude_is_link {
                (".agents/skills", ".claude/skills")
            } else {
                (".claude/skills", ".agents/skills")
            };
            good(&root, real, "one");
            good(&root, real, "two");
            fs::create_dir_all(root.join(link).parent().unwrap()).unwrap();
            symlink(root.join(real), root.join(link)).unwrap();
            // unpaired, the scan still keys each entry by the folder it was listed in
            let raw = inventory(&root, &[], None, None, &Switches::default()).unwrap();
            assert_eq!(raw.len(), 4);
            assert!(raw
                .iter()
                .any(|s| s.dir == ".agents/skills/one" && !s.native));
            assert!(raw
                .iter()
                .any(|s| s.dir == ".claude/skills/one" && s.native));
            let rows = paired(&root);
            assert_eq!(rows.len(), 2, "one row per skill");
            for name in ["one", "two"] {
                let r = row(&rows, name);
                assert!(!r.native, "the .agents row stays");
                assert_eq!(r.dir, format!(".agents/skills/{name}"));
                let twin = r.also_in_claude.as_ref().unwrap();
                assert_eq!(twin.relation, TwinRelation::Linked);
                assert_eq!(twin.dir, format!(".claude/skills/{name}"));
                // where the link is: `.claude/skills` itself, or the `.agents` side
                assert_eq!(
                    twin.linked,
                    claude_is_link.then_some(LinkKind::Folder),
                    "{name}"
                );
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_per_skill_link_either_way_is_one_row_and_a_link_out_of_the_vault_is_not_followed() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        good(&root, ".claude/skills", "real-claude");
        good(&root, ".agents/skills", "real-agents");
        fs::create_dir_all(root.join(".agents/skills")).unwrap();
        symlink(
            root.join(".claude/skills/real-claude"),
            root.join(".agents/skills/real-claude"),
        )
        .unwrap();
        symlink(
            root.join(".agents/skills/real-agents"),
            root.join(".claude/skills/real-agents"),
        )
        .unwrap();
        // a `.agents` link that leaves the vault is skipped, so its `.claude` copy stays a row
        let out = tempfile::tempdir().unwrap();
        skill(out.path(), "", "far", "name: far\ndescription: x");
        symlink(out.path().join("far"), root.join(".agents/skills/far")).unwrap();
        good(&root, ".claude/skills", "far");
        let rows = paired(&root);
        for n in ["real-claude", "real-agents"] {
            assert_eq!(
                row(&rows, n).also_in_claude.as_ref().unwrap().relation,
                TwinRelation::Linked
            );
        }
        assert_eq!(rows.iter().filter(|s| s.name == "real-claude").count(), 1);
        let far = row(&rows, "far");
        assert!(far.native && far.also_in_claude.is_none());
    }

    #[test]
    fn two_copies_are_one_row_saying_same_or_differs() {
        let (_t, root) = vault();
        for base in [".agents/skills", ".claude/skills"] {
            good(&root, base, "same");
            good(&root, base, "diff");
            fs::write(root.join(base).join("same/scripts/run.py"), "print(1)\n").unwrap();
        }
        fs::write(
            root.join(".claude/skills/diff/scripts/run.py"),
            "print(2)\n",
        )
        .unwrap();
        fs::write(
            root.join(".agents/skills/diff/scripts/run.py"),
            "print(1)\n",
        )
        .unwrap();
        // an extra file also makes them differ
        good(&root, ".agents/skills", "extra");
        good(&root, ".claude/skills", "extra");
        fs::write(root.join(".claude/skills/extra/notes.md"), "x").unwrap();
        // a `.claude` copy that differs and is broken keeps its findings on the one row
        good(&root, ".agents/skills", "broken");
        skill(
            &root,
            ".claude/skills",
            "broken",
            "name: Broken\ndescription: x",
        );
        // a `.claude` skill with no twin stays a row of its own
        good(&root, ".claude/skills", "alone");
        let rows = paired(&root);
        assert_eq!(rows.len(), 5);
        let twin = |n: &str| row(&rows, n).also_in_claude.clone().unwrap();
        assert!(twin("broken").findings.iter().any(|f| f.is_error()));
        assert_eq!(twin("broken").relation, TwinRelation::Differs);
        // the same copies carry no findings of their own twin
        assert!(twin("same").findings.is_empty() && twin("diff").findings.is_empty());
        let rel = |n: &str| row(&rows, n).also_in_claude.as_ref().map(|t| t.relation);
        assert_eq!(rel("same"), Some(TwinRelation::Same));
        assert_eq!(rel("diff"), Some(TwinRelation::Differs));
        assert_eq!(rel("extra"), Some(TwinRelation::Differs));
        assert!(row(&rows, "alone").native && rel("alone").is_none());
        // the survivors are the `.agents` rows, with their own switch key
        for n in ["same", "diff", "extra"] {
            assert_eq!(row(&rows, n).dir, format!(".agents/skills/{n}"));
            assert!(!row(&rows, n).native);
        }
    }

    #[test]
    fn a_project_pairs_with_its_own_claude_folder_only() {
        let (_t, root) = vault();
        good(&root, "P/.agents/skills", "x");
        good(&root, ".claude/skills", "x");
        fs::create_dir_all(root.join("P")).unwrap();
        let rows =
            pair_claude(inventory(&root, &["P".into()], None, None, &Switches::default()).unwrap());
        // the vault's `.claude` x is not the project's twin
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|s| s.also_in_claude.is_none()));
        good(&root, "P/.claude/skills", "x");
        let rows =
            pair_claude(inventory(&root, &["P".into()], None, None, &Switches::default()).unwrap());
        assert_eq!(rows.len(), 2);
        let p = rows.iter().find(|s| s.scope == "project").unwrap();
        assert_eq!(p.also_in_claude.as_ref().unwrap().dir, "P/.claude/skills/x");
    }

    #[test]
    fn the_switch_state_is_read_from_the_listed_folder() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "s");
        crate::skills_state::set_vault(&root, ".agents/skills/s", false).unwrap();
        let sw = Switches {
            vault: crate::skills_state::read_vault(&root),
            ..Default::default()
        };
        let rows = pair_claude(inventory(&root, &[], None, None, &sw).unwrap());
        assert!(!row(&rows, "s").enabled);
    }

    #[cfg(unix)]
    #[test]
    fn a_skill_is_writable_only_with_no_link_in_its_path_and_plan_update_agrees() {
        use crate::skills_store::{plan_update, Place, Update};
        use std::os::unix::fs::symlink;
        let update = |name: &str| Update {
            place: Place::Vault,
            name: name.into(),
            description: Some("new".into()),
            body: None,
            files: Default::default(),
            secrets: None,
            paths: None,
            network: None,
            timeout: None,
            skill_md: None,
            carried: None,
            based_on: Default::default(),
        };
        // a whole linked `.agents/skills`
        let (_t, root) = vault();
        good(&root, ".claude/skills", "x");
        fs::create_dir_all(root.join(".agents")).unwrap();
        symlink(root.join(".claude/skills"), root.join(".agents/skills")).unwrap();
        let rows = inventory(&root, &[], None, None, &Switches::default()).unwrap();
        let agents = rows.iter().find(|s| !s.native).unwrap();
        assert!(!agents.writable);
        assert_eq!(agents.linked, Some(LinkKind::Folder));
        assert_eq!(agents.real_dir.as_deref(), Some(".claude/skills/x"));
        assert!(plan_update(&root, &update("x")).is_err());
        // a per-skill link
        let (_t, root) = vault();
        good(&root, ".claude/skills", "y");
        fs::create_dir_all(root.join(".agents/skills")).unwrap();
        symlink(root.join(".claude/skills/y"), root.join(".agents/skills/y")).unwrap();
        let rows = inventory(&root, &[], None, None, &Switches::default()).unwrap();
        let y = rows.iter().find(|s| !s.native).unwrap();
        assert!(!y.writable && y.linked == Some(LinkKind::Entry));
        assert!(plan_update(&root, &update("y")).is_err());
        // a plain one is writable, a `.claude` one and a global one never are
        let (_t, root) = vault();
        good(&root, ".agents/skills", "z");
        good(&root, ".claude/skills", "c");
        let (_h, home) = home_with(&[(
            ".agents/skills/g/SKILL.md",
            "---\nname: g\ndescription: x\n---\n",
        )]);
        let rows = inventory(&root, &[], Some(&home), None, &Switches::default()).unwrap();
        let w = |n: &str| row(&rows, n).writable;
        assert!(w("z") && !w("c") && !w("g"));
        assert!(row(&rows, "z").linked.is_none() && row(&rows, "z").real_dir.is_none());
        assert!(plan_update(&root, &update("z")).is_ok());
    }

    #[test]
    fn a_tree_of_empty_folders_is_called_different_without_reading_anything() {
        let (_t, root) = vault();
        for base in [".agents/skills", ".claude/skills"] {
            good(&root, base, "deep");
            for i in 0..5000 {
                fs::create_dir_all(root.join(base).join("deep/d").join(i.to_string())).unwrap();
            }
        }
        let start = std::time::Instant::now();
        let rows = paired(&root);
        assert_eq!(
            row(&rows, "deep").also_in_claude.as_ref().unwrap().relation,
            TwinRelation::Differs
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // the byte budget of an inventory: once spent, equal copies are called different
        let mut plenty = TWIN_BUDGET;
        let mut tiny = 1;
        let x = root.join(".claude/skills/x");
        fs::create_dir_all(&x).unwrap();
        fs::write(x.join("f"), "abc").unwrap();
        let y = root.join(".agents/skills/x");
        fs::create_dir_all(&y).unwrap();
        fs::write(y.join("f"), "abc").unwrap();
        assert!(!same_tree(&x, &y, &mut tiny));
        assert!(same_tree(&x, &y, &mut plenty));
    }

    #[test]
    fn the_claude_twin_is_spelled_in_one_place() {
        assert_eq!(
            claude_twin_dir(".agents/skills/x").as_deref(),
            Some(".claude/skills/x")
        );
        assert_eq!(
            claude_twin_dir("P/.agents/skills/x").as_deref(),
            Some("P/.claude/skills/x")
        );
        assert_eq!(
            claude_twin_dir("/h/.agents/skills/x").as_deref(),
            Some("/h/.claude/skills/x")
        );
        assert_eq!(claude_twin_dir(".claude/skills/x"), None);
        assert_eq!(claude_twin_dir(".agents/skills/x/y"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_project_that_is_a_link_gives_writable_false_by_the_one_rule() {
        use std::os::unix::fs::symlink;
        let (_t, root) = vault();
        good(&root, "Real/.agents/skills", "x");
        symlink(root.join("Real"), root.join("P")).unwrap();
        good(&root, "Plain/.agents/skills", "y");
        let rows = inventory(
            &root,
            &["P".to_string(), "Plain".to_string()],
            None,
            None,
            &Switches::default(),
        )
        .unwrap();
        let x = rows
            .iter()
            .find(|s| s.name == "x" && s.scope == "project")
            .unwrap();
        // listed under the project as registered, where a link is in the path
        assert_eq!(x.dir, "P/.agents/skills/x");
        assert!(!x.writable && x.linked == Some(LinkKind::Folder));
        assert!(!crate::skills_store::writable_dir(&root, &x.dir));
        let y = rows.iter().find(|s| s.name == "y").unwrap();
        assert!(y.writable && crate::skills_store::writable_dir(&root, &y.dir));
    }

    fn native_on(name: &str) -> DiskSkill {
        test_native(name)
    }

    #[test]
    fn native_refusals_refuse_the_off_and_invalid_and_hand_nothing_a_native_one_already_loads() {
        let on = native_on("on");
        let mut off = native_on("off");
        off.enabled = false;
        let mut bad = native_on("bad");
        bad.findings = vec![Finding {
            severity: skills_spec::Severity::Error,
            code: "no-description",
            field: None,
            message: "needs a description".into(),
        }];
        let mut global_off = native_on("g-off");
        global_off.scope = "global";
        global_off.enabled = false;
        let mut global_on = native_on("g-on");
        global_on.scope = "global";
        let mut bundled_off = native_on("writer-cli");
        bundled_off.enabled = false;
        let mut handed = native_on("handed");
        handed.native = false;
        let all = [on, off, bad, global_off, global_on, bundled_off, handed];
        let r = native_refusals(&all, &["writer-cli".to_string()]);
        // refused by name, any place; a bundled name never (it would stop the bundle's skill too)
        assert_eq!(r.denied, ["bad", "g-off", "off"]);
        // not handed: what the vault's or the project's native folder loads, and what is refused;
        // a global native one does not stop a vault skill of its name from being handed
        assert_eq!(r.unhanded, ["bad", "g-off", "off", "on"]);
        // a backend that keys skills by bare name only refuses the globals it loads itself
        let g = name_keyed_refusals(&all, &["writer-cli".to_string()]);
        assert!(g.unhanded.is_empty());
    }

    fn off_switches(root: &Path, keys: &[&str]) -> Switches {
        for k in keys {
            crate::skills_state::set_vault(root, k, false).unwrap();
        }
        Switches {
            vault: crate::skills_state::read_vault(root),
            ..Default::default()
        }
    }

    #[test]
    fn a_native_entry_takes_the_switch_of_its_agents_twin_and_a_lone_one_has_its_own() {
        let (_t, root) = vault();
        for n in ["x", "solo"] {
            good(&root, ".claude/skills", n);
        }
        good(&root, ".agents/skills", "x");
        // the page writes the `.agents` key only
        let sw = off_switches(&root, &[".agents/skills/x"]);
        let rows = inventory(&root, &[], None, None, &sw).unwrap();
        let native = |n: &str| rows.iter().find(|s| s.native && s.name == n).unwrap();
        assert!(!native("x").enabled, "the pair is off as one");
        assert!(native("solo").enabled);
        assert_eq!(native_refusals(&rows, &[]).denied, ["x"]);
        // the lone native one has its own key
        let sw = off_switches(&root, &[".claude/skills/solo"]);
        let rows = inventory(&root, &[], None, None, &sw).unwrap();
        assert_eq!(native_refusals(&rows, &[]).denied, ["solo", "x"]);
        // and the listing leaves the off pair out whole
        let listed = list_skills_with(&root, None, None, None, Some(&sw)).unwrap();
        assert!(listed.iter().all(|s| s.name != "x" && s.name != "solo"));
    }

    #[cfg(unix)]
    #[test]
    fn a_linked_twin_is_switched_with_its_agents_skill() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "x");
        fs::create_dir_all(root.join(".claude")).unwrap();
        std::os::unix::fs::symlink("../.agents/skills", root.join(".claude/skills")).unwrap();
        let sw = off_switches(&root, &[".agents/skills/x"]);
        let rows = inventory(&root, &[], None, None, &sw).unwrap();
        assert_eq!(native_refusals(&rows, &[]).denied, ["x"]);
    }

    #[test]
    fn a_handed_skill_a_native_copy_refuses_says_why_and_an_unspellable_name_is_never_denied() {
        let (_t, root) = vault();
        good(&root, ".agents/skills", "x");
        // a `.claude` copy that is invalid (no description) refuses the name
        skill(&root, ".claude/skills", "x", "name: x");
        good(&root, ".agents/skills", "fine");
        let mut rows = inventory(&root, &[], None, None, &Switches::default()).unwrap();
        let r = native_refusals(&rows, &[]);
        assert_eq!(r.denied, ["x"]);
        fill_held_back(&mut rows, &r);
        let held = |n: &str, native: bool| {
            rows.iter()
                .find(|s| s.name == n && s.native == native)
                .unwrap()
                .held_back
                .clone()
        };
        assert_eq!(
            held("x", false).as_deref(),
            Some("the .claude copy is invalid")
        );
        assert_eq!(held("fine", false), None);
        // a native name the refusal cannot spell: no deny, not handed, its row says so
        let mut odd = test_native("a b)");
        odd.enabled = false;
        let r = native_refusals(&[odd.clone()], &[]);
        assert!(r.denied.is_empty());
        assert_eq!(r.unhanded, ["a b)"]);
        let mut rows = [odd];
        fill_held_back(&mut rows, &r);
        assert!(rows[0].held_back.is_some());
    }
}
