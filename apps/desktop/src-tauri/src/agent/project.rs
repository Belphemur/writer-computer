//! Agent projects (spec `SPECs/native-agent-spec.md` section 4; ADR "projects are vault folders
//! with project.md and AGENTS.md"). Tauri-free.
//!
//! A project is a vault folder holding `project.md` (Copilot-compatible `copilot-project-*`
//! frontmatter) and the project's own `AGENTS.md`. Everything here goes through
//! `vault_ops::confine` (path containment, `.obsidian`/`.git` refused, symlink escapes refused)
//! and `index::patch` (byte-minimal frontmatter edits: unknown keys, comments, key order and the
//! body survive every write). Files Writer did not ask to create are never touched, and an
//! existing `project.md`, `AGENTS.md` or `CLAUDE.md` is never overwritten.

use super::events::{NewProjectRequest, ProjectInfo, ProjectSource};
use crate::index::patch::{self, PatchError};
use crate::open_folder;
use crate::vault_ops::{self, VaultOpError};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub const PROJECT_FILE: &str = "project.md";
pub const AGENTS_FILE: &str = "AGENTS.md";
pub const CLAUDE_FILE: &str = "CLAUDE.md";
/// Where the dialog creates projects unless told otherwise.
pub const DEFAULT_PARENT: &str = "Projects";

pub const KEY_ID: &str = "copilot-project-id";
pub const KEY_NAME: &str = "copilot-project-name";
pub const KEY_DESCRIPTION: &str = "copilot-project-description";
pub const KEY_CREATED: &str = "copilot-project-created";
pub const KEY_LAST_USED: &str = "copilot-project-last-used";
pub const KEY_ARCHIVED: &str = "copilot-project-archived-at";
/// Where an archived project lived before the move (vault-relative folder), so Unarchive can put
/// it back. Writer's own key; Copilot ignores it.
pub const KEY_ARCHIVED_FROM: &str = "writer-project-archived-from";
/// The folder of the archive (core setting `files.archive-folder`, [`crate::archive`]) that
/// Archive moves a project into: `<archive folder>/Projects/<name>`.
pub const ARCHIVE_SUBFOLDER: &str = "Projects";
pub const KEY_INCLUSIONS: &str = "copilot-project-inclusions";
pub const KEY_EXCLUSIONS: &str = "copilot-project-exclusions";
pub const KEY_WEB_URLS: &str = "copilot-project-web-urls";
pub const KEY_YOUTUBE_URLS: &str = "copilot-project-youtube-urls";
pub const KEY_AGENT_MODE: &str = "writer-agent-mode";
/// The project's default agent backend id (`writer-project-agent`); a registered backend id.
pub const KEY_PROJECT_AGENT: &str = "writer-project-agent";
/// Warning recorded when a hand-written [`KEY_PROJECT_AGENT`] names no registered backend.
pub const PROJECT_AGENT_WARNING: &str = "writer-project-agent is not a registered agent backend";
pub const KEY_ICON: &str = "writer-project-icon";
pub const KEY_COLOR: &str = "writer-project-color";

#[derive(Deserialize)]
struct ProjectColors {
    /// Each also has a `dark` and a `light` value, read by the web theme applier only.
    colors: Vec<ProjectColorName>,
}

#[derive(serde::Deserialize)]
struct ProjectColorName {
    name: String,
}

/// The accent colors a project can have: `shared/project-colors.json`, the one list (the TS side
/// imports the same file and sets each `--project-color-<name>` token from its light/dark pair;
/// Rust needs the names only).
pub fn project_colors() -> &'static [String] {
    static COLORS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    COLORS.get_or_init(|| {
        serde_json::from_str::<ProjectColors>(include_str!("../../../shared/project-colors.json"))
            .expect("project-colors.json is malformed")
            .colors
            .into_iter()
            .map(|c| c.name)
            .collect()
    })
}

const MAX_ICON_CHARS: usize = 64;

/// A Hugeicons export name (`Rocket01Icon`). Rust cannot list the ~4,000 names, so it checks the
/// shape; the web side shows the default icon for a name the set does not have.
fn valid_icon(name: &str) -> bool {
    name.len() <= MAX_ICON_CHARS
        && name.len() > "Icon".len()
        && name.ends_with("Icon")
        && name.chars().all(|c| c.is_ascii_alphanumeric())
}

fn valid_color(name: &str) -> bool {
    project_colors().iter().any(|c| c == name)
}

/// Is `name` a registered agent backend id? The one registry (`features::registered_agent_backends`)
/// is the canonical list; a stale id still in a project file is ignored on read.
fn valid_project_agent(name: &str) -> bool {
    crate::features::registered_agent_backends()
        .iter()
        .any(|id| id == name)
}

/// `project.md` larger than this is not read (a project file is a few lines).
const MAX_PROJECT_MD_BYTES: u64 = 256 * 1024;
const MAX_NAME_CHARS: usize = 100;

/// Bounds of the folder walk behind [`list`] (the project UI's walk): a cheap walk of the
/// visible folders, so a huge vault still lists quickly. A walk cut short is logged and returned
/// as far as it got.
const MAX_DEPTH: usize = 10;
const MAX_DIRS: usize = 20_000;
pub(crate) const MAX_PROJECTS: usize = 500;

/// Bounds of the folder walk behind [`list_complete`] (the linked-skills rule, which must cover
/// every project): deliberately far above the UI walk's, since parsing a few thousand
/// `project.md` files is cheap. They stay cost bounds, not UI ones: a walk that hits them still
/// refuses (hiding nothing is no answer), but no realistic vault does.
const LINKED_MAX_DIRS: usize = 200_000;
pub(crate) const LINKED_MAX_PROJECTS: usize = 10_000;

#[derive(Debug, thiserror::Error)]
pub enum ProjectError {
    #[error("{0}")]
    Invalid(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("already exists: {0}")]
    Exists(String),
    #[error("{0}")]
    Io(String),
}

impl From<VaultOpError> for ProjectError {
    fn from(e: VaultOpError) -> Self {
        match e {
            VaultOpError::NotFound(m) => ProjectError::NotFound(m),
            VaultOpError::Invalid(m) | VaultOpError::Refused(m) => ProjectError::Invalid(m),
            VaultOpError::Io(m) => ProjectError::Io(m),
            VaultOpError::Patch(p) => ProjectError::Invalid(p.to_string()),
        }
    }
}

impl From<PatchError> for ProjectError {
    fn from(e: PatchError) -> Self {
        ProjectError::Invalid(e.to_string())
    }
}

impl From<std::io::Error> for ProjectError {
    fn from(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::NotFound {
            ProjectError::NotFound(e.to_string())
        } else {
            ProjectError::Io(e.to_string())
        }
    }
}

type Res<T> = Result<T, ProjectError>;

/// [`ProjectInfo`] (the shared contract) plus what the contract has no field for. Serialises as
/// a superset of `ProjectInfo`, so the typed client can read it as one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDetail {
    #[serde(flatten)]
    pub info: ProjectInfo,
    /// Entries of the inclusion/exclusion lists whose shape is not recognised (shown as warning
    /// rows, never dropped or rewritten).
    pub unsupported: Vec<String>,
    pub web_urls: Vec<String>,
    pub youtube_urls: Vec<String>,
    /// `writer-agent-mode` (`manual` or `acceptEdits`), when set.
    pub agent_mode: Option<String>,
    /// `writer-project-agent`: a registered agent backend id, when set and known.
    pub project_agent: Option<String>,
    /// `writer-project-icon`: a Hugeicons export name, when set and well formed.
    pub icon: Option<String>,
    /// `writer-project-color`: one of `shared/project-colors.json`, when set and known.
    pub color: Option<String>,
    /// Malformed values found in `project.md`.
    pub warnings: Vec<String>,
}

/// What a write did, for the dialog's confirmation line and for tests.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub struct WriteReport {
    pub project: ProjectDetail,
    pub created_project_md: bool,
    pub created_agents_md: bool,
    /// Keys added to an adopted `project.md` (existing keys are never changed).
    pub filled_keys: Vec<String>,
}

/// Partial update of `project.md`; only `Some` fields are written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct ProjectUpdate {
    pub name: Option<String>,
    pub description: Option<String>,
    pub inclusions: Option<Vec<String>>,
    pub exclusions: Option<Vec<String>>,
    pub web_urls: Option<Vec<String>>,
    pub youtube_urls: Option<Vec<String>>,
    /// `Some("")` removes the key.
    pub agent_mode: Option<String>,
    /// A registered agent backend id; `Some("")` removes the key.
    pub project_agent: Option<String>,
    /// A Hugeicons export name; `Some("")` removes the key.
    pub icon: Option<String>,
    /// A name from `shared/project-colors.json`; `Some("")` removes the key.
    pub color: Option<String>,
    pub touch_last_used: bool,
}

impl ProjectUpdate {
    /// Only the last-used time moves: bookkeeping Writer does when a chat starts, not an edit of
    /// the note (it must not move `project.md`'s `updated_at`, spec `SPECs/note-timestamps-spec.md`).
    /// Destructured whole, so a new field cannot be forgotten here.
    fn is_bookkeeping(&self) -> bool {
        let ProjectUpdate {
            name,
            description,
            inclusions,
            exclusions,
            web_urls,
            youtube_urls,
            agent_mode,
            project_agent,
            icon,
            color,
            touch_last_used,
        } = self;
        *touch_last_used
            && name.is_none()
            && description.is_none()
            && inclusions.is_none()
            && exclusions.is_none()
            && web_urls.is_none()
            && youtube_urls.is_none()
            && agent_mode.is_none()
            && project_agent.is_none()
            && icon.is_none()
            && color.is_none()
    }
}

/// Milliseconds since the epoch, the `now_ms` every project write takes.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

// -------------------------------------------------------------------------------------------
// Names and paths

/// Turn a user-typed project name into a folder name. Path separators are refused (the dialog
/// shows the error) rather than silently turned into nesting; characters that are illegal on
/// common file systems become `-`.
pub fn sanitize_name(name: &str) -> Res<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ProjectError::Invalid("the project needs a name".into()));
    }
    if name.contains(['/', '\\']) {
        return Err(ProjectError::Invalid(
            "a project name cannot contain / or \\ (use Location to choose a folder)".into(),
        ));
    }
    if name.chars().any(|c| c.is_control()) {
        return Err(ProjectError::Invalid(
            "a project name cannot contain control characters".into(),
        ));
    }
    let mut out = String::with_capacity(name.len());
    let mut last_space = false;
    for c in name.chars() {
        let c = if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') {
            '-'
        } else {
            c
        };
        if c.is_whitespace() {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    let out: String = out.chars().take(MAX_NAME_CHARS).collect();
    let out = out.trim().trim_end_matches('.').trim().to_string();
    if out.is_empty() || out.starts_with('.') {
        return Err(ProjectError::Invalid(
            "a project name cannot be empty or start with a dot (hidden folders are not indexed)"
                .into(),
        ));
    }
    Ok(out)
}

/// A folder the agent can use as a project is visible: Writer's index, sidebar and the
/// `writer` CLI skip dot segments, so a project there would never be listed.
fn reject_hidden(rel: &str) -> Res<()> {
    if vault_ops::has_hidden_segment(rel) {
        return Err(ProjectError::Invalid(format!(
            "{rel} is a hidden folder; projects live in visible vault folders"
        )));
    }
    Ok(())
}

/// Plain confinement for a project read, update or chat start: an in-vault link that stays
/// inside the vault is followed (like `fs_entry`); only escapes are refused (Decision 8 of
/// issue #120; moves/archive use [`confine_dir_no_link`]).
fn confine_dir(root: &Path, rel: &str) -> Res<vault_ops::Confined> {
    let c = vault_ops::confine(root, rel)?;
    reject_hidden(&c.rel)?;
    Ok(c)
}

/// The confinement of a project the caller is about to move or archive: a path that goes
/// through any symlink is refused even when it stays inside the vault.
fn confine_dir_no_link(root: &Path, rel: &str) -> Res<vault_ops::Confined> {
    let lexical = vault_ops::lexical_rel(root, rel)?;
    if let Some(link) = crate::fs_entry::symlink_in_path(root, Path::new(&lexical)) {
        return Err(ProjectError::Invalid(format!(
            "{rel} goes through the link {}, which Writer does not write through",
            link.display()
        )));
    }
    confine_dir(root, rel)
}

/// The CLI's working directory for a chat: the vault root, or a project folder verified to be
/// inside it (symlink escapes refused).
pub fn resolve_cwd(root: &Path, project_path: Option<&str>) -> Res<PathBuf> {
    let root = root.canonicalize()?;
    match project_path.map(str::trim).filter(|p| !p.is_empty()) {
        None => Ok(root),
        Some(p) => {
            let c = confine_dir(&root, p)?;
            if !c.abs.is_dir() {
                return Err(ProjectError::NotFound(format!("{} is not a folder", c.rel)));
            }
            Ok(c.abs)
        }
    }
}

// -------------------------------------------------------------------------------------------
// Context sources

/// Parse one `inclusions`/`exclusions` string (comma separated, spec 4.2). Entries of an
/// unrecognised shape are returned verbatim in the second list.
pub fn parse_sources(raw: &str) -> (Vec<ProjectSource>, Vec<String>) {
    let mut sources = Vec::new();
    let mut unsupported = Vec::new();
    for entry in raw.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        match parse_source(entry) {
            Some(s) => sources.push(s),
            None => unsupported.push(entry.to_string()),
        }
    }
    (sources, unsupported)
}

/// Copilot writes folder and note entries percent-encoded (`Management%2FEmployee/`,
/// `Weekly%20Sync.md`). Decodes every valid `%XX` escape; an entry without one, or whose decoded
/// bytes are not UTF-8, is returned unchanged. The file is never rewritten: `raw` keeps the
/// original text.
fn decode_percent(s: &str) -> std::borrow::Cow<'_, str> {
    let bytes = s.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    let mut changed = false;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                changed = true;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    if !changed {
        return s.into();
    }
    match String::from_utf8(out) {
        Ok(decoded) => decoded.into(),
        Err(_) => s.into(),
    }
}

fn safe_rel_path(p: &str) -> Option<String> {
    let p = p.trim().trim_start_matches("./");
    if p.is_empty() || p.starts_with('/') || p.contains('\\') {
        return None;
    }
    let segs: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    if segs.is_empty() || segs.iter().any(|s| *s == ".." || *s == ".") {
        return None;
    }
    Some(segs.join("/"))
}

fn parse_source(entry: &str) -> Option<ProjectSource> {
    let raw = entry.to_string();
    if let Some(tag) = entry.strip_prefix('#') {
        let tag = tag.trim();
        let ok = !tag.is_empty() && !tag.contains(char::is_whitespace);
        return ok.then(|| ProjectSource::Tag {
            tag: tag.to_string(),
            raw,
        });
    }
    if let Some(link) = crate::index::markdown::parse_whole_wikilink(entry) {
        // `[[Note|alias]]`, `[[Note#Heading]]`: the target is the note, never the alias or heading.
        let target = safe_rel_path(&decode_percent(&link.raw))?;
        let path = if target.to_ascii_lowercase().ends_with(".md") {
            target
        } else {
            format!("{target}.md")
        };
        return Some(ProjectSource::Note { path, raw });
    }
    let lower = entry.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(ProjectSource::Url {
            url: entry.to_string(),
            raw,
        });
    }
    if let Some((name, value)) = entry.split_once(':') {
        let name = name.trim();
        let name_ok = !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ' '));
        if name_ok {
            let value = value.trim();
            let value = (!value.is_empty() && value != "*").then(|| value.to_string());
            return Some(ProjectSource::Property {
                name: name.to_string(),
                value,
                raw,
            });
        }
        return None;
    }
    let is_folder_form = entry.ends_with('/');
    let path = safe_rel_path(&decode_percent(entry))?;
    let last = path.rsplit('/').next().unwrap_or("");
    if path.to_ascii_lowercase().ends_with(".md") && !is_folder_form {
        return Some(ProjectSource::Note { path, raw });
    }
    if is_folder_form || !last.contains('.') {
        return Some(ProjectSource::Folder { path, raw });
    }
    None
}

/// Newline- or comma-separated URLs; non-http(s) entries are dropped from the list (they stay in
/// the file untouched).
fn parse_urls(raw: &str) -> Vec<String> {
    raw.split(['\n', ','])
        .map(str::trim)
        .filter(|u| {
            let l = u.to_ascii_lowercase();
            l.starts_with("http://") || l.starts_with("https://")
        })
        .map(str::to_string)
        .collect()
}

// -------------------------------------------------------------------------------------------
// project.md parsing

fn props_map(text: &str) -> Result<HashMap<String, Json>, PatchError> {
    Ok(patch::read_properties(text)?
        .into_iter()
        .map(|p| (p.name, p.value))
        .collect())
}

/// Text of a property that may legitimately be a string, a number or (tolerated) a YAML list of
/// strings, which is joined with commas.
fn text_value(v: Option<&Json>) -> Option<String> {
    match v? {
        Json::String(s) => Some(s.clone()),
        Json::Number(n) => Some(n.to_string()),
        Json::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|i| i.as_str().map(str::to_string))
                .collect();
            Some(parts.join(","))
        }
        Json::Null => Some(String::new()),
        _ => None,
    }
}

fn ts_value(key: &str, v: Option<&Json>, warnings: &mut Vec<String>) -> Option<i64> {
    match v? {
        Json::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Json::String(s) if s.trim().is_empty() => None,
        Json::String(s) => match s.trim().parse::<i64>() {
            Ok(n) => Some(n),
            Err(_) => {
                warnings.push(format!("{key} is not a timestamp"));
                None
            }
        },
        Json::Null => None,
        _ => {
            warnings.push(format!("{key} is not a timestamp"));
            None
        }
    }
}

/// Parse `project.md` text. `None` when the file has no `copilot-project-id` (not a project).
/// Unparsable frontmatter is an error.
pub fn parse_project_md(
    text: &str,
    folder_rel: &str,
    folder_abs: &Path,
) -> Res<Option<ProjectDetail>> {
    let props = props_map(text)?;
    let Some(id) = text_value(props.get(KEY_ID)).filter(|s| !s.trim().is_empty()) else {
        return Ok(None);
    };
    let mut warnings = Vec::new();
    let folder_name = folder_rel.rsplit('/').next().unwrap_or(folder_rel);
    let name = text_value(props.get(KEY_NAME))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| folder_name.to_string());
    let description = text_value(props.get(KEY_DESCRIPTION)).unwrap_or_default();
    let (inclusions, mut unsupported) =
        parse_sources(&text_value(props.get(KEY_INCLUSIONS)).unwrap_or_default());
    let (exclusions, unsupported_ex) =
        parse_sources(&text_value(props.get(KEY_EXCLUSIONS)).unwrap_or_default());
    unsupported.extend(unsupported_ex);
    for key in [KEY_NAME, KEY_DESCRIPTION, KEY_INCLUSIONS, KEY_EXCLUSIONS] {
        if let Some(v) = props.get(key) {
            if text_value(Some(v)).is_none() {
                warnings.push(format!("{key} is not text"));
            }
        }
    }
    let agent_mode = text_value(props.get(KEY_AGENT_MODE))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    if let Some(m) = &agent_mode {
        if m != "manual" && m != "acceptEdits" {
            warnings.push(format!("{KEY_AGENT_MODE} must be manual or acceptEdits"));
        }
    }
    let project_agent = text_value(props.get(KEY_PROJECT_AGENT))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|id| {
            let ok = valid_project_agent(id);
            if !ok {
                warnings.push(PROJECT_AGENT_WARNING.to_string());
            }
            ok
        });
    let icon = text_value(props.get(KEY_ICON))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let icon = icon.filter(|i| {
        let ok = valid_icon(i);
        if !ok {
            warnings.push(format!("{KEY_ICON} is not an icon name"));
        }
        ok
    });
    let color = text_value(props.get(KEY_COLOR))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let color = color.filter(|c| {
        let ok = valid_color(c);
        if !ok {
            warnings.push(format!("{KEY_COLOR} is not one of the project colors"));
        }
        ok
    });
    let info = ProjectInfo {
        path: folder_rel.to_string(),
        id: id.trim().to_string(),
        name,
        description,
        created_at: ts_value(KEY_CREATED, props.get(KEY_CREATED), &mut warnings),
        last_used_at: ts_value(KEY_LAST_USED, props.get(KEY_LAST_USED), &mut warnings),
        archived_at: ts_value(KEY_ARCHIVED, props.get(KEY_ARCHIVED), &mut warnings),
        inclusions,
        exclusions,
        has_agents_md: is_file(&folder_abs.join(AGENTS_FILE)),
        has_claude_md: is_file(&folder_abs.join(CLAUDE_FILE)),
    };
    Ok(Some(ProjectDetail {
        info,
        unsupported,
        web_urls: parse_urls(&text_value(props.get(KEY_WEB_URLS)).unwrap_or_default()),
        youtube_urls: parse_urls(&text_value(props.get(KEY_YOUTUBE_URLS)).unwrap_or_default()),
        agent_mode,
        project_agent,
        icon,
        color,
        warnings,
    }))
}

fn is_file(p: &Path) -> bool {
    std::fs::symlink_metadata(p)
        .map(|m| m.is_file())
        .unwrap_or(false)
}

fn read_project_md(root: &Path, abs_folder: &Path) -> Res<Option<String>> {
    let file = abs_folder.join(PROJECT_FILE);
    match std::fs::metadata(&file) {
        Ok(m) if m.is_file() => {
            if m.len() > MAX_PROJECT_MD_BYTES {
                return Err(ProjectError::Invalid(format!(
                    "{PROJECT_FILE} is larger than {} KiB",
                    MAX_PROJECT_MD_BYTES / 1024
                )));
            }
            Ok(Some(vault_ops::read_text_in(root, &file)?))
        }
        Ok(_) => Err(ProjectError::Invalid(format!(
            "{PROJECT_FILE} exists but is not a file"
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Read the project in vault-relative folder `rel`.
pub fn read(root: &Path, rel: &str) -> Res<ProjectDetail> {
    let root = root.canonicalize()?;
    let c = confine_dir(&root, rel)?;
    if !c.abs.is_dir() {
        return Err(ProjectError::NotFound(format!("{} is not a folder", c.rel)));
    }
    let text = read_project_md(&root, &c.abs)?
        .ok_or_else(|| ProjectError::NotFound(format!("{} has no {PROJECT_FILE}", c.rel)))?;
    parse_project_md(&text, &c.rel, &c.abs)?
        .ok_or_else(|| ProjectError::NotFound(format!("{} is not a project (no {KEY_ID})", c.rel)))
}

// -------------------------------------------------------------------------------------------
// Discovery

/// Every project under `root`, found by a bounded walk of the visible folders (dot folders and
/// `node_modules` are skipped like the index does; symlinks are not followed). Copilot's own
/// `copilot/projects/*` are ordinary folders and are found too. Sorted by last use, then name.
/// The walk is cheap for the project UI: a walk cut short at its bounds is logged and returned as
/// far as it got. [`list_complete`] needs every project and so walks with its own much larger
/// bounds (`LINKED_MAX_DIRS`/`LINKED_MAX_PROJECTS`) and refuses one cut short instead.
pub fn list(root: &Path, include_archived: bool) -> Res<Vec<ProjectDetail>> {
    let (out, truncated) = list_within(root, include_archived, MAX_DIRS, MAX_PROJECTS)?;
    if truncated {
        log::warn!("{}", bounds_message(MAX_DIRS, MAX_PROJECTS));
    }
    Ok(out)
}

/// [`list`] that refuses a walk cut short at its folder or project bound: for a caller that must
/// not act on a list cut short (the sandbox's linked-skills rule). Its bounds are deliberately far
/// above [`list`]'s UI bounds (`LINKED_MAX_DIRS`/`LINKED_MAX_PROJECTS`), and a vault past them
/// refuses rather than hiding nothing. It follows `list`'s other rules: a folder it cannot read,
/// and anything deeper than `MAX_DEPTH`, is not looked in, and is no error.
pub fn list_complete(root: &Path, include_archived: bool) -> Res<Vec<ProjectDetail>> {
    let (out, truncated) =
        list_within(root, include_archived, LINKED_MAX_DIRS, LINKED_MAX_PROJECTS)?;
    if truncated {
        return Err(ProjectError::Invalid(bounds_message(
            LINKED_MAX_DIRS,
            LINKED_MAX_PROJECTS,
        )));
    }
    Ok(out)
}

/// What a walk cut short says: the bounds as the walk applies them (it stops past `max_dirs`
/// folders, or on finding `max_projects` with folders left to look in).
fn bounds_message(max_dirs: usize, max_projects: usize) -> String {
    format!(
        "project discovery stopped at its bounds: over {max_dirs} folders, or {max_projects} or more projects; dot folders and node_modules are skipped"
    )
}

/// The one bounded walk behind [`list`] and [`list_complete`]: the projects found and whether
/// the walk stopped before covering the vault. The caller passes the bounds its purpose needs:
/// `list`'s UI bounds or `list_complete`'s much larger linked-skills bounds.
fn list_within(
    root: &Path,
    include_archived: bool,
    max_dirs: usize,
    max_projects: usize,
) -> Res<(Vec<ProjectDetail>, bool)> {
    let root = root.canonicalize()?;
    let mut out: Vec<ProjectDetail> = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.clone(), String::new(), 0)];
    let mut dirs_seen = 0usize;
    let mut truncated = false;
    while let Some((dir, rel, depth)) = stack.pop() {
        dirs_seen += 1;
        if dirs_seen > max_dirs || out.len() >= max_projects {
            truncated = true;
            break;
        }
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut subdirs = Vec::new();
        let mut has_project_md = false;
        for entry in rd.flatten() {
            let Ok(ft) = entry.file_type() else { continue };
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if ft.is_dir() {
                if crate::vault_ops::is_hidden_name(&name) {
                    continue;
                }
                if depth < MAX_DEPTH {
                    let child_rel = if rel.is_empty() {
                        name.clone()
                    } else {
                        format!("{rel}/{name}")
                    };
                    subdirs.push((entry.path(), child_rel, depth + 1));
                }
            } else if ft.is_file() && name == PROJECT_FILE {
                has_project_md = true;
            }
        }
        if has_project_md && !rel.is_empty() {
            // A broken or foreign project.md is skipped, not fatal: one bad file must not hide
            // every other project.
            match read_project_md(&root, &dir).and_then(|t| match t {
                Some(t) => parse_project_md(&t, &rel, &dir),
                None => Ok(None),
            }) {
                Ok(Some(p)) => {
                    if include_archived || p.info.archived_at.is_none() {
                        out.push(p);
                    }
                }
                Ok(None) => {}
                Err(e) => log::warn!("skipping unreadable project file in a vault folder: {e}"),
            }
        }
        stack.extend(subdirs);
    }
    out.sort_by(|a, b| {
        b.info
            .last_used_at
            .unwrap_or(0)
            .cmp(&a.info.last_used_at.unwrap_or(0))
            .then_with(|| a.info.name.to_lowercase().cmp(&b.info.name.to_lowercase()))
            .then_with(|| a.info.path.cmp(&b.info.path))
    });
    Ok((out, truncated))
}

// -------------------------------------------------------------------------------------------
// Writing

/// Write `content` to `abs`, inside the vault, only if nothing is there (`vault_ops::create_note`).
/// Returns whether the file was created.
fn create_new_file(root: &Path, abs: &Path, content: &str) -> Res<bool> {
    let rel = crate::vault_events::rel_of(root, abs)
        .ok_or_else(|| ProjectError::Invalid("the project is outside the vault".into()))?;
    Ok(vault_ops::create_note(root, &rel, abs, content)?.is_some())
}

/// The `AGENTS.md` written when the user gave no instructions.
pub fn agents_md_template(name: &str) -> String {
    format!(
        "# {name}\n\nInstructions for the agent working in this project. Edit freely.\n\n- Goal:\n- Where to put new notes:\n- Conventions to follow:\n"
    )
}

fn agents_md_content(name: &str, instructions: &str) -> String {
    let t = instructions.trim();
    if t.is_empty() {
        agents_md_template(name)
    } else {
        format!("{t}\n")
    }
}

fn join_sources(items: &[String]) -> Res<String> {
    let mut parts = Vec::new();
    for i in items {
        let i = i.trim();
        if i.is_empty() {
            continue;
        }
        if i.contains(['\n', '\r']) {
            return Err(ProjectError::Invalid(
                "a context source cannot span lines".into(),
            ));
        }
        if i.contains(',') {
            return Err(ProjectError::Invalid(format!(
                "a context source cannot contain a comma: {i}"
            )));
        }
        parts.push(i);
    }
    Ok(parts.join(","))
}

fn single_line(label: &str, s: &str) -> Res<String> {
    let s = s.trim();
    if s.contains(['\n', '\r']) {
        return Err(ProjectError::Invalid(format!("{label} must be one line")));
    }
    Ok(s.to_string())
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

fn set(text: &str, key: &str, value: Json) -> Res<String> {
    Ok(patch::set_property(text, key, &value, None)?)
}

/// `text` without `key`; a key that is not there is not an error.
fn remove_key(text: &str, key: &str) -> Res<String> {
    match patch::remove_property(text, key) {
        Ok(t) => Ok(t),
        Err(PatchError::NotFound(_)) => Ok(text.to_string()),
        Err(e) => Err(e.into()),
    }
}

/// Set `key` to `value` when `valid`, remove it for the empty string, else refuse. Removing a key
/// that is not there is not an error.
fn set_or_remove(
    text: &str,
    key: &str,
    value: &str,
    valid: fn(&str) -> bool,
    expected: &str,
) -> Res<String> {
    if value.is_empty() {
        return remove_key(text, key);
    }
    if !valid(value) {
        return Err(ProjectError::Invalid(format!(
            "{key} must be {expected}, not {value}"
        )));
    }
    set(text, key, Json::from(value))
}

/// `project.md` text for a brand new project.
fn render_project_md(
    id: &str,
    name: &str,
    description: &str,
    inclusions: &str,
    now: i64,
) -> Res<String> {
    let mut t = String::new();
    t = set(&t, KEY_ID, Json::from(id))?;
    t = set(&t, KEY_NAME, Json::from(name))?;
    t = set(&t, KEY_DESCRIPTION, Json::from(description))?;
    t = set(&t, KEY_CREATED, Json::from(now))?;
    t = set(&t, KEY_LAST_USED, Json::from(now))?;
    if !inclusions.is_empty() {
        t = set(&t, KEY_INCLUSIONS, Json::from(inclusions))?;
    }
    t.push_str(&format!("\n# {name}\n"));
    Ok(t)
}

fn relative_join(parent: &str, name: &str) -> String {
    let parent = parent.trim().trim_matches('/');
    if parent.is_empty() {
        name.to_string()
    } else {
        format!("{parent}/{name}")
    }
}

/// Create a new project folder with `project.md` and `AGENTS.md`. The folder must not exist
/// (a duplicate name is an error, never a merge). On a failed write the folder it made is
/// removed again.
pub fn create(root: &Path, req: &NewProjectRequest, now_ms: i64) -> Res<WriteReport> {
    let root = root.canonicalize()?;
    let name = sanitize_name(&req.name)?;
    let description = single_line("the description", &req.description)?;
    let inclusions = join_sources(&req.inclusions)?;
    let parent = req
        .parent
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .unwrap_or(DEFAULT_PARENT);
    let rel = relative_join(parent, &name);
    let c = confine_dir(&root, &rel)?;
    if c.abs.exists() {
        return Err(ProjectError::Exists(format!(
            "{} already exists; pick another name or use Make project on that folder",
            c.rel
        )));
    }
    // `c.abs` has its links resolved: one put on the way since is an error in each step below
    vault_ops::create_parent(&c.abs)?;
    open_folder::create_dir(&c.abs).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            ProjectError::Exists(format!("{} already exists", c.rel))
        } else {
            e.into()
        }
    })?;
    let project_md = render_project_md(&new_id(), &name, &description, &inclusions, now_ms)?;
    let result = (|| -> Res<()> {
        if !create_new_file(&root, &c.abs.join(PROJECT_FILE), &project_md)? {
            return Err(ProjectError::Exists(PROJECT_FILE.into()));
        }
        create_new_file(
            &root,
            &c.abs.join(AGENTS_FILE),
            &agents_md_content(&name, &req.instructions),
        )?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = vault_ops::remove_file(&c.abs.join(PROJECT_FILE));
        let _ = vault_ops::remove_file(&c.abs.join(AGENTS_FILE));
        let _ = open_folder::remove_dir(&c.abs);
        return Err(e);
    }
    Ok(WriteReport {
        project: read(&root, &c.rel)?,
        created_project_md: true,
        created_agents_md: true,
        filled_keys: vec![],
    })
}

/// Options of [`make_with`]. `description` and `inclusions` are applied only to keys the folder's
/// `project.md` does not already have.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase", default)]
pub struct MakeOptions {
    pub create_agents_md: bool,
    /// Seeds a new `AGENTS.md`; empty means the template. Ignored when one exists.
    pub instructions: String,
    pub description: String,
    pub inclusions: Vec<String>,
}

/// [`make_with`] with defaults: template `AGENTS.md` when `create_agents_md`.
pub fn make(root: &Path, rel: &str, create_agents_md: bool, now_ms: i64) -> Res<WriteReport> {
    make_with(
        root,
        rel,
        &MakeOptions {
            create_agents_md,
            ..Default::default()
        },
        now_ms,
    )
}

/// "Make project" on an existing folder. Idempotent and never destructive:
///
/// - no `project.md`: it is written;
/// - a `project.md` without `copilot-project-id` (or missing name / created): only the missing
///   keys are added, the body and every other key stay byte-identical;
/// - a complete `project.md`: nothing is written;
/// - `AGENTS.md` is created only when absent and `create_agents_md` is set; an existing
///   `AGENTS.md` or `CLAUDE.md` is never touched.
pub fn make_with(root: &Path, rel: &str, opts: &MakeOptions, now_ms: i64) -> Res<WriteReport> {
    let root = root.canonicalize()?;
    let c = confine_dir(&root, rel)?;
    if !c.abs.is_dir() {
        return Err(ProjectError::NotFound(format!("{} is not a folder", c.rel)));
    }
    let description = single_line("the description", &opts.description)?;
    let inclusions = join_sources(&opts.inclusions)?;
    let folder_name = c.rel.rsplit('/').next().unwrap_or(&c.rel).to_string();
    let mut created_project_md = false;
    let mut filled_keys = Vec::new();
    let project_file = c.abs.join(PROJECT_FILE);
    match read_project_md(&root, &c.abs)? {
        None => {
            let text =
                render_project_md(&new_id(), &folder_name, &description, &inclusions, now_ms)?;
            if create_new_file(&root, &project_file, &text)? {
                created_project_md = true;
                filled_keys = vec![KEY_ID.into(), KEY_NAME.into(), KEY_CREATED.into()];
            }
        }
        Some(text) => {
            let props = props_map(&text)?;
            let present = |k: &str| {
                text_value(props.get(k))
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
            };
            let mut next = text.clone();
            let mut wanted: Vec<(&str, Json)> = vec![
                (KEY_ID, Json::from(new_id())),
                (KEY_NAME, Json::from(folder_name.clone())),
                (KEY_CREATED, Json::from(now_ms)),
            ];
            if !description.is_empty() {
                wanted.push((KEY_DESCRIPTION, Json::from(description.clone())));
            }
            if !inclusions.is_empty() {
                wanted.push((KEY_INCLUSIONS, Json::from(inclusions.clone())));
            }
            for (key, value) in wanted {
                if !present(key) {
                    next = set(&next, key, value)?;
                    filled_keys.push(key.to_string());
                }
            }
            if next != text {
                vault_ops::write_note_at(&root, &project_file, &next, vault_ops::Origin::Edit)?;
            }
        }
    }
    let mut created_agents = false;
    if opts.create_agents_md {
        let name = read(&root, &c.rel)
            .map(|d| d.info.name)
            .unwrap_or(folder_name);
        created_agents = create_new_file(
            &root,
            &c.abs.join(AGENTS_FILE),
            &agents_md_content(&name, &opts.instructions),
        )?;
    }
    Ok(WriteReport {
        project: read(&root, &c.rel)?,
        created_project_md,
        created_agents_md: created_agents,
        filled_keys,
    })
}

/// Apply a partial update to `project.md` (key-preserving patches). The project must already
/// be a project; use [`make`] to adopt a plain folder.
pub fn update(root: &Path, rel: &str, up: &ProjectUpdate, now_ms: i64) -> Res<ProjectDetail> {
    let root = root.canonicalize()?;
    let c = confine_dir(&root, rel)?;
    let text = read_project_md(&root, &c.abs)?
        .ok_or_else(|| ProjectError::NotFound(format!("{} has no {PROJECT_FILE}", c.rel)))?;
    if parse_project_md(&text, &c.rel, &c.abs)?.is_none() {
        return Err(ProjectError::NotFound(format!(
            "{} is not a project; use Make project first",
            c.rel
        )));
    }
    let mut next = text.clone();
    if let Some(n) = &up.name {
        let n = single_line("the name", n)?;
        if n.is_empty() {
            return Err(ProjectError::Invalid("the project needs a name".into()));
        }
        next = set(&next, KEY_NAME, Json::from(n))?;
    }
    if let Some(d) = &up.description {
        next = set(
            &next,
            KEY_DESCRIPTION,
            Json::from(single_line("the description", d)?),
        )?;
    }
    if let Some(i) = &up.inclusions {
        next = set(&next, KEY_INCLUSIONS, Json::from(join_sources(i)?))?;
    }
    if let Some(e) = &up.exclusions {
        next = set(&next, KEY_EXCLUSIONS, Json::from(join_sources(e)?))?;
    }
    if let Some(u) = &up.web_urls {
        next = set(&next, KEY_WEB_URLS, Json::from(join_sources(u)?))?;
    }
    if let Some(u) = &up.youtube_urls {
        next = set(&next, KEY_YOUTUBE_URLS, Json::from(join_sources(u)?))?;
    }
    if let Some(m) = &up.agent_mode {
        match m.as_str() {
            "" => next = remove_key(&next, KEY_AGENT_MODE)?,
            "manual" | "acceptEdits" => next = set(&next, KEY_AGENT_MODE, Json::from(m.as_str()))?,
            other => {
                return Err(ProjectError::Invalid(format!(
                    "agent mode must be manual or acceptEdits, not {other}"
                )))
            }
        }
    }
    if let Some(a) = &up.project_agent {
        next = set_or_remove(
            &next,
            KEY_PROJECT_AGENT,
            a,
            valid_project_agent,
            "a registered agent backend",
        )?;
    }
    if let Some(i) = &up.icon {
        next = set_or_remove(
            &next,
            KEY_ICON,
            i,
            valid_icon,
            "an icon name like Rocket01Icon",
        )?;
    }
    if let Some(c) = &up.color {
        next = set_or_remove(
            &next,
            KEY_COLOR,
            c,
            valid_color,
            "one of the project colors",
        )?;
    }
    if up.touch_last_used {
        next = set(&next, KEY_LAST_USED, Json::from(now_ms))?;
    }
    if next != text {
        let origin = if up.is_bookkeeping() {
            vault_ops::Origin::Mechanical
        } else {
            vault_ops::Origin::Edit
        };
        vault_ops::write_note_at(&root, &c.abs.join(PROJECT_FILE), &next, origin)?;
    }
    read(&root, &c.rel)
}

// -------------------------------------------------------------------------------------------
// Archive

/// Where Archive moves a project of the archive folder `archive_folder`: its `Projects`
/// subfolder. The one place that joins them.
fn archive_target(archive_folder: &str) -> String {
    format!("{archive_folder}/{ARCHIVE_SUBFOLDER}")
}

/// The one plan of Archive for the project folder `c_rel`: the folder it moves into, or `None`
/// when it is already inside the archive folder (Archive then only marks it). Refused when the
/// archive folder is inside the project (it would move into itself). Both [`archive`] and
/// [`archive_destination`] ask it, so the dialog never promises what Archive refuses.
fn archive_plan(c_rel: &str, archive_folder: &str) -> Res<Option<String>> {
    if crate::archive::within(c_rel, archive_folder) {
        return Ok(None);
    }
    if crate::archive::within(archive_folder, c_rel) {
        return Err(ProjectError::Invalid(format!(
            "the archive folder {archive_folder} is inside {c_rel}"
        )));
    }
    Ok(Some(archive_target(archive_folder)))
}

/// What Archive would do with the project in folder `rel`: [`archive_plan`]. What the Archive
/// dialog shows.
pub fn archive_destination(root: &Path, rel: &str, archive_folder: &str) -> Res<Option<String>> {
    let c = confine_dir_no_link(&root.canonicalize()?, rel)?;
    archive_plan(&c.rel, archive_folder)
}

/// `Projects/X` -> (`Projects`, `X`); a top-level folder has the empty parent.
fn split_folder(rel: &str) -> (String, String) {
    match rel.rsplit_once('/') {
        Some((parent, name)) => (parent.to_string(), name.to_string()),
        None => (String::new(), rel.to_string()),
    }
}

/// The one move of a project folder: write `next` over `project.md`, rename the whole folder
/// (chats, memory and all) to `<dest_parent>/<name>` (suffixed when taken, the parent created),
/// and put `project.md` back as it was if the move fails. Returns the new vault-relative path.
#[allow(clippy::too_many_arguments)] // the archive move's flat context, one line each
fn move_project(
    root: &Path,
    index: Option<&crate::index::Index>,
    from: &vault_ops::Confined,
    original: &str,
    next: &str,
    dest_parent: &str,
    name: &str,
    device: Option<&str>,
) -> Res<String> {
    let parent_abs = if dest_parent.is_empty() {
        root.to_path_buf()
    } else {
        confine_dir_no_link(root, dest_parent)?.abs
    };
    if parent_abs.starts_with(&from.abs) {
        return Err(ProjectError::Invalid(
            "a project cannot be moved into itself".into(),
        ));
    }
    let project_md = from.abs.join(PROJECT_FILE);
    vault_ops::write_note_at(root, &project_md, next, vault_ops::Origin::Edit)?;
    // the one move of a vault folder (`relocate`): links to the notes in it follow
    let moved = open_folder::Folder::make(&parent_abs)
        .map_err(ProjectError::from)
        .and_then(|_| {
            // the first of `name`, `name 2`, `name 3`… that nothing holds
            vault_ops::first_free(name, vault_ops::Numbering::FromTwo, |name| {
                let to = parent_abs.join(name);
                if vault_ops::taken(&to) {
                    return Ok(None);
                }
                crate::relocate::move_path_filtered(
                    root,
                    index,
                    crate::relocate::MoveScope::Strict,
                    &from.abs.to_string_lossy(),
                    &to.to_string_lossy(),
                    crate::relocate::LinkEdits::All(device),
                )?;
                Ok(Some(name.to_string()))
            })
        });
    match moved {
        Ok(name) if dest_parent.is_empty() => Ok(name),
        Ok(name) => Ok(format!("{dest_parent}/{name}")),
        Err(e) => {
            if let Err(restore) =
                vault_ops::write_note_at(root, &project_md, original, vault_ops::Origin::Mechanical)
            {
                log::error!("archive: could not restore project.md after a failed move: {restore}");
            }
            Err(e)
        }
    }
}

/// Archive (`archived = true`) or restore the project in folder `rel`. The one function behind
/// the app and the `writer project:archive` / `project:unarchive` commands (ADR "archive agent
/// projects by moving their folder"). `archive_folder` is the vault-relative archive folder
/// ([`crate::archive::resolve`]); a project is moved into its `Projects` subfolder.
///
/// Archive sets `copilot-project-archived-at` (the one "archived" test, also Copilot's) and
/// `writer-project-archived-from`, then moves the folder into `<archive folder>/Projects`; a
/// project already anywhere inside the archive folder is only flagged. Unarchive moves it back to `writer-project-archived-from`
/// (a project of the archive folder without that key goes to the vault root; one outside the
/// archive folder is only unflagged) and removes both keys. The caller makes sure no chat of the
/// project is running (`AgentSessions::stop_idle_in`). Returns the project at its new path.
pub fn archive(
    root: &Path,
    index: Option<&crate::index::Index>,
    rel: &str,
    archived: bool,
    archive_folder: &str,
    now_ms: i64,
    device: Option<&str>,
) -> Res<ProjectDetail> {
    let root = root.canonicalize()?;
    let c = confine_dir_no_link(&root, rel)?;
    let text = read_project_md(&root, &c.abs)?
        .ok_or_else(|| ProjectError::NotFound(format!("{} has no {PROJECT_FILE}", c.rel)))?;
    let detail = parse_project_md(&text, &c.rel, &c.abs)?
        .ok_or_else(|| ProjectError::NotFound(format!("{} is not a project", c.rel)))?;
    let in_archive = crate::archive::within(&c.rel, archive_folder);
    let name = c.rel.rsplit('/').next().unwrap_or(&c.rel).to_string();
    let (next, dest) = if archived {
        let mut next = text.clone();
        if detail.info.archived_at.is_none() {
            next = set(&next, KEY_ARCHIVED, Json::from(now_ms))?;
        }
        match archive_plan(&c.rel, archive_folder)? {
            None => (next, None),
            Some(target) => {
                let next = set(&next, KEY_ARCHIVED_FROM, Json::from(c.rel.clone()))?;
                (next, Some((target, name)))
            }
        }
    } else {
        let from = text_value(props_map(&text)?.get(KEY_ARCHIVED_FROM));
        let next = remove_key(&remove_key(&text, KEY_ARCHIVED)?, KEY_ARCHIVED_FROM)?;
        let dest = match from.as_deref().map(str::trim).filter(|f| !f.is_empty()) {
            // a recorded folder that is no longer a valid place falls back to the vault root
            Some(f) => Some(match confine_dir_no_link(&root, f) {
                Ok(t) => split_folder(&t.rel),
                Err(_) => (String::new(), name),
            }),
            None if in_archive => Some((String::new(), name)),
            None => None,
        };
        (next, dest)
    };
    let new_rel = match dest {
        Some((parent, name)) => {
            move_project(&root, index, &c, &text, &next, &parent, &name, device)?
        }
        None => {
            if next != text {
                vault_ops::write_note_at(
                    &root,
                    &c.abs.join(PROJECT_FILE),
                    &next,
                    vault_ops::Origin::Edit,
                )?;
            }
            c.rel.clone()
        }
    };
    read(&root, &new_rel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn vault() -> (TempDir, PathBuf) {
        let d = TempDir::new().unwrap();
        let r = d.path().canonicalize().unwrap();
        crate::vault_ops::keep_off_for_test(&r);
        (d, r)
    }

    fn req(name: &str) -> NewProjectRequest {
        NewProjectRequest {
            name: name.into(),
            parent: None,
            description: "A demo".into(),
            inclusions: vec!["Notes/".into(), "#client".into()],
            instructions: String::new(),
        }
    }

    const NOW: i64 = 1_796_000_000_000;

    #[test]
    fn create_writes_project_md_and_agents_md() {
        let (_d, root) = vault();
        let rep = create(&root, &req("Client X"), NOW).unwrap();
        assert_eq!(rep.project.info.path, "Projects/Client X");
        assert_eq!(rep.project.info.name, "Client X");
        assert_eq!(rep.project.info.description, "A demo");
        assert_eq!(rep.project.info.created_at, Some(NOW));
        assert!(rep.project.info.has_agents_md);
        assert!(!rep.project.info.id.is_empty());
        assert_eq!(rep.project.info.inclusions.len(), 2);
        let agents = std::fs::read_to_string(root.join("Projects/Client X/AGENTS.md")).unwrap();
        assert!(agents.starts_with("# Client X\n"));
        let md = std::fs::read_to_string(root.join("Projects/Client X/project.md")).unwrap();
        assert!(md.starts_with("---\n"));
        assert!(md.contains("copilot-project-id:"));
        assert!(
            md.contains("copilot-project-inclusions: \"Notes/,#client\"")
                || md.contains("copilot-project-inclusions: Notes/,#client")
        );
        // No stray temp files.
        let names: Vec<_> = std::fs::read_dir(root.join("Projects/Client X"))
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    #[test]
    fn create_uses_given_instructions_and_parent() {
        let (_d, root) = vault();
        let mut r = req("Plan");
        r.parent = Some("Work/Clients".into());
        r.instructions = "Always answer in French.\n\n".into();
        let rep = create(&root, &r, NOW).unwrap();
        assert_eq!(rep.project.info.path, "Work/Clients/Plan");
        let agents = std::fs::read_to_string(root.join("Work/Clients/Plan/AGENTS.md")).unwrap();
        assert_eq!(agents, "Always answer in French.\n");
    }

    #[test]
    fn duplicate_name_is_refused_and_leaves_the_folder_alone() {
        let (_d, root) = vault();
        create(&root, &req("Dup"), NOW).unwrap();
        let before = std::fs::read(root.join("Projects/Dup/AGENTS.md")).unwrap();
        let err = create(&root, &req("Dup"), NOW).unwrap_err();
        assert!(matches!(err, ProjectError::Exists(_)), "{err}");
        assert_eq!(
            std::fs::read(root.join("Projects/Dup/AGENTS.md")).unwrap(),
            before
        );
        // An existing plain folder of the same name is a duplicate too.
        std::fs::create_dir_all(root.join("Projects/Plain")).unwrap();
        assert!(matches!(
            create(&root, &req("Plain"), NOW).unwrap_err(),
            ProjectError::Exists(_)
        ));
    }

    #[test]
    fn name_sanitizing() {
        assert_eq!(sanitize_name("  My   Project ").unwrap(), "My Project");
        assert_eq!(sanitize_name("a:b*c?").unwrap(), "a-b-c-");
        assert_eq!(sanitize_name("end.").unwrap(), "end");
        assert!(sanitize_name("").is_err());
        assert!(sanitize_name("   ").is_err());
        assert!(sanitize_name("a/b").is_err());
        assert!(sanitize_name("a\\b").is_err());
        assert!(sanitize_name(".hidden").is_err());
        assert!(sanitize_name("..").is_err());
        assert!(sanitize_name("bad\nname").is_err());
        assert_eq!(
            sanitize_name(&"x".repeat(300)).unwrap().chars().count(),
            100
        );
    }

    #[test]
    fn traversal_and_protected_paths_are_refused() {
        let (_d, root) = vault();
        let mut r = req("Ok");
        r.parent = Some("../outside".into());
        assert!(create(&root, &r, NOW).is_err());
        // A leading slash means "from the vault root", never the file system root.
        r.parent = Some("/etc".into());
        create(&root, &r, NOW).unwrap();
        assert!(root.join("etc/Ok/project.md").exists());
        assert!(!Path::new("/etc/Ok").exists());
        r.parent = Some(".obsidian/plugins".into());
        assert!(create(&root, &r, NOW).is_err());
        r.parent = Some(".hidden".into());
        assert!(create(&root, &r, NOW).is_err());
        assert!(make(&root, "../x", true, NOW).is_err());
        assert!(make(&root, ".git", true, NOW).is_err());
        assert!(resolve_cwd(&root, Some("../x")).is_err());
        assert!(!root.parent().unwrap().join("outside").exists());
    }

    #[cfg(unix)]
    #[test]
    fn symlink_escape_is_refused() {
        let (_d, root) = vault();
        // a folder that is no vault: it must stay empty
        let _o = TempDir::new().unwrap();
        let outside = _o.path().canonicalize().unwrap();
        std::os::unix::fs::symlink(&outside, root.join("Link")).unwrap();
        let mut r = req("Escape");
        r.parent = Some("Link".into());
        assert!(create(&root, &r, NOW).is_err());
        assert!(make(&root, "Link", true, NOW).is_err());
        assert!(resolve_cwd(&root, Some("Link")).is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
    }

    /// Security review R9: the new project's folder became a link while its files were written: no
    /// file is made behind it, and cleaning up removes none of what is there.
    #[cfg(unix)]
    #[test]
    fn a_project_folder_swapped_for_a_link_costs_nothing_behind_it() {
        let (_d, root) = vault();
        let _o = TempDir::new().unwrap();
        let outside = _o.path().canonicalize().unwrap();
        for name in [PROJECT_FILE, "keep"] {
            std::fs::write(outside.join(name), "theirs").unwrap();
        }
        let (at, to) = (root.join("Projects/Swap"), outside.clone());
        crate::commands::fs::before_rename_hook(Some(Box::new(move |_| {
            if !at.is_symlink() {
                std::fs::rename(&at, at.with_file_name("Moved")).unwrap();
                std::os::unix::fs::symlink(&to, &at).unwrap();
            }
        })));
        let made = create(&root, &req("Swap"), NOW);
        crate::commands::fs::before_rename_hook(None);
        assert!(made.is_err());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 2);
        let kept = std::fs::read_to_string(outside.join(PROJECT_FILE)).unwrap();
        assert_eq!(kept, "theirs");
    }

    #[test]
    fn make_on_plain_folder_then_idempotent() {
        let (_d, root) = vault();
        std::fs::create_dir_all(root.join("Research/Topic")).unwrap();
        let rep = make(&root, "Research/Topic", true, NOW).unwrap();
        assert!(rep.created_project_md && rep.created_agents_md);
        assert_eq!(rep.project.info.name, "Topic");
        let md1 = std::fs::read(root.join("Research/Topic/project.md")).unwrap();
        let ag1 = std::fs::read(root.join("Research/Topic/AGENTS.md")).unwrap();
        let rep2 = make(&root, "Research/Topic", true, NOW + 5).unwrap();
        assert!(!rep2.created_project_md && !rep2.created_agents_md);
        assert!(rep2.filled_keys.is_empty());
        assert_eq!(rep2.project.info.id, rep.project.info.id);
        assert_eq!(
            std::fs::read(root.join("Research/Topic/project.md")).unwrap(),
            md1
        );
        assert_eq!(
            std::fs::read(root.join("Research/Topic/AGENTS.md")).unwrap(),
            ag1
        );
    }

    #[test]
    fn make_never_overwrites_agents_or_claude_md() {
        let (_d, root) = vault();
        let dir = root.join("Docs");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "my rules \u{e9}\r\n").unwrap();
        std::fs::write(dir.join("CLAUDE.md"), "claude rules").unwrap();
        let rep = make(&root, "Docs", true, NOW).unwrap();
        assert!(!rep.created_agents_md);
        assert!(rep.project.info.has_agents_md && rep.project.info.has_claude_md);
        assert_eq!(
            std::fs::read(dir.join("AGENTS.md")).unwrap(),
            "my rules \u{e9}\r\n".as_bytes()
        );
        assert_eq!(
            std::fs::read(dir.join("CLAUDE.md")).unwrap(),
            b"claude rules"
        );
    }

    #[test]
    fn make_without_agents_option_leaves_it_absent() {
        let (_d, root) = vault();
        std::fs::create_dir_all(root.join("F")).unwrap();
        let rep = make(&root, "F", false, NOW).unwrap();
        assert!(!rep.created_agents_md);
        assert!(!root.join("F/AGENTS.md").exists());
    }

    #[test]
    fn make_adopts_existing_project_md_and_fills_only_missing_keys() {
        let (_d, root) = vault();
        let dir = root.join("copilot/projects/Old");
        std::fs::create_dir_all(&dir).unwrap();
        let original = "---\r\n# my comment\r\nzeta: 1\r\ncopilot-project-description: 'keep me'\r\ntags: [a, b]\r\n---\r\nBody text stays.\r\n";
        std::fs::write(dir.join("project.md"), original).unwrap();
        let rep = make(&root, "copilot/projects/Old", false, NOW).unwrap();
        assert!(!rep.created_project_md);
        assert_eq!(
            rep.filled_keys,
            vec![
                KEY_ID.to_string(),
                KEY_NAME.to_string(),
                KEY_CREATED.to_string()
            ]
        );
        assert_eq!(rep.project.info.description, "keep me");
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        // Every original line is still there, byte for byte, in order.
        let mut cursor = 0;
        for line in original
            .split_inclusive("\r\n")
            .filter(|l| !l.starts_with("---"))
        {
            let at = after[cursor..]
                .find(line)
                .unwrap_or_else(|| panic!("lost {line:?} in {after:?}"));
            cursor += at + line.len();
        }
        assert!(after.ends_with("Body text stays.\r\n"));
    }

    #[test]
    fn make_with_applies_description_sources_and_instructions_without_overwriting() {
        let (_d, root) = vault();
        std::fs::create_dir_all(root.join("W")).unwrap();
        let rep = make_with(
            &root,
            "W",
            &MakeOptions {
                create_agents_md: true,
                instructions: "Use bullet points.".into(),
                description: "Work stuff".into(),
                inclusions: vec!["#work".into()],
            },
            NOW,
        )
        .unwrap();
        assert_eq!(rep.project.info.description, "Work stuff");
        assert_eq!(rep.project.info.inclusions.len(), 1);
        assert_eq!(
            std::fs::read_to_string(root.join("W/AGENTS.md")).unwrap(),
            "Use bullet points.\n"
        );
        // Second run with other values changes nothing.
        let md = std::fs::read(root.join("W/project.md")).unwrap();
        make_with(
            &root,
            "W",
            &MakeOptions {
                create_agents_md: true,
                instructions: "other".into(),
                description: "other".into(),
                inclusions: vec!["#other".into()],
            },
            NOW + 1,
        )
        .unwrap();
        assert_eq!(std::fs::read(root.join("W/project.md")).unwrap(), md);
        assert_eq!(
            std::fs::read_to_string(root.join("W/AGENTS.md")).unwrap(),
            "Use bullet points.\n"
        );
    }

    #[test]
    fn make_keeps_an_existing_id() {
        let (_d, root) = vault();
        let dir = root.join("P");
        std::fs::create_dir_all(&dir).unwrap();
        let text = "---\ncopilot-project-id: abc-123\ncopilot-project-name: Named\ncopilot-project-created: 5\n---\n";
        std::fs::write(dir.join("project.md"), text).unwrap();
        let rep = make(&root, "P", false, NOW).unwrap();
        assert!(rep.filled_keys.is_empty());
        assert_eq!(rep.project.info.id, "abc-123");
        assert_eq!(
            std::fs::read_to_string(dir.join("project.md")).unwrap(),
            text
        );
    }

    #[test]
    fn make_refuses_unparsable_frontmatter_without_touching_it() {
        let (_d, root) = vault();
        let dir = root.join("Bad");
        std::fs::create_dir_all(&dir).unwrap();
        let text = "---\nkey: [unclosed\nother: : :\n---\nbody\n";
        std::fs::write(dir.join("project.md"), text).unwrap();
        assert!(make(&root, "Bad", true, NOW).is_err());
        assert_eq!(
            std::fs::read_to_string(dir.join("project.md")).unwrap(),
            text
        );
        assert!(!dir.join("AGENTS.md").exists());
    }

    #[test]
    fn parses_a_copilot_shaped_project() {
        let (_d, root) = vault();
        let dir = root.join("copilot/projects/Alpha");
        std::fs::create_dir_all(&dir).unwrap();
        let text = "---\n\
copilot-project-id: proj_17abc\n\
copilot-project-name: Alpha\n\
copilot-project-description: First one\n\
copilot-project-created: 1700000000000\n\
copilot-project-last-used: 1700000005000\n\
copilot-project-archived-at: 1700000009000\n\
copilot-project-inclusions: \"Folder/Sub/, [[Some Note]], #tag/nested, status:open, kind:*, file.pdf\"\n\
copilot-project-exclusions: Folder/Sub/Private/\n\
copilot-project-web-urls: \"https://example.com/a\\nhttps://example.com/b\"\n\
copilot-project-youtube-urls: \"https://youtu.be/xyz\"\n\
custom: value\n---\nfree notes\n";
        std::fs::write(dir.join("project.md"), text).unwrap();
        let p = read(&root, "copilot/projects/Alpha").unwrap();
        assert_eq!(p.info.id, "proj_17abc");
        assert_eq!(p.info.last_used_at, Some(1_700_000_005_000));
        assert_eq!(p.info.archived_at, Some(1_700_000_009_000));
        assert_eq!(p.info.inclusions.len(), 5);
        assert!(
            matches!(&p.info.inclusions[0], ProjectSource::Folder { path, .. } if path == "Folder/Sub")
        );
        assert!(
            matches!(&p.info.inclusions[1], ProjectSource::Note { path, .. } if path == "Some Note.md")
        );
        assert!(
            matches!(&p.info.inclusions[2], ProjectSource::Tag { tag, .. } if tag == "tag/nested")
        );
        assert!(
            matches!(&p.info.inclusions[3], ProjectSource::Property { name, value: Some(v), .. } if name == "status" && v == "open")
        );
        assert!(matches!(
            &p.info.inclusions[4],
            ProjectSource::Property { value: None, .. }
        ));
        assert_eq!(p.unsupported, vec!["file.pdf".to_string()]);
        assert_eq!(p.youtube_urls, vec!["https://youtu.be/xyz".to_string()]);
        assert_eq!(p.web_urls.len(), 2);
        assert_eq!(p.info.exclusions.len(), 1);
        // list finds it, archived hidden by default
        assert!(list(&root, false).unwrap().is_empty());
        assert_eq!(list(&root, true).unwrap().len(), 1);
    }

    #[test]
    fn copilot_percent_encoded_sources_are_decoded() {
        let (s, u) = parse_sources(
            "Management%2FEmployee/, Meetings%2FRecurring%2FSRE%20Sync%2F2025/, Weekly%20Sync.md, 100%/, [[My%20Note]]",
        );
        assert!(u.is_empty());
        let paths: Vec<String> = s
            .iter()
            .map(|x| match x {
                ProjectSource::Folder { path, .. } | ProjectSource::Note { path, .. } => {
                    path.clone()
                }
                _ => String::new(),
            })
            .collect();
        assert_eq!(
            paths,
            [
                "Management/Employee",
                "Meetings/Recurring/SRE Sync/2025",
                "Weekly Sync.md",
                "100%",
                "My Note.md"
            ]
        );
        // The original text is kept for writes, and a decoded `..` is still refused.
        assert!(
            matches!(&s[0], ProjectSource::Folder { raw, .. } if raw == "Management%2FEmployee/")
        );
        let (s, u) = parse_sources("a%2F..%2Fb/");
        assert!(s.is_empty());
        assert_eq!(u.len(), 1);
        assert_eq!(decode_percent("%ZZ%4"), "%ZZ%4");
        assert_eq!(decode_percent("%FF"), "%FF");
    }

    #[test]
    fn source_shapes() {
        let (s, u) =
            parse_sources("a/b, ../etc, /abs, [[x/../y]], file.pdf, #, https://a.b/c, k:v");
        assert_eq!(s.len(), 3, "{s:?}");
        assert!(matches!(&s[0], ProjectSource::Folder { path, .. } if path == "a/b"));
        assert!(matches!(&s[1], ProjectSource::Url { .. }));
        assert!(matches!(&s[2], ProjectSource::Property { .. }));
        assert_eq!(u.len(), 5, "{u:?}");
    }

    #[test]
    fn icon_and_color_round_trip_and_leave_copilot_keys_alone() {
        let (_d, root) = vault();
        let dir = root.join("I");
        std::fs::create_dir_all(&dir).unwrap();
        let head = "---\ncopilot-project-id: id1\ncopilot-project-name: I\ncopilot-project-description: 'keep me'   # c\ncopilot-project-inclusions: \"Notes/,#client\"\n";
        std::fs::write(dir.join("project.md"), format!("{head}---\nbody\n")).unwrap();
        let up = ProjectUpdate {
            icon: Some("Rocket01Icon".into()),
            color: Some("blue".into()),
            ..Default::default()
        };
        let p = update(&root, "I", &up, NOW).unwrap();
        assert_eq!(p.icon.as_deref(), Some("Rocket01Icon"));
        assert_eq!(p.color.as_deref(), Some("blue"));
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(after.starts_with(head), "{after}");
        assert!(after.contains("writer-project-icon: Rocket01Icon"));
        assert!(after.contains("writer-project-color: blue"));
        assert!(after.ends_with("---\nbody\n"));
        // reset removes both keys and restores the original bytes
        let up = ProjectUpdate {
            icon: Some(String::new()),
            color: Some(String::new()),
            ..Default::default()
        };
        let p = update(&root, "I", &up, NOW).unwrap();
        assert_eq!((p.icon, p.color), (None, None));
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert_eq!(after, format!("{head}---\nbody\n"));
        // removing again is a no-op
        assert!(update(&root, "I", &up, NOW).is_ok());
    }

    #[test]
    fn unknown_color_and_bad_icon_are_rejected() {
        let (_d, root) = vault();
        create(&root, &req("Pick"), NOW).unwrap();
        for up in [
            ProjectUpdate {
                color: Some("#ff0000".into()),
                ..Default::default()
            },
            ProjectUpdate {
                color: Some("chartreuse".into()),
                ..Default::default()
            },
            ProjectUpdate {
                icon: Some("rocket".into()),
                ..Default::default()
            },
            ProjectUpdate {
                icon: Some("../Icon".into()),
                ..Default::default()
            },
        ] {
            assert!(matches!(
                update(&root, "Projects/Pick", &up, NOW),
                Err(ProjectError::Invalid(_))
            ));
        }
        let p = read(&root, "Projects/Pick").unwrap();
        assert_eq!((p.icon, p.color), (None, None));
    }

    #[test]
    fn a_hand_written_bad_value_is_a_warning_not_a_crash() {
        let text = "---\ncopilot-project-id: x\nwriter-project-color: chartreuse\nwriter-project-icon: nope\n---\n";
        let d = parse_project_md(text, "X", Path::new("/nonexistent"))
            .unwrap()
            .unwrap();
        assert_eq!((d.icon.as_deref(), d.color.as_deref()), (None, None));
        assert_eq!(d.warnings.len(), 2);
    }

    #[test]
    fn the_color_list_is_the_shared_one() {
        assert_eq!(project_colors().len(), 8);
        assert!(project_colors().iter().all(|c| valid_color(c)));
    }

    #[test]
    fn a_chat_start_does_not_move_the_projects_updated_at_but_an_edit_does() {
        let (_d, root) = vault();
        let dir = root.join("U");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::create_dir_all(root.join(".writer")).unwrap();
        std::fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        crate::note_stamp::forget_switch(&root);
        let text = "---\ncopilot-project-id: id1\ncopilot-project-name: U\ncreated_at: 2026-12-01T10:00:00Z\nupdated_at: 2026-12-10T09:00:00Z\n---\nbody\n";
        std::fs::write(dir.join("project.md"), text).unwrap();
        let touch = ProjectUpdate {
            touch_last_used: true,
            ..Default::default()
        };
        assert!(touch.is_bookkeeping());
        update(&root, "U", &touch, NOW).unwrap();
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(
            after.contains("updated_at: 2026-12-10T09:00:00Z"),
            "{after}"
        );
        assert!(
            after.contains(&NOW.to_string()),
            "the last-used time was written: {after}"
        );
        // a rename is an edit of the note: stamped
        let rename = ProjectUpdate {
            name: Some("V".into()),
            touch_last_used: true,
            ..Default::default()
        };
        assert!(!rename.is_bookkeeping());
        update(&root, "U", &rename, NOW + 1).unwrap();
        let edited = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(
            !edited.contains("updated_at: 2026-12-10T09:00:00Z"),
            "{edited}"
        );
    }

    #[test]
    fn update_round_trips_unknown_keys_and_body() {
        let (_d, root) = vault();
        let dir = root.join("U");
        std::fs::create_dir_all(&dir).unwrap();
        let text = "---\nextra: [1, 2]   # note\ncopilot-project-id: id1\ncopilot-project-name: U\n---\nbody\n";
        std::fs::write(dir.join("project.md"), text).unwrap();
        let up = ProjectUpdate {
            description: Some("Has: colon".into()),
            inclusions: Some(vec!["Notes/".into()]),
            agent_mode: Some("acceptEdits".into()),
            touch_last_used: true,
            ..Default::default()
        };
        let p = update(&root, "U", &up, NOW).unwrap();
        assert_eq!(p.info.description, "Has: colon");
        assert_eq!(p.agent_mode.as_deref(), Some("acceptEdits"));
        assert_eq!(p.info.last_used_at, Some(NOW));
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(after.contains("extra: [1, 2]   # note\n"));
        assert!(after.ends_with("---\nbody\n"));
        // removing the mode
        let up = ProjectUpdate {
            agent_mode: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(update(&root, "U", &up, NOW).unwrap().agent_mode, None);
        assert!(update(
            &root,
            "U",
            &ProjectUpdate {
                agent_mode: Some("bypassPermissions".into()),
                ..Default::default()
            },
            NOW
        )
        .is_err());
        assert!(update(
            &root,
            "U",
            &ProjectUpdate {
                inclusions: Some(vec!["a,b".into()]),
                ..Default::default()
            },
            NOW
        )
        .is_err());
    }

    #[test]
    fn project_agent_round_trips_keeps_unknown_keys_and_removes_on_empty() {
        let (_d, root) = vault();
        let dir = root.join("A");
        std::fs::create_dir_all(&dir).unwrap();
        let head = "---\nextra: [1, 2]   # keep\ncopilot-project-id: id1\ncopilot-project-name: A\ncustom: value\n";
        std::fs::write(
            dir.join("project.md"),
            format!("{head}writer-project-agent: claude\n---\nbody\n"),
        )
        .unwrap();
        let p = read(&root, "A").unwrap();
        assert_eq!(p.project_agent.as_deref(), Some("claude"));
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        // an unrelated update leaves the key and every other line byte-identical
        let up = ProjectUpdate {
            description: Some("Work".into()),
            ..Default::default()
        };
        let p = update(&root, "A", &up, NOW).unwrap();
        assert_eq!(p.project_agent.as_deref(), Some("claude"));
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(after.starts_with(head), "{after}");
        assert!(after.contains("writer-project-agent: claude\n"));
        assert!(after.ends_with("---\nbody\n"));
        // empty removes the key, exactly like writer-agent-mode
        let p = update(
            &root,
            "A",
            &ProjectUpdate {
                project_agent: Some(String::new()),
                ..Default::default()
            },
            NOW,
        )
        .unwrap();
        assert_eq!(p.project_agent, None);
        let after = std::fs::read_to_string(dir.join("project.md")).unwrap();
        assert!(!after.contains(KEY_PROJECT_AGENT));
        assert!(after.starts_with(head), "{after}");
        // a valid id writes back, an unknown one is refused
        assert!(update(
            &root,
            "A",
            &ProjectUpdate {
                project_agent: Some("nope".into()),
                ..Default::default()
            },
            NOW
        )
        .is_err());
        let p = update(
            &root,
            "A",
            &ProjectUpdate {
                project_agent: Some("claude".into()),
                ..Default::default()
            },
            NOW,
        )
        .unwrap();
        assert_eq!(p.project_agent.as_deref(), Some("claude"));
    }

    #[test]
    fn an_unknown_project_agent_is_ignored_with_a_warning() {
        let text = "---\ncopilot-project-id: x\nwriter-project-agent: nope\n---\n";
        let d = parse_project_md(text, "X", Path::new("/nonexistent"))
            .unwrap()
            .unwrap();
        assert_eq!(d.project_agent, None);
        assert_eq!(d.warnings, vec![PROJECT_AGENT_WARNING.to_string()]);
        // a known registered backend is kept without a warning
        let text = "---\ncopilot-project-id: x\nwriter-project-agent: claude\n---\n";
        let d = parse_project_md(text, "X", Path::new("/nonexistent"))
            .unwrap()
            .unwrap();
        assert_eq!(d.project_agent.as_deref(), Some("claude"));
        assert!(d.warnings.is_empty());
    }

    const ARCH: &str = crate::archive::DEFAULT_FOLDER;

    fn archive_to_default(root: &Path, rel: &str, archived: bool, now: i64) -> Res<ProjectDetail> {
        archive(root, None, rel, archived, ARCH, now, None)
    }

    fn read_md(root: &Path, rel: &str) -> String {
        std::fs::read_to_string(root.join(rel).join(PROJECT_FILE)).unwrap()
    }

    #[test]
    fn archive_moves_the_folder_and_flags_it_and_unarchive_brings_it_back() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        std::fs::create_dir_all(root.join("Projects/Arc/.chats")).unwrap();
        std::fs::write(root.join("Projects/Arc/.chats/c.md"), "chat").unwrap();
        std::fs::write(root.join("Projects/Arc/Note.md"), "note").unwrap();

        let p = archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap();
        assert_eq!(p.info.path, "Archive/Projects/Arc");
        assert_eq!(p.info.archived_at, Some(NOW + 1));
        assert!(!root.join("Projects/Arc").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("Archive/Projects/Arc/.chats/c.md")).unwrap(),
            "chat"
        );
        assert!(root.join("Archive/Projects/Arc/Note.md").is_file());
        let md = read_md(&root, "Archive/Projects/Arc");
        assert!(md.contains("writer-project-archived-from: Projects/Arc"));
        assert!(md.contains("copilot-project-archived-at: 1796000000001"));
        assert!(list(&root, false).unwrap().is_empty());
        assert_eq!(list(&root, true).unwrap().len(), 1);

        let p = archive_to_default(&root, "Archive/Projects/Arc", false, NOW + 2).unwrap();
        assert_eq!(p.info.path, "Projects/Arc");
        assert_eq!(p.info.archived_at, None);
        assert!(!root.join("Archive/Projects/Arc").exists());
        assert!(root.join("Projects/Arc/.chats/c.md").is_file());
        let md = read_md(&root, "Projects/Arc");
        assert!(!md.contains("archived"));
        assert_eq!(list(&root, false).unwrap().len(), 1);
    }

    #[test]
    fn archive_keeps_unknown_frontmatter_and_the_body() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        let path = root.join("Projects/Arc/project.md");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, text.replacen("---\n", "---\nmine: 1 # keep\n", 1)).unwrap();
        archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap();
        archive_to_default(&root, "Archive/Projects/Arc", false, NOW + 2).unwrap();
        assert!(read_md(&root, "Projects/Arc").contains("mine: 1 # keep"));
    }

    #[test]
    fn a_taken_name_gets_a_numeric_suffix_on_both_sides() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        // the archive already holds an "Arc"
        std::fs::create_dir_all(root.join("Archive/Projects/Arc")).unwrap();
        std::fs::write(root.join("Archive/Projects/Arc/keep.md"), "old").unwrap();
        let p = archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap();
        assert_eq!(p.info.path, "Archive/Projects/Arc 2");
        assert_eq!(
            std::fs::read_to_string(root.join("Archive/Projects/Arc/keep.md")).unwrap(),
            "old"
        );
        // the original folder name is taken again when restoring
        std::fs::create_dir_all(root.join("Projects/Arc")).unwrap();
        std::fs::write(root.join("Projects/Arc/new.md"), "new").unwrap();
        let p = archive_to_default(&root, "Archive/Projects/Arc 2", false, NOW + 2).unwrap();
        assert_eq!(p.info.path, "Projects/Arc 2");
        assert_eq!(
            std::fs::read_to_string(root.join("Projects/Arc/new.md")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_failed_move_restores_project_md() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        let before = read_md(&root, "Projects/Arc");
        // a file where the archive folder's parent must be: the folders cannot be created
        std::fs::write(root.join("Archive"), "a file").unwrap();
        let err = archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap_err();
        assert!(matches!(
            err,
            ProjectError::Io(_) | ProjectError::Invalid(_)
        ));
        assert_eq!(read_md(&root, "Projects/Arc"), before);
        assert!(root.join("Projects/Arc").is_dir());
    }

    #[test]
    fn unarchive_without_a_recorded_folder_goes_to_the_vault_root() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap();
        let path = root.join("Archive/Projects/Arc/project.md");
        let text = std::fs::read_to_string(&path).unwrap();
        let text: String = text
            .lines()
            .filter(|l| !l.starts_with(KEY_ARCHIVED_FROM))
            .map(|l| format!("{l}\n"))
            .collect();
        std::fs::write(&path, text).unwrap();
        let p = archive_to_default(&root, "Archive/Projects/Arc", false, NOW + 2).unwrap();
        assert_eq!(p.info.path, "Arc");
        assert!(root.join("Arc/project.md").is_file());
        // an invalid recorded folder (outside the vault) falls back the same way
        archive_to_default(&root, "Arc", true, NOW + 3).unwrap();
        let path = root.join("Archive/Projects/Arc/project.md");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replace(
                "writer-project-archived-from: Arc",
                "writer-project-archived-from: ../x",
            ),
        )
        .unwrap();
        let p = archive_to_default(&root, "Archive/Projects/Arc", false, NOW + 4).unwrap();
        assert_eq!(p.info.path, "Arc");
    }

    #[test]
    fn unarchive_creates_a_missing_parent() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        archive_to_default(&root, "Projects/Arc", true, NOW + 1).unwrap();
        std::fs::remove_dir_all(root.join("Projects")).unwrap();
        let p = archive_to_default(&root, "Archive/Projects/Arc", false, NOW + 2).unwrap();
        assert_eq!(p.info.path, "Projects/Arc");
    }

    #[test]
    fn a_project_already_in_the_archive_folder_is_only_flagged_and_a_flag_only_one_is_only_unflagged(
    ) {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        std::fs::create_dir_all(root.join("Archive/Projects")).unwrap();
        std::fs::rename(root.join("Projects/Arc"), root.join("Archive/Projects/Arc")).unwrap();
        let p = archive_to_default(&root, "Archive/Projects/Arc", true, NOW + 1).unwrap();
        assert_eq!(p.info.path, "Archive/Projects/Arc");
        assert_eq!(p.info.archived_at, Some(NOW + 1));
        assert!(!read_md(&root, "Archive/Projects/Arc").contains(KEY_ARCHIVED_FROM));
        // flagged elsewhere (by Copilot): unarchive removes the flag and leaves the folder
        create(&root, &req("Other"), NOW).unwrap();
        let path = root.join("Projects/Other/project.md");
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::write(
            &path,
            text.replacen("---\n", "---\ncopilot-project-archived-at: 5\n", 1),
        )
        .unwrap();
        let p = archive_to_default(&root, "Projects/Other", false, NOW + 2).unwrap();
        assert_eq!(p.info.path, "Projects/Other");
        assert_eq!(p.info.archived_at, None);
    }

    #[test]
    fn a_project_is_archived_into_projects_under_the_archive_folder() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        create(&root, &req("Two"), NOW).unwrap();
        let p = archive(
            &root,
            None,
            "Projects/Arc",
            true,
            "Old/Stuff",
            NOW + 1,
            None,
        )
        .unwrap();
        assert_eq!(p.info.path, "Old/Stuff/Projects/Arc");
        // a project elsewhere in the archive folder is only flagged, not moved
        std::fs::create_dir_all(root.join("Old/Stuff/Notes")).unwrap();
        std::fs::rename(root.join("Projects/Two"), root.join("Old/Stuff/Notes/Two")).unwrap();
        let p = archive(
            &root,
            None,
            "Old/Stuff/Notes/Two",
            true,
            "Old/Stuff",
            NOW + 2,
            None,
        )
        .unwrap();
        assert_eq!(p.info.path, "Old/Stuff/Notes/Two");
        assert_eq!(p.info.archived_at, Some(NOW + 2));
    }

    #[test]
    fn the_destination_is_projects_under_the_archive_folder_or_none_inside_it() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        let dest = |rel: &str, f: &str| archive_destination(&root, rel, f).unwrap();
        assert_eq!(
            dest("Projects/Arc", "Old/Stuff").as_deref(),
            Some("Old/Stuff/Projects")
        );
        assert_eq!(dest("Archive/Projects/Arc", "Archive"), None);
        assert_eq!(dest("Archive/Notes/Arc", "Archive"), None);
        // the archive folder inside the project: refused, as Archive refuses it
        assert!(matches!(
            archive_destination(&root, "Projects/Arc", "Projects/Arc/old"),
            Err(ProjectError::Invalid(_))
        ));
        // the folder `archive` really moves into is the one shown
        let moved = archive(
            &root,
            None,
            "Projects/Arc",
            true,
            "Old/Stuff",
            NOW + 1,
            None,
        )
        .unwrap();
        assert_eq!(moved.info.path, "Old/Stuff/Projects/Arc");
    }

    #[test]
    fn an_archive_folder_inside_the_project_is_refused() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        let err = archive(
            &root,
            None,
            "Projects/Arc",
            true,
            "Projects/Arc/old",
            NOW,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, ProjectError::Invalid(_)));
        assert!(root.join("Projects/Arc").is_dir());
        assert!(!read_md(&root, "Projects/Arc").contains(KEY_ARCHIVED));
    }

    #[test]
    fn archiving_a_project_rewrites_only_the_chat_notes_this_device_may_edit() {
        let (_d, root) = vault();
        create(&root, &req("Arc"), NOW).unwrap();
        std::fs::write(root.join("Projects/Arc/Note.md"), "# Note\n").unwrap();
        let own = "---\nwriter-chat-id: 22222222-2222-4222-8222-222222222222\nwriter-chat-owner: dev-a\nwriter-chat-owner-epoch: 1\n---\n\n[[Projects/Arc/Note]]\n";
        let foreign = "---\nwriter-chat-id: 11111111-1111-4111-8111-111111111111\nwriter-chat-owner: dev-b\nwriter-chat-owner-epoch: 1\n---\n\n[[Projects/Arc/Note]]\n";
        let legacy = "---\nwriter-chat-id: 33333333-3333-4333-8333-333333333333\n---\n\n[[Projects/Arc/Note]]\n";
        let chats = root.join("Projects/Arc/.chats");
        std::fs::create_dir_all(&chats).unwrap();
        std::fs::write(chats.join("2026-01-01-own-22222222.md"), own).unwrap();
        std::fs::write(chats.join("2026-01-01-foreign-11111111.md"), foreign).unwrap();
        std::fs::write(chats.join("2026-01-01-legacy-33333333.md"), legacy).unwrap();
        let data = TempDir::new().unwrap();
        let index = crate::index::Index::open_for_cli(&root, Some(data.path())).unwrap();
        let p = archive(
            &root,
            Some(&index),
            "Projects/Arc",
            true,
            ARCH,
            NOW + 1,
            Some("dev-a"),
        )
        .unwrap();
        assert_eq!(p.info.path, "Archive/Projects/Arc");
        let moved = root.join("Archive/Projects/Arc/.chats");
        assert_eq!(
            std::fs::read_to_string(moved.join("2026-01-01-own-22222222.md")).unwrap(),
            own.replace("Projects/Arc/Note", "Archive/Projects/Arc/Note"),
            "this device's own chat note follows the folder"
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("2026-01-01-foreign-11111111.md")).unwrap(),
            foreign,
            "another device's chat note is untouched"
        );
        assert_eq!(
            std::fs::read_to_string(moved.join("2026-01-01-legacy-33333333.md")).unwrap(),
            legacy.replace("Projects/Arc/Note", "Archive/Projects/Arc/Note"),
            "a legacy/unowned chat note follows the folder"
        );
        // unarchive back: a fresh index sees the archived paths
        let data2 = TempDir::new().unwrap();
        let index2 = crate::index::Index::open_for_cli(&root, Some(data2.path())).unwrap();
        let p = archive(
            &root,
            Some(&index2),
            "Archive/Projects/Arc",
            false,
            ARCH,
            NOW + 2,
            Some("dev-a"),
        )
        .unwrap();
        assert_eq!(p.info.path, "Projects/Arc");
        assert_eq!(
            std::fs::read_to_string(root.join("Projects/Arc/.chats/2026-01-01-own-22222222.md"))
                .unwrap(),
            own,
            "the own chat note's link comes back with the folder"
        );
        assert_eq!(
            std::fs::read_to_string(
                root.join("Projects/Arc/.chats/2026-01-01-foreign-11111111.md")
            )
            .unwrap(),
            foreign,
            "the foreign chat note stays untouched on the way back"
        );
    }

    #[test]
    fn list_skips_hidden_dirs_and_non_projects_and_sorts_by_last_use() {
        let (_d, root) = vault();
        create(&root, &req("Old"), NOW).unwrap();
        create(&root, &req("New"), NOW + 100).unwrap();
        // project.md without an id is not a project
        std::fs::create_dir_all(root.join("Notes")).unwrap();
        std::fs::write(root.join("Notes/project.md"), "---\ntitle: x\n---\n").unwrap();
        // inside a dot folder
        std::fs::create_dir_all(root.join(".hidden/P")).unwrap();
        std::fs::write(
            root.join(".hidden/P/project.md"),
            "---\ncopilot-project-id: z\n---\n",
        )
        .unwrap();
        // a project.md at the vault root is not a folder project
        std::fs::write(
            root.join("project.md"),
            "---\ncopilot-project-id: root\n---\n",
        )
        .unwrap();
        let names: Vec<_> = list(&root, false)
            .unwrap()
            .into_iter()
            .map(|p| p.info.name)
            .collect();
        assert_eq!(names, vec!["New", "Old"]);
    }

    #[test]
    fn a_walk_cut_short_is_reported_and_the_complete_list_refuses_it() {
        let (_d, root) = vault();
        create(&root, &req("A"), NOW).unwrap();
        create(&root, &req("B"), NOW + 100).unwrap();
        assert_eq!(list(&root, false).unwrap().len(), 2);
        assert_eq!(list_complete(&root, false).unwrap().len(), 2);
        // a folder bound or a project bound smaller than the vault is cut short and says so
        let (found, cut) = list_within(&root, false, 2, MAX_PROJECTS).unwrap();
        assert!(cut);
        assert!(found.len() < 2, "{}", found.len());
        let (found, cut) = list_within(&root, false, MAX_DIRS, 1).unwrap();
        assert!(cut);
        assert_eq!(found.len(), 1);
        // the message names the bounds the walk was given, not another pair
        assert_eq!(
            bounds_message(2, 3),
            "project discovery stopped at its bounds: over 2 folders, or 3 or more projects; dot folders and node_modules are skipped"
        );
    }

    /// The depth rule is `list_complete`'s too (pinned): a project `MAX_DEPTH` folders down is
    /// listed, one deeper is not, and the walk is not refused for it.
    #[test]
    fn list_complete_does_not_look_past_the_walks_depth() {
        let (_d, root) = vault();
        for n in [MAX_DEPTH, MAX_DEPTH + 1] {
            let rel = (1..=n)
                .map(|i| format!("d{i}"))
                .collect::<Vec<_>>()
                .join("/");
            let dir = root.join(&rel);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(PROJECT_FILE),
                format!("---\n{KEY_ID}: p-{n}\n{KEY_NAME}: P{n}\n---\n"),
            )
            .unwrap();
        }
        let names: Vec<String> = list_complete(&root, false)
            .unwrap()
            .into_iter()
            .map(|p| p.info.name)
            .collect();
        assert_eq!(names, vec![format!("P{MAX_DEPTH}")]);
    }

    /// A vault with more projects than the UI walk covers: `list` stops at its own project bound
    /// and returns that many, while `list_complete` (the linked-skills walk, with far larger
    /// bounds) returns every project.
    #[test]
    fn list_complete_returns_every_project_past_the_ui_walks_bound() {
        let (_d, root) = vault();
        for i in 0..=MAX_PROJECTS {
            let dir = root.join(format!("p{i:03}"));
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join(PROJECT_FILE),
                format!("---\n{KEY_ID}: p-{i}\n{KEY_NAME}: P{i}\n---\n"),
            )
            .unwrap();
        }
        assert_eq!(list(&root, false).unwrap().len(), MAX_PROJECTS);
        assert_eq!(list_complete(&root, false).unwrap().len(), MAX_PROJECTS + 1);
    }

    #[test]
    fn resolve_cwd_handles_root_and_projects() {
        let (_d, root) = vault();
        assert_eq!(resolve_cwd(&root, None).unwrap(), root);
        assert_eq!(resolve_cwd(&root, Some("")).unwrap(), root);
        create(&root, &req("C"), NOW).unwrap();
        assert_eq!(
            resolve_cwd(&root, Some("Projects/C")).unwrap(),
            root.join("Projects/C")
        );
        assert!(matches!(
            resolve_cwd(&root, Some("Projects/Nope")).unwrap_err(),
            ProjectError::NotFound(_)
        ));
    }

    #[test]
    fn a_project_is_created_with_the_two_keys_only_in_a_vault_that_keeps_them() {
        let (_d, root) = vault();
        create(&root, &req("Plain"), NOW).unwrap();
        let plain =
            std::fs::read_to_string(root.join("Projects/Plain").join(PROJECT_FILE)).unwrap();
        assert!(!plain.contains("created_at"));
        std::fs::create_dir_all(root.join(".writer")).unwrap();
        std::fs::write(
            root.join(".writer/config"),
            "workspace.note-timestamps = true\n",
        )
        .unwrap();
        create(&root, &req("Kept"), NOW).unwrap();
        for file in [PROJECT_FILE, AGENTS_FILE] {
            let text = std::fs::read_to_string(root.join("Projects/Kept").join(file)).unwrap();
            assert!(
                text.contains("created_at: 20") && text.contains("updated_at: 20"),
                "{file}"
            );
        }
        // a later change of the project is an update: `updated_at` is set, `created_at` stays
        let first = std::fs::read_to_string(root.join("Projects/Kept").join(PROJECT_FILE)).unwrap();
        let up = ProjectUpdate {
            description: Some("Another".into()),
            ..Default::default()
        };
        update(&root, "Projects/Kept", &up, NOW).unwrap();
        let after = std::fs::read_to_string(root.join("Projects/Kept").join(PROJECT_FILE)).unwrap();
        let get = |t: &str, k: &str| {
            patch::read_properties(t)
                .unwrap()
                .into_iter()
                .find(|p| p.name == k)
                .and_then(|p| p.value.as_str().map(str::to_string))
        };
        assert_eq!(get(&after, "created_at"), get(&first, "created_at"));
        assert!(get(&after, "updated_at") >= get(&first, "updated_at"));
    }

    #[test]
    fn write_preserves_when_agents_md_exists_race() {
        // create_new_file never replaces an existing file.
        let (_d, root) = vault();
        let f = root.join("x.md");
        assert!(create_new_file(&root, &f, "one").unwrap());
        assert!(!create_new_file(&root, &f, "two").unwrap());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "one");
    }

    #[cfg(unix)]
    #[test]
    fn archiving_a_project_through_a_symlinked_folder_is_refused_and_changes_nothing() {
        let (_d, root) = vault();
        create(&root, &req("Demo"), NOW).unwrap();
        std::fs::create_dir_all(root.join("Real")).unwrap();
        std::fs::rename(root.join("Projects/Demo"), root.join("Real/Demo")).unwrap();
        std::os::unix::fs::symlink(root.join("Real/Demo"), root.join("Projects/Demo")).unwrap();
        let project_md = std::fs::read_to_string(root.join("Real/Demo/project.md")).unwrap();
        assert!(matches!(
            archive_destination(&root, "Projects/Demo", ARCH),
            Err(ProjectError::Invalid(_))
        ));
        let err = archive(
            &root,
            None,
            "Projects/Demo",
            true,
            ARCH,
            NOW + 1,
            Some("dev-a"),
        )
        .unwrap_err();
        assert!(
            matches!(err, ProjectError::Invalid(ref m) if m.contains("link")),
            "{err}"
        );
        assert!(root.join("Real/Demo").is_dir());
        assert!(root
            .join("Projects/Demo")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!root.join("Archive/Projects/Demo").exists());
        assert_eq!(
            std::fs::read_to_string(root.join("Real/Demo/project.md")).unwrap(),
            project_md
        );
        // a normal (non-symlinked) project folder still archives
        create(&root, &req("Other"), NOW).unwrap();
        let p = archive(
            &root,
            None,
            "Projects/Other",
            true,
            ARCH,
            NOW + 2,
            Some("dev-a"),
        )
        .unwrap();
        assert_eq!(p.info.path, "Archive/Projects/Other");
    }
    #[cfg(unix)]
    #[test]
    fn a_project_through_an_in_vault_link_is_read_updated_and_started_but_not_archived() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("Real/Demo")).unwrap();
        make(&root, "Real/Demo", false, 1000).unwrap();
        std::fs::create_dir_all(root.join("Projects")).unwrap();
        std::os::unix::fs::symlink(root.join("Real/Demo"), root.join("Projects/Demo")).unwrap();
        // read through the in-vault link works (Decision 8: only moves/archive refuse a link)
        let detail = read(&root, "Projects/Demo").unwrap();
        assert_eq!(detail.info.name, "Demo");
        // chat start / cwd resolves through the link to the real folder
        let cwd = resolve_cwd(&root, Some("Projects/Demo")).unwrap();
        assert_eq!(cwd, root.join("Real/Demo"));
        // update through the link writes the project in place
        update(
            &root,
            "Projects/Demo",
            &ProjectUpdate {
                description: Some("Updated".into()),
                ..Default::default()
            },
            2000,
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(root.join("Real/Demo").join(PROJECT_FILE))
                .unwrap()
                .contains("Updated")
        );
        // archive still refuses the path through the link and changes nothing
        let err = archive(&root, None, "Projects/Demo", true, "Archive", 3000, None).unwrap_err();
        assert!(
            matches!(err, ProjectError::Invalid(ref m) if m.contains("link")),
            "{err:?}"
        );
        assert!(root
            .join("Projects/Demo")
            .symlink_metadata()
            .unwrap()
            .is_symlink());
    }
}
