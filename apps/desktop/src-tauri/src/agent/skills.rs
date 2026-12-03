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
//! whether it is; `.claude/skills` is read by Claude itself whatever Writer says, so it is
//! **native**: always listed, its findings shown, never switched.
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
use std::io::Read;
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
    /// Lives in `.claude/skills`: Claude loads it itself and the switch cannot stop it.
    pub native: bool,
    /// The switch: on unless `.writer/skills.json` (or the device's file for a global skill) says
    /// off. Always true for a native or a bundled skill.
    pub enabled: bool,
    /// What the validator found (errors: not loaded; hints: loaded).
    pub findings: Vec<Finding>,
    /// The secrets it needs, by name (`metadata.writer-secrets`).
    pub secrets: Vec<String>,
    pub has_scripts: bool,
    /// `metadata.writer-created-by: agent`.
    pub agent_made: bool,
    /// The folder as it is on disk once links are followed: what a chat is handed.
    #[serde(skip)]
    #[specta(skip)]
    pub target: Option<PathBuf>,
}

impl DiskSkill {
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
fn read_capped(path: &Path) -> Option<String> {
    let mut buf = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_SKILL_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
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
    scan_folder(scan, &base.join(CLAUDE_DIR), true, out);
    if scan.user.is_some() {
        scan_folder(scan, &base.join(AGENTS_DIR), false, out);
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
                // the key of a switch is the folder where the skill is listed, links not followed
                let Some(k) = rel(root, &dir.join(&dir_name)) else {
                    continue;
                };
                (p, k)
            }
            None => (
                file.to_string_lossy().into_owned(),
                dir.join(&dir_name).to_string_lossy().into_owned(),
            ),
        };
        let enabled = native
            || scan.user.is_none_or(|sw| {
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
            secrets: parsed.secrets(),
            has_scripts,
            agent_made: parsed.created_by_agent(),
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
            scan_dir(scan, &confined.abs, &mut found);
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
    // a skill that is off or invalid never takes the place of another of its name
    found.retain(|s| s.native || s.scope == "writer" || s.handed());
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

/// The folder of links a chat starting in `project` of the vault `root` is handed (ADR 2026-12-02):
/// the skills of Writer's storage that are on and valid, in `data_dir`, with a name no bundled
/// skill has, and the global skills to refuse. The one function `agent_start` and the tests share.
pub fn user_skills_folder(
    data_dir: &Path,
    root: &Path,
    project: Option<&str>,
    home: Option<&Path>,
    switches: &Switches,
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
    Ok(UserSkillSet {
        folder: crate::managed_skills::ensure_user_skills(
            data_dir,
            &user_links(&listed, &bundled),
        )?,
        denied: denied_globals(&all, &bundled),
    })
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
            scan_dir(scan, &confined.abs, &mut out);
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
        let got = list_skills(&root, None, None, None).unwrap();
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
            "name: writer-python",
        );
        skill(&root, ".claude/skills", "mine", "name: mine");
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
    fn a_global_skill_is_switched_by_its_name_and_a_claude_one_cannot_be() {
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
        assert!(!g.enabled && n.enabled && n.native);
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
        let set = user_skills_folder(data.path(), &root, None, Some(&home), &sw).unwrap();
        // off and invalid are refused by name; a native skill cannot be switched, so it is not
        assert_eq!(set.denied, ["broken", "off"]);
        // what is handed: the vault's `shared`, and the global `fine`
        let handed = set.folder.unwrap();
        assert_eq!(handed.skills(), ["fine", "shared"]);
    }
}
